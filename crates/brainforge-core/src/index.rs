//! In-memory index of a vault's files: metadata per note, link resolution, backlinks
//! and unresolved links, updated incrementally as files change.
//!
//! # Link resolution
//!
//! Matching is case-insensitive and `.md` is optional, as in Obsidian:
//!
//! 1. An empty target (`[[#Heading]]`) is the linking note itself.
//! 2. A target starting with `./` or `../` is resolved against the linking note's folder.
//! 3. Otherwise every file whose path equals the target or ends with `/<target>` is a
//!    candidate, and the best is chosen in this order: exact full path, same folder as
//!    the linking note, shortest path, alphabetical path.
//!
//! Aliases do not resolve links (Obsidian only uses them for suggestions).

use std::cmp::Ordering;

use brainforge_markdown::{LinkRef, NoteMetadata};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

use crate::fs::FileStamp;
use crate::path::VaultPath;

/// Handle to a file in a [`VaultIndex`]. Handles of removed files may be reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FileId(u32);

impl FileId {
    fn index(self) -> usize {
        // `as usize` is lossless: u32 always fits in usize on supported targets.
        self.0 as usize
    }
}

/// A file to add to the index: its path, stamp and, for notes, its metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedFile {
    /// Vault-relative path.
    pub path: VaultPath,
    /// Modification time and size when the metadata was extracted.
    pub stamp: FileStamp,
    /// Metadata for notes; `None` for attachments.
    pub metadata: Option<NoteMetadata>,
}

#[derive(Debug)]
struct FileRecord {
    path: VaultPath,
    /// Lowercase path without `.md` for notes: what link targets are compared with.
    link_path: String,
    stamp: FileStamp,
    metadata: Option<NoteMetadata>,
    /// Resolution of each of `metadata.links()`, in the same order.
    resolved: Vec<Option<FileId>>,
    /// Notes linking here, sorted and unique, excluding this file itself.
    backlinks: Vec<FileId>,
}

/// Index of every file in a vault.
#[derive(Debug, Default)]
pub struct VaultIndex {
    files: Vec<Option<FileRecord>>,
    free: Vec<FileId>,
    by_path: FxHashMap<VaultPath, FileId>,
    /// Last segment of `link_path` to files with that name.
    by_name: FxHashMap<String, Vec<FileId>>,
    /// Name of each link target to the notes containing such a link, so adding or
    /// removing a file re-resolves only the notes that could link to it.
    linkers_by_name: FxHashMap<String, Vec<FileId>>,
}

impl VaultIndex {
    /// Build an index from a full file list, resolving all links in parallel.
    ///
    /// # Arguments
    ///
    /// * `files` - Every file in the vault
    ///
    /// # Returns
    ///
    /// The populated index
    pub fn build(files: Vec<IndexedFile>) -> Self {
        let mut index = Self {
            files: Vec::with_capacity(files.len()),
            ..Self::default()
        };
        for file in files {
            index.insert_record(file);
        }
        let resolutions: Vec<_> = index
            .files
            .par_iter()
            .enumerate()
            .filter(|(_, record)| record.is_some())
            .map(|(slot, _)| {
                let id = FileId(u32::try_from(slot).expect("fewer than 2^32 files"));
                (id, index.resolve_links_of(id))
            })
            .collect();
        for (id, resolved) in resolutions {
            index.set_resolution(id, resolved);
        }
        index
    }

    /// Add a file, or replace the stamp and metadata of an indexed one, and update links.
    ///
    /// # Arguments
    ///
    /// * `file` - The file's path, stamp and metadata
    ///
    /// # Returns
    ///
    /// The file's handle
    pub fn upsert(&mut self, file: IndexedFile) -> FileId {
        if let Some(&id) = self.by_path.get(&file.path) {
            self.unregister_linker(id);
            let record = self.record_mut(id);
            record.stamp = file.stamp;
            record.metadata = file.metadata;
            self.register_linker(id);
            let resolved = self.resolve_links_of(id);
            self.set_resolution(id, resolved);
            return id;
        }
        let id = self.insert_record(file);
        let resolved = self.resolve_links_of(id);
        self.set_resolution(id, resolved);
        // Notes linking to this name may now resolve here instead of elsewhere or nowhere.
        let name = name_of(&self.record(id).link_path).to_owned();
        self.reresolve(self.linkers_by_name.get(&name).cloned().unwrap_or_default());
        id
    }

