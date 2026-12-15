//! Saving and restoring the layout: panes, tabs, sidebars and scroll positions, in
//! `.brainforge/workspace.json` inside the vault.

use std::collections::HashMap;

use anyhow::{Context as _, Result};
use brainforge_core::{Vault, VaultFs, VaultPath};
use egui::Context;
use serde::{Deserialize, Serialize};

use super::Workspace;
use super::explorer::SortOrder;
use super::panes::{Pane, PaneId, PaneTree, SplitAxis, Tab, TabContent};
use super::sidebar::{Sidebar, SidebarView};
use super::util::write_vault_file;
use crate::editor::EditorMode;
use crate::graph::GraphView;

/// Where the layout is saved, relative to the vault.
const WORKSPACE_FILE: &str = ".brainforge/workspace.json";
/// Format version; files of another version are ignored.
const VERSION: u32 = 1;

/// One tab: its file, view mode and scroll position.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SavedTab {
    path: Option<String>,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    reading: bool,
    #[serde(default)]
    source: bool,
    #[serde(default)]
    scroll: f32,
    /// The tab shows the graph view.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    graph: bool,
}

/// A pane tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
// `tag = "type"` writes each variant as an object with a `"type"` field.
#[serde(tag = "type", rename_all = "snake_case")]
enum SavedTree {
    Leaf {
        tabs: Vec<SavedTab>,
        active: usize,
        link: Option<u64>,
    },
    Split {
        axis: SplitAxis,
        children: Vec<SavedTree>,
        shares: Vec<f32>,
    },
}

/// One sidebar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SavedSidebar {
    open: bool,
    active: SidebarView,
    width: f32,
}

impl SavedSidebar {
    fn capture(sidebar: &Sidebar) -> Self {
        Self {
            open: sidebar.open,
            active: sidebar.active,
            width: sidebar.width,
        }
    }

    fn apply(&self, sidebar: &mut Sidebar) {
        sidebar.open = self.open;
        sidebar.select(self.active);
        if self.width.is_finite() && self.width > 0.0 {
            sidebar.width = self.width;
        }
    }
}

/// The saved layout of a vault's workspace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedWorkspace {
    version: u32,
    layout: SavedTree,
    /// Index of the active pane in reading order.
    active_pane: usize,
    left: SavedSidebar,
    right: SavedSidebar,
    #[serde(default)]
    sort: SortOrder,
    #[serde(default)]
    recent: Vec<String>,
}

fn workspace_path() -> VaultPath {
    VaultPath::new(WORKSPACE_FILE).expect("the workspace path is a valid vault path")
}

fn capture_tab(tab: &Tab) -> SavedTab {
    let path = tab.history.current().map(|path| path.as_str().to_owned());
    let (reading, source, scroll) = match &tab.content {
        TabContent::Note(view) => (
            view.reading,
            view.edit_mode == EditorMode::Source,
            if view.reading {
                view.reading_scroll
            } else {
                view.editor.scroll_offset()
            },
        ),
        TabContent::Empty | TabContent::File(_) | TabContent::Graph(_) => (false, false, 0.0),
    };
    SavedTab {
        path,
        pinned: tab.pinned,
        reading,
        source,
        scroll,
        graph: matches!(tab.content, TabContent::Graph(_)),
    }
}

fn capture_tree(tree: &PaneTree) -> SavedTree {
    match tree {
        PaneTree::Leaf(pane) => SavedTree::Leaf {
            tabs: pane.tabs.iter().map(capture_tab).collect(),
            active: pane.active,
            link: pane.link,
        },
        PaneTree::Split {
            axis,
            children,
            shares,
        } => SavedTree::Split {
            axis: *axis,
            children: children.iter().map(capture_tree).collect(),
            shares: shares.clone(),
        },
    }
}

impl SavedWorkspace {
    /// Snapshot a workspace's layout. Tabs in pop-out windows are saved in the first
    /// pane of the main window.
    pub fn capture(workspace: &Workspace) -> Self {
        let mut layout = capture_tree(&workspace.layout);
        let popped: Vec<SavedTab> = workspace
            .windows
            .iter()
            .flat_map(|window| window.tree.panes())
            .flat_map(|pane| pane.tabs.iter().map(capture_tab))
            .collect();
        let mut first = &mut layout;
        // Walk down the first children to the top-left leaf.
        while let SavedTree::Split { children, .. } = first {
            first = &mut children[0];
        }
        if let SavedTree::Leaf { tabs, .. } = first {
            tabs.extend(popped);
        }
        let active_pane = workspace
            .layout
            .panes()
            .iter()
            .position(|pane| pane.id == workspace.active_pane)
            .unwrap_or(0);
        Self {
            version: VERSION,
            layout,
            active_pane,
            left: SavedSidebar::capture(&workspace.left),
            right: SavedSidebar::capture(&workspace.right),
            sort: workspace.explorer.sort,
            recent: workspace
                .recent
                .iter()
                .map(|path| path.as_str().to_owned())
                .collect(),
        }
    }

