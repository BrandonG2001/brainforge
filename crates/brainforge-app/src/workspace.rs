//! An open vault: file explorer, tabs, editor and reading view, sidebars and status bar.
//!
//! Notes autosave two seconds after typing stops. Before every write the file on disk
//! is compared with the version the tab last saw; if something else changed it, the
//! tab shows a conflict banner instead of overwriting, so external edits are never lost.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, anyhow};
use brainforge_core::{MetadataCache, Vault, VaultError, VaultFs, VaultPath, VaultWatcher};
use brainforge_markdown::{CodeTheme, Document, Subpath, parse_document};
use egui::{
    Align, Area, CollapsingHeader, Context, Event, Frame, Id, Key, KeyboardShortcut, Layout,
    Modifiers, Order, Panel, Pos2, Rect, RichText, Role, ScrollArea, Ui, WidgetInfo, vec2,
};

use crate::attachments::{ImageClipboard, embed_text, import_file, save_pasted_image};
use crate::diagrams::DiagramCache;
use crate::editor::buffer::{After, Edit, EditKind};
use crate::editor::preview::{BlockContext, LineKind};
use crate::editor::{
    CompletionKind, CompletionSource, EditorEnv, EditorMode, EditorState, EmbedResolver, HitTarget,
};
use crate::media::{AudioOutput, FileKind, FileView, file_uri};
use crate::reading::{
    CodeCache, HOVER_PREVIEW_SIZE, ReadingAction, ReadingEnv, ReadingResolver, section,
    show_blocks, show_document,
};

/// Quiet time after the last keystroke before a note is saved.
const AUTOSAVE_IDLE: Duration = Duration::from_secs(2);
/// Longest a note stays unsaved while typing continues.
const AUTOSAVE_MAX: Duration = Duration::from_secs(10);
/// How often the UI wakes up to poll the file watcher and autosave.
const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Bursts of file events on one path within this window are merged.
const WATCH_DEBOUNCE: Duration = Duration::from_millis(200);

/// Outside services the workspace uses; tests swap in fakes.
pub struct WorkspaceIo<'a> {
    /// Source of pasted images.
    pub clipboard: &'a mut dyn ImageClipboard,
    /// Opens a URL or file path in the system's default app.
    pub opener: &'a dyn Fn(&str),
    /// Code and diagram colors for the current theme.
    pub code_theme: CodeTheme,
}

/// An open vault and everything shown for it.
pub struct Workspace {
    root: PathBuf,
    vault: Vault,
    watcher: Option<VaultWatcher>,
    cache_path: Option<PathBuf>,
    tabs: Vec<Tab>,
    active: Option<usize>,
    left_open: bool,
    right_open: bool,
    /// Autocomplete names; `OnceCell` builds them lazily on first use after each change.
    names: OnceCell<Names>,
    tree: OnceCell<Folder>,
    diagrams: DiagramCache,
    code: CodeCache,
    audio: AudioOutput,
    hover: Option<HoverPreview>,
    error: Option<String>,
}

impl std::fmt::Debug for Workspace {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Workspace")
            .field("root", &self.root)
            .field("tabs", &self.tabs.len())
            .finish_non_exhaustive()
    }
}

/// One open tab.
struct Tab {
    path: VaultPath,
    content: TabContent,
}

enum TabContent {
    /// Boxed because a note tab is much larger than a file tab.
    Note(Box<NoteTab>),
    File(FileView),
}

/// An open note and its save state.
struct NoteTab {
    editor: EditorState,
    edit_mode: EditorMode,
    reading: bool,
    /// Hash of the file's text as this tab last read or wrote it.
    disk_hash: u64,
    /// Buffer revision that matches the disk.
    saved_revision: u64,
    first_unsaved_edit: Option<Instant>,
    last_edit: Option<Instant>,
    /// The file changed on disk while this tab had unsaved edits.
    conflict: bool,
    /// The file was deleted on disk.
    deleted: bool,
    /// Parsed text for the reading view, by buffer revision.
    rendered: Option<(u64, String, Document)>,
    outline: Option<(u64, Vec<OutlineEntry>)>,
    counts: Option<(u64, TextCounts)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OutlineEntry {
    level: u8,
    text: String,
    /// Char position of the heading.
    position: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TextCounts {
    words: usize,
    chars: usize,
}

/// A Ctrl+hover preview of a linked note.
struct HoverPreview {
    target: String,
    path: VaultPath,
    text: String,
    document: Document,
    subpath: Option<Subpath>,
    position: Pos2,
    /// Where the popup was drawn, so moving the pointer into it keeps it open.
    rect: Option<Rect>,
}

/// Explorer folder; `BTreeMap` keeps subfolders sorted by name.
#[derive(Debug, Default)]
struct Folder {
    folders: BTreeMap<String, Folder>,
    files: Vec<VaultPath>,
}

/// Autocomplete candidates with lowercase copies for matching.
#[derive(Debug, Default)]
struct Names {
    notes: Vec<(String, String)>,
    tags: Vec<(String, String)>,
}

/// Lookups for one note: completions, embeds and hover text.
struct Lookup<'a> {
    vault: &'a Vault,
    root: &'a Path,
    note: &'a VaultPath,
    names: &'a OnceCell<Names>,
    /// The note's own text, for `![[#Heading]]` self-embeds.
    current_text: Option<&'a str>,
}

/// What the user asked for this frame that needs `&mut Workspace`.
#[derive(Debug, Default)]
struct Requests {
    open: Option<(HitTarget, VaultPath)>,
    hover: Option<(HitTarget, VaultPath)>,
    open_path: Option<VaultPath>,
    activate: Option<usize>,
    close: Option<usize>,
    new_note: bool,
}

impl Workspace {
    /// Open the vault in `root` and start watching it.
    ///
    /// # Arguments
    ///
    /// * `root` - Vault folder
    /// * `cache_path` - Metadata cache file from earlier sessions (created on close)
    ///
    /// # Errors
    ///
    /// Returns an error if the folder is not a vault that can be indexed.
    pub fn open(root: &Path, cache_path: Option<PathBuf>) -> Result<Self> {
        let cache = cache_path
            .as_deref()
            .filter(|path| path.exists())
            .and_then(|path| MetadataCache::load(path).ok());
        let vault = Vault::open(root, cache)
            .with_context(|| format!("cannot open vault {}", root.display()))?;
        let watcher = VaultWatcher::start(root, WATCH_DEBOUNCE)
            .inspect_err(|error| tracing::warn!(%error, "file watcher unavailable"))
            .ok();
        Ok(Self {
            root: root.to_path_buf(),
            vault,
            watcher,
            cache_path,
            tabs: Vec::new(),
            active: None,
            left_open: true,
            right_open: true,
            names: OnceCell::new(),
            tree: OnceCell::new(),
            diagrams: DiagramCache::default(),
            code: CodeCache::default(),
            audio: AudioOutput::default(),
            hover: None,
            error: None,
        })
    }

    /// Show or hide the file explorer.
    pub fn toggle_left(&mut self) {
        self.left_open = !self.left_open;
    }

    /// Show or hide the backlinks and outline sidebar.
    pub fn toggle_right(&mut self) {
        self.right_open = !self.right_open;
    }

    /// True if the file explorer is shown.
    pub fn left_open(&self) -> bool {
        self.left_open
    }

    /// True if the right sidebar is shown.
    pub fn right_open(&self) -> bool {
        self.right_open
    }