    /// Remove a file; notes linking to it are re-resolved.
    ///
    /// # Arguments
    ///
    /// * `path` - File to remove
    ///
    /// # Returns
    ///
    /// The removed file's stamp and metadata, or `None` if it was not indexed.
    pub fn remove(&mut self, path: &VaultPath) -> Option<IndexedFile> {
        let id = self.by_path.remove(path)?;
        self.set_resolution(id, Vec::new());
        self.unregister_linker(id);
        let name = name_of(&self.record(id).link_path).to_owned();
        if let Some(named) = self.by_name.get_mut(&name) {
            named.retain(|&other| other != id);
            if named.is_empty() {
                self.by_name.remove(&name);
            }
        }
        let record = self.files[id.index()]
            .take()
            .expect("indexed path has a record");
        self.free.push(id);
        self.reresolve(record.backlinks);
        Some(IndexedFile {
            path: record.path,
            stamp: record.stamp,
            metadata: record.metadata,
        })
    }

    /// Move a file to a new path, keeping its metadata; links are re-resolved.
    ///
    /// # Arguments
    ///
    /// * `from` - Current path
    /// * `to` - New path
    ///
    /// # Returns
    ///
    /// The file's new handle, or `None` if `from` was not indexed.
    pub fn rename(&mut self, from: &VaultPath, to: VaultPath) -> Option<FileId> {
        let file = self.remove(from)?;
        Some(self.upsert(IndexedFile { path: to, ..file }))
    }

    /// Number of indexed files.
    pub fn len(&self) -> usize {
        self.by_path.len()
    }

    /// True if no files are indexed.
    pub fn is_empty(&self) -> bool {
        self.by_path.is_empty()
    }

    /// Handle of the file at `path`.
    ///
    /// # Arguments
    ///
    /// * `path` - Exact vault path (case-sensitive)
    pub fn id(&self, path: &VaultPath) -> Option<FileId> {
        self.by_path.get(path).copied()
    }

    /// Path of a file.
    ///
    /// # Arguments
    ///
    /// * `id` - File handle
    pub fn path(&self, id: FileId) -> Option<&VaultPath> {
        self.get(id).map(|record| &record.path)
    }

    /// Stamp recorded when the file was last indexed.
    ///
    /// # Arguments
    ///
    /// * `id` - File handle
    pub fn stamp(&self, id: FileId) -> Option<FileStamp> {
        self.get(id).map(|record| record.stamp)
    }

    /// Metadata of a note; `None` for attachments and unknown handles.
    ///
    /// # Arguments
    ///
    /// * `id` - File handle
    pub fn metadata(&self, id: FileId) -> Option<&NoteMetadata> {
        self.get(id).and_then(|record| record.metadata.as_ref())
    }

    /// Every indexed file.
    pub fn files(&self) -> impl Iterator<Item = (FileId, &VaultPath)> {
        self.by_path.iter().map(|(path, &id)| (id, path))
    }

    /// Every note with its stamp and metadata (for the cache).
    pub(crate) fn notes(&self) -> impl Iterator<Item = (&VaultPath, FileStamp, &NoteMetadata)> {
        self.files.iter().flatten().filter_map(|record| {
            record
                .metadata
                .as_ref()
                .map(|metadata| (&record.path, record.stamp, metadata))
        })
    }

    /// Files at or below `folder`.
    ///
    /// # Arguments
    ///
    /// * `folder` - Folder (or file) path
    pub fn files_under(&self, folder: &VaultPath) -> Vec<(FileId, VaultPath)> {
        self.files()
            .filter(|(_, path)| path.starts_with(folder))
            .map(|(id, path)| (id, path.clone()))
            .collect()
    }

