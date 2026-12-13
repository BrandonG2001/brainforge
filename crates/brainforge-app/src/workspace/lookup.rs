//! Vault lookups the editor and reading view need: autocomplete, embeds, note text and
//! embedded search results.

use std::cell::OnceCell;
use std::collections::BTreeSet;
use std::path::Path;

use brainforge_core::{Vault, VaultPath};

use super::util::split_target;
use crate::editor::{CompletionKind, CompletionSource, EmbedResolver};
use crate::fuzzy::rank;
use crate::media::file_uri;
use crate::reading::ReadingResolver;
use crate::search::{QueryBlock, QueryBlocks};

/// Autocomplete candidates, built once per vault change.
#[derive(Debug, Default)]
pub struct Names {
    /// What `[[` inserts for each file: its name if unique, else its path.
    notes: Vec<String>,
    /// Every tag in the vault, without `#`.
    tags: Vec<String>,
}

impl Names {
    /// Collect link names and tags from the vault's index.
    pub fn build(vault: &Vault) -> Self {
        let index = vault.index();
        let mut tags = BTreeSet::new();
        let notes = index
            .files()
            .map(|(id, path)| {
                if let Some(metadata) = index.metadata(id) {
                    tags.extend(metadata.tags().iter().map(|tag| tag.as_str()));
                }
                match (index.is_name_unique(id), path.is_markdown()) {
                    (true, true) => path.stem().to_owned(),
                    (true, false) => path.file_name().to_owned(),
                    (false, true) => path.as_str().trim_end_matches(".md").to_owned(),
                    (false, false) => path.as_str().to_owned(),
                }
            })
            .collect();
        let tags = tags.into_iter().map(str::to_owned).collect();
        Self { notes, tags }
    }
}

/// Lookups on behalf of one note.
#[derive(Clone, Copy)]
pub struct Lookup<'a> {
    /// The vault.
    pub vault: &'a Vault,
    /// The vault folder.
    pub root: &'a Path,
    /// The note links are resolved from.
    pub note: &'a VaultPath,
    /// Lazily built autocomplete names.
    pub names: &'a OnceCell<Names>,
    /// The note's own text, for `![[#Heading]]` self-embeds.
    pub current_text: Option<&'a str>,
    /// Results of embedded `query` blocks.
    pub queries: &'a QueryBlocks,
}

impl Lookup<'_> {
    fn resolve(&self, target: &str) -> Option<&VaultPath> {
        let index = self.vault.index();
        index.path(index.resolve(split_target(target).0, self.note)?)
    }
}

impl CompletionSource for Lookup<'_> {
    fn complete(&self, kind: CompletionKind, query: &str, limit: usize) -> Vec<String> {
        let names = self.names.get_or_init(|| Names::build(self.vault));
        let candidates = match kind {
            CompletionKind::Note => &names.notes,
            CompletionKind::Tag => &names.tags,
        };
        rank(candidates.iter(), |name| name.as_str(), query, limit)
            .into_iter()
            .map(|(name, _)| name.clone())
            .collect()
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

    fn query(&self, ctx: &egui::Context, source: &str) -> QueryBlock {
        self.queries.get(ctx, source)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn completes_notes_and_tags_fuzzily() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("Home.md"), "#project/active").unwrap();
        fs::write(folder.path().join("Other.md"), "[[Home]]").unwrap();
        fs::create_dir(folder.path().join("sub")).unwrap();
        fs::write(folder.path().join("sub/Other.md"), "").unwrap();
        let vault = Vault::open(folder.path(), None).unwrap();
        let note = VaultPath::new("Home.md").unwrap();
        let names = OnceCell::new();
        let service = crate::search::SearchService::start(folder.path(), None).unwrap();
        let queries = QueryBlocks::new(service.handle().clone());
        let lookup = Lookup {
            vault: &vault,
            root: folder.path(),
            note: &note,
            names: &names,
            current_text: Some("self"),
            queries: &queries,
        };

        assert_eq!(lookup.complete(CompletionKind::Note, "hme", 8), ["Home"]);
        assert_eq!(
            lookup.complete(CompletionKind::Note, "oth", 8),
            ["Other", "sub/Other"]
        );
        assert_eq!(
            lookup.complete(CompletionKind::Tag, "pa", 8),
            ["project/active"]
        );
        assert_eq!(lookup.note_text("").as_deref(), Some("self"));
        assert_eq!(lookup.note_text("Other#x").as_deref(), Some("[[Home]]"));
        assert!(EmbedResolver::image_uri(&lookup, "missing.png").is_none());
    }
}