    /// Create an `Untitled` note in the vault root and open it.
    ///
    /// # Arguments
    ///
    /// * `ctx` - For opening the tab
    pub fn new_note(&mut self, ctx: &Context) {
        let created = unique_path(&self.vault, "", "Untitled", "md")
            .and_then(|path| Ok(self.vault.create_note(&path, "").map(|_| path)?));
        match created {
            Ok(path) => {
                self.invalidate();
                self.open_path(ctx, &path);
                if let Some(note) = self.active_note_mut() {
                    note.editor.request_focus();
                }
            }
            Err(error) => self.error = Some(format!("Cannot create a note: {error:#}")),
        }
    }

    /// Open a vault file in a tab (or switch to it if it is open).
    ///
    /// # Arguments
    ///
    /// * `ctx` - For viewers that load in the background
    /// * `path` - File to open
    pub fn open_path(&mut self, ctx: &Context, path: &VaultPath) {
        if let Some(index) = self.tabs.iter().position(|tab| tab.path == *path) {
            self.active = Some(index);
            return;
        }
        let content = if path.is_markdown() {
            self.vault
                .read_text(path)
                .map(|text| TabContent::Note(Box::new(NoteTab::new(&text))))
                .map_err(anyhow::Error::from)
        } else {
            FileView::open(ctx, &path.to_fs_path(&self.root))
                .map(TabContent::File)
                .map_err(anyhow::Error::from)
        };
        match content {
            Ok(content) => {
                self.tabs.push(Tab {
                    path: path.clone(),
                    content,
                });
                self.active = Some(self.tabs.len() - 1);
            }
            Err(error) => self.error = Some(format!("Cannot open {path}: {error:#}")),
        }
    }

    /// Path of the active tab.
    pub fn active_path(&self) -> Option<&VaultPath> {
        self.active
            .and_then(|index| self.tabs.get(index))
            .map(|tab| &tab.path)
    }

    /// Text of the active note.
    #[cfg(test)]
    pub fn active_text(&self) -> Option<String> {
        self.active_note().map(|note| note.editor.buffer().text())
    }

    /// Save every note with unsaved edits now.
    ///
    /// A note in conflict with its file on disk is written to a
    /// `... (conflicted copy).md` next to it instead, so neither version is lost.
    pub fn save_all(&mut self) {
        for index in 0..self.tabs.len() {
            self.save_tab(index, true);
        }
    }

    /// Save everything and the metadata cache; call before closing the vault.
    pub fn close(&mut self) {
        self.save_all();
        if let Some(path) = &self.cache_path
            && let Err(error) = self.vault.save_cache(path)
        {
            tracing::warn!(%error, "cannot save the metadata cache");
        }
    }

    /// Draw the workspace: sidebars, status bar, tabs and the active view.
    ///
    /// # Arguments
    ///
    /// * `ui` - The window's root `Ui`, after the ribbon
    /// * `io` - Clipboard, opener and theme
    pub fn show(&mut self, ui: &mut Ui, io: &mut WorkspaceIo<'_>) {
        let ctx = ui.ctx().clone();
        ctx.request_repaint_after(POLL_INTERVAL);
        self.poll_watcher(&ctx);
        self.autosave();
        let mut requests = Requests::default();
        self.handle_shortcuts(&ctx, &mut requests);
        self.handle_drops(&ctx);
        self.handle_image_paste(&ctx, io.clipboard);

        if self.left_open {
            Panel::left("brainforge-explorer")
                .resizable(true)
                .default_size(240.0)
                .min_size(140.0)
                .show(ui, |ui| self.explorer(ui, &mut requests));
        }
        if self.right_open {
            Panel::right("brainforge-right-sidebar")
                .resizable(true)
                .default_size(240.0)
                .min_size(140.0)
                .show(ui, |ui| self.right_sidebar(ui, &mut requests));
        }
        Panel::bottom("brainforge-status-bar").show(ui, |ui| self.status_bar(ui));
        egui::CentralPanel::default().show(ui, |ui| {
            self.error_banner(ui);
            self.tab_bar(ui, &mut requests);
            ui.separator();
            self.active_view(ui, io, &mut requests);
        });
        self.hover_preview(ui, io.code_theme, &requests);
        self.apply_requests(&ctx, requests, io.opener);
    }

    fn active_note(&self) -> Option<&NoteTab> {
        match &self.tabs.get(self.active?)?.content {
            TabContent::Note(note) => Some(note),
            TabContent::File(_) => None,
        }
    }

    fn active_note_mut(&mut self) -> Option<&mut NoteTab> {
        match &mut self.tabs.get_mut(self.active?)?.content {
            TabContent::Note(note) => Some(note),
            TabContent::File(_) => None,
        }
    }

    /// Forget cached names and the explorer tree after the index changed.
    fn invalidate(&mut self) {
        self.names = OnceCell::new();
        self.tree = OnceCell::new();
    }

    fn poll_watcher(&mut self, ctx: &Context) {
        let Some(changes) = self.watcher.as_ref().map(VaultWatcher::poll) else {
            return;
        };
        if changes.is_empty() {
            return;
        }
        if let Err(error) = self.vault.apply_changes(&changes) {
            tracing::warn!(%error, "cannot apply file changes");
        }
        self.invalidate();
        for tab in &mut self.tabs {
            let touched = changes.needs_rescan()
                || changes
                    .paths()
                    .iter()
                    .any(|changed| tab.path.starts_with(changed));
            if !touched {
                continue;
            }
            match &mut tab.content {
                TabContent::Note(note) => note.sync_from_disk(&self.vault, &tab.path),
                TabContent::File(FileView::Image(path)) => ctx.forget_image(&file_uri(path)),
                TabContent::File(_) => {}
            }
        }
    }

    fn autosave(&mut self) {
        let now = Instant::now();
        for index in 0..self.tabs.len() {
            let due = match &self.tabs[index].content {
                TabContent::Note(note) => note.autosave_due(now),
                TabContent::File(_) => false,
            };
            if due {
                self.save_tab(index, false);
            }
        }
    }

    /// Save tab `index` if it has unsaved edits. With `force`, a conflict is resolved
    /// by writing a conflicted copy (used on close).
    fn save_tab(&mut self, index: usize, force: bool) {
        let Some(Tab {
            path,
            content: TabContent::Note(note),
        }) = self.tabs.get_mut(index)
        else {
            return;
        };
        if !note.is_dirty() {
            return;
        }
        let result = if note.conflict && force {
            note.save_conflicted_copy(&mut self.vault, path)
        } else {
            note.save(&mut self.vault, path)
        };
        if let Err(error) = result {
            self.error = Some(format!("Cannot save {path}: {error:#}"));
        }
        self.invalidate();
    }

