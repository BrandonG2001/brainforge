//! An open vault: sidebars, split panes with tabs, editor and reading view, status bar,
//! quick switcher and pop-out windows.
//!
//! Notes autosave two seconds after typing stops. Before every write the file on disk
//! is compared with the version last seen; if something else changed it, the note
//! shows a conflict banner instead of overwriting, so external edits are never lost.
//!
//! One shared document holds each open note's text, shared by every tab showing it;
//! each tab has its own cursor, scroll position and history.

mod bookmarks;
mod doc;
mod explorer;
mod lookup;
mod panes;
mod persist;
mod search;
mod sidebar;
mod switcher;
mod util;

use std::cell::OnceCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context as _, Result};
use brainforge_core::{MetadataCache, Vault, VaultPath, VaultWatcher};
use brainforge_markdown::{CodeTheme, Subpath};
use egui::{
    Align, Area, CentralPanel, Context, Event, Frame, Id, Key, Layout, Modal, Order, Panel, Pos2,
    Rect, RichText, Role, ScrollArea, TextEdit, Ui, ViewportBuilder, ViewportId, WidgetInfo, vec2,
};

use self::bookmarks::Bookmarks;
use self::doc::NoteDoc;
use self::explorer::Explorer;
use self::lookup::{Lookup, Names};
use self::panes::{Pane, PaneId, PaneTree, SplitAxis, Tab, TabContent};
use self::persist::SavedWorkspace;
use self::search::SearchPane;
use self::sidebar::{Panels, Sidebar, SidebarView};
use self::switcher::Switcher;
use self::util::{create_linked_note, display_name, split_target, timestamp, unique_path};
use crate::attachments::{ImageClipboard, embed_text, import_file, save_pasted_image};
use crate::commands::Command;
use crate::diagrams::DiagramCache;
use crate::editor::buffer::{EditKind, ViewId};
use crate::editor::{EditorEnv, EditorMode, EditorState, HitTarget};
use crate::graph::{GraphSource, GraphView};
use crate::media::{AudioOutput, FileView, file_uri};
use crate::reading::{
    CodeCache, HOVER_PREVIEW_SIZE, ReadingAction, ReadingEnv, section, show_blocks, show_document,
};
use crate::search::{QueryBlocks, SearchService};

/// How often the UI wakes up to poll the file watcher and autosave.
const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Bursts of file events on one path within this window are merged.
const WATCH_DEBOUNCE: Duration = Duration::from_millis(200);
/// Files remembered for the empty quick switcher.
const RECENT_FILES: usize = 20;

/// Outside services the workspace uses; tests swap in fakes.
pub struct WorkspaceIo<'a> {
    /// Source of pasted images.
    pub clipboard: &'a mut dyn ImageClipboard,
    /// Opens a URL or file path in the system's default app.
    pub opener: &'a dyn Fn(&str),
    /// Code and diagram colors for the current theme.
    pub code_theme: CodeTheme,
}

/// Where to open a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenIn {
    /// In the active tab (a new tab if it is pinned).
    Current,
    /// In a new tab next to the active one.
    NewTab,
    /// In a new pane next to the active one.
    Split(SplitAxis),
}

/// Something the user asked for while the UI was drawn, applied afterwards (when
/// nothing else is borrowed).
#[derive(Debug, Clone, PartialEq)]
enum Action {
    Open {
        path: VaultPath,
        how: OpenIn,
    },
    /// Follow a link; `pane` is the pane it was clicked in (`None`: the active one).
    Follow {
        target: HitTarget,
        source: VaultPath,
        pane: Option<PaneId>,
        how: OpenIn,
    },
    /// Open a note at a zero-based line.
    OpenAt {
        path: VaultPath,
        line: usize,
    },
    /// Open a bookmarked file, at a heading if one is given.
    OpenBookmark {
        path: VaultPath,
        heading: Option<String>,
    },
    Reveal(VaultPath),
    Focus(PaneId),
    Activate {
        pane: PaneId,
        tab: usize,
    },
    Close {
        pane: PaneId,
        tab: usize,
    },
    Run(Command),
    Jump(usize),
    Dialog(Dialog),
    Move {
        from: VaultPath,
        folder: String,
    },
    NewNoteIn(String),
    ToggleBookmark(VaultPath, Option<String>),
    BookmarkFolder(String),
    BookmarkSearch(String),
    RemoveBookmark(Vec<usize>),
    /// Show the search pane with this query.
    OpenSearch(String),
    /// Save every note, then preview the search pane's replacement.
    PreviewReplace,
    /// Make the previewed replacements in the files still checked.
    ApplyReplace,
    OpenExternal(VaultPath),
}

/// A modal dialog.
#[derive(Debug, Clone, PartialEq)]
enum Dialog {
    Rename { path: VaultPath, name: String },
    NewFolder { parent: String, name: String },
    Delete { path: VaultPath },
}

/// A pane tree in its own OS window.
#[derive(Debug)]
struct PopOut {
    id: u64,
    tree: PaneTree,
    closed: bool,
}

/// A Ctrl+hover preview of a linked note.
struct HoverPreview {
    target: String,
    path: VaultPath,
    text: String,
    document: brainforge_markdown::Document,
    subpath: Option<Subpath>,
    position: Pos2,
    /// Where the popup was drawn, so moving the pointer into it keeps it open.
    rect: Option<Rect>,
}

/// An open vault and everything shown for it.
pub struct Workspace {
    root: PathBuf,
    vault: Vault,
    watcher: Option<VaultWatcher>,
    cache_path: Option<PathBuf>,
    /// Bumps on every index change (sidebar caches key on it).
    generation: u64,
    /// Bumps when files or folders appear, vanish or move (the explorer keys on it).
    structure: u64,
    docs: HashMap<VaultPath, NoteDoc>,
    layout: PaneTree,
    windows: Vec<PopOut>,
    active_pane: PaneId,
    next_id: u64,
    left: Sidebar,
    right: Sidebar,
    explorer: Explorer,
    bookmarks: Bookmarks,
    panels: Panels,
    /// Keeps the search index in step with the vault.
    search: SearchService,
    search_pane: SearchPane,
    queries: QueryBlocks,
    /// The active note's neighborhood, shown in a sidebar.
    local_graph: GraphView,
    /// Autocomplete names; `OnceCell` builds them lazily on first use after a change.
    names: OnceCell<Names>,
    diagrams: DiagramCache,
    code: CodeCache,
    audio: AudioOutput,
    hover: Option<HoverPreview>,
    switcher: Option<Switcher>,
    dialog: Option<Dialog>,
    recent: Vec<VaultPath>,
    /// Saved layout, applied on the first frame (opening files needs the context).
    restore: Option<SavedWorkspace>,
    error: Option<String>,
}

impl std::fmt::Debug for Workspace {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Workspace")
            .field("root", &self.root)
            .field("docs", &self.docs.len())
            .finish_non_exhaustive()
    }
}

