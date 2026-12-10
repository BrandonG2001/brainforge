//! File explorer: the vault's folders and files as a tree, with sorting,
//! drag-and-drop moves and context menus.

use std::collections::BTreeMap;

use brainforge_core::{Vault, VaultPath};
use egui::collapsing_header::CollapsingState;
use egui::{Id, Label, Response, RichText, Sense, Ui};
use serde::{Deserialize, Serialize};

use super::util::display_name;
use super::{Action, Dialog, OpenIn, SplitAxis};
use crate::commands::Command;

/// Order of files within a folder (folders always come first, by name).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortOrder {
    /// A to Z.
    #[default]
    NameAsc,
    /// Z to A.
    NameDesc,
    /// Most recently modified first.
    ModifiedNewest,
    /// Least recently modified first.
    ModifiedOldest,
}

impl SortOrder {
    /// Every order, for the sort menu.
    pub const ALL: [Self; 4] = [
        Self::NameAsc,
        Self::NameDesc,
        Self::ModifiedNewest,
        Self::ModifiedOldest,
    ];

    /// Menu label.
    pub fn label(self) -> &'static str {
        match self {
            Self::NameAsc => "File name (A to Z)",
            Self::NameDesc => "File name (Z to A)",
            Self::ModifiedNewest => "Modified time (new to old)",
            Self::ModifiedOldest => "Modified time (old to new)",
        }
    }

    fn by_time(self) -> bool {
        matches!(self, Self::ModifiedNewest | Self::ModifiedOldest)
    }
}

/// Index revisions the tree depends on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Revision {
    /// Bumps on any index change (modification times).
    pub generation: u64,
    /// Bumps when files or folders appear, vanish or move.
    pub structure: u64,
}

/// One folder of the tree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Folder {
    /// Vault-relative path; empty for the vault root.
    path: String,
    folders: Vec<Folder>,
    files: Vec<VaultPath>,
}

/// Contents of one folder while the tree is built.
#[derive(Debug, Default)]
struct Pending {
    folders: Vec<String>,
    files: Vec<(VaultPath, u64)>,
}

/// The folder part of `path` (`""` at the root).
fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

/// The last component of a folder path.
fn folder_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

/// Add `folder` and its ancestors to the tree being built.
fn ensure(pending: &mut BTreeMap<String, Pending>, folder: &str) {
    if pending.contains_key(folder) {
        return;
    }
    pending.insert(folder.to_owned(), Pending::default());
    if !folder.is_empty() {
        let parent = parent_of(folder);
        ensure(pending, parent);
        if let Some(entry) = pending.get_mut(parent) {
            entry.folders.push(folder.to_owned());
        }
    }
}

/// Assemble the folder at `path` from the pending map, sorting as it goes.
fn assemble(pending: &mut BTreeMap<String, Pending>, path: String, sort: SortOrder) -> Folder {
    let Pending {
        mut folders,
        mut files,
    } = pending.remove(&path).unwrap_or_default();
    // `sort_by_cached_key` lowercases each name once instead of on every comparison.
    folders.sort_by_cached_key(|folder| folder_name(folder).to_lowercase());
    match sort {
        SortOrder::NameAsc => files.sort_by_cached_key(|(file, _)| file.file_name().to_lowercase()),
        SortOrder::NameDesc => {
            folders.reverse();
            files
                .sort_by_cached_key(|(file, _)| std::cmp::Reverse(file.file_name().to_lowercase()));
        }
        SortOrder::ModifiedNewest => {
            files.sort_by_key(|(_, modified)| std::cmp::Reverse(*modified))
        }
        SortOrder::ModifiedOldest => files.sort_by_key(|(_, modified)| *modified),
    }
    Folder {
        folders: folders
            .into_iter()
            .map(|folder| assemble(pending, folder, sort))
            .collect(),
        files: files.into_iter().map(|(file, _)| file).collect(),
        path,
    }
}

/// Build the vault's tree.
fn build(vault: &Vault, sort: SortOrder) -> Folder {
    let index = vault.index();
    let mut pending = BTreeMap::new();
    ensure(&mut pending, "");
    let folders = vault.folders().unwrap_or_else(|error| {
        tracing::warn!(%error, "cannot list folders");
        Vec::new()
    });
    for folder in &folders {
        ensure(&mut pending, folder.as_str());
    }
    for (id, path) in index.files() {
        let modified = index.stamp(id).map_or(0, |stamp| stamp.modified_nanos());
        let parent = path.parent();
        ensure(&mut pending, parent);
        if let Some(entry) = pending.get_mut(parent) {
            entry.files.push((path.clone(), modified));
        }
    }
    assemble(&mut pending, String::new(), sort)
}

/// What the tree needs while drawn.
struct Render<'a> {
    current: Option<&'a VaultPath>,
    reveal: Option<&'a VaultPath>,
    collapse: bool,
    actions: &'a mut Vec<Action>,
}

