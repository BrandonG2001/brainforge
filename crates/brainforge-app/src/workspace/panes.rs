//! Split panes: a tree of panes, each holding tabs; each tab has its own history.

use brainforge_core::VaultPath;
use egui::{CursorIcon, Id, Rect, Sense, Ui, UiBuilder, pos2};
use serde::{Deserialize, Serialize};

use crate::editor::{EditorMode, EditorState};
use crate::graph::GraphView;
use crate::media::FileView;

/// Space between split panes, which is also the drag handle.
const DIVIDER: f32 = 4.0;
/// Smallest share of a split a pane can be dragged down to.
const MIN_SHARE: f32 = 0.1;

/// Identifies a pane for as long as the workspace is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PaneId(pub u64);

/// Direction panes are placed in a split.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SplitAxis {
    /// Side by side (split right).
    Horizontal,
    /// One above the other (split down).
    Vertical,
}

/// Back/forward history of one tab.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct History {
    entries: Vec<VaultPath>,
    index: usize,
}

impl History {
    /// The file shown now; `None` for an empty tab.
    pub fn current(&self) -> Option<&VaultPath> {
        self.entries.get(self.index)
    }

    /// Navigate to `path`, dropping forward history (no-op if already there).
    pub fn push(&mut self, path: VaultPath) {
        if self.current() == Some(&path) {
            return;
        }
        if !self.entries.is_empty() {
            self.entries.truncate(self.index + 1);
            self.index += 1;
        }
        self.entries.push(path);
    }

    /// Step back; returns false at the oldest entry.
    pub fn back(&mut self) -> bool {
        let moved = self.index > 0;
        self.index = self.index.saturating_sub(1);
        moved
    }

    /// Step forward; returns false at the newest entry.
    pub fn forward(&mut self) -> bool {
        let moved = self.index + 1 < self.entries.len();
        if moved {
            self.index += 1;
        }
        moved
    }

    /// Update entries after `from` (a file or folder) moved to `to`.
    pub fn rebase(&mut self, from: &VaultPath, to: &VaultPath) {
        for entry in &mut self.entries {
            if let Some(moved) = entry.rebase(from, to) {
                *entry = moved;
            }
        }
    }

    /// Forget entries for `deleted` (a file or folder) and anything inside it.
    pub fn remove(&mut self, deleted: &VaultPath) {
        let current = self.current().cloned();
        self.entries.retain(|entry| !entry.starts_with(deleted));
        self.index = current
            .and_then(|current| self.entries.iter().position(|entry| *entry == current))
            .unwrap_or(self.entries.len().saturating_sub(1));
    }
}

/// How a note tab shows its note.
#[derive(Debug)]
pub struct NoteView {
    /// The editor view (cursor, scroll, find bar).
    pub editor: EditorState,
    /// Reading view instead of the editor.
    pub reading: bool,
    /// Source or live preview when editing.
    pub edit_mode: EditorMode,
    /// Reading view scroll position as of the last frame.
    pub reading_scroll: f32,
    /// Reading view scroll position to restore on the next frame.
    pub restore_reading_scroll: Option<f32>,
}

/// What a tab shows.
#[derive(Debug, Default)]
pub enum TabContent {
    /// Nothing yet (a new tab).
    #[default]
    Empty,
    /// A note.
    Note(Box<NoteView>),
    /// An image, PDF, audio or other file.
    File(FileView),
    /// The graph of the whole vault.
    Graph(Box<GraphView>),
}

/// A tab in a pane.
#[derive(Debug)]
pub struct Tab {
    /// Unique id (also used for the editor view id).
    pub id: u64,
    /// Files this tab has shown.
    pub history: History,
    /// The current file's view.
    pub content: TabContent,
    /// Pinned tabs open links in a new tab instead of navigating away.
    pub pinned: bool,
}

impl Tab {
    /// An empty tab.
    pub fn new(id: u64) -> Self {
        Self {
            id,
            history: History::default(),
            content: TabContent::Empty,
            pinned: false,
        }
    }

    /// The note view, if this tab shows a note.
    pub fn note_view(&mut self) -> Option<&mut NoteView> {
        match &mut self.content {
            TabContent::Note(view) => Some(view),
            TabContent::Empty | TabContent::File(_) | TabContent::Graph(_) => None,
        }
    }
}

/// A group of tabs with one tab bar.
#[derive(Debug)]
pub struct Pane {
    /// Unique id.
    pub id: PaneId,
    /// Open tabs.
    pub tabs: Vec<Tab>,
    /// Index of the shown tab (meaningless when `tabs` is empty).
    pub active: usize,
    /// Linked panes share a group: links followed in one open in the other.
    pub link: Option<u64>,
}

impl Pane {
    /// A pane with no tabs.
    pub fn new(id: PaneId) -> Self {
        Self {
            id,
            tabs: Vec::new(),
            active: 0,
            link: None,
        }
    }

    /// The shown tab.
    pub fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    /// The shown tab, mutably.
    pub fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.active)
    }
}