    /// A note's links, each with the file it resolves to.
    ///
    /// # Arguments
    ///
    /// * `id` - Note handle
    pub fn outgoing(&self, id: FileId) -> impl Iterator<Item = (&LinkRef, Option<FileId>)> {
        self.get(id)
            .and_then(|record| {
                record
                    .metadata
                    .as_ref()
                    .map(|metadata| metadata.links().iter().zip(record.resolved.iter().copied()))
            })
            .into_iter()
            .flatten()
    }

    /// Notes that link to a file, sorted by handle.
    ///
    /// # Arguments
    ///
    /// * `id` - File handle
    pub fn backlinks(&self, id: FileId) -> &[FileId] {
        self.get(id).map_or(&[], |record| &record.backlinks)
    }

    /// Every link in the vault that resolves to no file.
    pub fn unresolved_links(&self) -> impl Iterator<Item = (FileId, &LinkRef)> {
        self.by_path.values().flat_map(move |&id| {
            self.outgoing(id)
                .filter(|(_, target)| target.is_none())
                .map(move |(link, _)| (id, link))
        })
    }

    /// True if no other file shares this file's name (so the name alone links to it).
    ///
    /// # Arguments
    ///
    /// * `id` - File handle
    pub fn is_name_unique(&self, id: FileId) -> bool {
        self.get(id)
            .and_then(|record| self.by_name.get(name_of(&record.link_path)))
            .is_some_and(|named| named.len() == 1)
    }

    /// Resolve a link target as written in `source`.
    ///
    /// # Arguments
    ///
    /// * `target` - Link path without subpath, e.g. `Folder/Note` (see [`LinkRef::target`])
    /// * `source` - Path of the note containing the link
    ///
    /// # Returns
    ///
    /// The linked file, or `None` if no file matches.
    pub fn resolve(&self, target: &str, source: &VaultPath) -> Option<FileId> {
        let key = target_key(target);
        if key.is_empty() {
            return self.id(source);
        }
        if key.starts_with("./") || key.starts_with("../") {
            let wanted = join_relative(&source.parent().to_lowercase(), &key)?;
            return self
                .candidates(&wanted)
                .find(|&id| self.record(id).link_path == wanted);
        }
        let mut best: Option<FileId> = None;
        let mut source_folder: Option<String> = None;
        for id in self.candidates(&key) {
            let link_path = &self.record(id).link_path;
            let matches = *link_path == key
                || (link_path.ends_with(&key)
                    && link_path.as_bytes()[link_path.len() - key.len() - 1] == b'/');
            if !matches {
                continue;
            }
            best = Some(match best {
                None => id,
                Some(current) => {
                    // Lowercase the source folder only when there is a tie to break.
                    let folder =
                        source_folder.get_or_insert_with(|| source.parent().to_lowercase());
                    if self
                        .rank(id, &key, folder)
                        .cmp(&self.rank(current, &key, folder))
                        == Ordering::Less
                    {
                        id
                    } else {
                        current
                    }
                }
            });
        }
        best
    }