/// The file explorer's state.
#[derive(Debug, Default)]
pub struct Explorer {
    /// File order.
    pub sort: SortOrder,
    tree: Option<(Revision, SortOrder, Folder)>,
    reveal: Option<VaultPath>,
    collapse: bool,
}

impl Explorer {
    /// Expand the folders above `path` and scroll to it on the next frame.
    pub fn reveal(&mut self, path: VaultPath) {
        self.reveal = Some(path);
    }

    /// Draw the explorer.
    ///
    /// # Arguments
    ///
    /// * `ui` - Where to draw
    /// * `vault` - The indexed vault
    /// * `revision` - Index revisions (the tree is rebuilt when they change)
    /// * `current` - The active file, highlighted
    /// * `actions` - Receives what the user asked for
    pub fn show(
        &mut self,
        ui: &mut Ui,
        vault: &Vault,
        revision: Revision,
        current: Option<&VaultPath>,
        actions: &mut Vec<Action>,
    ) {
        self.header(ui, actions);
        ui.separator();
        // Name sorts only change with the file set; time sorts change on every save.
        let key = if self.sort.by_time() {
            revision
        } else {
            Revision {
                generation: 0,
                ..revision
            }
        };
        let stale = self
            .tree
            .as_ref()
            .is_none_or(|(seen, sort, _)| *seen != key || *sort != self.sort);
        if stale {
            self.tree = Some((key, self.sort, build(vault, self.sort)));
        }
        let Some((_, _, root)) = &self.tree else {
            return;
        };
        let mut render = Render {
            current,
            reveal: self.reveal.as_ref(),
            collapse: self.collapse,
            actions,
        };
        // The root row is where files are dropped to move them to the top level.
        let root_row = ui.add(Label::new(RichText::new("Vault root").weak()).sense(Sense::hover()));
        drop_target(&root_row, "", &mut render);
        folder_contents(ui, root, &mut render);
        self.reveal = None;
        self.collapse = false;
    }

    fn header(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        ui.horizontal_wrapped(|ui| {
            if ui.small_button("New note").clicked() {
                actions.push(Action::Run(Command::NewNote));
            }
            if ui.small_button("New folder").clicked() {
                actions.push(Action::Run(Command::NewFolder));
            }
            ui.menu_button("Sort", |ui| {
                for order in SortOrder::ALL {
                    if ui
                        .radio_value(&mut self.sort, order, order.label())
                        .clicked()
                    {
                        ui.close();
                    }
                }
            });
            if ui.small_button("Collapse all").clicked() {
                self.collapse = true;
            }
        });
    }
}

/// Move a dropped file or folder into `folder`.
fn drop_target(response: &Response, folder: &str, render: &mut Render<'_>) {
    // `dnd_release_payload` is `Some` on the frame a drag carrying a path ends here.
    let Some(dragged) = response.dnd_release_payload::<VaultPath>() else {
        return;
    };
    let into_itself =
        folder == dragged.as_str() || folder.starts_with(&format!("{}/", dragged.as_str()));
    if dragged.parent() != folder && !into_itself {
        render.actions.push(Action::Move {
            from: (*dragged).clone(),
            folder: folder.to_owned(),
        });
    }
}

fn folder_contents(ui: &mut Ui, folder: &Folder, render: &mut Render<'_>) {
    for child in &folder.folders {
        folder_row(ui, child, render);
    }
    for file in &folder.files {
        file_row(ui, file, render);
    }
}

fn folder_row(ui: &mut Ui, folder: &Folder, render: &mut Render<'_>) {
    let id = Id::unique(("brainforge-explorer-folder", &folder.path));
    let mut state = CollapsingState::load_with_default_open(ui.ctx(), id, false);
    if render.collapse {
        state.set_open(false);
    }
    if render
        .reveal
        .is_some_and(|reveal| reveal.as_str().starts_with(&format!("{}/", folder.path)))
    {
        state.set_open(true);
    }
    let Ok(path) = VaultPath::new(&folder.path) else {
        return;
    };
    let header = state.show_header(ui, |ui| {
        // Sensing drags too lets the row be dragged onto another folder.
        let row = ui.add(Label::new(folder_name(&folder.path)).sense(Sense::click_and_drag()));
        row.dnd_set_drag_payload(path.clone());
        row
    });
    let (_, header_response, _) = header.body(|ui| folder_contents(ui, folder, render));
    let row = header_response.inner;
    drop_target(&row, &folder.path, render);
    row.context_menu(|ui| {
        let mut push = |ui: &mut Ui, label: &str, action: Action| {
            if ui.button(label).clicked() {
                render.actions.push(action);
                ui.close();
            }
        };
        push(ui, "New note", Action::NewNoteIn(folder.path.clone()));
        push(
            ui,
            "New folder",
            Action::Dialog(Dialog::NewFolder {
                parent: folder.path.clone(),
                name: String::new(),
            }),
        );
        push(ui, "Bookmark", Action::BookmarkFolder(folder.path.clone()));
        push(
            ui,
            "Rename",
            Action::Dialog(Dialog::Rename {
                name: folder_name(&folder.path).to_owned(),
                path: path.clone(),
            }),
        );
        push(
            ui,
            "Delete",
            Action::Dialog(Dialog::Delete { path: path.clone() }),
        );
    });
}