/// Panes arranged by splitting.
#[derive(Debug)]
pub enum PaneTree {
    /// One pane.
    Leaf(Pane),
    /// Panes side by side or stacked; `shares` sum to 1.
    Split {
        /// Direction.
        axis: SplitAxis,
        /// At least two children.
        children: Vec<PaneTree>,
        /// Fraction of the space for each child.
        shares: Vec<f32>,
    },
}

impl Default for PaneTree {
    fn default() -> Self {
        Self::Leaf(Pane::new(PaneId(0)))
    }
}

impl PaneTree {
    /// Every pane, in reading order (left to right, top to bottom).
    pub fn panes(&self) -> Vec<&Pane> {
        let mut panes = Vec::new();
        self.collect(&mut panes);
        panes
    }

    fn collect<'a>(&'a self, panes: &mut Vec<&'a Pane>) {
        match self {
            Self::Leaf(pane) => panes.push(pane),
            Self::Split { children, .. } => children.iter().for_each(|child| child.collect(panes)),
        }
    }

    /// Every pane, mutably, in reading order.
    pub fn panes_mut(&mut self) -> Vec<&mut Pane> {
        let mut panes = Vec::new();
        self.collect_mut(&mut panes);
        panes
    }

    fn collect_mut<'a>(&'a mut self, panes: &mut Vec<&'a mut Pane>) {
        match self {
            Self::Leaf(pane) => panes.push(pane),
            Self::Split { children, .. } => children
                .iter_mut()
                .for_each(|child| child.collect_mut(panes)),
        }
    }

    /// The pane with `id`.
    pub fn pane_mut(&mut self, id: PaneId) -> Option<&mut Pane> {
        match self {
            Self::Leaf(pane) => (pane.id == id).then_some(pane),
            Self::Split { children, .. } => {
                children.iter_mut().find_map(|child| child.pane_mut(id))
            }
        }
    }

    /// True if the tree contains pane `id`.
    pub fn contains(&self, id: PaneId) -> bool {
        self.panes().iter().any(|pane| pane.id == id)
    }

    /// Put `new` next to pane `target` along `axis`.
    ///
    /// # Returns
    ///
    /// `Err(new)` if `target` is not in this tree
    pub fn split(&mut self, target: PaneId, axis: SplitAxis, new: Pane) -> Result<(), Pane> {
        match self {
            Self::Leaf(pane) if pane.id == target => {
                let old = std::mem::take(self);
                *self = Self::Split {
                    axis,
                    children: vec![old, Self::Leaf(new)],
                    shares: vec![0.5, 0.5],
                };
                Ok(())
            }
            Self::Leaf(_) => Err(new),
            Self::Split {
                axis: own_axis,
                children,
                shares,
            } => {
                // Same direction: add a sibling instead of nesting another split.
                let direct = children
                    .iter()
                    .position(|child| matches!(child, Self::Leaf(pane) if pane.id == target));
                if let Some(index) = direct
                    && *own_axis == axis
                {
                    let half = shares[index] / 2.0;
                    shares[index] = half;
                    shares.insert(index + 1, half);
                    children.insert(index + 1, Self::Leaf(new));
                    return Ok(());
                }
                let mut new = new;
                for child in children.iter_mut() {
                    match child.split(target, axis, new) {
                        Ok(()) => return Ok(()),
                        Err(back) => new = back,
                    }
                }
                Err(new)
            }
        }
    }

    /// Take pane `id` out of the tree, collapsing splits left with one child.
    ///
    /// # Returns
    ///
    /// The pane, or `None` if it is not here or is the only pane
    pub fn remove(&mut self, id: PaneId) -> Option<Pane> {
        let Self::Split {
            children, shares, ..
        } = self
        else {
            return None;
        };
        let index = children
            .iter()
            .position(|child| matches!(child, Self::Leaf(pane) if pane.id == id));
        let removed = match index {
            Some(index) => {
                let share = shares.remove(index);
                let total = 1.0 - share;
                shares
                    .iter_mut()
                    .for_each(|value| *value /= total.max(f32::EPSILON));
                match children.remove(index) {
                    Self::Leaf(pane) => Some(pane),
                    Self::Split { .. } => None,
                }
            }
            None => children.iter_mut().find_map(|child| child.remove(id)),
        };
        if children.len() == 1 {
            let only = children.pop().expect("one child is left");
            *self = only;
        }
        removed
    }

    /// Lay out the panes in the available space and draw each with `draw`.
    ///
    /// # Arguments
    ///
    /// * `ui` - Where to draw (fills the available space)
    /// * `draw` - Draws one pane in its own `Ui`
    pub fn show(&mut self, ui: &mut Ui, draw: &mut dyn FnMut(&mut Ui, &mut Pane)) {
        let rect = ui.available_rect_before_wrap();
        self.show_in(ui, rect, draw);
        ui.advance_cursor_after_rect(rect);
    }

    fn show_in(&mut self, ui: &mut Ui, rect: Rect, draw: &mut dyn FnMut(&mut Ui, &mut Pane)) {
        match self {
            Self::Leaf(pane) => {
                let builder = UiBuilder::new().max_rect(rect).id_salt(("pane", pane.id.0));
                ui.scope_builder(builder, |ui| {
                    ui.set_clip_rect(rect.intersect(ui.clip_rect()));
                    draw(ui, pane);
                });
            }
            Self::Split {
                axis,
                children,
                shares,
            } => {
                let horizontal = *axis == SplitAxis::Horizontal;
                let length = if horizontal {
                    rect.width()
                } else {
                    rect.height()
                };
                let dividers = DIVIDER * (children.len() - 1) as f32;
                let usable = (length - dividers).max(0.0);
                let mut start = if horizontal { rect.left() } else { rect.top() };
                for index in 0..children.len() {
                    let size = usable * shares[index];
                    let child_rect = if horizontal {
                        Rect::from_min_max(
                            pos2(start, rect.top()),
                            pos2(start + size, rect.bottom()),
                        )
                    } else {
                        Rect::from_min_max(
                            pos2(rect.left(), start),
                            pos2(rect.right(), start + size),
                        )
                    };
                    children[index].show_in(ui, child_rect, draw);
                    start += size;
                    if index + 1 == children.len() {
                        break;
                    }
                    let handle = if horizontal {
                        Rect::from_min_max(
                            pos2(start, rect.top()),
                            pos2(start + DIVIDER, rect.bottom()),
                        )
                    } else {
                        Rect::from_min_max(
                            pos2(rect.left(), start),
                            pos2(rect.right(), start + DIVIDER),
                        )
                    };
                    let first_pane = children[index + 1].panes()[0].id.0;
                    let response =
                        ui.interact(handle, Id::unique(("divider", first_pane)), Sense::drag());
                    let stroke = ui.visuals().widgets.noninteractive.bg_stroke;
                    ui.painter().rect_filled(handle, 0.0, stroke.color);
                    if response.hovered() || response.dragged() {
                        ui.set_cursor_icon(if horizontal {
                            CursorIcon::ResizeHorizontal
                        } else {
                            CursorIcon::ResizeVertical
                        });
                    }
                    let delta = response.drag_delta();
                    let moved = if horizontal { delta.x } else { delta.y };
                    if moved != 0.0 && usable > 0.0 {
                        let pair = shares[index] + shares[index + 1];
                        let left =
                            (shares[index] + moved / usable).clamp(MIN_SHARE, pair - MIN_SHARE);
                        shares[index] = left;
                        shares[index + 1] = pair - left;
                    }
                    start += DIVIDER;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(text: &str) -> VaultPath {
        VaultPath::new(text).unwrap()
    }

    fn ids(tree: &PaneTree) -> Vec<u64> {
        tree.panes().iter().map(|pane| pane.id.0).collect()
    }

    #[test]
    fn history_moves_back_and_forward_and_drops_forward_on_push() {
        let mut history = History::default();
        history.push(path("a.md"));
        history.push(path("b.md"));
        history.push(path("b.md"));

        assert!(history.back());
        assert_eq!(history.current(), Some(&path("a.md")));
        assert!(!history.back());
        history.push(path("c.md"));
        assert!(!history.forward());
        assert!(history.back());
        assert!(history.forward());
        assert_eq!(history.current(), Some(&path("c.md")));
    }

    #[test]
    fn history_follows_renames_and_deletes() {
        let mut history = History::default();
        history.push(path("old/a.md"));
        history.push(path("b.md"));

        history.rebase(&path("old"), &path("new"));
        history.remove(&path("b.md"));

        assert_eq!(history.current(), Some(&path("new/a.md")));
        assert!(!history.forward());
    }

    #[test]
    fn split_adds_siblings_on_the_same_axis_and_nests_otherwise() {
        let mut tree = PaneTree::default();

        tree.split(PaneId(0), SplitAxis::Horizontal, Pane::new(PaneId(1)))
            .unwrap();
        tree.split(PaneId(0), SplitAxis::Horizontal, Pane::new(PaneId(2)))
            .unwrap();
        tree.split(PaneId(1), SplitAxis::Vertical, Pane::new(PaneId(3)))
            .unwrap();

        assert_eq!(ids(&tree), [0, 2, 1, 3]);
        let PaneTree::Split {
            children, shares, ..
        } = &tree
        else {
            panic!()
        };
        assert_eq!(children.len(), 3);
        assert!((shares.iter().sum::<f32>() - 1.0).abs() < 1e-6);
        assert!(
            tree.split(PaneId(9), SplitAxis::Vertical, Pane::new(PaneId(4)))
                .is_err()
        );
    }

    #[test]
    fn remove_collapses_single_child_splits() {
        let mut tree = PaneTree::default();
        tree.split(PaneId(0), SplitAxis::Horizontal, Pane::new(PaneId(1)))
            .unwrap();
        tree.split(PaneId(1), SplitAxis::Vertical, Pane::new(PaneId(2)))
            .unwrap();

        assert_eq!(tree.remove(PaneId(2)).map(|pane| pane.id), Some(PaneId(2)));
        assert_eq!(tree.remove(PaneId(0)).map(|pane| pane.id), Some(PaneId(0)));

        assert!(matches!(&tree, PaneTree::Leaf(pane) if pane.id == PaneId(1)));
        assert!(tree.remove(PaneId(1)).is_none());
    }
}