    fn handle_shortcuts(&mut self, ctx: &Context, requests: &mut Requests) {
        let pressed = |key| {
            ctx.input_mut(|input| {
                input.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, key))
            })
        };
        if pressed(Key::S)
            && let Some(index) = self.active
        {
            self.save_tab(index, false);
        }
        if pressed(Key::N) {
            requests.new_note = true;
        }
        if pressed(Key::W) {
            requests.close = self.active;
        }
        if pressed(Key::E)
            && let Some(note) = self.active_note_mut()
        {
            note.reading = !note.reading;
        }
    }

    /// Import files dropped on the window and embed them at the cursor.
    fn handle_drops(&mut self, ctx: &Context) {
        let dropped: Vec<PathBuf> = ctx.input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .map(|file| file.path().to_path_buf())
                .filter(|path| !path.as_os_str().is_empty())
                .collect()
        });
        if dropped.is_empty() {
            return;
        }
        let Some(note_path) = self.active_note().and(self.active_path().cloned()) else {
            self.error = Some("Open a note to drop files into it.".to_owned());
            return;
        };
        let mut embeds = Vec::with_capacity(dropped.len());
        for source in &dropped {
            match import_file(&mut self.vault, &self.root, &note_path, source) {
                Ok(file) => embeds.push(embed_text(&self.vault, &file)),
                Err(error) => {
                    self.error = Some(format!("Cannot import {}: {error:#}", source.display()));
                }
            }
        }
        self.insert_into_active(&embeds.join("\n"));
    }

    /// Ctrl+V with an image on the clipboard saves it as an attachment.
    fn handle_image_paste(&mut self, ctx: &Context, clipboard: &mut dyn ImageClipboard) {
        let Some(note_path) = self.active_path().cloned() else {
            return;
        };
        let editing = self.active_note().is_some_and(|note| !note.reading)
            && ctx.memory(|memory| memory.has_focus(editor_id(&note_path)));
        let paste_key = ctx.input(|input| {
            let mut key = false;
            let mut text = false;
            for event in &input.events {
                match event {
                    Event::Key {
                        key: Key::V,
                        pressed: true,
                        modifiers,
                        ..
                    } if modifiers.command => key = true,
                    Event::Paste(_) => text = true,
                    _ => {}
                }
            }
            key && !text
        });
        if !editing || !paste_key {
            return;
        }
        let Some(image) = clipboard.image() else {
            return;
        };
        match save_pasted_image(
            &mut self.vault,
            &note_path,
            image,
            &timestamp(SystemTime::now()),
        ) {
            Ok(file) => {
                let embed = embed_text(&self.vault, &file);
                self.insert_into_active(&embed);
            }
            Err(error) => self.error = Some(format!("Cannot paste the image: {error:#}")),
        }
    }

    fn insert_into_active(&mut self, text: &str) {
        self.invalidate();
        if text.is_empty() {
            return;
        }
        if let Some(note) = self.active_note_mut() {
            note.editor.buffer_mut().insert(text, EditKind::Other);
            note.touch();
        }
    }

    fn explorer(&mut self, ui: &mut Ui, requests: &mut Requests) {
        ui.horizontal(|ui| {
            ui.strong("Files");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("New note").clicked() {
                    requests.new_note = true;
                }
            });
        });
        ui.separator();
        let tree = self.tree.get_or_init(|| build_tree(&self.vault));
        let active = self
            .active
            .and_then(|index| self.tabs.get(index))
            .map(|tab| &tab.path);
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            show_folder(ui, tree, "", active, requests);
        });
    }

    fn right_sidebar(&mut self, ui: &mut Ui, requests: &mut Requests) {
        let Some(index) = self.active else {
            ui.weak("No file open");
            return;
        };
        let path = self.tabs[index].path.clone();
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            CollapsingHeader::new("Backlinks")
                .default_open(true)
                .show(ui, |ui| {
                    let index_ref = self.vault.index();
                    let backlinks = index_ref
                        .id(&path)
                        .map_or(&[][..], |id| index_ref.backlinks(id));
                    if backlinks.is_empty() {
                        ui.weak("No backlinks");
                    }
                    for &id in backlinks {
                        if let Some(source) = index_ref.path(id)
                            && ui
                                .link(source.stem())
                                .on_hover_text(source.as_str())
                                .clicked()
                        {
                            requests.open_path = Some(source.clone());
                        }
                    }
                });
            let TabContent::Note(note) = &mut self.tabs[index].content else {
                return;
            };
            CollapsingHeader::new("Outline")
                .default_open(true)
                .show(ui, |ui| {
                    let outline = note.outline();
                    if outline.is_empty() {
                        ui.weak("No headings");
                    }
                    let mut jump = None;
                    for entry in outline {
                        ui.horizontal(|ui| {
                            ui.add_space(f32::from(entry.level.saturating_sub(1)) * 12.0);
                            if ui.link(&entry.text).clicked() {
                                jump = Some(entry.position);
                            }
                        });
                    }
                    if let Some(position) = jump {
                        note.reading = false;
                        note.editor.go_to(position);
                    }
                });
        });
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        let backlinks = self
            .active_path()
            .and_then(|path| self.vault.index().id(path))
            .map_or(0, |id| self.vault.index().backlinks(id).len());
        let Some(note) = self.active_note_mut() else {
            ui.weak(" ");
            return;
        };
        ui.horizontal(|ui| {
            let counts = note.counts();
            ui.label(format!("{} words", counts.words));
            ui.label(format!("{} characters", counts.chars));
            ui.label(format!("{backlinks} backlinks"));
            let state = if note.conflict {
                "Conflict"
            } else if note.is_dirty() {
                "Unsaved"
            } else {
                "Saved"
            };
            ui.label(state);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.selectable_label(note.reading, "Reading").clicked() {
                    note.reading = true;
                }
                let live = !note.reading && note.edit_mode == EditorMode::LivePreview;
                if ui.selectable_label(live, "Live preview").clicked() {
                    note.reading = false;
                    note.edit_mode = EditorMode::LivePreview;
                }
                let source = !note.reading && note.edit_mode == EditorMode::Source;
                if ui.selectable_label(source, "Source").clicked() {
                    note.reading = false;
                    note.edit_mode = EditorMode::Source;
                }
            });
        });
    }

    fn error_banner(&mut self, ui: &mut Ui) {
        let Some(error) = &self.error else {
            return;
        };
        let mut dismiss = false;
        Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.colored_label(ui.visuals().error_fg_color, error);
                dismiss = ui.small_button("Dismiss").clicked();
            });
        });
        if dismiss {
            self.error = None;
        }
    }

    fn tab_bar(&mut self, ui: &mut Ui, requests: &mut Requests) {
        ScrollArea::horizontal()
            .id_salt("brainforge-tabs")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for (index, tab) in self.tabs.iter().enumerate() {
                        let dirty =
                            matches!(&tab.content, TabContent::Note(note) if note.is_dirty());
                        let name = tab_title(&tab.path, dirty);
                        let close_label = format!("Close {name}");
                        if ui
                            .selectable_label(self.active == Some(index), name)
                            .clicked()
                        {
                            requests.activate = Some(index);
                        }
                        let close = ui.small_button("x").on_hover_text("Close tab");
                        // Name the button for screen readers ("x" alone says nothing).
                        close.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, true, close_label.as_str())
                        });
                        if close.clicked() {
                            requests.close = Some(index);
                        }
                        ui.add_space(6.0);
                    }
                });
            });
    }

    fn active_view(&mut self, ui: &mut Ui, io: &mut WorkspaceIo<'_>, requests: &mut Requests) {
        let Some(index) = self.active else {
            ui.centered_and_justified(|ui| {
                ui.weak("Open a file from the explorer, or press Ctrl+N for a new note.");
            });
            return;
        };
        // Destructuring borrows each field separately, so the tab can be `&mut` while
        // the vault and caches are borrowed alongside it.
        let Self {
            root,
            vault,
            tabs,
            names,
            diagrams,
            code,
            audio,
            ..
        } = self;
        let Tab { path, content } = &mut tabs[index];
        match content {
            TabContent::File(view) => {
                let opener = io.opener;
                view.show(ui, audio, &|file: &Path| opener(&file.to_string_lossy()));
            }
            TabContent::Note(note) => {
                note.banners(ui, vault, path);
                let lookup = Lookup {
                    vault,
                    root,
                    note: path,
                    names,
                    current_text: None,
                };
                if note.reading {
                    note.show_reading_and_act(
                        ui,
                        &lookup,
                        (diagrams, code),
                        io.code_theme,
                        requests,
                    );
                } else {
                    let mut env = EditorEnv {
                        id: editor_id(path),
                        mode: note.edit_mode,
                        spell: None,
                        completions: &lookup,
                        embeds: &lookup,
                        diagrams,
                        code_theme: io.code_theme,
                    };
                    let output = crate::editor::show(ui, &mut note.editor, &mut env);
                    if output.changed {
                        note.touch();
                    }
                    requests.open = output.open.map(|target| (target, path.clone()));
                    requests.hover = output.hover.map(|target| (target, path.clone()));
                }
            }
        }
    }

    fn hover_preview(&mut self, ui: &Ui, code_theme: CodeTheme, requests: &Requests) {
        let pointer = ui.ctx().pointer_latest_pos();
        let inside_popup = self
            .hover
            .as_ref()
            .and_then(|hover| hover.rect)
            .zip(pointer)
            .is_some_and(|(rect, pointer)| rect.contains(pointer));
        match &requests.hover {
            Some((HitTarget::Note(target), source))
                if self
                    .hover
                    .as_ref()
                    .is_none_or(|hover| hover.target != *target) =>
            {
                self.hover = self.load_hover(target, source, pointer.unwrap_or_default());
            }
            Some(_) => {}
            None if inside_popup => {}
            None => self.hover = None,
        }
        let Some(hover) = &mut self.hover else {
            return;
        };
        let lookup = Lookup {
            vault: &self.vault,
            root: &self.root,
            note: &hover.path,
            names: &self.names,
            current_text: Some(&hover.text),
        };
        let response = Area::new(Id::unique("brainforge-hover-preview"))
            .order(Order::Foreground)
            .fixed_pos(hover.position + vec2(12.0, 12.0))
            .show(ui.ctx(), |ui| {
                Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_max_size(HOVER_PREVIEW_SIZE);
                    ui.strong(hover.path.stem());
                    ScrollArea::vertical().show(ui, |ui| {
                        ui.set_width(HOVER_PREVIEW_SIZE.x);
                        let mut env = ReadingEnv::new(
                            ui,
                            &hover.text,
                            &lookup,
                            &mut self.diagrams,
                            &mut self.code,
                            code_theme,
                        );
                        match &hover.subpath {
                            Some(subpath) => show_blocks(
                                ui,
                                section(hover.document.blocks(), Some(subpath)),
                                &mut env,
                            ),
                            None => show_document(ui, &hover.document, &mut env),
                        }
                    });
                });
            });
        hover.rect = Some(response.response.rect);
    }

    fn load_hover(&self, target: &str, source: &VaultPath, position: Pos2) -> Option<HoverPreview> {
        let (name, subpath) = split_target(target);
        let index = self.vault.index();
        let path = index.path(index.resolve(name, source)?)?.clone();
        if !path.is_markdown() {
            return None;
        }
        let text = self.vault.read_text(&path).ok()?;
        Some(HoverPreview {
            target: target.to_owned(),
            document: parse_document(&text),
            path,
            text,
            subpath,
            position,
            rect: None,
        })
    }

    fn apply_requests(&mut self, ctx: &Context, requests: Requests, opener: &dyn Fn(&str)) {
        if let Some(index) = requests.activate {
            self.active = Some(index);
        }
        if let Some(path) = requests.open_path {
            self.open_path(ctx, &path);
        }
        if let Some((target, source)) = requests.open {
            self.follow_link(ctx, &target, &source, opener);
        }
        if requests.new_note {
            self.new_note(ctx);
        }
        if let Some(index) = requests.close {
            self.close_tab(index);
        }
    }

    /// Open a clicked link; unresolved note links create the note, like Obsidian.
    fn follow_link(
        &mut self,
        ctx: &Context,
        target: &HitTarget,
        source: &VaultPath,
        opener: &dyn Fn(&str),
    ) {
        let HitTarget::Note(target) = target else {
            if let HitTarget::External(url) = target {
                opener(url);
            }
            return;
        };
        let (name, subpath) = split_target(target);
        let index = self.vault.index();
        let resolved = index
            .resolve(name, source)
            .and_then(|id| index.path(id))
            .cloned();
        let path = match resolved {
            Some(path) => path,
            None => match create_linked_note(&mut self.vault, name) {
                Ok(path) => {
                    self.invalidate();
                    path
                }
                Err(error) => {
                    self.error = Some(format!("Cannot create {name}: {error:#}"));
                    return;
                }
            },
        };
        self.open_path(ctx, &path);
        if let Some(Subpath::Heading(heading)) = subpath
            && let Some(note) = self.active_note_mut()
            && let Some(entry) = note.outline().iter().find(|entry| entry.text == heading)
        {
            let position = entry.position;
            note.editor.go_to(position);
        }
    }

    /// Close a tab after saving it; a tab in conflict stays open until resolved.
    fn close_tab(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        if matches!(&self.tabs[index].content, TabContent::Note(note) if note.conflict) {
            self.error = Some("Resolve the conflict before closing this note.".to_owned());
            return;
        }
        self.save_tab(index, false);
        if matches!(&self.tabs[index].content, TabContent::Note(note) if note.is_dirty()) {
            return;
        }
        self.tabs.remove(index);
        self.active = match self.active {
            _ if self.tabs.is_empty() => None,
            Some(active) if active > index => Some(active - 1),
            Some(active) => Some(active.min(self.tabs.len() - 1)),
            None => None,
        };
    }
}