impl Workspace {
    /// Open the vault in `root`, start watching it and load its saved layout.
    ///
    /// # Arguments
    ///
    /// * `root` - Vault folder
    /// * `cache_path` - Metadata cache file from earlier sessions (written on close)
    ///
    /// # Errors
    ///
    /// Returns an error if the folder cannot be indexed.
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
        let mut error = None;
        let bookmarks = Bookmarks::load(&vault).unwrap_or_else(|load_error| {
            error = Some(format!("{load_error:#}"));
            Bookmarks::default()
        });
        let restore = SavedWorkspace::load(&vault)
            .inspect_err(|load_error| tracing::warn!(error = %format!("{load_error:#}"), "layout not restored"))
            .ok()
            .flatten();
        let search_folder = cache_path
            .as_deref()
            .map(|path| path.with_extension("search"));
        let search = SearchService::start(root, search_folder.as_deref())?;
        search.sync(&vault);
        let queries = QueryBlocks::new(search.handle().clone());
        Ok(Self {
            root: root.to_path_buf(),
            vault,
            watcher,
            cache_path,
            generation: 0,
            structure: 0,
            docs: HashMap::new(),
            layout: PaneTree::Leaf(Pane::new(PaneId(0))),
            windows: Vec::new(),
            active_pane: PaneId(0),
            next_id: 1,
            left: Sidebar::left(),
            right: Sidebar::right(),
            explorer: Explorer::default(),
            bookmarks,
            panels: Panels::default(),
            search,
            search_pane: SearchPane::default(),
            queries,
            local_graph: GraphView::new(true),
            names: OnceCell::new(),
            diagrams: DiagramCache::default(),
            code: CodeCache::default(),
            audio: AudioOutput::default(),
            hover: None,
            switcher: None,
            dialog: None,
            recent: Vec::new(),
            restore,
            error,
        })
    }

    /// True if the left sidebar is shown.
    pub fn left_open(&self) -> bool {
        self.left.open
    }

    /// True if the right sidebar is shown.
    pub fn right_open(&self) -> bool {
        self.right.open
    }

    /// Path of the active tab's file.
    pub fn active_path(&self) -> Option<&VaultPath> {
        let pane = self.pane(self.active_pane)?;
        pane.active_tab()?.history.current()
    }

    /// Text of the active note.
    #[cfg(test)]
    pub fn active_text(&self) -> Option<String> {
        Some(self.docs.get(self.active_path()?)?.buffer.text())
    }

    /// True if keyboard focus is on a note editor or nowhere, so editor hotkeys apply.
    ///
    /// # Arguments
    ///
    /// * `ctx` - The egui context
    pub fn editor_scope(&self, ctx: &Context) -> bool {
        let Some(focused) = ctx.memory(|memory| memory.focused()) else {
            return true;
        };
        self.all_panes()
            .into_iter()
            .flat_map(|pane| &pane.tabs)
            .any(|tab| match &tab.content {
                TabContent::Note(view) => editor_id(view.editor.view()) == focused,
                TabContent::Empty | TabContent::File(_) | TabContent::Graph(_) => false,
            })
    }

    /// True while a popup (quick switcher or dialog) takes the keyboard.
    pub fn modal_open(&self) -> bool {
        self.switcher.is_some() || self.dialog.is_some()
    }

    /// Open a file.
    ///
    /// # Arguments
    ///
    /// * `ctx` - For viewers that load in the background
    /// * `path` - File to open
    /// * `how` - Which tab or pane to use
    pub fn open_path(&mut self, ctx: &Context, path: &VaultPath, how: OpenIn) {
        self.open_file(ctx, path, how);
    }

    /// Save every note with unsaved edits now. With `force`, a note in conflict with
    /// its file is written to a `... (conflicted copy).md` instead, so nothing is lost.
    pub fn save_all(&mut self, force: bool) {
        let paths: Vec<VaultPath> = self.docs.keys().cloned().collect();
        for path in paths {
            self.save_doc(&path, force);
        }
    }

    /// Save everything, the metadata cache and the layout; call before closing.
    pub fn close(&mut self) {
        self.save_all(true);
        if let Some(path) = &self.cache_path
            && let Err(error) = self.vault.save_cache(path)
        {
            tracing::warn!(%error, "cannot save the metadata cache");
        }
        if let Err(error) = SavedWorkspace::capture(self).save(&self.vault) {
            tracing::warn!(error = %format!("{error:#}"), "cannot save the layout");
        }
    }

    /// Run a command; returns false if it is not a workspace command.
    ///
    /// # Arguments
    ///
    /// * `ctx` - The egui context
    /// * `command` - What to run
    /// * `opener` - Opens files in the system's default app
    pub fn execute(&mut self, ctx: &Context, command: Command, opener: &dyn Fn(&str)) -> bool {
        if let Some(editor_command) = command.editor_command() {
            if let Some((tab, _)) = self.active_note_tab()
                && let Some(view) = tab.note_view()
                && !view.reading
            {
                view.editor.queue(editor_command);
            }
            return true;
        }
        let active_path = self.active_path().cloned();
        match command {
            Command::QuickSwitcher => self.switcher = Some(Switcher::default()),
            Command::NewNote => self.new_note_in(ctx, ""),
            Command::NewFolder => {
                self.dialog = Some(Dialog::NewFolder {
                    parent: String::new(),
                    name: String::new(),
                });
            }
            Command::Save => {
                if let Some(path) = active_path {
                    self.save_doc(&path, false);
                }
            }
            Command::RenameFile => {
                if let Some(path) = active_path {
                    self.dialog = Some(Dialog::Rename {
                        name: display_name(&path).to_owned(),
                        path,
                    });
                }
            }
            Command::DeleteFile => {
                if let Some(path) = active_path {
                    self.dialog = Some(Dialog::Delete { path });
                }
            }
            Command::RevealFile => {
                if let Some(path) = active_path {
                    self.reveal(path);
                }
            }
            Command::OpenExternally => {
                if let Some(path) = active_path {
                    opener(&path.to_fs_path(&self.root).to_string_lossy());
                }
            }
            Command::CloseTab => {
                if let Some(pane) = self.pane(self.active_pane) {
                    let tab = pane.active;
                    self.close_tab(self.active_pane, tab);
                }
            }
            Command::CloseOtherTabs => self.close_other_tabs(),
            Command::NextTab | Command::PreviousTab => {
                let forward = command == Command::NextTab;
                if let Some(pane) = self.pane_mut(self.active_pane)
                    && !pane.tabs.is_empty()
                {
                    let count = pane.tabs.len();
                    pane.active = (pane.active + if forward { 1 } else { count - 1 }) % count;
                }
            }
            Command::GoBack | Command::GoForward => {
                self.step_history(ctx, command == Command::GoBack)
            }
            Command::TogglePin => {
                if let Some(tab) = self
                    .pane_mut(self.active_pane)
                    .and_then(Pane::active_tab_mut)
                {
                    tab.pinned = !tab.pinned;
                }
            }
            Command::SplitRight | Command::SplitDown => {
                let axis = if command == Command::SplitRight {
                    SplitAxis::Horizontal
                } else {
                    SplitAxis::Vertical
                };
                self.split_active(ctx, axis, active_path);
            }
            Command::FocusNextPane => {
                let panes: Vec<PaneId> = self.all_panes().iter().map(|pane| pane.id).collect();
                if let Some(index) = panes.iter().position(|&id| id == self.active_pane) {
                    self.active_pane = panes[(index + 1) % panes.len()];
                }
            }
            Command::ToggleLinkPane => self.toggle_link(),
            Command::MoveToNewWindow => self.move_to_window(),
            Command::ToggleLeftSidebar => self.left.open = !self.left.open,
            Command::ToggleRightSidebar => self.right.open = !self.right.open,
            Command::ToggleReadingView | Command::SourceMode | Command::LivePreviewMode => {
                if let Some((tab, _)) = self.active_note_tab()
                    && let Some(view) = tab.note_view()
                {
                    match command {
                        Command::SourceMode => {
                            view.reading = false;
                            view.edit_mode = EditorMode::Source;
                        }
                        Command::LivePreviewMode => {
                            view.reading = false;
                            view.edit_mode = EditorMode::LivePreview;
                        }
                        _ => view.reading = !view.reading,
                    }
                }
            }
            Command::ShowFiles => self.show_view(SidebarView::Files),
            Command::ShowSearch => {
                self.show_view(SidebarView::Search);
                self.search_pane.focus();
            }
            Command::ReplaceInFiles => {
                self.show_view(SidebarView::Search);
                self.search_pane.open_replace();
            }
            Command::ShowBookmarks => self.show_view(SidebarView::Bookmarks),
            Command::ShowTags => self.show_view(SidebarView::Tags),
            Command::ShowProperties => self.show_view(SidebarView::Properties),
            Command::ShowBacklinks => self.show_view(SidebarView::Backlinks),
            Command::ShowOutgoingLinks => self.show_view(SidebarView::OutgoingLinks),
            Command::ShowOutline => self.show_view(SidebarView::Outline),
            Command::ShowLocalGraph => self.show_view(SidebarView::LocalGraph),
            Command::OpenGraph => self.open_graph(),
            Command::BookmarkFile => {
                if let Some(path) = active_path {
                    self.toggle_bookmark(&path, None);
                }
            }
            Command::BookmarkHeading => {
                let heading = self.active_note_tab().and_then(|(tab, docs)| {
                    let path = tab.history.current()?.clone();
                    let view = tab.note_view()?.editor.view();
                    let doc = docs.get_mut(&path)?;
                    doc.buffer.activate_view(view);
                    let head = doc.buffer.primary().head;
                    Some((path, doc.heading_at(head)?))
                });
                if let Some((path, heading)) = heading {
                    self.toggle_bookmark(&path, Some(format!("#{heading}")));
                }
            }
            _ => return false,
        }
        true
    }

    /// Draw the workspace: sidebars, status bar, panes, pop-out windows and popups.
    ///
    /// # Arguments
    ///
    /// * `ui` - The window's root `Ui`, after the ribbon
    /// * `io` - Clipboard, opener and theme
    pub fn show(&mut self, ui: &mut Ui, io: &mut WorkspaceIo<'_>) {
        let ctx = ui.ctx().clone();
        ctx.request_repaint_after(POLL_INTERVAL);
        if let Some(saved) = self.restore.take() {
            saved.apply(self, &ctx);
        }
        self.poll_watcher(&ctx);
        self.autosave();
        self.panels.poll();
        self.handle_drops(&ctx);
        self.handle_image_paste(&ctx, io.clipboard);

        let mut actions = Vec::new();
        let mut hover = None;
        if self.left.open {
            let shown = Panel::left("brainforge-left-sidebar")
                .resizable(true)
                .default_size(self.left.width)
                .min_size(160.0)
                .show(ui, |ui| self.sidebar(ui, true, &mut actions));
            self.left.width = shown.response.rect.width();
        }
        if self.right.open {
            let shown = Panel::right("brainforge-right-sidebar")
                .resizable(true)
                .default_size(self.right.width)
                .min_size(160.0)
                .show(ui, |ui| self.sidebar(ui, false, &mut actions));
            self.right.width = shown.response.rect.width();
        }
        Panel::bottom("brainforge-status-bar").show(ui, |ui| self.status_bar(ui));
        CentralPanel::default().show(ui, |ui| {
            self.error_banner(ui);
            // The tree is taken out while drawn so panes and the rest of `self` can be
            // borrowed separately; `take` leaves an empty tree for that time.
            let mut layout = std::mem::take(&mut self.layout);
            layout.show(ui, &mut |ui, pane| {
                self.show_pane(ui, pane, io, &mut actions, &mut hover);
            });
            self.layout = layout;
        });
        self.show_windows(&ctx, io, &mut actions, &mut hover);
        self.hover_preview(&ctx, io.code_theme, hover);
        self.show_switcher(&ctx, &mut actions);
        self.show_dialog(&ctx);
        for action in actions {
            self.apply(&ctx, action, io.opener);
        }
    }

    fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Note that the index changed; `structural` when files appeared, vanished or moved
    /// (the search index then re-checks every file's stamp).
    fn invalidate(&mut self, structural: bool) {
        self.generation += 1;
        if structural {
            self.structure += 1;
            self.search.sync(&self.vault);
        }
        self.names = OnceCell::new();
    }

    fn all_panes(&self) -> Vec<&Pane> {
        let mut panes = self.layout.panes();
        panes.extend(self.windows.iter().flat_map(|window| window.tree.panes()));
        panes
    }

    fn all_panes_mut(&mut self) -> Vec<&mut Pane> {
        let mut panes = self.layout.panes_mut();
        panes.extend(
            self.windows
                .iter_mut()
                .flat_map(|window| window.tree.panes_mut()),
        );
        panes
    }

    fn pane(&self, id: PaneId) -> Option<&Pane> {
        self.all_panes().into_iter().find(|pane| pane.id == id)
    }

    fn pane_mut(&mut self, id: PaneId) -> Option<&mut Pane> {
        self.all_panes_mut().into_iter().find(|pane| pane.id == id)
    }

    /// The active tab if it shows a note, with the open documents (borrowed together).
    fn active_note_tab(&mut self) -> Option<(&mut Tab, &mut HashMap<VaultPath, NoteDoc>)> {
        let pane = self.active_pane;
        let index = self.pane(pane)?.active;
        let (tab, docs) = self.tab_with_docs(pane, index)?;
        matches!(tab.content, TabContent::Note(_)).then_some((tab, docs))
    }

    /// A tab with the open documents, borrowed together: the panes and `docs` are
    /// separate fields, so both can be changed at once.
    fn tab_with_docs(
        &mut self,
        pane: PaneId,
        index: usize,
    ) -> Option<(&mut Tab, &mut HashMap<VaultPath, NoteDoc>)> {
        let pane = self
            .layout
            .panes_mut()
            .into_iter()
            .chain(
                self.windows
                    .iter_mut()
                    .flat_map(|window| window.tree.panes_mut()),
            )
            .find(|candidate| candidate.id == pane)?;
        Some((pane.tabs.get_mut(index)?, &mut self.docs))
    }

    /// True if any tab shows the note at `path`.
    fn showing(&self, path: &VaultPath) -> bool {
        self.all_panes()
            .iter()
            .flat_map(|pane| &pane.tabs)
            .any(|tab| {
                matches!(tab.content, TabContent::Note(_)) && tab.history.current() == Some(path)
            })
    }

    fn save_doc(&mut self, path: &VaultPath, force: bool) {
        let Some(doc) = self.docs.get_mut(path) else {
            return;
        };
        if !doc.is_dirty() {
            return;
        }
        let result = if doc.conflict && force {
            doc.save_conflicted_copy(&mut self.vault, path)
        } else {
            doc.save(&mut self.vault, path)
        };
        if let Err(error) = result {
            self.error = Some(format!("Cannot save {path}: {error:#}"));
        }
        self.invalidate(false);
        self.search.update(&self.vault, [path]);
    }

    /// Drop a note's document when no tab shows it any more (after saving it).
    fn release_doc(&mut self, path: &VaultPath) {
        if self.showing(path) {
            return;
        }
        self.save_doc(path, false);
        if self.docs.get(path).is_some_and(|doc| !doc.is_dirty()) {
            self.docs.remove(path);
        }
    }

    fn content_for(&mut self, ctx: &Context, tab_id: u64, path: &VaultPath) -> Result<TabContent> {
        if !path.is_markdown() {
            return Ok(TabContent::File(FileView::open(
                ctx,
                &path.to_fs_path(&self.root),
            )?));
        }
        if !self.docs.contains_key(path) {
            let text = self.vault.read_text(path)?;
            self.docs.insert(path.clone(), NoteDoc::new(&text));
        }
        Ok(TabContent::Note(Box::new(panes::NoteView {
            editor: EditorState::new(ViewId(tab_id)),
            reading: false,
            edit_mode: EditorMode::default(),
            reading_scroll: 0.0,
            restore_reading_scroll: None,
        })))
    }

    /// Show the tab's current history entry, replacing what it showed before.
    fn load_tab(&mut self, ctx: &Context, pane: PaneId, index: usize, previous: Option<VaultPath>) {
        let Some(tab) = self.pane(pane).and_then(|pane| pane.tabs.get(index)) else {
            return;
        };
        let (tab_id, path) = (tab.id, tab.history.current().cloned());
        let content = match path
            .as_ref()
            .map(|path| self.content_for(ctx, tab_id, path))
        {
            None => Ok(TabContent::Empty),
            Some(result) => result,
        };
        let content = content.unwrap_or_else(|error| {
            self.error = Some(format!(
                "Cannot open {}: {error:#}",
                path.as_ref().map_or("", |path| path.as_str())
            ));
            TabContent::Empty
        });
        let Some(tab) = self
            .pane_mut(pane)
            .and_then(|pane| pane.tabs.get_mut(index))
        else {
            return;
        };
        let old = std::mem::replace(&mut tab.content, content);
        self.release(old, previous);
        if let Some(path) = path {
            self.recent.retain(|recent| *recent != path);
            self.recent.insert(0, path);
            self.recent.truncate(RECENT_FILES);
        }
    }

    /// Clean up after a tab stops showing `path`.
    fn release(&mut self, content: TabContent, path: Option<VaultPath>) {
        let Some(path) = path else {
            return;
        };
        if let TabContent::Note(view) = content
            && let Some(doc) = self.docs.get_mut(&path)
        {
            doc.buffer.forget_view(view.editor.view());
        }
        self.release_doc(&path);
    }

    /// Insert an empty tab after the active one in `pane`; returns its index.
    fn add_tab(&mut self, pane: PaneId) -> Option<usize> {
        let id = self.next_id();
        let pane = self.pane_mut(pane)?;
        let index = if pane.tabs.is_empty() {
            0
        } else {
            pane.active + 1
        };
        pane.tabs.insert(index, Tab::new(id));
        pane.active = index;
        Some(index)
    }

    /// Open `path`; returns where it was shown.
    fn open_file(
        &mut self,
        ctx: &Context,
        path: &VaultPath,
        how: OpenIn,
    ) -> Option<(PaneId, usize)> {
        if self.pane(self.active_pane).is_none() {
            self.active_pane = self.layout.panes()[0].id;
        }
        let pane = match how {
            OpenIn::Split(axis) => self.split_pane(axis)?,
            OpenIn::Current | OpenIn::NewTab => self.active_pane,
        };
        let reuse = how == OpenIn::Current
            && self
                .pane(pane)
                .and_then(Pane::active_tab)
                .is_some_and(|tab| !tab.pinned);
        let index = if reuse {
            self.pane(pane)?.active
        } else {
            self.add_tab(pane)?
        };
        let tab = &mut self.pane_mut(pane)?.tabs[index];
        let previous = tab.history.current().cloned();
        if previous.as_ref() == Some(path) && !matches!(tab.content, TabContent::Empty) {
            return Some((pane, index));
        }
        tab.history.push(path.clone());
        self.load_tab(ctx, pane, index, previous);
        self.active_pane = pane;
        Some((pane, index))
    }

    /// A new empty pane next to the active one.
    fn split_pane(&mut self, axis: SplitAxis) -> Option<PaneId> {
        let id = PaneId(self.next_id());
        let target = self.active_pane;
        let pane = Pane::new(id);
        let tree = if self.layout.contains(target) {
            &mut self.layout
        } else {
            &mut self
                .windows
                .iter_mut()
                .find(|window| window.tree.contains(target))?
                .tree
        };
        // `split` hands the pane back (`Err`) only if the target is not in the tree.
        tree.split(target, axis, pane).is_ok().then_some(id)
    }

    fn split_active(&mut self, ctx: &Context, axis: SplitAxis, path: Option<VaultPath>) {
        match path {
            Some(path) => {
                self.open_file(ctx, &path, OpenIn::Split(axis));
            }
            None => {
                if let Some(pane) = self.split_pane(axis) {
                    self.active_pane = pane;
                }
            }
        }
    }

    fn step_history(&mut self, ctx: &Context, back: bool) {
        let pane = self.active_pane;
        let Some(pane_ref) = self.pane_mut(pane) else {
            return;
        };
        let index = pane_ref.active;
        let Some(tab) = pane_ref.tabs.get_mut(index) else {
            return;
        };
        let previous = tab.history.current().cloned();
        let moved = if back {
            tab.history.back()
        } else {
            tab.history.forward()
        };
        if moved {
            self.load_tab(ctx, pane, index, previous);
        }
    }

    /// Close a tab (after saving); a note in conflict stays open until resolved.
    fn close_tab(&mut self, pane_id: PaneId, index: usize) {
        let Some(pane) = self.pane(pane_id) else {
            return;
        };
        let Some(tab) = pane.tabs.get(index) else {
            return;
        };
        let path = tab.history.current().cloned();
        let in_conflict = matches!(tab.content, TabContent::Note(_))
            && path
                .as_ref()
                .and_then(|path| self.docs.get(path))
                .is_some_and(|doc| doc.conflict);
        if in_conflict {
            self.error = Some("Resolve the conflict before closing this note.".to_owned());
            return;
        }
        let Some(pane) = self.pane_mut(pane_id) else {
            return;
        };
        let tab = pane.tabs.remove(index);
        if pane.active > index || pane.active >= pane.tabs.len() {
            pane.active = pane.active.saturating_sub(1);
        }
        let now_empty = pane.tabs.is_empty();
        self.release(tab.content, path);
        if now_empty {
            self.remove_pane(pane_id);
        }
    }

    /// Remove an empty pane unless it is the main window's last one.
    fn remove_pane(&mut self, id: PaneId) {
        let removed = if self.layout.contains(id) {
            self.layout.remove(id).is_some()
        } else {
            for window in &mut self.windows {
                if window.tree.contains(id) && window.tree.remove(id).is_none() {
                    // The window's only pane is now empty: close the window.
                    window.closed = true;
                }
            }
            true
        };
        if removed && self.active_pane == id {
            self.active_pane = self.layout.panes()[0].id;
        }
    }

    fn close_other_tabs(&mut self) {
        let pane_id = self.active_pane;
        loop {
            let Some(pane) = self.pane(pane_id) else {
                return;
            };
            let active = pane.active;
            let victim = pane
                .tabs
                .iter()
                .enumerate()
                .find(|(index, tab)| *index != active && !tab.pinned)
                .map(|(index, _)| index);
            let Some(victim) = victim else {
                return;
            };
            let count = pane.tabs.len();
            self.close_tab(pane_id, victim);
            if self
                .pane(pane_id)
                .is_none_or(|pane| pane.tabs.len() == count)
            {
                return;
            }
        }
    }

    /// Link the active pane with the next one, or unlink it if linked.
    fn toggle_link(&mut self) {
        let panes: Vec<(PaneId, Option<u64>)> = self
            .all_panes()
            .iter()
            .map(|pane| (pane.id, pane.link))
            .collect();
        let Some(index) = panes.iter().position(|(id, _)| *id == self.active_pane) else {
            return;
        };
        if panes.len() < 2 {
            self.error = Some("Split the workspace first to link panes.".to_owned());
            return;
        }
        let (active, link) = panes[index];
        if link.is_some() {
            if let Some(pane) = self.pane_mut(active) {
                pane.link = None;
            }
            return;
        }
        let next = panes[(index + 1) % panes.len()].0;
        let group = self.next_id();
        for id in [active, next] {
            if let Some(pane) = self.pane_mut(id) {
                pane.link = Some(group);
            }
        }
    }

    /// Move the active tab into a new OS window.
    fn move_to_window(&mut self) {
        let pane_id = self.active_pane;
        let Some(pane) = self.pane_mut(pane_id) else {
            return;
        };
        if pane.tabs.is_empty() {
            return;
        }
        let index = pane.active;
        let tab = pane.tabs.remove(index);
        pane.active = pane.active.min(pane.tabs.len().saturating_sub(1));
        if pane.tabs.is_empty() {
            self.remove_pane(pane_id);
        }
        let mut new_pane = Pane::new(PaneId(self.next_id()));
        new_pane.tabs.push(tab);
        self.active_pane = new_pane.id;
        let id = self.next_id();
        self.windows.push(PopOut {
            id,
            tree: PaneTree::Leaf(new_pane),
            closed: false,
        });
    }

    /// Move a closed window's tabs back into the main window.
    fn merge_closed_windows(&mut self) {
        let (closed, open): (Vec<PopOut>, Vec<PopOut>) = std::mem::take(&mut self.windows)
            .into_iter()
            .partition(|window| window.closed);
        self.windows = open;
        let target = self.layout.panes()[0].id;
        let tabs: Vec<Tab> = closed
            .into_iter()
            .flat_map(|mut window| {
                window
                    .tree
                    .panes_mut()
                    .into_iter()
                    .flat_map(|pane| std::mem::take(&mut pane.tabs))
                    .collect::<Vec<_>>()
            })
            .collect();
        if !self
            .all_panes()
            .iter()
            .any(|pane| pane.id == self.active_pane)
        {
            self.active_pane = target;
        }
        if let Some(pane) = self.layout.pane_mut(target) {
            pane.tabs.extend(tabs);
        }
    }

    /// Open the vault's graph in a new tab of the active pane.
    fn open_graph(&mut self) {
        if self.pane(self.active_pane).is_none() {
            self.active_pane = self.layout.panes()[0].id;
        }
        let pane = self.active_pane;
        if let Some(index) = self.add_tab(pane)
            && let Some(tab) = self
                .pane_mut(pane)
                .and_then(|pane| pane.tabs.get_mut(index))
        {
            tab.content = TabContent::Graph(Box::new(GraphView::new(false)));
        }
    }

    fn show_view(&mut self, view: SidebarView) {
        for sidebar in [&mut self.left, &mut self.right] {
            if sidebar.select(view) {
                sidebar.open = true;
            }
        }
    }

    fn reveal(&mut self, path: VaultPath) {
        self.show_view(SidebarView::Files);
        self.explorer.reveal(path);
    }

    fn toggle_bookmark(&mut self, path: &VaultPath, subpath: Option<String>) {
        self.bookmarks.toggle_file(path, subpath.as_deref());
        self.save_bookmarks();
    }

    fn save_bookmarks(&mut self) {
        if let Err(error) = self.bookmarks.save(&self.vault) {
            self.error = Some(format!("{error:#}"));
        }
    }

    fn new_note_in(&mut self, ctx: &Context, folder: &str) {
        let created = unique_path(&self.vault, folder, "Untitled", "md")
            .and_then(|path| Ok(self.vault.create_note(&path, "").map(|_| path)?));
        match created {
            Ok(path) => {
                self.invalidate(true);
                if let Some((pane, index)) = self.open_file(ctx, &path, OpenIn::Current)
                    && let Some(view) = self
                        .pane_mut(pane)
                        .and_then(|pane| pane.tabs.get_mut(index))
                        .and_then(Tab::note_view)
                {
                    view.editor.request_focus();
                }
            }
            Err(error) => self.error = Some(format!("Cannot create a note: {error:#}")),
        }
    }

    /// Move or rename a file or folder, rewriting links, and update everything that
    /// refers to it.
    fn rename(&mut self, from: &VaultPath, to: &VaultPath) -> Result<()> {
        // Linking notes are rewritten on disk: save edits first so none are lost.
        self.save_all(false);
        self.vault.rename(from, to)?;
        let moved: Vec<VaultPath> = self
            .docs
            .keys()
            .filter(|path| path.starts_with(from))
            .cloned()
            .collect();
        for old in moved {
            if let (Some(doc), Some(new)) = (self.docs.remove(&old), old.rebase(from, to)) {
                self.docs.insert(new, doc);
            }
        }
        for pane in self.all_panes_mut() {
            for tab in &mut pane.tabs {
                tab.history.rebase(from, to);
            }
        }
        for recent in &mut self.recent {
            if let Some(moved) = recent.rebase(from, to) {
                *recent = moved;
            }
        }
        if self.bookmarks.rebase(from, to) {
            self.save_bookmarks();
        }
        for (path, doc) in &mut self.docs {
            doc.sync_from_disk(&self.vault, path);
        }
        self.invalidate(true);
        Ok(())
    }

    /// Move a file or folder to the trash and close what showed it.
    fn delete(&mut self, path: &VaultPath) -> Result<()> {
        self.vault.delete(path)?;
        let victims: Vec<(PaneId, u64)> = self
            .all_panes()
            .iter()
            .flat_map(|pane| {
                pane.tabs
                    .iter()
                    .filter(|tab| {
                        tab.history
                            .current()
                            .is_some_and(|current| current.starts_with(path))
                    })
                    .map(|tab| (pane.id, tab.id))
                    .collect::<Vec<_>>()
            })
            .collect();
        self.docs.retain(|open, _| !open.starts_with(path));
        for (pane_id, tab_id) in victims {
            if let Some(index) = self
                .pane(pane_id)
                .and_then(|pane| pane.tabs.iter().position(|tab| tab.id == tab_id))
            {
                self.close_tab(pane_id, index);
            }
        }
        for pane in self.all_panes_mut() {
            for tab in &mut pane.tabs {
                tab.history.remove(path);
            }
        }
        self.recent.retain(|recent| !recent.starts_with(path));
        if self.bookmarks.remove_path(path) {
            self.save_bookmarks();
        }
        self.invalidate(true);
        Ok(())
    }

    fn poll_watcher(&mut self, ctx: &Context) {
        let Some(changes) = self.watcher.as_ref().map(VaultWatcher::poll) else {
            return;
        };
        if changes.is_empty() {
            return;
        }
        let indexed_before: Vec<bool> = changes
            .paths()
            .iter()
            .map(|path| self.vault.index().id(path).is_some())
            .collect();
        if let Err(error) = self.vault.apply_changes(&changes) {
            tracing::warn!(%error, "cannot apply file changes");
        }
        // A path that is not an indexed file before and after is a folder.
        let structural = changes.needs_rescan()
            || changes
                .paths()
                .iter()
                .zip(indexed_before)
                .any(|(path, before)| !before || self.vault.index().id(path).is_none());
        self.invalidate(structural);
        if !structural {
            self.search.update(&self.vault, changes.paths());
        }
        for (path, doc) in &mut self.docs {
            let touched = changes.needs_rescan()
                || changes
                    .paths()
                    .iter()
                    .any(|changed| path.starts_with(changed));
            if touched {
                doc.sync_from_disk(&self.vault, path);
            }
        }
        for pane in self.all_panes() {
            for tab in &pane.tabs {
                if let TabContent::File(FileView::Image(image)) = &tab.content {
                    ctx.forget_image(&file_uri(image));
                }
            }
        }
    }

    fn autosave(&mut self) {
        let now = Instant::now();
        let due: Vec<VaultPath> = self
            .docs
            .iter()
            .filter(|(_, doc)| doc.autosave_due(now))
            .map(|(path, _)| path.clone())
            .collect();
        for path in due {
            self.save_doc(&path, false);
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
        let Some(note) = self.active_editor_path() else {
            self.error = Some("Open a note to drop files into it.".to_owned());
            return;
        };
        let mut embeds = Vec::with_capacity(dropped.len());
        for source in &dropped {
            match import_file(&mut self.vault, &self.root, &note, source) {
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
        if !paste_key || !self.editor_scope(ctx) {
            return;
        }
        let Some(note) = self.active_editor_path() else {
            return;
        };
        let Some(image) = clipboard.image() else {
            return;
        };
        match save_pasted_image(&mut self.vault, &note, image, &timestamp(SystemTime::now())) {
            Ok(file) => {
                let embed = embed_text(&self.vault, &file);
                self.insert_into_active(&embed);
            }
            Err(error) => self.error = Some(format!("Cannot paste the image: {error:#}")),
        }
    }

    /// Path of the active note if it is being edited (not in reading view).
    fn active_editor_path(&mut self) -> Option<VaultPath> {
        let (tab, _) = self.active_note_tab()?;
        let path = tab.history.current().cloned();
        let reading = tab.note_view().is_some_and(|view| view.reading);
        path.filter(|_| !reading)
    }

    /// Insert `text` at the active editor's cursors.
    fn insert_into_active(&mut self, text: &str) {
        self.invalidate(true);
        if text.is_empty() {
            return;
        }
        if let Some((tab, docs)) = self.active_note_tab()
            && let Some(path) = tab.history.current().cloned()
            && let Some(view) = tab.note_view().map(|view| view.editor.view())
            && let Some(doc) = docs.get_mut(&path)
        {
            doc.buffer.activate_view(view);
            doc.buffer.insert(text, EditKind::Other);
            doc.touch();
        }
    }

    fn apply(&mut self, ctx: &Context, action: Action, opener: &dyn Fn(&str)) {
        match action {
            Action::Open { path, how } => {
                self.open_file(ctx, &path, how);
            }
            Action::Follow {
                target,
                source,
                pane,
                how,
            } => self.follow_link(ctx, &target, &source, pane, how, opener),
            Action::OpenAt { path, line } => {
                if let Some((pane, index)) = self.open_file(ctx, &path, OpenIn::Current)
                    && let Some((tab, docs)) = self.tab_with_docs(pane, index)
                    && let TabContent::Note(view) = &mut tab.content
                    && let Some(doc) = docs.get_mut(&path)
                {
                    let line = line.min(doc.buffer.len_lines().saturating_sub(1));
                    view.reading = false;
                    let position = doc.buffer.line_start(line);
                    view.editor.go_to(&mut doc.buffer, position);
                }
            }
            Action::OpenBookmark { path, heading } => {
                if let Some((pane, index)) = self.open_file(ctx, &path, OpenIn::Current)
                    && let Some(heading) = heading
                {
                    self.jump_to_heading(pane, index, &heading);
                }
            }
            Action::Reveal(path) => self.reveal(path),
            Action::Focus(pane) => self.active_pane = pane,
            Action::Activate { pane, tab } => {
                self.active_pane = pane;
                if let Some(pane) = self.pane_mut(pane) {
                    pane.active = tab.min(pane.tabs.len().saturating_sub(1));
                }
            }
            Action::Close { pane, tab } => self.close_tab(pane, tab),
            Action::Run(command) => {
                self.execute(ctx, command, opener);
            }
            Action::Jump(position) => {
                if let Some((tab, docs)) = self.active_note_tab()
                    && let Some(path) = tab.history.current().cloned()
                    && let Some(view) = tab.note_view()
                    && let Some(doc) = docs.get_mut(&path)
                {
                    view.reading = false;
                    view.editor.go_to(&mut doc.buffer, position);
                }
            }
            Action::Dialog(dialog) => self.dialog = Some(dialog),
            Action::Move { from, folder } => {
                let target = VaultPath::in_folder(&folder, from.file_name());
                let result = target.map_err(anyhow::Error::from).and_then(|to| {
                    if to == from {
                        Ok(())
                    } else {
                        self.rename(&from, &to)
                    }
                });
                if let Err(error) = result {
                    self.error = Some(format!("Cannot move {from}: {error:#}"));
                }
            }
            Action::NewNoteIn(folder) => self.new_note_in(ctx, &folder),
            Action::ToggleBookmark(path, subpath) => self.toggle_bookmark(&path, subpath),
            Action::BookmarkFolder(folder) => {
                self.bookmarks.add(bookmarks::Bookmark::Folder(&folder));
                self.save_bookmarks();
            }
            Action::BookmarkSearch(query) => {
                self.bookmarks.add(bookmarks::Bookmark::Search(&query));
                self.save_bookmarks();
            }
            Action::RemoveBookmark(location) => {
                self.bookmarks.remove(&location);
                self.save_bookmarks();
            }
            Action::OpenSearch(query) => {
                self.search_pane.set_query(query);
                self.show_view(SidebarView::Search);
            }
            Action::PreviewReplace => {
                self.save_all(false);
                self.search_pane
                    .preview_replace(ctx, &self.vault, &self.root);
            }
            Action::ApplyReplace => self.apply_replace(),
            Action::OpenExternal(path) => opener(&path.to_fs_path(&self.root).to_string_lossy()),
        }
    }

    /// Open a clicked link; unresolved note links create the note, like Obsidian.
    /// In a linked pane the link opens in the pane linked to it.
    fn follow_link(
        &mut self,
        ctx: &Context,
        target: &HitTarget,
        source: &VaultPath,
        pane: Option<PaneId>,
        how: OpenIn,
        opener: &dyn Fn(&str),
    ) {
        let pane = pane.unwrap_or(self.active_pane);
        let target = match target {
            HitTarget::Note(target) => target,
            HitTarget::External(url) => return opener(url),
            HitTarget::Task(_) => return,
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
                    self.invalidate(true);
                    path
                }
                Err(error) => {
                    self.error = Some(format!("Cannot create {name}: {error:#}"));
                    return;
                }
            },
        };
        let link = self.pane(pane).and_then(|pane| pane.link);
        let linked = link.and_then(|group| {
            self.all_panes()
                .iter()
                .find(|other| other.id != pane && other.link == Some(group))
                .map(|other| other.id)
        });
        self.active_pane = match (how, linked) {
            (OpenIn::Current, Some(linked)) => linked,
            _ => pane,
        };
        let Some((pane, index)) = self.open_file(ctx, &path, how) else {
            return;
        };
        if let Some(Subpath::Heading(heading)) = subpath {
            self.jump_to_heading(pane, index, &heading);
        }
    }

    fn jump_to_heading(&mut self, pane: PaneId, index: usize, heading: &str) {
        let Some((tab, docs)) = self.tab_with_docs(pane, index) else {
            return;
        };
        let Some(path) = tab.history.current().cloned() else {
            return;
        };
        let TabContent::Note(view) = &mut tab.content else {
            return;
        };
        let Some(doc) = docs.get_mut(&path) else {
            return;
        };
        if let Some(position) = doc
            .outline()
            .iter()
            .find(|entry| entry.text == heading)
            .map(|entry| entry.position)
        {
            view.reading = false;
            view.editor.go_to(&mut doc.buffer, position);
        }
    }

    fn show_pane(
        &mut self,
        ui: &mut Ui,
        pane: &mut Pane,
        io: &mut WorkspaceIo<'_>,
        actions: &mut Vec<Action>,
        hover: &mut Option<(HitTarget, VaultPath)>,
    ) {
        let rect = ui.max_rect();
        if ui.input(|input| input.pointer.any_pressed())
            && ui.rect_contains_pointer(rect)
            && pane.id != self.active_pane
        {
            actions.push(Action::Focus(pane.id));
        }
        self.tab_bar(ui, pane, actions);
        ui.separator();
        let pane_id = pane.id;
        let Some(tab) = pane.tabs.get_mut(pane.active) else {
            empty_pane(ui, pane_id, None, actions);
            return;
        };
        let path = tab.history.current().cloned();
        match (&mut tab.content, path) {
            (TabContent::Graph(graph), _) => {
                let source = GraphSource {
                    vault: &self.vault,
                    generation: self.generation,
                    search: self.search.handle(),
                    center: None,
                };
                // The graph keeps its tab: notes open next to it (Ctrl: in a split).
                if let Some(click) = graph.show(ui, &source) {
                    actions.push(Action::Open {
                        path: click.path,
                        how: if click.new_tab {
                            OpenIn::Split(SplitAxis::Horizontal)
                        } else {
                            OpenIn::NewTab
                        },
                    });
                }
            }
            (_, None) => empty_pane(ui, pane_id, Some(pane.active), actions),
            (TabContent::Empty, Some(path)) => {
                ui.weak(format!("{path} could not be opened."));
            }
            (TabContent::File(view), Some(_)) => {
                let opener = io.opener;
                view.show(ui, &mut self.audio, &|file: &Path| {
                    opener(&file.to_string_lossy())
                });
            }
            (TabContent::Note(view), Some(path)) => {
                let Some(doc) = self.docs.get_mut(&path) else {
                    return;
                };
                note_banners(ui, doc, &mut self.vault, &path, &mut self.error);
                let lookup = Lookup {
                    vault: &self.vault,
                    root: &self.root,
                    note: &path,
                    names: &self.names,
                    current_text: None,
                    queries: &self.queries,
                };
                if view.reading {
                    let (text, document) = doc.rendered();
                    let lookup = Lookup {
                        current_text: Some(text),
                        ..lookup
                    };
                    let mut scroll = ScrollArea::vertical()
                        .id_salt(("brainforge-reading", tab.id))
                        .auto_shrink(false);
                    if let Some(offset) = view.restore_reading_scroll.take() {
                        scroll = scroll.vertical_scroll_offset(offset);
                    }
                    let mut reading_actions = Vec::new();
                    let shown = scroll.show(ui, |ui| {
                        Frame::new().inner_margin(12.0).show(ui, |ui| {
                            let mut env = ReadingEnv::new(
                                ui,
                                text,
                                &lookup,
                                &mut self.diagrams,
                                &mut self.code,
                                io.code_theme,
                            );
                            show_document(ui, document, &mut env);
                            reading_actions = env.actions;
                        });
                    });
                    view.reading_scroll = shown.state.clamped_offset().y;
                    let new_tab = ui.input(|input| input.modifiers.command);
                    for action in reading_actions {
                        match action {
                            ReadingAction::Open(target) => actions.push(Action::Follow {
                                target,
                                source: path.clone(),
                                pane: Some(pane_id),
                                how: if new_tab {
                                    OpenIn::NewTab
                                } else {
                                    OpenIn::Current
                                },
                            }),
                            ReadingAction::Hover(target) => *hover = Some((target, path.clone())),
                            ReadingAction::ToggleTask(byte) => doc.toggle_task(byte),
                        }
                    }
                } else {
                    let mut env = EditorEnv {
                        id: editor_id(view.editor.view()),
                        mode: view.edit_mode,
                        spell: None,
                        completions: &lookup,
                        embeds: &lookup,
                        diagrams: &mut self.diagrams,
                        code_theme: io.code_theme,
                    };
                    let output =
                        crate::editor::show(ui, &mut view.editor, &mut doc.buffer, &mut env);
                    if output.changed {
                        doc.touch();
                    }
                    if let Some(target) = output.open {
                        actions.push(Action::Follow {
                            target,
                            source: path.clone(),
                            pane: Some(pane_id),
                            how: OpenIn::Current,
                        });
                    }
                    if let Some(target) = output.hover {
                        *hover = Some((target, path.clone()));
                    }
                }
            }
        }
    }

    fn tab_bar(&mut self, ui: &mut Ui, pane: &Pane, actions: &mut Vec<Action>) {
        let active_pane = pane.id == self.active_pane;
        ui.horizontal(|ui| {
            ScrollArea::horizontal()
                .id_salt(("brainforge-tabs", pane.id.0))
                .max_width((ui.available_width() - 90.0).max(40.0))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        for (index, tab) in pane.tabs.iter().enumerate() {
                            self.tab_title(ui, pane, index, tab, active_pane, actions);
                            ui.add_space(6.0);
                        }
                    });
                });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.menu_button("More", |ui| {
                    let mut run = |ui: &mut Ui, label: &str, command: Command| {
                        if ui.button(label).clicked() {
                            actions.push(Action::Focus(pane.id));
                            actions.push(Action::Run(command));
                            ui.close();
                        }
                    };
                    run(ui, "Split right", Command::SplitRight);
                    run(ui, "Split down", Command::SplitDown);
                    let link = if pane.link.is_some() {
                        "Unlink pane"
                    } else {
                        "Link with next pane"
                    };
                    run(ui, link, Command::ToggleLinkPane);
                    run(ui, "Move tab to new window", Command::MoveToNewWindow);
                    run(ui, "Close other tabs", Command::CloseOtherTabs);
                });
                if ui.small_button("+").on_hover_text("New tab").clicked() {
                    actions.push(Action::Focus(pane.id));
                    actions.push(Action::Run(Command::QuickSwitcher));
                }
                if pane.link.is_some() {
                    ui.weak("Linked");
                }
            });
        });
    }

    fn tab_title(
        &self,
        ui: &mut Ui,
        pane: &Pane,
        index: usize,
        tab: &Tab,
        active_pane: bool,
        actions: &mut Vec<Action>,
    ) {
        let path = tab.history.current();
        let dirty = matches!(tab.content, TabContent::Note(_))
            && path
                .and_then(|path| self.docs.get(path))
                .is_some_and(NoteDoc::is_dirty);
        let name = match (&tab.content, path) {
            (TabContent::Graph(_), _) => "Graph view",
            (_, Some(path)) => display_name(path),
            (_, None) => "New tab",
        };
        let title = if dirty {
            format!("{name} *")
        } else {
            name.to_owned()
        };
        let selected = index == pane.active;
        let mut text = RichText::new(&title);
        if selected && active_pane {
            text = text.strong();
        }
        let response = ui.selectable_label(selected, text);
        if response.clicked() {
            actions.push(Action::Activate {
                pane: pane.id,
                tab: index,
            });
        }
        response.context_menu(|ui| {
            let mut run = |ui: &mut Ui, label: &str, command: Command| {
                if ui.button(label).clicked() {
                    actions.push(Action::Activate {
                        pane: pane.id,
                        tab: index,
                    });
                    actions.push(Action::Run(command));
                    ui.close();
                }
            };
            run(
                ui,
                if tab.pinned { "Unpin" } else { "Pin" },
                Command::TogglePin,
            );
            run(ui, "Close", Command::CloseTab);
            run(ui, "Close others", Command::CloseOtherTabs);
            run(ui, "Split right", Command::SplitRight);
            run(ui, "Move to new window", Command::MoveToNewWindow);
            if let Some(path) = path {
                let bookmarked = self.bookmarks.contains(path, None);
                let label = if bookmarked {
                    "Remove bookmark"
                } else {
                    "Bookmark"
                };
                run(ui, label, Command::BookmarkFile);
                run(ui, "Reveal in file explorer", Command::RevealFile);
            }
        });
        let (button, label) = if tab.pinned {
            ("pin", format!("Unpin {name}"))
        } else {
            ("x", format!("Close {name}"))
        };
        let close = ui.small_button(button).on_hover_text(&label);
        // Name the button for screen readers ("x" alone says nothing).
        close.widget_info(|| WidgetInfo::labeled(Role::Button, true, label.as_str()));
        if close.clicked() {
            if tab.pinned {
                actions.push(Action::Activate {
                    pane: pane.id,
                    tab: index,
                });
                actions.push(Action::Run(Command::TogglePin));
            } else {
                actions.push(Action::Close {
                    pane: pane.id,
                    tab: index,
                });
            }
        }
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        let backlinks = self
            .active_path()
            .and_then(|path| self.vault.index().id(path))
            .map_or(0, |id| self.vault.index().backlinks(id).len());
        let Some((tab, docs)) = self.active_note_tab() else {
            ui.weak(" ");
            return;
        };
        let Some(path) = tab.history.current().cloned() else {
            return;
        };
        let (Some(view), Some(doc)) = (tab.note_view(), docs.get_mut(&path)) else {
            return;
        };
        ui.horizontal(|ui| {
            let counts = doc.counts();
            ui.label(format!("{} words", counts.words));
            ui.label(format!("{} characters", counts.chars));
            ui.label(format!("{backlinks} backlinks"));
            ui.label(if doc.conflict {
                "Conflict"
            } else if doc.is_dirty() {
                "Unsaved"
            } else {
                "Saved"
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.selectable_label(view.reading, "Reading").clicked() {
                    view.reading = true;
                }
                let live = !view.reading && view.edit_mode == EditorMode::LivePreview;
                if ui.selectable_label(live, "Live preview").clicked() {
                    view.reading = false;
                    view.edit_mode = EditorMode::LivePreview;
                }
                let source = !view.reading && view.edit_mode == EditorMode::Source;
                if ui.selectable_label(source, "Source").clicked() {
                    view.reading = false;
                    view.edit_mode = EditorMode::Source;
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

    fn show_windows(
        &mut self,
        ctx: &Context,
        io: &mut WorkspaceIo<'_>,
        actions: &mut Vec<Action>,
        hover: &mut Option<(HitTarget, VaultPath)>,
    ) {
        let mut windows = std::mem::take(&mut self.windows);
        for window in &mut windows {
            let title = window
                .tree
                .panes()
                .first()
                .and_then(|pane| pane.active_tab())
                .and_then(|tab| tab.history.current())
                .map_or("BrainForge", display_name)
                .to_owned();
            let builder = ViewportBuilder::default()
                .with_title(&title)
                .with_inner_size([800.0, 600.0]);
            let viewport = ViewportId::from_hash_of(("brainforge-window", window.id));
            ctx.show_viewport_immediate(viewport, builder, |ui, _class| {
                if ui.input(|input| input.viewport().close_requested()) {
                    window.closed = true;
                }
                CentralPanel::default().show(ui, |ui| {
                    window.tree.show(ui, &mut |ui, pane| {
                        self.show_pane(ui, pane, io, actions, hover);
                    });
                });
            });
        }
        // Windows opened while drawing (none today) would be in `self.windows`.
        windows.append(&mut self.windows);
        self.windows = windows;
        if self.windows.iter().any(|window| window.closed) {
            self.merge_closed_windows();
        }
    }

    fn hover_preview(
        &mut self,
        ctx: &Context,
        code_theme: CodeTheme,
        request: Option<(HitTarget, VaultPath)>,
    ) {
        let pointer = ctx.pointer_latest_pos();
        let inside_popup = self
            .hover
            .as_ref()
            .and_then(|hover| hover.rect)
            .zip(pointer)
            .is_some_and(|(rect, pointer)| rect.contains(pointer));
        match &request {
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
            queries: &self.queries,
        };
        let response = Area::new(Id::unique("brainforge-hover-preview"))
            .order(Order::Foreground)
            .fixed_pos(hover.position + vec2(12.0, 12.0))
            .show(ctx, |ui| {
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
        let text = self
            .docs
            .get(&path)
            .map(|doc| doc.buffer.text())
            .map_or_else(|| self.vault.read_text(&path).ok(), Some)?;
        Some(HoverPreview {
            target: target.to_owned(),
            document: brainforge_markdown::parse_document(&text),
            path,
            text,
            subpath,
            position,
            rect: None,
        })
    }

    fn show_dialog(&mut self, ctx: &Context) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let (mut submit, mut cancel) = (false, false);
        let modal = Modal::new(Id::unique("brainforge-dialog")).show(ctx, |ui| {
            ui.set_width(380.0);
            let (title, field) = match &mut dialog {
                Dialog::Rename { name, .. } => ("Rename", Some(name)),
                Dialog::NewFolder { name, .. } => ("New folder", Some(name)),
                Dialog::Delete { path } => {
                    ui.heading("Delete file");
                    ui.label(format!(
                        "Move \"{}\" to the system trash?",
                        path.file_name()
                    ));
                    ("", None)
                }
            };
            if let Some(name) = field {
                let heading = ui.heading(title);
                let response = ui
                    .add(TextEdit::singleline(name).desired_width(f32::INFINITY))
                    .labelled_by(heading.id);
                if !response.has_focus() && !response.lost_focus() {
                    response.request_focus();
                }
                submit |= response.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
            }
            ui.horizontal(|ui| {
                let confirm = if matches!(dialog, Dialog::Delete { .. }) {
                    "Delete"
                } else {
                    "Save"
                };
                submit |= ui.button(confirm).clicked();
                cancel |= ui.button("Cancel").clicked();
            });
        });
        if cancel || modal.should_close() {
            return;
        }
        if !submit {
            self.dialog = Some(dialog);
            return;
        }
        let result = match &dialog {
            Dialog::Rename { path, name } => {
                let name = name.trim();
                let file_name = if path.is_markdown() {
                    format!("{name}.md")
                } else {
                    name.to_owned()
                };
                VaultPath::in_folder(path.parent(), &file_name)
                    .map_err(anyhow::Error::from)
                    .and_then(|to| {
                        if to == *path {
                            Ok(())
                        } else {
                            self.rename(path, &to)
                        }
                    })
            }
            Dialog::NewFolder { parent, name } => VaultPath::in_folder(parent, name.trim())
                .map_err(anyhow::Error::from)
                .and_then(|folder| {
                    self.vault.create_folder(&folder)?;
                    self.invalidate(true);
                    Ok(())
                }),
            Dialog::Delete { path } => self.delete(&path.clone()),
        };
        if let Err(error) = result {
            self.error = Some(format!("{error:#}"));
        }
    }
}

/// The editor's widget id for a view.
fn editor_id(view: ViewId) -> Id {
    Id::unique(("brainforge-editor", view.0))
}

/// What an empty pane or new tab shows.
fn empty_pane(ui: &mut Ui, pane: PaneId, tab: Option<usize>, actions: &mut Vec<Action>) {
    ui.vertical_centered(|ui| {
        ui.add_space(ui.available_height() * 0.3);
        ui.weak("No file is open");
        ui.add_space(8.0);
        let mut run = |ui: &mut Ui, label: &str, command: Command| {
            if ui.link(label).clicked() {
                actions.push(Action::Focus(pane));
                actions.push(Action::Run(command));
            }
        };
        run(ui, "Create new note (Ctrl+N)", Command::NewNote);
        run(ui, "Go to file (Ctrl+O)", Command::QuickSwitcher);
        if let Some(tab) = tab
            && ui.link("Close").clicked()
        {
            actions.push(Action::Close { pane, tab });
        }
    });
}

/// Conflict and deleted-file banners above a note.
fn note_banners(
    ui: &mut Ui,
    doc: &mut NoteDoc,
    vault: &mut Vault,
    path: &VaultPath,
    error: &mut Option<String>,
) {
    let mut result: Result<()> = Ok(());
    if doc.conflict {
        Frame::group(ui.style()).show(ui, |ui| {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "This note changed on disk while you were editing it.",
            );
            ui.horizontal(|ui| {
                if ui.button("Keep my version").clicked() {
                    result = doc.keep_mine(vault, path);
                }
                if ui.button("Load disk version").clicked() {
                    result = doc.load_disk(vault, path);
                }
            });
        });
    }
    if doc.deleted {
        Frame::group(ui.style()).show(ui, |ui| {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "This note was deleted on disk. Your text is still here.",
            );
            if ui.button("Recreate file").clicked() {
                result = doc.recreate(vault, path);
            }
        });
    }
    if let Err(failure) = result {
        *error = Some(format!("{failure:#}"));
    }
}

#[cfg(test)]
mod tests;