fn file_row(ui: &mut Ui, file: &VaultPath, render: &mut Render<'_>) {
    let selected = render.current == Some(file);
    // `interact` adds drag sensing to the clickable label, so it can be dropped on a
    // folder; `dnd_set_drag_payload` attaches the path while it is dragged.
    let row = ui
        .selectable_label(selected, display_name(file))
        .interact(Sense::drag());
    row.dnd_set_drag_payload(file.clone());
    if render.reveal == Some(file) {
        row.scroll_to_me(None);
    }
    if row.clicked() {
        let new_tab = ui.input(|input| input.modifiers.command);
        render.actions.push(Action::Open {
            path: file.clone(),
            how: if new_tab {
                OpenIn::NewTab
            } else {
                OpenIn::Current
            },
        });
    }
    if row.middle_clicked() {
        render.actions.push(Action::Open {
            path: file.clone(),
            how: OpenIn::NewTab,
        });
    }
    row.context_menu(|ui| {
        let mut push = |ui: &mut Ui, label: &str, action: Action| {
            if ui.button(label).clicked() {
                render.actions.push(action);
                ui.close();
            }
        };
        let open = |how| Action::Open {
            path: file.clone(),
            how,
        };
        push(ui, "Open in new tab", open(OpenIn::NewTab));
        push(
            ui,
            "Open to the right",
            open(OpenIn::Split(SplitAxis::Horizontal)),
        );
        push(
            ui,
            "Open in default app",
            Action::OpenExternal(file.clone()),
        );
        push(ui, "Bookmark", Action::ToggleBookmark(file.clone(), None));
        push(
            ui,
            "Rename",
            Action::Dialog(Dialog::Rename {
                name: display_name(file).to_owned(),
                path: file.clone(),
            }),
        );
        push(
            ui,
            "Delete",
            Action::Dialog(Dialog::Delete { path: file.clone() }),
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(entries: &[(&str, u64)], folders: &[&str], sort: SortOrder) -> Folder {
        let mut pending = BTreeMap::new();
        ensure(&mut pending, "");
        for folder in folders {
            ensure(&mut pending, folder);
        }
        for (path, modified) in entries {
            let path = VaultPath::new(path).expect("valid test path");
            let parent = path.parent().to_owned();
            ensure(&mut pending, &parent);
            if let Some(entry) = pending.get_mut(&parent) {
                entry.files.push((path, *modified));
            }
        }
        assemble(&mut pending, String::new(), sort)
    }

    fn names(folder: &Folder) -> Vec<&str> {
        folder
            .folders
            .iter()
            .map(|child| child.path.as_str())
            .chain(folder.files.iter().map(VaultPath::as_str))
            .collect()
    }

    #[test]
    fn tree_lists_folders_first_then_files_in_the_chosen_order() {
        // Arrange
        let entries = [("b.md", 1), ("A.md", 3), ("c.md", 2), ("Zed/x.md", 0)];

        // Act
        let by_name = tree(&entries, &["empty"], SortOrder::NameAsc);
        let by_name_desc = tree(&entries, &["empty"], SortOrder::NameDesc);
        let newest = tree(&entries, &["empty"], SortOrder::ModifiedNewest);
        let oldest = tree(&entries, &["empty"], SortOrder::ModifiedOldest);

        // Assert
        assert_eq!(names(&by_name), ["empty", "Zed", "A.md", "b.md", "c.md"]);
        assert_eq!(
            names(&by_name_desc),
            ["Zed", "empty", "c.md", "b.md", "A.md"]
        );
        assert_eq!(names(&newest), ["empty", "Zed", "A.md", "c.md", "b.md"]);
        assert_eq!(names(&oldest), ["empty", "Zed", "b.md", "c.md", "A.md"]);
        assert_eq!(names(&by_name.folders[1]), ["Zed/x.md"]);
    }

    #[test]
    fn nested_files_create_their_ancestor_folders() {
        // Arrange
        let entries = [("a/b/c/note.md", 0)];

        // Act
        let root = tree(&entries, &[], SortOrder::NameAsc);

        // Assert
        assert_eq!(names(&root), ["a"]);
        assert_eq!(names(&root.folders[0]), ["a/b"]);
        assert_eq!(names(&root.folders[0].folders[0]), ["a/b/c"]);
        assert_eq!(
            names(&root.folders[0].folders[0].folders[0]),
            ["a/b/c/note.md"]
        );
    }
}