impl NoteTab {
    fn new(text: &str) -> Self {
        let editor = EditorState::new(text);
        let saved_revision = editor.buffer().revision();
        Self {
            editor,
            edit_mode: EditorMode::default(),
            reading: false,
            disk_hash: text_hash(text),
            saved_revision,
            first_unsaved_edit: None,
            last_edit: None,
            conflict: false,
            deleted: false,
            rendered: None,
            outline: None,
            counts: None,
        }
    }

    fn is_dirty(&self) -> bool {
        self.editor.buffer().revision() != self.saved_revision
    }

    /// Record an edit for the autosave timer.
    fn touch(&mut self) {
        let now = Instant::now();
        self.first_unsaved_edit.get_or_insert(now);
        self.last_edit = Some(now);
    }

    fn autosave_due(&self, now: Instant) -> bool {
        if !self.is_dirty() || self.conflict || self.deleted {
            return false;
        }
        let idle = self
            .last_edit
            .is_none_or(|last| now - last >= AUTOSAVE_IDLE);
        let overdue = self
            .first_unsaved_edit
            .is_some_and(|first| now - first >= AUTOSAVE_MAX);
        idle || overdue
    }

    fn mark_saved(&mut self, disk_hash: u64) {
        self.disk_hash = disk_hash;
        self.saved_revision = self.editor.buffer().revision();
        self.first_unsaved_edit = None;
        self.last_edit = None;
        self.conflict = false;
        self.deleted = false;
    }