    /// Sort key for resolution candidates; smaller is better.
    fn rank<'s>(
        &'s self,
        id: FileId,
        key: &str,
        source_folder: &str,
    ) -> (bool, bool, usize, &'s str) {
        let link_path = &self.record(id).link_path;
        let folder = link_path.rsplit_once('/').map_or("", |(folder, _)| folder);
        (
            link_path != key,
            folder != source_folder,
            link_path.len(),
            link_path,
        )
    }

    /// Files whose name matches the last segment of a target key.
    fn candidates(&self, key: &str) -> impl Iterator<Item = FileId> + '_ {
        self.by_name
            .get(name_of(key))
            .into_iter()
            .flatten()
            .copied()
    }

    fn get(&self, id: FileId) -> Option<&FileRecord> {
        self.files.get(id.index()).and_then(Option::as_ref)
    }

    fn record(&self, id: FileId) -> &FileRecord {
        self.get(id).expect("FileId refers to a live record")
    }

    fn record_mut(&mut self, id: FileId) -> &mut FileRecord {
        self.files[id.index()]
            .as_mut()
            .expect("FileId refers to a live record")
    }

    /// Store a file without resolving links; returns its new handle.
    fn insert_record(&mut self, file: IndexedFile) -> FileId {
        let mut link_path = file.path.as_str().to_lowercase();
        if file.path.is_markdown() {
            link_path.truncate(link_path.len() - ".md".len());
        }
        let record = FileRecord {
            path: file.path.clone(),
            link_path,
            stamp: file.stamp,
            metadata: file.metadata,
            resolved: Vec::new(),
            backlinks: Vec::new(),
        };
        let id = match self.free.pop() {
            Some(id) => {
                self.files[id.index()] = Some(record);
                id
            }
            None => {
                self.files.push(Some(record));
                FileId(u32::try_from(self.files.len() - 1).expect("fewer than 2^32 files"))
            }
        };
        self.by_path.insert(file.path, id);
        let name = name_of(&self.record(id).link_path).to_owned();
        self.by_name.entry(name).or_default().push(id);
        self.register_linker(id);
        id
    }

    fn resolve_links_of(&self, id: FileId) -> Vec<Option<FileId>> {
        let record = self.record(id);
        record.metadata.as_ref().map_or_else(Vec::new, |metadata| {
            metadata
                .links()
                .iter()
                .map(|link| self.resolve(link.target(), &record.path))
                .collect()
        })
    }

    fn reresolve(&mut self, sources: Vec<FileId>) {
        for source in sources {
            if self.get(source).is_some() {
                let resolved = self.resolve_links_of(source);
                self.set_resolution(source, resolved);
            }
        }
    }

    /// Replace a note's link resolution and update the backlinks of old and new targets.
    fn set_resolution(&mut self, source: FileId, resolved: Vec<Option<FileId>>) {
        let old_targets = unique_targets(&self.record(source).resolved, source);
        let new_targets = unique_targets(&resolved, source);
        self.record_mut(source).resolved = resolved;
        for &target in old_targets
            .iter()
            .filter(|target| new_targets.binary_search(target).is_err())
        {
            if let Some(Some(record)) = self.files.get_mut(target.index())
                && let Ok(position) = record.backlinks.binary_search(&source)
            {
                record.backlinks.remove(position);
            }
        }
        for &target in new_targets
            .iter()
            .filter(|target| old_targets.binary_search(target).is_err())
        {
            let backlinks = &mut self.record_mut(target).backlinks;
            if let Err(position) = backlinks.binary_search(&source) {
                backlinks.insert(position, source);
            }
        }
    }

    fn register_linker(&mut self, id: FileId) {
        for name in self.link_names(id) {
            self.linkers_by_name.entry(name).or_default().push(id);
        }
    }

    fn unregister_linker(&mut self, id: FileId) {
        for name in self.link_names(id) {
            if let Some(sources) = self.linkers_by_name.get_mut(&name) {
                sources.retain(|&source| source != id);
                if sources.is_empty() {
                    self.linkers_by_name.remove(&name);
                }
            }
        }
    }

    /// Unique target names (last segment of each link's key) a note links to.
    fn link_names(&self, id: FileId) -> Vec<String> {
        let Some(metadata) = &self.record(id).metadata else {
            return Vec::new();
        };
        let mut names: Vec<String> = metadata
            .links()
            .iter()
            .map(|link| target_key(link.target()))
            .filter(|key| !key.is_empty())
            .map(|key| name_of(&key).to_owned())
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }
}

/// Sorted, unique resolved targets, excluding the source itself.
fn unique_targets(resolved: &[Option<FileId>], source: FileId) -> Vec<FileId> {
    let mut targets: Vec<FileId> = resolved
        .iter()
        .flatten()
        .copied()
        .filter(|&target| target != source)
        .collect();
    targets.sort_unstable();
    targets.dedup();
    targets
}

