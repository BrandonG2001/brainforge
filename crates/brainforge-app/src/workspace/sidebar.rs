//! Sidebar views: bookmarks, tags, properties, backlinks, outgoing links and outline.
//! (The file explorer lives in `explorer.rs`.)
//!
//! Views that scan the whole vault cache their result by the workspace's index
//! generation, so they are rebuilt only after something changed. Unlinked mentions
//! read every note, so they are searched on a background thread.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use brainforge_core::{Vault, VaultIndex, VaultPath};
use brainforge_markdown::{Frontmatter, PropertyValue};
use egui::collapsing_header::CollapsingState;
use egui::{Button, CollapsingHeader, Context, ScrollArea, Ui};
// `prelude::*` brings rayon's parallel-iterator traits (`par_iter`) into scope.
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::bookmarks::{Bookmark, bookmark_title};
use super::doc::OutlineEntry;
use super::explorer::Revision;
use super::util::display_name;
use super::{Action, OpenIn, Workspace};
use crate::editor::HitTarget;
use crate::graph::GraphSource;
use crate::search::highlighted_job;

/// One view a sidebar can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SidebarView {
    /// File explorer.
    Files,
    /// Vault-wide search and replace.
    Search,
    /// Bookmarked files, headings, folders and searches.
    Bookmarks,
    /// Every tag with its note count.
    Tags,
    /// Every frontmatter property in the vault.
    Properties,
    /// Notes linking to (or mentioning) the active note.
    Backlinks,
    /// Links from the active note.
    OutgoingLinks,
    /// Headings of the active note.
    Outline,
    /// Graph of the notes around the active note.
    LocalGraph,
}

impl SidebarView {
    /// Name shown on the view's tab.
    pub fn label(self) -> &'static str {
        match self {
            Self::Files => "Files",
            Self::Search => "Search",
            Self::Bookmarks => "Bookmarks",
            Self::Tags => "Tags",
            Self::Properties => "Properties",
            Self::Backlinks => "Backlinks",
            Self::OutgoingLinks => "Outgoing",
            Self::Outline => "Outline",
            Self::LocalGraph => "Graph",
        }
    }
}

/// One side of the window: which views it holds and which is shown.
#[derive(Debug, Clone, PartialEq)]
pub struct Sidebar {
    /// Shown at all.
    pub open: bool,
    /// Views in tab order.
    pub views: Vec<SidebarView>,
    /// The visible view.
    pub active: SidebarView,
    /// Width in points.
    pub width: f32,
}

impl Sidebar {
    /// The left sidebar: files, search, bookmarks, tags and properties.
    pub fn left() -> Self {
        Self {
            open: true,
            views: vec![
                SidebarView::Files,
                SidebarView::Search,
                SidebarView::Bookmarks,
                SidebarView::Tags,
                SidebarView::Properties,
            ],
            active: SidebarView::Files,
            width: 240.0,
        }
    }

    /// The right sidebar: backlinks, outgoing links, outline and local graph.
    pub fn right() -> Self {
        Self {
            open: true,
            views: vec![
                SidebarView::Backlinks,
                SidebarView::OutgoingLinks,
                SidebarView::Outline,
                SidebarView::LocalGraph,
            ],
            active: SidebarView::Backlinks,
            width: 260.0,
        }
    }

    /// Show `view` if this sidebar holds it.
    ///
    /// # Returns
    ///
    /// True if the view is in this sidebar
    pub fn select(&mut self, view: SidebarView) -> bool {
        let holds = self.views.contains(&view);
        if holds {
            self.active = view;
        }
        holds
    }
}

/// A line of another note that links to or names the active note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mention {
    /// The note containing it.
    pub source: VaultPath,
    /// Zero-based line number.
    pub line: usize,
    /// The whole line.
    pub context: String,
    /// Byte range of the link or name within `context`.
    pub highlight: Range<usize>,
}

/// Linked and unlinked mentions of one note.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mentions {
    /// Lines with a link to the note.
    pub linked: Vec<Mention>,
    /// Lines naming the note (or an alias) without linking it.
    pub unlinked: Vec<Mention>,
}

/// A tag, the notes using it and its nested tags (`parent/child`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TagNode {
    /// This level's name as first written, e.g. `child`.
    pub name: String,
    /// Notes with this tag or a nested one; its length is the count shown.
    pub notes: BTreeSet<brainforge_core::FileId>,
    /// Notes tagged with exactly this tag.
    pub direct: BTreeSet<brainforge_core::FileId>,
    /// Nested tags, keyed by lowercase name (tags ignore case).
    pub children: BTreeMap<String, TagNode>,
}