    /// Write the buffer unless the file changed on disk since this tab last saw it.
    fn save(&mut self, vault: &mut Vault, path: &VaultPath) -> Result<()> {
        let text = self.editor.buffer().text();
        let exists = vault
            .fs()
            .stat(path)
            .with_context(|| format!("cannot inspect {path}"))?;
        if exists.is_some() {
            let disk = vault.read_text(path)?;
            if text_hash(&disk) != self.disk_hash {
                self.conflict = true;
                return Ok(());
            }
        }
        vault.write_note(path, &text)?;
        self.mark_saved(text_hash(&text));
        Ok(())
    }

    /// Keep both versions: write this tab's text to a new conflicted-copy note.
    fn save_conflicted_copy(&mut self, vault: &mut Vault, path: &VaultPath) -> Result<()> {
        let text = self.editor.buffer().text();
        let copy = unique_path(
            vault,
            path.parent(),
            &format!("{} (conflicted copy)", path.stem()),
            "md",
        )?;
        vault.create_note(&copy, &text)?;
        let disk = vault.read_text(path).unwrap_or_default();
        self.mark_saved(text_hash(&disk));
        Ok(())
    }

    /// React to the file changing on disk: reload if clean, flag a conflict if not.
    fn sync_from_disk(&mut self, vault: &Vault, path: &VaultPath) {
        match vault.fs().stat(path) {
            Ok(Some(_)) => {}
            Ok(None) => {
                self.deleted = true;
                return;
            }
            Err(error) => {
                tracing::warn!(%error, "cannot inspect an open note");
                return;
            }
        }
        let Ok(disk) = vault.read_text(path) else {
            return;
        };
        self.deleted = false;
        let disk_hash = text_hash(&disk);
        if disk_hash == self.disk_hash {
            return;
        }
        if self.is_dirty() {
            self.conflict = true;
        } else {
            self.load_text(&disk);
        }
    }

    /// Replace the buffer with `text` from disk (undoable).
    fn load_text(&mut self, text: &str) {
        self.editor.buffer_mut().replace_all(text);
        self.mark_saved(text_hash(text));
    }

    fn banners(&mut self, ui: &mut Ui, vault: &mut Vault, path: &VaultPath) {
        if self.conflict {
            let mut choice = None;
            Frame::group(ui.style()).show(ui, |ui| {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    "This note changed on disk while you were editing it.",
                );
                ui.horizontal(|ui| {
                    if ui.button("Keep my version").clicked() {
                        choice = Some(true);
                    }
                    if ui.button("Load disk version").clicked() {
                        choice = Some(false);
                    }
                });
            });
            match (choice, vault.read_text(path)) {
                (Some(true), Ok(disk)) => {
                    self.disk_hash = text_hash(&disk);
                    self.conflict = false;
                    if let Err(error) = self.save(vault, path) {
                        tracing::warn!(%error, "cannot save a note");
                    }
                }
                (Some(false), Ok(disk)) => self.load_text(&disk),
                (Some(_), Err(_)) => {
                    self.conflict = false;
                    self.deleted = true;
                }
                (None, _) => {}
            }
        }
        if self.deleted {
            let mut recreate = false;
            Frame::group(ui.style()).show(ui, |ui| {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    "This note was deleted on disk. Your text is still here.",
                );
                recreate = ui.button("Recreate file").clicked();
            });
            if recreate {
                let text = self.editor.buffer().text();
                match vault.write_note(path, &text) {
                    Ok(_) => self.mark_saved(text_hash(&text)),
                    Err(error) => tracing::warn!(%error, "cannot recreate a note"),
                }
            }
        }
    }

    fn show_reading(
        &mut self,
        ui: &mut Ui,
        lookup: &Lookup<'_>,
        diagrams: &mut DiagramCache,
        code: &mut CodeCache,
        code_theme: CodeTheme,
    ) -> Vec<ReadingAction> {
        let revision = self.editor.buffer().revision();
        if self
            .rendered
            .as_ref()
            .is_none_or(|(seen, ..)| *seen != revision)
        {
            let text = self.editor.buffer().text();
            let document = parse_document(&text);
            self.rendered = Some((revision, text, document));
        }
        let Some((_, text, document)) = &self.rendered else {
            return Vec::new();
        };
        let lookup = Lookup {
            current_text: Some(text),
            ..*lookup
        };
        let mut actions = Vec::new();
        ScrollArea::vertical()
            .id_salt("brainforge-reading")
            .auto_shrink(false)
            .show(ui, |ui| {
                Frame::new().inner_margin(12.0).show(ui, |ui| {
                    let mut env = ReadingEnv::new(ui, text, &lookup, diagrams, code, code_theme);
                    show_document(ui, document, &mut env);
                    actions = env.actions;
                });
            });
        actions
    }

    /// Flip the task box whose inner char is at `byte` in the source.
    fn toggle_task(&mut self, byte: usize) {
        let buffer = self.editor.buffer_mut();
        if byte >= buffer.rope().len_bytes() {
            return;
        }
        let position = buffer.rope().byte_to_char(byte);
        let checked = buffer.rope().char(position) != ' ';
        let mark = if checked { " " } else { "x" };
        buffer.apply(
            vec![Edit::new(position..position + 1, mark)],
            After::MapSelections,
            EditKind::Other,
        );
        self.touch();
    }

    fn outline(&mut self) -> &[OutlineEntry] {
        let revision = self.editor.buffer().revision();
        if self
            .outline
            .as_ref()
            .is_none_or(|(seen, _)| *seen != revision)
        {
            let buffer = self.editor.buffer();
            let lines = || (0..buffer.len_lines()).map(|line| buffer.line_text(line));
            // Headings inside code blocks, frontmatter and math are not headings.
            let context = BlockContext::new(lines());
            let entries = lines()
                .enumerate()
                .filter(|(line, _)| context.kind(*line) == LineKind::Text)
                .filter_map(|(line, text)| {
                    let (level, heading) = atx_heading(&text)?;
                    Some(OutlineEntry {
                        level,
                        text: heading.to_owned(),
                        position: buffer.line_start(line),
                    })
                })
                .collect();
            self.outline = Some((revision, entries));
        }
        self.outline.as_ref().map_or(&[], |(_, entries)| entries)
    }

    fn counts(&mut self) -> TextCounts {
        let revision = self.editor.buffer().revision();
        match self.counts {
            Some((seen, counts)) if seen == revision => counts,
            _ => {
                let counts = count_text(self.editor.buffer().rope().chunks());
                self.counts = Some((revision, counts));
                counts
            }
        }
    }

    /// Reading view plus its actions; task toggles apply here, the rest go to `requests`.
    fn show_reading_and_act(
        &mut self,
        ui: &mut Ui,
        lookup: &Lookup<'_>,
        caches: (&mut DiagramCache, &mut CodeCache),
        code_theme: CodeTheme,
        requests: &mut Requests,
    ) {
        let actions = self.show_reading(ui, lookup, caches.0, caches.1, code_theme);
        for action in actions {
            match action {
                ReadingAction::Open(target) => requests.open = Some((target, lookup.note.clone())),
                ReadingAction::Hover(target) => {
                    requests.hover = Some((target, lookup.note.clone()))
                }
                ReadingAction::ToggleTask(byte) => self.toggle_task(byte),
            }
        }
    }
}

impl Lookup<'_> {
    fn resolve(&self, target: &str) -> Option<&VaultPath> {
        let index = self.vault.index();
        index.path(index.resolve(split_target(target).0, self.note)?)
    }

    fn names(&self) -> &Names {
        self.names.get_or_init(|| build_names(self.vault))
    }
}