/// Normalize a link target for matching: `/` separators, no leading `/`, lowercase,
/// without a trailing `.md`.
fn target_key(target: &str) -> String {
    let mut key = target
        .trim()
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_lowercase();
    if key.ends_with(".md") {
        key.truncate(key.len() - ".md".len());
    }
    key
}

/// Last `/`-separated segment.
fn name_of(key: &str) -> &str {
    key.rsplit('/').next().unwrap_or(key)
}

/// Join a `./` or `../` key onto a folder; `None` if it climbs above the vault root.
fn join_relative(folder: &str, relative: &str) -> Option<String> {
    let mut segments: Vec<&str> = folder
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    for segment in relative.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            other => segments.push(other),
        }
    }
    Some(segments.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use brainforge_markdown::extract_metadata;

    fn note(path: &str, text: &str) -> IndexedFile {
        IndexedFile {
            path: VaultPath::new(path).unwrap(),
            stamp: FileStamp::new(1, text.len() as u64),
            metadata: Some(extract_metadata(text)),
        }
    }

    fn attachment(path: &str) -> IndexedFile {
        IndexedFile {
            path: VaultPath::new(path).unwrap(),
            stamp: FileStamp::new(1, 1),
            metadata: None,
        }
    }

    fn id(index: &VaultIndex, path: &str) -> FileId {
        index.id(&VaultPath::new(path).unwrap()).unwrap()
    }

    fn resolve(index: &VaultIndex, target: &str, source: &str) -> Option<String> {
        index
            .resolve(target, &VaultPath::new(source).unwrap())
            .map(|found| index.path(found).unwrap().to_string())
    }

    fn backlink_paths(index: &VaultIndex, path: &str) -> Vec<String> {
        let mut paths: Vec<_> = index
            .backlinks(id(index, path))
            .iter()
            .map(|&source| index.path(source).unwrap().to_string())
            .collect();
        paths.sort();
        paths
    }

    fn sample() -> VaultIndex {
        VaultIndex::build(vec![
            note(
                "Home.md",
                "[[Projects/Plan]] [[plan]] ![[diagram.png]] [[Missing]] [[#Top]]",
            ),
            note("Projects/Plan.md", "[[Home]] [[../Home]]"),
            note("Archive/Plan.md", "old"),
            note("Projects/Sub/Deep.md", "[[./Note]] [[Plan]]"),
            note("Projects/Sub/Note.md", ""),
            attachment("Assets/diagram.png"),
        ])
    }

    #[test]
    fn resolves_by_name_path_and_extension_case_insensitively() {
        let index = sample();

        assert_eq!(
            resolve(&index, "home", "Projects/Plan.md").as_deref(),
            Some("Home.md")
        );
        assert_eq!(
            resolve(&index, "HOME.md", "x.md").as_deref(),
            Some("Home.md")
        );
        assert_eq!(
            resolve(&index, "archive/plan", "Home.md").as_deref(),
            Some("Archive/Plan.md")
        );
        assert_eq!(
            resolve(&index, "Diagram.PNG", "Home.md").as_deref(),
            Some("Assets/diagram.png")
        );
        assert_eq!(resolve(&index, "diagram", "Home.md"), None);
        assert_eq!(resolve(&index, "rchive/plan", "Home.md"), None);
    }

    #[test]
    fn ambiguous_names_prefer_same_folder_then_shortest_then_alphabetical() {
        let index = sample();

        assert_eq!(
            resolve(&index, "Plan", "Projects/Other.md").as_deref(),
            Some("Projects/Plan.md")
        );
        assert_eq!(
            resolve(&index, "Plan", "Archive/x.md").as_deref(),
            Some("Archive/Plan.md")
        );
        assert_eq!(
            resolve(&index, "Plan", "Home.md").as_deref(),
            Some("Archive/Plan.md")
        );
    }

    #[test]
    fn relative_and_same_note_links() {
        let index = sample();

        assert_eq!(
            resolve(&index, "./Note", "Projects/Sub/Deep.md").as_deref(),
            Some("Projects/Sub/Note.md")
        );
        assert_eq!(
            resolve(&index, "../Home", "Projects/Plan.md").as_deref(),
            Some("Home.md")
        );
        assert_eq!(resolve(&index, "../../../x", "Projects/Plan.md"), None);
        assert_eq!(resolve(&index, "", "Home.md").as_deref(), Some("Home.md"));
    }

    #[test]
    fn backlinks_are_unique_and_exclude_self() {
        let index = sample();

        assert_eq!(backlink_paths(&index, "Home.md"), vec!["Projects/Plan.md"]);
        assert_eq!(backlink_paths(&index, "Projects/Plan.md"), vec!["Home.md"]);
        assert_eq!(
            backlink_paths(&index, "Assets/diagram.png"),
            vec!["Home.md"]
        );
    }

    #[test]
    fn unresolved_links_are_reported() {
        let index = sample();

        let unresolved: Vec<_> = index
            .unresolved_links()
            .map(|(_, link)| link.target().to_owned())
            .collect();

        assert_eq!(unresolved, vec!["Missing"]);
    }

    #[test]
    fn adding_a_file_resolves_waiting_links() {
        let mut index = sample();

        index.upsert(note("Missing.md", ""));

        assert_eq!(index.unresolved_links().count(), 0);
        assert_eq!(backlink_paths(&index, "Missing.md"), vec!["Home.md"]);
    }

    #[test]
    fn adding_a_closer_file_takes_over_resolution() {
        let mut index = sample();

        index.upsert(note("Plan.md", ""));

        assert_eq!(
            backlink_paths(&index, "Plan.md"),
            vec!["Home.md", "Projects/Sub/Deep.md"]
        );
        assert!(backlink_paths(&index, "Archive/Plan.md").is_empty());
    }

    #[test]
    fn removing_a_file_moves_links_to_the_next_candidate() {
        let mut index = sample();

        index.remove(&VaultPath::new("Projects/Plan.md").unwrap());

        assert_eq!(
            resolve(&index, "Plan", "Projects/Sub/Deep.md").as_deref(),
            Some("Archive/Plan.md")
        );
        assert_eq!(
            backlink_paths(&index, "Archive/Plan.md"),
            vec!["Home.md", "Projects/Sub/Deep.md"]
        );
        assert!(backlink_paths(&index, "Home.md").is_empty());
        assert_eq!(index.unresolved_links().count(), 2);
    }

    #[test]
    fn editing_a_note_updates_its_backlinks() {
        let mut index = sample();

        index.upsert(note("Projects/Plan.md", "no links now"));

        assert!(backlink_paths(&index, "Home.md").is_empty());
    }

    #[test]
    fn rename_keeps_metadata_and_reuses_slots() {
        let mut index = sample();
        let before = index.len();

        let renamed = index
            .rename(
                &VaultPath::new("Home.md").unwrap(),
                VaultPath::new("Start.md").unwrap(),
            )
            .unwrap();

        assert_eq!(index.len(), before);
        assert_eq!(index.outgoing(renamed).count(), 5);
        assert!(index.id(&VaultPath::new("Home.md").unwrap()).is_none());
        assert_eq!(
            backlink_paths(&index, "Assets/diagram.png"),
            vec!["Start.md"]
        );
    }

    #[test]
    fn name_uniqueness() {
        let index = sample();

        assert!(index.is_name_unique(id(&index, "Home.md")));
        assert!(!index.is_name_unique(id(&index, "Archive/Plan.md")));
    }

    #[test]
    fn files_under_folder() {
        let index = sample();

        let mut under: Vec<_> = index
            .files_under(&VaultPath::new("Projects").unwrap())
            .into_iter()
            .map(|(_, path)| path.to_string())
            .collect();
        under.sort();

        assert_eq!(
            under,
            vec![
                "Projects/Plan.md",
                "Projects/Sub/Deep.md",
                "Projects/Sub/Note.md"
            ]
        );
    }
}