impl TagNode {
    /// Build the tag tree of the whole vault.
    ///
    /// # Arguments
    ///
    /// * `vault` - The indexed vault
    pub fn build(vault: &Vault) -> Self {
        let index = vault.index();
        let mut root = Self::default();
        for (id, _) in index.files() {
            let Some(metadata) = index.metadata(id) else {
                continue;
            };
            for tag in metadata.tags() {
                let mut node = &mut root;
                for segment in tag
                    .as_str()
                    .split('/')
                    .filter(|segment| !segment.is_empty())
                {
                    node = node
                        .children
                        .entry(segment.to_lowercase())
                        .or_insert_with(|| Self {
                            name: segment.to_owned(),
                            ..Self::default()
                        });
                    node.notes.insert(id);
                }
                node.direct.insert(id);
            }
        }
        root
    }
}

/// One frontmatter property key and the notes that set it.
#[derive(Debug, Clone, PartialEq)]
pub struct PropertySummary {
    /// Key as first written.
    pub key: String,
    /// Type of its first non-empty value.
    pub kind: &'static str,
    /// Notes with the property and its value there.
    pub notes: Vec<(VaultPath, String)>,
}

impl PropertySummary {
    /// Collect every property in the vault, most used first.
    ///
    /// # Arguments
    ///
    /// * `vault` - The indexed vault
    pub fn build(vault: &Vault) -> Vec<Self> {
        let index = vault.index();
        let notes: Vec<(&VaultPath, &str)> = index
            .files()
            .filter_map(|(id, path)| Some((path, index.metadata(id)?.frontmatter()?)))
            .collect();
        // YAML parsing is the costly part: spread it over all cores.
        let parsed: Vec<(&VaultPath, Vec<ParsedProperty>)> = notes
            .par_iter()
            .map(|&(path, yaml)| {
                let properties = Frontmatter::parse(yaml)
                    .properties()
                    .iter()
                    .map(|property| {
                        let (kind, value) = describe(property.value());
                        (property.key().to_owned(), kind, value)
                    })
                    .collect();
                (path, properties)
            })
            .collect();
        let mut by_key: BTreeMap<String, Self> = BTreeMap::new();
        for (path, properties) in parsed {
            for (key, kind, value) in properties {
                let summary = by_key.entry(key.to_lowercase()).or_insert_with(|| Self {
                    key,
                    kind,
                    notes: Vec::new(),
                });
                if summary.kind == "empty" {
                    summary.kind = kind;
                }
                summary.notes.push((path.clone(), value));
            }
        }
        let mut summaries: Vec<Self> = by_key.into_values().collect();
        // A stable sort keeps alphabetical order among keys used equally often.
        summaries.sort_by_key(|summary| std::cmp::Reverse(summary.notes.len()));
        summaries
    }
}