impl CompletionSource for Lookup<'_> {
    fn complete(&self, kind: CompletionKind, query: &str, limit: usize) -> Vec<String> {
        let names = self.names();
        let candidates = match kind {
            CompletionKind::Note => &names.notes,
            CompletionKind::Tag => &names.tags,
        };
        best_matches(candidates, query, limit)
    }
}

impl EmbedResolver for Lookup<'_> {
    fn image_uri(&self, target: &str) -> Option<String> {
        self.resolve(target)
            .map(|path| file_uri(&path.to_fs_path(self.root)))
    }
}

impl ReadingResolver for Lookup<'_> {
    fn image_uri(&self, target: &str) -> Option<String> {
        EmbedResolver::image_uri(self, target)
    }

    fn note_text(&self, target: &str) -> Option<String> {
        if target.is_empty() {
            return self.current_text.map(str::to_owned);
        }
        self.vault.read_text(self.resolve(target)?).ok()
    }
}

/// The editor's widget id for a note (stable while the note is open).
fn editor_id(path: &VaultPath) -> Id {
    Id::unique(("brainforge-editor", path.as_str()))
}

fn tab_title(path: &VaultPath, dirty: bool) -> String {
    let name = if path.is_markdown() {
        path.stem()
    } else {
        path.file_name()
    };
    if dirty {
        format!("{name} *")
    } else {
        name.to_owned()
    }
}

fn text_hash(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// Count words (runs of non-whitespace) and chars over text chunks (e.g. a rope's),
/// without copying the text. ASCII chunks are scanned as bytes, which is much faster.
fn count_text<'a>(chunks: impl Iterator<Item = &'a str>) -> TextCounts {
    let mut counts = TextCounts { words: 0, chars: 0 };
    let mut in_word = false;
    let mut visit = |word_char: bool| {
        if word_char && !in_word {
            counts.words += 1;
        }
        in_word = word_char;
    };
    for chunk in chunks {
        if chunk.is_ascii() {
            chunk
                .bytes()
                .for_each(|byte| visit(!byte.is_ascii_whitespace()));
            counts.chars += chunk.len();
        } else {
            chunk
                .chars()
                .for_each(|character| visit(!character.is_whitespace()));
            counts.chars += chunk.chars().count();
        }
    }
    counts
}

/// An ATX heading line (`## Title ##`): its level and text.
fn atx_heading(line: &str) -> Option<(u8, &str)> {
    let body = line
        .strip_prefix("   ")
        .or_else(|| line.strip_prefix("  "))
        .or_else(|| line.strip_prefix(' '))
        .unwrap_or(line);
    let level = body.bytes().take_while(|&byte| byte == b'#').count();
    let rest = &body[level..];
    if !(1..=6).contains(&level) || !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    let text = rest.trim();
    // Drop an optional closing run of `#` that follows a space.
    let without_closing = text.trim_end_matches('#');
    let text = if without_closing.is_empty() || without_closing.ends_with([' ', '\t']) {
        without_closing.trim_end()
    } else {
        text
    };
    // `as u8` is lossless: `level` is at most 6 here.
    Some((level as u8, text))
}

/// Split `Note#Heading` or `Note#^block` into the note and its subpath.
fn split_target(target: &str) -> (&str, Option<Subpath>) {
    match target.split_once('#') {
        None => (target, None),
        Some((name, rest)) => {
            let subpath = match rest.strip_prefix('^') {
                Some(block) => Subpath::Block(block.to_owned()),
                None => Subpath::Heading(rest.to_owned()),
            };
            (name, (!rest.is_empty()).then_some(subpath))
        }
    }
}

/// First free `folder/base.ext`, `folder/base 1.ext`, ...
fn unique_path(vault: &Vault, folder: &str, base: &str, extension: &str) -> Result<VaultPath> {
    for counter in 0_u32.. {
        let name = if counter == 0 {
            format!("{base}.{extension}")
        } else {
            format!("{base} {counter}.{extension}")
        };
        let path = VaultPath::in_folder(folder, &name)?;
        if vault
            .fs()
            .stat(&path)
            .with_context(|| format!("cannot inspect {path}"))?
            .is_none()
        {
            return Ok(path);
        }
    }
    Err(anyhow!("no free name for {base}"))
}

/// Create the note an unresolved link points at.
fn create_linked_note(vault: &mut Vault, target: &str) -> Result<VaultPath> {
    let has_extension = target
        .rsplit('/')
        .next()
        .is_some_and(|name| name.contains('.'));
    let path = if has_extension {
        VaultPath::new(target)?
    } else {
        VaultPath::new(&format!("{target}.md"))?
    };
    match vault.create_note(&path, "") {
        Ok(_) | Err(VaultError::AlreadyExists(_)) => Ok(path),
        Err(error) => Err(error.into()),
    }
}

fn build_tree(vault: &Vault) -> Folder {
    let mut root = Folder::default();
    for (_, path) in vault.index().files() {
        let parent = path.parent();
        let folder = parent
            .split('/')
            .filter(|segment| !segment.is_empty())
            .fold(&mut root, |folder, segment| {
                folder.folders.entry(segment.to_owned()).or_default()
            });
        folder.files.push(path.clone());
    }
    sort_files(&mut root);
    root
}

fn sort_files(folder: &mut Folder) {
    folder
        .files
        .sort_by_cached_key(|path| path.file_name().to_lowercase());
    folder.folders.values_mut().for_each(sort_files);
}

fn show_folder(
    ui: &mut Ui,
    folder: &Folder,
    prefix: &str,
    active: Option<&VaultPath>,
    requests: &mut Requests,
) {
    for (name, child) in &folder.folders {
        let path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        CollapsingHeader::new(name)
            .id_salt(("brainforge-folder", &path))
            .show(ui, |ui| show_folder(ui, child, &path, active, requests));
    }
    for file in &folder.files {
        let name = if file.is_markdown() {
            file.stem()
        } else {
            file.file_name()
        };
        let mut text = RichText::new(name);
        if !file.is_markdown() && FileKind::of(file.file_name()) == FileKind::Other {
            text = text.weak();
        }
        if ui.selectable_label(active == Some(file), text).clicked() {
            requests.open_path = Some(file.clone());
        }
    }
}

fn build_names(vault: &Vault) -> Names {
    let index = vault.index();
    let mut tags = BTreeSet::new();
    let notes = index
        .files()
        .map(|(id, path)| {
            if let Some(metadata) = index.metadata(id) {
                tags.extend(metadata.tags().iter().map(|tag| tag.as_str()));
            }
            let name = match (index.is_name_unique(id), path.is_markdown()) {
                (true, true) => path.stem().to_owned(),
                (true, false) => path.file_name().to_owned(),
                (false, true) => path.as_str().trim_end_matches(".md").to_owned(),
                (false, false) => path.as_str().to_owned(),
            };
            let lower = name.to_lowercase();
            (name, lower)
        })
        .collect();
    let tags = tags
        .into_iter()
        .map(|tag| (tag.to_owned(), tag.to_lowercase()))
        .collect();
    Names { notes, tags }
}

/// How well `candidate` matches `query` (both lowercase): lower is better.
/// 0 = prefix, 1 = substring, 2 = in-order letters; `None` = no match.
fn match_rank(candidate: &str, query: &str) -> Option<u8> {
    if candidate.starts_with(query) {
        return Some(0);
    }
    if candidate.contains(query) {
        return Some(1);
    }
    let mut letters = candidate.chars();
    query
        .chars()
        .all(|wanted| letters.any(|letter| letter == wanted))
        .then_some(2)
}