    /// Read the vault's saved layout.
    ///
    /// # Returns
    ///
    /// The layout, or `None` if there is none or it is from another version
    ///
    /// # Errors
    ///
    /// Returns an error if the file exists but cannot be read or parsed.
    pub fn load(vault: &Vault) -> Result<Option<Self>> {
        let path = workspace_path();
        if vault
            .fs()
            .stat(&path)
            .context("cannot inspect the layout")?
            .is_none()
        {
            return Ok(None);
        }
        let bytes = vault.fs().read(&path).context("cannot read the layout")?;
        let saved: Self = serde_json::from_slice(&bytes).context("invalid layout file")?;
        Ok((saved.version == VERSION).then_some(saved))
    }

    /// Write the layout to the vault.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be written.
    pub fn save(&self, vault: &Vault) -> Result<()> {
        let json = serde_json::to_vec_pretty(self).context("cannot encode the layout")?;
        write_vault_file(vault, &workspace_path(), &json)
    }

    /// Restore this layout into a freshly opened workspace. Tabs of files that no
    /// longer exist are dropped.
    ///
    /// # Arguments
    ///
    /// * `workspace` - The workspace to restore into
    /// * `ctx` - Needed to open file viewers
    pub fn apply(self, workspace: &mut Workspace, ctx: &Context) {
        let mut links = HashMap::new();
        let mut views = Vec::new();
        workspace.layout = build_tree(workspace, &self.layout, &mut links, &mut views);
        for (pane, index, tab) in views {
            workspace.load_tab(ctx, pane, index, None);
            let Some(view) = workspace
                .pane_mut(pane)
                .and_then(|pane| pane.tabs.get_mut(index))
                .and_then(Tab::note_view)
            else {
                continue;
            };
            view.reading = tab.reading;
            if tab.source {
                view.edit_mode = EditorMode::Source;
            }
            if tab.reading {
                view.restore_reading_scroll = Some(tab.scroll);
            } else {
                view.editor.set_scroll_offset(tab.scroll);
            }
        }
        let panes = workspace.layout.panes();
        workspace.active_pane = panes.get(self.active_pane).unwrap_or(&panes[0]).id;
        self.left.apply(&mut workspace.left);
        self.right.apply(&mut workspace.right);
        workspace.explorer.sort = self.sort;
        let index = workspace.vault.index();
        workspace.recent = self
            .recent
            .iter()
            .filter_map(|path| VaultPath::new(path).ok())
            .filter(|path| index.id(path).is_some())
            .collect();
    }
}

/// Rebuild a pane tree with fresh ids; `views` collects the tabs to load.
fn build_tree(
    workspace: &mut Workspace,
    saved: &SavedTree,
    links: &mut HashMap<u64, u64>,
    views: &mut Vec<(PaneId, usize, SavedTab)>,
) -> PaneTree {
    match saved {
        SavedTree::Leaf { tabs, active, link } => {
            let mut pane = Pane::new(PaneId(workspace.next_id()));
            pane.link =
                link.map(|group| *links.entry(group).or_insert_with(|| workspace.next_id()));
            for saved_tab in tabs {
                let path = saved_tab
                    .path
                    .as_deref()
                    .and_then(|path| VaultPath::new(path).ok())
                    .filter(|path| workspace.vault.index().id(path).is_some());
                if saved_tab.path.is_some() && path.is_none() {
                    continue;
                }
                let mut tab = Tab::new(workspace.next_id());
                tab.pinned = saved_tab.pinned;
                if saved_tab.graph {
                    tab.content = TabContent::Graph(Box::new(GraphView::new(false)));
                }
                if let Some(path) = path {
                    tab.history.push(path);
                    views.push((pane.id, pane.tabs.len(), saved_tab.clone()));
                }
                pane.tabs.push(tab);
            }
            pane.active = (*active).min(pane.tabs.len().saturating_sub(1));
            PaneTree::Leaf(pane)
        }
        SavedTree::Split {
            axis,
            children,
            shares,
        } => {
            let children: Vec<PaneTree> = children
                .iter()
                .map(|child| build_tree(workspace, child, links, views))
                .collect();
            let valid = shares.len() == children.len()
                && shares.iter().all(|share| share.is_finite() && *share > 0.0);
            let shares = if valid {
                let total: f32 = shares.iter().sum();
                shares.iter().map(|share| share / total).collect()
            } else {
                vec![1.0 / children.len().max(1) as f32; children.len()]
            };
            match children.len() {
                0 => PaneTree::Leaf(Pane::new(PaneId(workspace.next_id()))),
                // A split needs two children; one is just that child.
                1 => children.into_iter().next().unwrap_or_default(),
                _ => PaneTree::Split {
                    axis: *axis,
                    children,
                    shares,
                },
            }
        }
    }
}