/// A property's key, type name and display text.
type ParsedProperty = (String, &'static str, String);

/// A property value's type name and display text.
fn describe(value: &PropertyValue) -> (&'static str, String) {
    match value {
        PropertyValue::Empty => ("empty", String::new()),
        PropertyValue::Text(text) => ("text", text.clone()),
        PropertyValue::List(items) => ("list", items.join(", ")),
        PropertyValue::Number(number) => ("number", number.to_string()),
        PropertyValue::Checkbox(checked) => ("checkbox", checked.to_string()),
        PropertyValue::Date(date) => ("date", date.clone()),
        PropertyValue::DateTime(time) => ("date & time", time.clone()),
    }
}

/// A note to search for mentions, gathered on the UI thread.
#[derive(Debug, Clone)]
struct MentionSource {
    path: VaultPath,
    file: PathBuf,
    /// Spans of links that resolve to the target.
    linked: Vec<Range<usize>>,
    /// Spans of every link (names inside links are not unlinked mentions).
    links: Vec<Range<usize>>,
}

/// Find mentions of `names` in `text`.
///
/// # Arguments
///
/// * `path` - The note `text` came from
/// * `text` - Its contents
/// * `linked` - Byte spans of links to the target
/// * `links` - Byte spans of all links
/// * `names` - ASCII-lowercase names to look for (the note's name and aliases)
///
/// # Returns
///
/// Linked and unlinked mentions in `text`
fn find_mentions(
    path: &VaultPath,
    text: &str,
    linked: &[Range<usize>],
    links: &[Range<usize>],
    names: &[String],
) -> Mentions {
    // ASCII lowercasing keeps byte offsets, so matches map straight back to `text`.
    let lower = text.to_ascii_lowercase();
    let mut unlinked: Vec<Range<usize>> = names
        .iter()
        .filter(|name| !name.is_empty())
        .flat_map(|name| {
            lower
                .match_indices(name.as_str())
                .map(|(start, found)| start..start + found.len())
        })
        .filter(|found| is_word(&lower, found))
        .filter(|found| {
            !links
                .iter()
                .any(|link| link.start < found.end && found.start < link.end)
        })
        .collect();
    unlinked.sort_by_key(|found| found.start);
    // Overlapping names (an alias inside the title) count once.
    unlinked.dedup_by(|later, earlier| later.start < earlier.end);
    // Link spans come from the index and may be stale if the file just changed.
    let linked: Vec<&Range<usize>> = linked
        .iter()
        .filter(|span| {
            span.end <= text.len()
                && text.is_char_boundary(span.start)
                && text.is_char_boundary(span.end)
        })
        .collect();
    if linked.is_empty() && unlinked.is_empty() {
        return Mentions::default();
    }
    let line_starts: Vec<usize> = std::iter::once(0)
        .chain(text.match_indices('\n').map(|(at, _)| at + 1))
        .collect();
    let mention = |span: &Range<usize>| {
        // `partition_point` is a binary search for the first line starting after `span`.
        let line = line_starts.partition_point(|&start| start <= span.start) - 1;
        let start = line_starts[line];
        let end = line_starts
            .get(line + 1)
            .map_or(text.len(), |&next| next - 1);
        let end = end.max(span.end.min(text.len()));
        let context = text[start..end].trim_end_matches('\r').to_owned();
        let highlight =
            (span.start - start).min(context.len())..(span.end - start).min(context.len());
        Mention {
            source: path.clone(),
            line,
            context,
            highlight,
        }
    };
    Mentions {
        linked: linked.into_iter().map(mention).collect(),
        unlinked: unlinked.iter().map(mention).collect(),
    }
}

/// True if `found` in `text` is a whole word.
fn is_word(text: &str, found: &Range<usize>) -> bool {
    let before = text[..found.start].chars().next_back();
    let after = text[found.end..].chars().next();
    [before, after]
        .into_iter()
        .flatten()
        .all(|neighbor| !neighbor.is_alphanumeric())
}

/// Search the sources for mentions on all cores.
fn search_mentions(sources: &[MentionSource], names: &[String]) -> Mentions {
    let found: Vec<Mentions> = sources
        .par_iter()
        .filter_map(|source| {
            let text = std::fs::read_to_string(&source.file).ok()?;
            Some(find_mentions(
                &source.path,
                &text,
                &source.linked,
                &source.links,
                names,
            ))
        })
        .collect();
    let mut all = Mentions::default();
    for mentions in found {
        all.linked.extend(mentions.linked);
        all.unlinked.extend(mentions.unlinked);
    }
    all
}

/// A search for one note's mentions.
#[derive(Debug)]
struct MentionJob {
    generation: u64,
    target: VaultPath,
    result: Receiver<Mentions>,
}

/// Cached results of the vault-wide views.
#[derive(Debug, Default)]
pub struct Panels {
    mentions: Option<(u64, VaultPath, Mentions)>,
    job: Option<MentionJob>,
    tags: Option<(u64, TagNode)>,
    properties: Option<(u64, Vec<PropertySummary>)>,
}

impl Panels {
    /// Collect a finished background search.
    pub fn poll(&mut self) {
        let Some(job) = &self.job else {
            return;
        };
        match job.result.try_recv() {
            Ok(mentions) => {
                self.mentions = Some((job.generation, job.target.clone(), mentions));
                self.job = None;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => self.job = None,
        }
    }

    /// Mentions of `target`, starting a search when they are missing or stale.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Repainted when the search finishes
    /// * `vault` - The indexed vault
    /// * `root` - The vault folder (notes are read from disk)
    /// * `generation` - Current index generation
    /// * `target` - The note to find mentions of
    ///
    /// # Returns
    ///
    /// The mentions, or `None` while they are being searched for
    pub fn mentions(
        &mut self,
        ctx: &Context,
        vault: &Vault,
        root: &Path,
        generation: u64,
        target: &VaultPath,
    ) -> Option<&Mentions> {
        let fresh = |cached_generation: u64, cached: &VaultPath| {
            cached_generation == generation && cached == target
        };
        let running = self
            .job
            .as_ref()
            .is_some_and(|job| fresh(job.generation, &job.target));
        let cached = self
            .mentions
            .as_ref()
            .is_some_and(|(seen, path, _)| fresh(*seen, path));
        if !cached && !running {
            self.job = start_search(ctx, vault, root, generation, target);
        }
        self.mentions
            .as_ref()
            .filter(|(seen, path, _)| fresh(*seen, path))
            .map(|(_, _, mentions)| mentions)
    }

    /// The vault's tag tree, rebuilt when `generation` changed.
    pub fn tags(&mut self, vault: &Vault, generation: u64) -> &TagNode {
        if self
            .tags
            .as_ref()
            .is_some_and(|(seen, _)| *seen != generation)
        {
            self.tags = None;
        }
        &self
            .tags
            .get_or_insert_with(|| (generation, TagNode::build(vault)))
            .1
    }

    /// Every property in the vault, rebuilt when `generation` changed.
    pub fn properties(&mut self, vault: &Vault, generation: u64) -> &[PropertySummary] {
        if self
            .properties
            .as_ref()
            .is_none_or(|(seen, _)| *seen != generation)
        {
            self.properties = Some((generation, PropertySummary::build(vault)));
        }
        self.properties
            .as_ref()
            .map_or(&[], |(_, summaries)| summaries.as_slice())
    }
}

/// Gather what the search needs from the index and start it on a new thread.
fn start_search(
    ctx: &Context,
    vault: &Vault,
    root: &Path,
    generation: u64,
    target: &VaultPath,
) -> Option<MentionJob> {
    let index = vault.index();
    let target_id = index.id(target)?;
    let mut names = vec![target.stem().to_ascii_lowercase()];
    if let Some(metadata) = index.metadata(target_id) {
        names.extend(
            metadata
                .aliases()
                .iter()
                .map(|alias| alias.to_ascii_lowercase()),
        );
    }
    let sources: Vec<MentionSource> = index
        .files()
        .filter(|(id, path)| *id != target_id && path.is_markdown())
        .map(|(id, path)| {
            let (linked, links) = index.outgoing(id).fold(
                (Vec::new(), Vec::new()),
                |(mut linked, mut links), (link, resolved)| {
                    if resolved == Some(target_id) {
                        linked.push(link.span());
                    }
                    links.push(link.span());
                    (linked, links)
                },
            );
            MentionSource {
                path: path.clone(),
                file: path.to_fs_path(root),
                linked,
                links,
            }
        })
        .collect();
    let (sender, result) = channel();
    let ctx = ctx.clone();
    // `move` hands the gathered data to the thread; the UI keeps running meanwhile.
    std::thread::spawn(move || {
        let mut mentions = search_mentions(&sources, &names);
        let order = |mention: &Mention| (mention.source.as_str().to_owned(), mention.line);
        mentions.linked.sort_by_cached_key(order);
        mentions.unlinked.sort_by_cached_key(order);
        // The receiver is gone if the workspace closed; nothing to do then.
        let _ = sender.send(mentions);
        ctx.request_repaint();
    });
    Some(MentionJob {
        generation,
        target: target.clone(),
        result,
    })
}

impl Workspace {
    /// Draw one sidebar: its view tabs and the active view.
    pub(super) fn sidebar(&mut self, ui: &mut Ui, left: bool, actions: &mut Vec<Action>) {
        let sidebar = if left {
            &mut self.left
        } else {
            &mut self.right
        };
        ui.horizontal_wrapped(|ui| {
            for &view in &sidebar.views {
                if ui
                    .selectable_label(sidebar.active == view, view.label())
                    .clicked()
                {
                    sidebar.active = view;
                }
            }
        });
        let active = sidebar.active;
        ui.separator();
        if active == SidebarView::LocalGraph {
            // The graph fills the sidebar and handles its own scrolling (zoom).
            return self.local_graph_view(ui, actions);
        }
        ScrollArea::vertical()
            .id_salt(("brainforge-sidebar", left))
            .auto_shrink(false)
            .show(ui, |ui| match active {
                SidebarView::Files => {
                    let current = self.active_path().cloned();
                    self.explorer.show(
                        ui,
                        &self.vault,
                        Revision {
                            generation: self.generation,
                            structure: self.structure,
                        },
                        current.as_ref(),
                        actions,
                    );
                }
                SidebarView::Search => self.search_view(ui, actions),
                SidebarView::Bookmarks => self.bookmarks_view(ui, actions),
                SidebarView::Tags => self.tags_view(ui, actions),
                SidebarView::Properties => self.properties_view(ui, actions),
                SidebarView::Backlinks => self.backlinks_view(ui, actions),
                SidebarView::OutgoingLinks => self.outgoing_view(ui, actions),
                SidebarView::Outline => self.outline_view(ui, actions),
                SidebarView::LocalGraph => {}
            });
    }

    fn bookmarks_view(&self, ui: &mut Ui, actions: &mut Vec<Action>) {
        if self.bookmarks.items().is_empty() {
            ui.weak("No bookmarks yet. Use \"Bookmark current file\" from the command palette.");
            return;
        }
        let mut location = Vec::new();
        bookmark_items(ui, self.bookmarks.items(), &mut location, actions);
    }

    fn tags_view(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let index = self.vault.index();
        let tags = self.panels.tags(&self.vault, self.generation);
        if tags.children.is_empty() {
            ui.weak("No tags found.");
            return;
        }
        for (key, node) in &tags.children {
            tag_node(ui, key, node, index, actions);
        }
    }

    fn properties_view(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let summaries = self.panels.properties(&self.vault, self.generation);
        if summaries.is_empty() {
            ui.weak("No properties found.");
            return;
        }
        for summary in summaries {
            CollapsingHeader::new(format!(
                "{}  ({})  {}",
                summary.key,
                summary.kind,
                summary.notes.len()
            ))
            .id_salt(("brainforge-property", &summary.key))
            .show(ui, |ui| {
                for (path, value) in &summary.notes {
                    let label = if value.is_empty() {
                        display_name(path).to_owned()
                    } else {
                        format!("{}: {value}", display_name(path))
                    };
                    if ui.add(Button::new(label).frame(false)).clicked() {
                        actions.push(Action::Open {
                            path: path.clone(),
                            how: OpenIn::Current,
                        });
                    }
                }
            });
        }
    }

    fn backlinks_view(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let Some(path) = self.active_path().cloned() else {
            ui.weak("No file is open.");
            return;
        };
        let ctx = ui.ctx().clone();
        let Some(mentions) =
            self.panels
                .mentions(&ctx, &self.vault, &self.root, self.generation, &path)
        else {
            ui.weak("Searching...");
            return;
        };
        CollapsingHeader::new(format!("Linked mentions  {}", mentions.linked.len()))
            .id_salt("brainforge-linked-mentions")
            .default_open(true)
            .show(ui, |ui| mention_list(ui, &mentions.linked, actions));
        CollapsingHeader::new(format!("Unlinked mentions  {}", mentions.unlinked.len()))
            .id_salt("brainforge-unlinked-mentions")
            .show(ui, |ui| mention_list(ui, &mentions.unlinked, actions));
    }

    fn outgoing_view(&self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let Some(path) = self.active_path() else {
            ui.weak("No file is open.");
            return;
        };
        let index = self.vault.index();
        let Some(id) = index.id(path) else {
            ui.weak("This file is not indexed yet.");
            return;
        };
        let mut resolved = BTreeSet::new();
        let mut unresolved = BTreeSet::new();
        for (link, target) in index.outgoing(id) {
            match target {
                Some(target) if target != id => {
                    if let Some(target_path) = index.path(target) {
                        resolved.insert(target_path);
                    }
                }
                Some(_) => {}
                None if !link.target().is_empty() => {
                    unresolved.insert(link.target());
                }
                None => {}
            }
        }
        ui.strong(format!("Links  {}", resolved.len()));
        for target in resolved {
            if ui
                .add(Button::new(display_name(target)).frame(false))
                .clicked()
            {
                actions.push(Action::Open {
                    path: target.clone(),
                    how: OpenIn::Current,
                });
            }
        }
        ui.add_space(8.0);
        ui.strong(format!("Unresolved links  {}", unresolved.len()));
        for target in unresolved {
            let response = ui
                .add(Button::new(target).frame(false))
                .on_hover_text("Create this note");
            if response.clicked() {
                actions.push(Action::Follow {
                    target: HitTarget::Note(target.to_owned()),
                    source: path.clone(),
                    pane: None,
                    how: OpenIn::Current,
                });
            }
        }
    }

    fn local_graph_view(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let Some(path) = self.active_path().cloned() else {
            ui.weak("No file is open.");
            return;
        };
        let source = GraphSource {
            vault: &self.vault,
            generation: self.generation,
            search: self.search.handle(),
            center: Some(&path),
        };
        if let Some(click) = self.local_graph.show(ui, &source) {
            actions.push(Action::Open {
                path: click.path,
                how: if click.new_tab {
                    OpenIn::NewTab
                } else {
                    OpenIn::Current
                },
            });
        }
    }

    fn outline_view(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let Some(path) = self.active_path().cloned() else {
            ui.weak("No file is open.");
            return;
        };
        let Some(doc) = self.docs.get_mut(&path) else {
            ui.weak("Outlines are shown for notes.");
            return;
        };
        let entries = doc.outline();
        if entries.is_empty() {
            ui.weak("No headings.");
            return;
        }
        outline_entries(ui, entries, actions);
    }
}

/// Draw headings as a tree; a heading's children are the deeper ones after it.
fn outline_entries(ui: &mut Ui, entries: &[OutlineEntry], actions: &mut Vec<Action>) {
    let mut index = 0;
    while index < entries.len() {
        let entry = &entries[index];
        let children = entries[index + 1..]
            .iter()
            .take_while(|child| child.level > entry.level)
            .count();
        let heading = |ui: &mut Ui, actions: &mut Vec<Action>| {
            if ui.add(Button::new(&entry.text).frame(false)).clicked() {
                actions.push(Action::Jump(entry.position));
            }
        };
        if children == 0 {
            heading(ui, actions);
        } else {
            let id = ui.make_persistent_id(("brainforge-outline", index, &entry.text));
            CollapsingState::load_with_default_open(ui.ctx(), id, true)
                .show_header(ui, |ui| heading(ui, actions))
                .body(|ui| {
                    outline_entries(ui, &entries[index + 1..=index + children], actions);
                });
        }
        index += children + 1;
    }
}

/// Draw a tag and, when expanded, its nested tags and notes; its context menu searches
/// for it.
fn tag_node(ui: &mut Ui, key: &str, node: &TagNode, index: &VaultIndex, actions: &mut Vec<Action>) {
    let shown = CollapsingHeader::new(format!("#{}  {}", node.name, node.notes.len()))
        .id_salt(("brainforge-tag", key))
        .show(ui, |ui| {
            for (child_key, child) in &node.children {
                tag_node(ui, &format!("{key}/{child_key}"), child, index, actions);
            }
            for path in node.direct.iter().filter_map(|&id| index.path(id)) {
                if ui
                    .add(Button::new(display_name(path)).frame(false))
                    .clicked()
                {
                    actions.push(Action::Open {
                        path: path.clone(),
                        how: OpenIn::Current,
                    });
                }
            }
        });
    shown.header_response.context_menu(|ui| {
        if ui.button("Search for this tag").clicked() {
            actions.push(Action::OpenSearch(format!("tag:#{key}")));
            ui.close();
        }
    });
}

/// Draw mentions grouped by the note they are in.
fn mention_list(ui: &mut Ui, mentions: &[Mention], actions: &mut Vec<Action>) {
    if mentions.is_empty() {
        ui.weak("None");
        return;
    }
    // `chunk_by` yields runs of consecutive mentions from the same note.
    for group in mentions.chunk_by(|first, second| first.source == second.source) {
        let source = &group[0].source;
        if ui
            .add(Button::new(egui::RichText::new(display_name(source)).strong()).frame(false))
            .clicked()
        {
            actions.push(Action::Open {
                path: source.clone(),
                how: OpenIn::Current,
            });
        }
        for mention in group {
            let text = mention.context.trim_start();
            let offset = mention.context.len() - text.len();
            let highlight = mention.highlight.start.saturating_sub(offset)
                ..mention.highlight.end.saturating_sub(offset);
            let job = highlighted_job(ui, text, std::slice::from_ref(&highlight));
            if ui.add(Button::new(job).frame(false)).clicked() {
                actions.push(Action::OpenAt {
                    path: mention.source.clone(),
                    line: mention.line,
                });
            }
        }
        ui.add_space(4.0);
    }
}

/// Draw bookmarks; `location` is the index path of `items` in the bookmark tree.
fn bookmark_items(
    ui: &mut Ui,
    items: &[Value],
    location: &mut Vec<usize>,
    actions: &mut Vec<Action>,
) {
    for (index, item) in items.iter().enumerate() {
        location.push(index);
        let title = bookmark_title(item);
        let response = match Bookmark::of(item) {
            Bookmark::Group(children) => {
                CollapsingHeader::new(&title)
                    .id_salt(("brainforge-bookmark-group", location.as_slice()))
                    .default_open(true)
                    .show(ui, |ui| bookmark_items(ui, children, location, actions))
                    .header_response
            }
            Bookmark::File { path, subpath } => {
                let response = ui.add(Button::new(&title).frame(false));
                if response.clicked()
                    && let Ok(path) = VaultPath::new(path)
                {
                    actions.push(Action::OpenBookmark {
                        path,
                        heading: subpath
                            .and_then(|subpath| subpath.strip_prefix('#'))
                            .filter(|heading| !heading.starts_with('^'))
                            .map(str::to_owned),
                    });
                }
                response
            }
            Bookmark::Folder(folder) => {
                let response = ui.add(Button::new(&title).frame(false));
                if response.clicked()
                    && let Ok(path) = VaultPath::new(folder)
                {
                    actions.push(Action::Reveal(path));
                }
                response
            }
            Bookmark::Search(query) => {
                let response = ui.add(Button::new(&title).frame(false));
                if response.clicked() {
                    actions.push(Action::OpenSearch(query.to_owned()));
                }
                response
            }
            Bookmark::Other => ui.weak(&title),
        };
        response.context_menu(|ui| {
            if ui.button("Remove bookmark").clicked() {
                actions.push(Action::RemoveBookmark(location.clone()));
                ui.close();
            }
        });
        location.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(text: &str) -> VaultPath {
        VaultPath::new(text).expect("valid test path")
    }

    #[test]
    fn sidebars_select_only_their_own_views() {
        // Arrange
        let mut left = Sidebar::left();
        let mut right = Sidebar::right();

        // Act
        let left_took = left.select(SidebarView::Outline);
        let right_took = right.select(SidebarView::Outline);

        // Assert
        assert!(!left_took);
        assert_eq!(left.active, SidebarView::Files);
        assert!(right_took);
        assert_eq!(right.active, SidebarView::Outline);
    }

    #[test]
    fn mentions_find_links_and_whole_word_names_outside_links() {
        // Arrange
        let text = "Intro\nSee [[Rust Notes]] here.\nrust notes are great; trust notesy no.\n";
        let link_start = text.find("[[").expect("link in text");
        let link = link_start..link_start + "[[Rust Notes]]".len();
        let names = vec!["rust notes".to_owned()];

        // Act
        let found = find_mentions(
            &path("Other.md"),
            text,
            std::slice::from_ref(&link),
            std::slice::from_ref(&link),
            &names,
        );

        // Assert
        assert_eq!(found.linked.len(), 1);
        assert_eq!(found.linked[0].line, 1);
        assert_eq!(found.linked[0].context, "See [[Rust Notes]] here.");
        assert_eq!(
            &found.linked[0].context[found.linked[0].highlight.clone()],
            "[[Rust Notes]]"
        );
        assert_eq!(found.unlinked.len(), 1);
        assert_eq!(found.unlinked[0].line, 2);
        assert_eq!(found.unlinked[0].highlight, 0..10);
    }

    #[test]
    fn mentions_on_crlf_lines_drop_the_carriage_return() {
        // Arrange
        let text = "alpha beta\r\nbeta\r\n";
        let names = vec!["beta".to_owned()];

        // Act
        let found = find_mentions(&path("A.md"), text, &[], &[], &names);

        // Assert
        let contexts: Vec<&str> = found.unlinked.iter().map(|m| m.context.as_str()).collect();
        assert_eq!(contexts, ["alpha beta", "beta"]);
    }

    #[test]
    fn property_values_describe_their_type() {
        // Arrange
        let values = [
            PropertyValue::Empty,
            PropertyValue::List(vec!["a".to_owned(), "b".to_owned()]),
            PropertyValue::Checkbox(true),
        ];

        // Act
        let described: Vec<(&str, String)> = values.iter().map(describe).collect();

        // Assert
        assert_eq!(
            described,
            [
                ("empty", String::new()),
                ("list", "a, b".to_owned()),
                ("checkbox", "true".to_owned())
            ]
        );
    }
}