/// The `limit` best candidates for `query`: best rank, then shortest, then alphabetical.
fn best_matches(candidates: &[(String, String)], query: &str, limit: usize) -> Vec<String> {
    let query = query.to_lowercase();
    let mut ranked: Vec<(u8, usize, &str)> = candidates
        .iter()
        .filter_map(|(name, lower)| Some((match_rank(lower, &query)?, name.len(), name.as_str())))
        .collect();
    // Partition so only the best `limit` need a full sort: O(n + limit log limit).
    if ranked.len() > limit && limit > 0 {
        ranked.select_nth_unstable(limit - 1);
    }
    ranked.truncate(limit);
    ranked.sort_unstable();
    ranked
        .into_iter()
        .map(|(_, _, name)| name.to_owned())
        .collect()
}

/// `YYYYMMDDHHMMSS` in UTC, as Obsidian names pasted images.
fn timestamp(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let shifted = days + 719_468;
    let era = shifted / 146_097;
    let day_of_era = shifted % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}{:02}{:02}{:02}",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::rc::Rc;

    use egui::vec2;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    use super::*;
    use crate::attachments::ClipboardImage;

    /// Clipboard fake that hands out one 2x2 image.
    #[derive(Default)]
    struct FakeClipboard {
        image: Option<ClipboardImage>,
    }

    impl ImageClipboard for FakeClipboard {
        fn image(&mut self) -> Option<ClipboardImage> {
            self.image.take()
        }
    }

    struct Fixture {
        vault: tempfile::TempDir,
        opened: Rc<RefCell<Vec<String>>>,
    }

    fn fixture() -> Fixture {
        let vault = tempfile::tempdir().unwrap();
        fs::write(
            vault.path().join("Home.md"),
            "# Home\n\nSee [[Other]] and [[Missing]].\n\n- [ ] task\n\n## Later\n",
        )
        .unwrap();
        fs::write(
            vault.path().join("Other.md"),
            "# Other\n\nBack to [[Home]] #project\n",
        )
        .unwrap();
        Fixture {
            vault,
            opened: Rc::default(),
        }
    }

    fn harness(fixture: &Fixture, clipboard: FakeClipboard) -> Harness<'static, Workspace> {
        let workspace = Workspace::open(fixture.vault.path(), None).unwrap();
        let opened = Rc::clone(&fixture.opened);
        let mut clipboard = clipboard;
        let opener = move |target: &str| opened.borrow_mut().push(target.to_owned());
        Harness::builder()
            .with_size(vec2(1000.0, 700.0))
            .build_ui_state(
                move |ui, workspace: &mut Workspace| {
                    let mut io = WorkspaceIo {
                        clipboard: &mut clipboard,
                        opener: &opener,
                        code_theme: CodeTheme::Dark,
                    };
                    workspace.show(ui, &mut io);
                },
                workspace,
            )
    }

    fn open(harness: &mut Harness<'_, Workspace>, name: &str) {
        let path = VaultPath::new(name).unwrap();
        let ctx = harness.ctx.clone();
        harness.state_mut().open_path(&ctx, &path);
        harness.run();
    }

    fn type_into_editor(harness: &mut Harness<'_, Workspace>, text: &str) {
        let editor = harness.get_by_label("Note editor");
        editor.focus();
        editor.type_text(text);
        harness.run();
    }

    fn read(fixture: &Fixture, name: &str) -> String {
        fs::read_to_string(fixture.vault.path().join(name)).unwrap()
    }

    #[test]
    fn explorer_lists_notes_and_opens_them_in_tabs() {
        let fixture = fixture();
        let mut harness = harness(&fixture, FakeClipboard::default());
        harness.run();

        harness.get_by_label("Home").click();
        harness.run();

        assert_eq!(harness.state().active_path().unwrap().as_str(), "Home.md");
        harness.get_by_label("Note editor");
        harness.get_by_label("Close Home");
    }

    #[test]
    fn typing_marks_unsaved_and_ctrl_s_saves() {
        let fixture = fixture();
        let mut harness = harness(&fixture, FakeClipboard::default());
        open(&mut harness, "Home.md");

        type_into_editor(&mut harness, "Hi ");
        harness.get_by_label("Unsaved");
        harness.key_press_modifiers(Modifiers::COMMAND, Key::S);
        harness.run();

        harness.get_by_label("Saved");
        assert!(read(&fixture, "Home.md").starts_with("Hi # Home"));
    }

    #[test]
    fn external_edit_during_typing_raises_conflict_and_keeps_both() {
        let fixture = fixture();
        let mut harness = harness(&fixture, FakeClipboard::default());
        open(&mut harness, "Home.md");
        type_into_editor(&mut harness, "Mine ");

        fs::write(fixture.vault.path().join("Home.md"), "Theirs\n").unwrap();
        harness.key_press_modifiers(Modifiers::COMMAND, Key::S);
        harness.run();

        harness.get_by_label("This note changed on disk while you were editing it.");
        assert_eq!(read(&fixture, "Home.md"), "Theirs\n");
        harness.get_by_label("Keep my version").click();
        harness.run();
        assert!(read(&fixture, "Home.md").starts_with("Mine # Home"));
    }

    #[test]
    fn load_disk_version_replaces_the_buffer_undoably() {
        let fixture = fixture();
        let mut harness = harness(&fixture, FakeClipboard::default());
        open(&mut harness, "Home.md");
        type_into_editor(&mut harness, "Mine ");
        fs::write(fixture.vault.path().join("Home.md"), "Theirs\n").unwrap();
        harness.key_press_modifiers(Modifiers::COMMAND, Key::S);
        harness.run();

        harness.get_by_label("Load disk version").click();
        harness.run();

        assert_eq!(harness.state().active_text().unwrap(), "Theirs\n");
        harness.get_by_label("Saved");
    }

    #[test]
    fn clean_tab_reloads_external_edits_and_flags_deletion() {
        let fixture = fixture();
        let mut harness = harness(&fixture, FakeClipboard::default());
        open(&mut harness, "Home.md");
        let path = VaultPath::new("Home.md").unwrap();

        fs::write(fixture.vault.path().join("Home.md"), "Changed\n").unwrap();
        let workspace = harness.state_mut();
        let TabContent::Note(note) = &mut workspace.tabs[0].content else {
            panic!()
        };
        note.sync_from_disk(&workspace.vault, &path);
        assert_eq!(note.editor.buffer().text(), "Changed\n");
        assert!(!note.is_dirty());

        fs::remove_file(fixture.vault.path().join("Home.md")).unwrap();
        note.sync_from_disk(&workspace.vault, &path);
        harness.run();
        harness.get_by_label("This note was deleted on disk. Your text is still here.");
        harness.get_by_label("Recreate file").click();
        harness.run();
        assert_eq!(read(&fixture, "Home.md"), "Changed\n");
    }

    #[test]
    fn closing_in_conflict_is_refused_and_save_all_writes_a_copy() {
        let fixture = fixture();
        let mut harness = harness(&fixture, FakeClipboard::default());
        open(&mut harness, "Home.md");
        type_into_editor(&mut harness, "Mine ");
        fs::write(fixture.vault.path().join("Home.md"), "Theirs\n").unwrap();
        harness.key_press_modifiers(Modifiers::COMMAND, Key::S);
        harness.run();

        harness.key_press_modifiers(Modifiers::COMMAND, Key::W);
        harness.run();
        assert_eq!(harness.state().tabs.len(), 1);
        harness.state_mut().save_all();

        assert_eq!(read(&fixture, "Home.md"), "Theirs\n");
        assert!(read(&fixture, "Home (conflicted copy).md").starts_with("Mine # Home"));
    }

    #[test]
    fn reading_view_renders_and_toggles_tasks() {
        let fixture = fixture();
        let mut harness = harness(&fixture, FakeClipboard::default());
        open(&mut harness, "Home.md");

        harness.key_press_modifiers(Modifiers::COMMAND, Key::E);
        harness.run();
        assert!(harness.query_by_label("Note editor").is_none());
        harness.get_by_label_contains("See Other");
        harness.get_by_role(Role::CheckBox).click();
        harness.run();

        assert!(
            harness
                .state()
                .active_text()
                .unwrap()
                .contains("- [x] task")
        );
        harness.get_by_label("Unsaved");
    }

    #[test]
    fn unresolved_link_creates_the_note() {
        let fixture = fixture();
        let mut harness = harness(&fixture, FakeClipboard::default());
        open(&mut harness, "Home.md");
        let ctx = harness.ctx.clone();
        let source = VaultPath::new("Home.md").unwrap();

        let workspace = harness.state_mut();
        workspace.follow_link(&ctx, &HitTarget::Note("Missing".into()), &source, &|_| {});
        workspace.follow_link(
            &ctx,
            &HitTarget::External("https://example.com".into()),
            &source,
            &|url| {
                assert_eq!(url, "https://example.com");
            },
        );

        assert_eq!(workspace.active_path().unwrap().as_str(), "Missing.md");
        assert!(fixture.vault.path().join("Missing.md").exists());
    }

    #[test]
    fn sidebars_show_backlinks_and_outline_that_jumps() {
        let fixture = fixture();
        let mut harness = harness(&fixture, FakeClipboard::default());
        open(&mut harness, "Home.md");

        harness.get_by_role_and_label(Role::Link, "Other").click();
        harness.run();
        assert_eq!(harness.state().active_path().unwrap().as_str(), "Other.md");
        open(&mut harness, "Home.md");
        harness.get_by_label("Later").click();
        harness.run();

        let TabContent::Note(note) = &harness.state().tabs[0].content else {
            panic!()
        };
        let position = note.editor.buffer().primary().head;
        assert_eq!(note.editor.buffer().line_of(position), 6);
        harness.get_by_label("1 backlinks");
    }

    #[test]
    fn status_bar_switches_modes_and_counts_words() {
        let fixture = fixture();
        let mut harness = harness(&fixture, FakeClipboard::default());
        open(&mut harness, "Other.md");

        harness.get_by_label("6 words");
        harness.get_by_label("Source").click();
        harness.run();

        let TabContent::Note(note) = &harness.state().tabs[0].content else {
            panic!()
        };
        assert_eq!(note.edit_mode, EditorMode::Source);
    }

    #[test]
    fn new_note_shortcut_creates_untitled_notes() {
        let fixture = fixture();
        let mut harness = harness(&fixture, FakeClipboard::default());
        harness.run();

        harness.key_press_modifiers(Modifiers::COMMAND, Key::N);
        harness.run();
        harness.key_press_modifiers(Modifiers::COMMAND, Key::N);
        harness.run();

        assert!(fixture.vault.path().join("Untitled.md").exists());
        assert_eq!(
            harness.state().active_path().unwrap().as_str(),
            "Untitled 1.md"
        );
    }

    #[test]
    fn pasting_an_image_saves_and_embeds_it() {
        let fixture = fixture();
        let clipboard = FakeClipboard {
            image: Some(ClipboardImage {
                width: 2,
                height: 2,
                rgba: vec![255; 16],
            }),
        };
        let mut harness = harness(&fixture, clipboard);
        open(&mut harness, "Other.md");
        harness.get_by_label("Note editor").focus();
        harness.run();

        harness.key_press_modifiers(Modifiers::COMMAND, Key::V);
        harness.run();

        let text = harness.state().active_text().unwrap();
        assert!(text.starts_with("![[Pasted image "), "{text}");
        assert!(
            harness
                .state()
                .vault
                .index()
                .files()
                .any(|(_, path)| path.extension() == Some("png"))
        );
    }

    #[test]
    fn hover_preview_loads_the_linked_section() {
        let fixture = fixture();
        let workspace = Workspace::open(fixture.vault.path(), None).unwrap();
        let source = VaultPath::new("Other.md").unwrap();

        let preview = workspace
            .load_hover("Home#Later", &source, Pos2::ZERO)
            .unwrap();

        assert_eq!(preview.path.as_str(), "Home.md");
        assert_eq!(preview.subpath, Some(Subpath::Heading("Later".into())));
        assert!(
            workspace
                .load_hover("Nowhere", &source, Pos2::ZERO)
                .is_none()
        );
    }

    #[test]
    fn completion_ranks_prefix_matches_first() {
        let fixture = fixture();
        let workspace = Workspace::open(fixture.vault.path(), None).unwrap();
        let note = VaultPath::new("Home.md").unwrap();
        let lookup = Lookup {
            vault: &workspace.vault,
            root: &workspace.root,
            note: &note,
            names: &workspace.names,
            current_text: None,
        };

        assert_eq!(
            lookup.complete(CompletionKind::Note, "o", 8),
            vec!["Other", "Home"]
        );
        assert_eq!(
            lookup.complete(CompletionKind::Note, "hme", 8),
            vec!["Home"]
        );
        assert_eq!(
            lookup.complete(CompletionKind::Tag, "pro", 8),
            vec!["project"]
        );
        assert!(lookup.complete(CompletionKind::Note, "zz", 8).is_empty());
    }

    #[test]
    fn best_matches_keeps_only_the_limit() {
        let names: Vec<(String, String)> = ["abc", "ab", "xab", "a_b"]
            .iter()
            .map(|name| ((*name).to_owned(), (*name).to_owned()))
            .collect();

        assert_eq!(best_matches(&names, "ab", 2), vec!["ab", "abc"]);
        assert_eq!(best_matches(&names, "ab", 0), Vec::<String>::new());
    }

    #[test]
    fn helpers_split_targets_count_text_and_format_time() {
        assert_eq!(split_target("Note"), ("Note", None));
        assert_eq!(
            split_target("Note#^id"),
            ("Note", Some(Subpath::Block("id".into())))
        );
        assert_eq!(split_target("Note#"), ("Note", None));
        assert_eq!(
            count_text(["two wo", "rds\n  é"].into_iter()),
            TextCounts {
                words: 3,
                chars: 13
            }
        );
        assert_eq!(atx_heading("## Title ##"), Some((2, "Title")));
        assert_eq!(atx_heading("# C#"), Some((1, "C#")));
        assert_eq!(atx_heading("#tag"), None);
        assert_eq!(atx_heading("    # code"), None);
        assert_eq!(atx_heading("#"), Some((1, "")));
        assert_eq!(timestamp(UNIX_EPOCH), "19700101000000");
        assert_eq!(
            timestamp(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            "20231114221320"
        );
        assert_eq!(
            timestamp(UNIX_EPOCH + Duration::from_secs(951_782_400)),
            "20000229000000"
        );
    }
}
