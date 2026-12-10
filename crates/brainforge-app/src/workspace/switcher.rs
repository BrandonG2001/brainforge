//! Quick switcher: fuzzy-find a file by path or alias and open it, or create a note
//! when nothing matches.

use brainforge_core::{Vault, VaultPath};
use egui::Context;

use super::util::create_linked_note;
use super::{Action, OpenIn, Workspace};
use crate::fuzzy::rank;
use crate::palette::{ListItem, ListOutcome, ListState, MAX_ROWS, show_list};

/// One searchable name of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Candidate {
    path: VaultPath,
    /// Matched and shown: the path without `.md`, or an alias.
    text: String,
    alias: bool,
}

/// The name a file is listed under: its path, without `.md` for notes.
fn listed_name(path: &VaultPath) -> &str {
    if path.is_markdown() {
        path.as_str().strip_suffix(".md").unwrap_or(path.as_str())
    } else {
        path.as_str()
    }
}

/// Every file name and alias in the vault.
fn candidates(vault: &Vault) -> Vec<Candidate> {
    let index = vault.index();
    let mut candidates = Vec::with_capacity(index.len());
    for (id, path) in index.files() {
        candidates.push(Candidate {
            path: path.clone(),
            text: listed_name(path).to_owned(),
            alias: false,
        });
        let aliases = index
            .metadata(id)
            .map_or(&[][..], |metadata| metadata.aliases());
        candidates.extend(aliases.iter().map(|alias| Candidate {
            path: path.clone(),
            text: alias.clone(),
            alias: true,
        }));
    }
    candidates
}

/// An open quick switcher.
#[derive(Debug, Clone, Default)]
pub struct Switcher {
    list: ListState,
    /// File names, cached by index generation.
    candidates: Option<(u64, Vec<Candidate>)>,
}

impl Switcher {
    /// A switcher pre-filled with `query`.
    pub fn with_query(query: String) -> Self {
        Self {
            list: ListState::with_query(query),
            candidates: None,
        }
    }

    fn candidates(&mut self, vault: &Vault, generation: u64) -> &[Candidate] {
        if self
            .candidates
            .as_ref()
            .is_some_and(|(seen, _)| *seen != generation)
        {
            self.candidates = None;
        }
        &self
            .candidates
            .get_or_insert_with(|| (generation, candidates(vault)))
            .1
    }
}

impl Workspace {
    /// Draw the quick switcher if it is open and act on the choice.
    ///
    /// Enter opens in the current tab, Ctrl+Enter in a new tab, and Shift+Enter
    /// creates a note named after the query.
    pub(super) fn show_switcher(&mut self, ctx: &Context, actions: &mut Vec<Action>) {
        let Some(mut switcher) = self.switcher.take() else {
            return;
        };
        let query = switcher.list.query.trim().to_owned();
        let (paths, mut items): (Vec<VaultPath>, Vec<ListItem>) = if query.is_empty() {
            let index = self.vault.index();
            self.recent
                .iter()
                .filter(|path| index.id(path).is_some())
                .map(|path| {
                    let item = ListItem {
                        label: listed_name(path).to_owned(),
                        positions: Vec::new(),
                        detail: None,
                    };
                    (path.clone(), item)
                })
                .unzip()
        } else {
            let candidates = switcher.candidates(&self.vault, self.generation);
            rank(
                candidates.iter(),
                |candidate| candidate.text.as_str(),
                &query,
                MAX_ROWS,
            )
            .into_iter()
            .map(|(candidate, found)| {
                let item = ListItem {
                    label: candidate.text.clone(),
                    positions: found.positions,
                    detail: candidate
                        .alias
                        .then(|| listed_name(&candidate.path).to_owned()),
                };
                (candidate.path.clone(), item)
            })
            .unzip()
        };
        let exact = items
            .iter()
            .any(|item| item.label.eq_ignore_ascii_case(&query));
        if !query.is_empty() && !exact {
            items.push(ListItem {
                label: format!("Create new note: {query}"),
                positions: Vec::new(),
                detail: Some("Shift+Enter".to_owned()),
            });
        }
        let outcome = show_list(
            ctx,
            "Quick switcher",
            "Find or create a note...",
            &mut switcher.list,
            &items,
        );
        match outcome {
            ListOutcome::Pending => self.switcher = Some(switcher),
            ListOutcome::Cancelled => {}
            ListOutcome::Chosen { index, modifiers } => {
                let how = if modifiers.command {
                    OpenIn::NewTab
                } else {
                    OpenIn::Current
                };
                match paths.get(index) {
                    Some(path) if !modifiers.shift => actions.push(Action::Open {
                        path: path.clone(),
                        how,
                    }),
                    _ if !query.is_empty() => self.create_named(ctx, &query, how),
                    _ => {}
                }
            }
        }
    }

    /// Create the note `name` (a path without `.md`) and open it.
    fn create_named(&mut self, ctx: &Context, name: &str, how: OpenIn) {
        match create_linked_note(&mut self.vault, name) {
            Ok(path) => {
                self.invalidate(true);
                self.open_file(ctx, &path, how);
            }
            Err(error) => self.error = Some(format!("Cannot create {name}: {error:#}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_are_listed_without_their_extension() {
        // Arrange
        let note = VaultPath::new("folder/Note.md").expect("valid path");
        let image = VaultPath::new("folder/image.png").expect("valid path");

        // Act
        let names = [listed_name(&note), listed_name(&image)];

        // Assert
        assert_eq!(names, ["folder/Note", "folder/image.png"]);
    }
}
