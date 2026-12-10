//! An open vault: its file system, settings and index, kept in sync by every operation.

use std::io;
use std::path::Path;

use brainforge_markdown::{LinkKind, extract_metadata};
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::cache::MetadataCache;
use crate::error::{VaultError, VaultResult};
use crate::fs::{FileEntry, OsFs, PathKind, VaultFs};
use crate::index::{FileId, IndexedFile, VaultIndex};
use crate::links::{LinkStyle, apply_edits, link_path, retarget};
use crate::path::VaultPath;
use crate::settings::VaultSettings;

/// Totals from [`Vault::rename`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RenameReport {
    files_moved: usize,
    notes_updated: usize,
    links_updated: usize,
}

impl RenameReport {
    /// Files moved (more than one when a folder moves).
    pub fn files_moved(&self) -> usize {
        self.files_moved
    }

    /// Notes whose text was rewritten.
    pub fn notes_updated(&self) -> usize {
        self.notes_updated
    }

    /// Links rewritten across all notes.
    pub fn links_updated(&self) -> usize {
        self.links_updated
    }
}

/// A note whose links to moved files must be rewritten after a rename.
struct PendingRewrite {
    source: VaultPath,
    text: String,
    /// Span, syntax and moved target of each link to rewrite.
    links: Vec<(std::ops::Range<usize>, LinkKind, FileId)>,
}

/// An open vault.
///
/// `F` is the file system; it defaults to the real one ([`OsFs`]).
#[derive(Debug)]
pub struct Vault<F: VaultFs = OsFs> {
    fs: F,
    settings: VaultSettings,
    index: VaultIndex,
}

impl Vault<OsFs> {
    /// Open the vault in folder `root`.
    ///
    /// # Arguments
    ///
    /// * `root` - Vault folder
    /// * `cache` - Metadata from a previous session; unchanged notes are not re-parsed
    ///
    /// # Errors
    ///
    /// Returns [`VaultError::NotAFolder`] if `root` is not a folder, or any error from
    /// [`Vault::load`].
    pub fn open(root: &Path, cache: Option<MetadataCache>) -> VaultResult<Self> {
        if !root.is_dir() {
            return Err(VaultError::NotAFolder(root.to_path_buf()));
        }
        Self::load(OsFs::new(root), cache)
    }
}

impl<F: VaultFs> Vault<F> {
    /// Load settings, list every file and index the notes in parallel.
    ///
    /// # Arguments
    ///
    /// * `fs` - The vault's file system
    /// * `cache` - Metadata from a previous session; unchanged notes are not re-parsed
    ///
    /// # Errors
    ///
    /// Returns an error if the settings are invalid or the vault cannot be listed.
    /// Notes that vanish or cannot be read during loading are skipped.
    pub fn load(fs: F, cache: Option<MetadataCache>) -> VaultResult<Self> {
        let settings = VaultSettings::load(&fs)?;
        let entries = fs
            .list_files(None, settings.excluded_folders())
            .map_err(|error| VaultError::io("vault root", error))?;
        let mut cache = cache.unwrap_or_default();
        // Cache lookups need `&mut`, so they run first; parsing then runs in parallel.
        let with_cached: Vec<_> = entries
            .into_iter()
            .map(|entry| {
                let cached = if entry.path.is_markdown() {
                    cache.take(&entry.path, entry.stamp)
                } else {
                    None
                };
                (entry, cached)
            })
            .collect();
        let files: Vec<IndexedFile> = with_cached
            .into_par_iter()
            .filter_map(|(entry, cached)| match cached {
                Some(metadata) => Some(IndexedFile {
                    path: entry.path,
                    stamp: entry.stamp,
                    metadata: Some(metadata),
                }),
                None => index_entry(&fs, entry),
            })
            .collect();
        Ok(Self {
            fs,
            settings,
            index: VaultIndex::build(files),
        })
    }

    /// The vault's index of files, links and backlinks.
    pub fn index(&self) -> &VaultIndex {
        &self.index
    }

    /// The vault's settings.
    pub fn settings(&self) -> &VaultSettings {
        &self.settings
    }

    /// The vault's file system.
    pub fn fs(&self) -> &F {
        &self.fs
    }

    /// Replace the settings and save them to `.brainforge/settings.toml`; the vault is
    /// rescanned so a changed excluded-folder list takes effect.
    ///
    /// # Arguments
    ///
    /// * `settings` - New settings
    ///
    /// # Errors
    ///
    /// Returns an error if the settings cannot be saved or the rescan fails.
    pub fn set_settings(&mut self, settings: VaultSettings) -> VaultResult<()> {
        settings.save(&self.fs)?;
        self.settings = settings;
        self.rescan()
    }

    /// Save the index to a metadata cache file for the next [`Vault::load`].
    ///
    /// # Arguments
    ///
    /// * `path` - Cache file location (outside the vault)
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be written.
    pub fn save_cache(&self, path: &Path) -> VaultResult<()> {
        MetadataCache::save(&self.index, path)
    }

    /// Read a note as text.
    ///
    /// # Arguments
    ///
    /// * `path` - Note to read
    ///
    /// # Errors
    ///
    /// Returns [`VaultError::Io`] if it cannot be read or is not valid UTF-8.
    pub fn read_text(&self, path: &VaultPath) -> VaultResult<String> {
        let bytes = self.fs.read(path).map_err(|error| io_error(path, error))?;
        String::from_utf8(bytes).map_err(|error| {
            VaultError::io(path, io::Error::new(io::ErrorKind::InvalidData, error))
        })
    }

    /// Create a note (and missing folders) and index it.
    ///
    /// # Arguments
    ///
    /// * `path` - New note's path
    /// * `contents` - Initial text
    ///
    /// # Errors
    ///
    /// Returns [`VaultError::AlreadyExists`] if the path is taken, or [`VaultError::Io`].
    pub fn create_note(&mut self, path: &VaultPath, contents: &str) -> VaultResult<FileId> {
        self.create_file(path, contents.as_bytes())
    }

    /// Create any file, such as an attachment (and missing folders), and index it.
    ///
    /// # Arguments
    ///
    /// * `path` - New file's path, e.g. from [`Vault::attachment_path`]
    /// * `contents` - File bytes
    ///
    /// # Errors
    ///
    /// Returns [`VaultError::AlreadyExists`] if the path is taken, or [`VaultError::Io`].
    pub fn create_file(&mut self, path: &VaultPath, contents: &[u8]) -> VaultResult<FileId> {
        self.fs
            .create_new(path, contents)
            .map_err(|error| io_error(path, error))?;
        self.reindex_file(path)
    }

    /// Replace a note's text atomically and re-index it.
    ///
    /// # Arguments
    ///
    /// * `path` - Note to write
    /// * `contents` - New text
    ///
    /// # Errors
    ///
    /// Returns [`VaultError::Io`] if the file cannot be written.
    pub fn write_note(&mut self, path: &VaultPath, contents: &str) -> VaultResult<FileId> {
        self.fs
            .write_atomic(path, contents.as_bytes())
            .map_err(|error| io_error(path, error))?;
        self.reindex_file(path)
    }

    /// Create a folder and its parents.
    ///
    /// # Arguments
    ///
    /// * `path` - Folder to create
    ///
    /// # Errors
    ///
    /// Returns [`VaultError::Io`] if it cannot be created.
    pub fn create_folder(&self, path: &VaultPath) -> VaultResult<()> {
        self.fs
            .create_dir_all(path)
            .map_err(|error| io_error(path, error))
    }

    /// Every folder in the vault, including empty ones (hidden and excluded folders
    /// are skipped).
    ///
    /// # Errors
    ///
    /// Returns [`VaultError::Io`] if the vault cannot be listed.
    pub fn folders(&self) -> VaultResult<Vec<VaultPath>> {
        self.fs
            .list_folders(self.settings.excluded_folders())
            .map_err(|error| VaultError::io("vault root", error))
    }

    /// Move a file or folder to the system trash and drop it from the index.
    ///
    /// # Arguments
    ///
    /// * `path` - File or folder to delete
    ///
    /// # Errors
    ///
    /// Returns [`VaultError::NotFound`] if it does not exist, or [`VaultError::Io`].
    pub fn delete(&mut self, path: &VaultPath) -> VaultResult<()> {
        self.fs.trash(path).map_err(|error| io_error(path, error))?;
        for (_, removed) in self.index.files_under(path) {
            self.index.remove(&removed);
        }
        Ok(())
    }

    /// Move or rename a file or folder, and rewrite every link to the moved files in
    /// the vault's link format, keeping headings, block references, display text and
    /// embed markers.
    ///
    /// # Arguments
    ///
    /// * `from` - Current file or folder path
    /// * `to` - New path
    ///
    /// # Returns
    ///
    /// Counts of moved files and updated notes and links
    ///
    /// # Errors
    ///
    /// Returns [`VaultError::NotFound`], [`VaultError::AlreadyExists`] or
    /// [`VaultError::Io`]. If rewriting a linking note fails, the move has already
    /// happened and earlier notes are already updated.
    pub fn rename(&mut self, from: &VaultPath, to: &VaultPath) -> VaultResult<RenameReport> {
        let moved: Vec<(FileId, VaultPath)> = self.index.files_under(from);
        let moved_ids: FxHashSet<FileId> = moved.iter().map(|(id, _)| *id).collect();
        let rewrites = self.plan_rewrites(&moved_ids)?;

        self.fs
            .rename(from, to)
            .map_err(|error| io_error(from, error))?;
        let new_paths: FxHashMap<FileId, VaultPath> = moved
            .iter()
            .map(|(id, old)| {
                (
                    *id,
                    old.rebase(from, to).expect("moved files are under `from`"),
                )
            })
            .collect();
        for (id, old) in &moved {
            self.index.rename(old, new_paths[id].clone());
        }

        let mut report = RenameReport {
            files_moved: moved.len(),
            ..RenameReport::default()
        };
        for rewrite in rewrites {
            let source = rewrite.source.rebase(from, to).unwrap_or(rewrite.source);
            let mut edits = Vec::with_capacity(rewrite.links.len());
            for (span, kind, target) in rewrite.links {
                let raw = &rewrite.text[span.clone()];
                if let Some(updated) = self
                    .retargeted(raw, kind, &new_paths[&target], &source)
                    .filter(|updated| updated != raw)
                {
                    edits.push((span, updated));
                }
            }
            if !edits.is_empty() {
                report.links_updated += edits.len();
                report.notes_updated += 1;
                self.write_note(&source, &apply_edits(&rewrite.text, edits))?;
            }
        }
        Ok(report)
    }

    /// Re-read every note that links into `moved` and find those links with fresh
    /// byte spans, before anything moves.
    fn plan_rewrites(&self, moved: &FxHashSet<FileId>) -> VaultResult<Vec<PendingRewrite>> {
        let mut sources: Vec<FileId> = moved
            .iter()
            .flat_map(|&id| self.index.backlinks(id).iter().copied().chain([id]))
            .collect();
        sources.sort_unstable();
        sources.dedup();
        let mut rewrites = Vec::new();
        for source in sources {
            let Some(path) = self
                .index
                .path(source)
                .filter(|path| path.is_markdown())
                .cloned()
            else {
                continue;
            };
            let text = self.read_text(&path)?;
            let links: Vec<_> = extract_metadata(&text)
                .links()
                .iter()
                .filter(|link| !link.target().is_empty())
                .filter_map(|link| {
                    let target = self.index.resolve(link.target(), &path)?;
                    moved
                        .contains(&target)
                        .then(|| (link.span(), link.kind(), target))
                })
                .collect();
            if !links.is_empty() {
                rewrites.push(PendingRewrite {
                    source: path,
                    text,
                    links,
                });
            }
        }
        Ok(rewrites)
    }

    /// `raw` rewritten to point at `target` from `source`, in the vault's link format.
    fn retargeted(
        &self,
        raw: &str,
        kind: LinkKind,
        target: &VaultPath,
        source: &VaultPath,
    ) -> Option<String> {
        let name_is_unique = self
            .index
            .id(target)
            .is_some_and(|id| self.index.is_name_unique(id));
        let style = LinkStyle {
            format: self.settings.link_format(),
            name_is_unique,
        };
        retarget(raw, kind, &link_path(target, source, kind, style))
    }

    /// A free path for a new attachment of `note`, following the attachment-folder
    /// setting; `name 1.ext`, `name 2.ext`, … are tried when the name is taken.
    ///
    /// # Arguments
    ///
    /// * `note` - Note the attachment is added to
    /// * `file_name` - Desired file name, e.g. `Pasted image.png`
    ///
    /// # Errors
    ///
    /// Returns [`VaultError::InvalidPath`] if the name is not a valid file name, or
    /// [`VaultError::Io`] if existing files cannot be checked.
    pub fn attachment_path(&self, note: &VaultPath, file_name: &str) -> VaultResult<VaultPath> {
        let folder = self.settings.attachment_folder().folder_for(note);
        let wanted = VaultPath::in_folder(&folder, file_name)?;
        let (stem, extension) = (
            wanted.stem().to_owned(),
            wanted.extension().map(|extension| format!(".{extension}")),
        );
        let mut candidate = wanted;
        for counter in 1.. {
            if self
                .fs
                .stat(&candidate)
                .map_err(|error| io_error(&candidate, error))?
                .is_none()
            {
                break;
            }
            candidate = VaultPath::in_folder(
                &folder,
                &format!("{stem} {counter}{}", extension.as_deref().unwrap_or("")),
            )?;
        }
        Ok(candidate)
    }

    /// Bring the index in line with one changed path (a file or folder that was
    /// created, modified, moved or deleted outside BrainForge).
    ///
    /// # Arguments
    ///
    /// * `path` - Changed path
    ///
    /// # Errors
    ///
    /// Returns [`VaultError::Io`] if the path cannot be inspected.
    pub fn refresh(&mut self, path: &VaultPath) -> VaultResult<()> {
        if self.is_ignored(path) {
            return Ok(());
        }
        match self.fs.stat(path).map_err(|error| io_error(path, error))? {
            Some(PathKind::File(stamp)) => {
                if self.index.id(path).and_then(|id| self.index.stamp(id)) != Some(stamp) {
                    self.reindex_file(path)?;
                }
            }
            Some(PathKind::Folder) => {
                let listed = self
                    .fs
                    .list_files(Some(path), self.settings.excluded_folders())
                    .map_err(|error| io_error(path, error))?;
                self.sync_entries(listed, Some(path));
            }
            None => {
                for (_, removed) in self.index.files_under(path) {
                    self.index.remove(&removed);
                }
            }
        }
        Ok(())
    }

    /// Re-list the whole vault and re-index whatever changed since it was indexed.
    ///
    /// # Errors
    ///
    /// Returns [`VaultError::Io`] if the vault cannot be listed.
    pub fn rescan(&mut self) -> VaultResult<()> {
        let listed = self
            .fs
            .list_files(None, self.settings.excluded_folders())
            .map_err(|error| VaultError::io("vault root", error))?;
        self.sync_entries(listed, None);
        Ok(())
    }

    /// Make the index under `scope` (or everywhere) match `listed`: parse new and
    /// changed files in parallel, drop files that are gone.
    fn sync_entries(&mut self, listed: Vec<FileEntry>, scope: Option<&VaultPath>) {
        let listed_paths: FxHashSet<&VaultPath> = listed.iter().map(|entry| &entry.path).collect();
        let gone: Vec<VaultPath> = self
            .index
            .files()
            .filter(|(_, path)| {
                scope.is_none_or(|folder| path.starts_with(folder)) && !listed_paths.contains(path)
            })
            .map(|(_, path)| path.clone())
            .collect();
        let changed: Vec<FileEntry> = listed
            .into_iter()
            .filter(|entry| {
                self.index
                    .id(&entry.path)
                    .and_then(|id| self.index.stamp(id))
                    != Some(entry.stamp)
            })
            .collect();
        let fs = &self.fs;
        let parsed: Vec<IndexedFile> = changed
            .into_par_iter()
            .filter_map(|entry| index_entry(fs, entry))
            .collect();
        for path in gone {
            self.index.remove(&path);
        }
        for file in parsed {
            self.index.upsert(file);
        }
    }

    /// Read and index one file now on disk.
    fn reindex_file(&mut self, path: &VaultPath) -> VaultResult<FileId> {
        let Some(PathKind::File(stamp)) =
            self.fs.stat(path).map_err(|error| io_error(path, error))?
        else {
            return Err(VaultError::NotFound(path.clone()));
        };
        let file = index_entry(
            &self.fs,
            FileEntry {
                path: path.clone(),
                stamp,
            },
        )
        .ok_or_else(|| VaultError::NotFound(path.clone()))?;
        Ok(self.index.upsert(file))
    }

    /// True for hidden paths and paths in excluded folders, which are never indexed.
    fn is_ignored(&self, path: &VaultPath) -> bool {
        path.as_str()
            .split('/')
            .any(|segment| segment.starts_with('.'))
            || self
                .settings
                .excluded_folders()
                .iter()
                .any(|folder| path.starts_with(folder))
    }
}

/// Build an index entry; notes are read and parsed. `None` if a note cannot be read.
fn index_entry(fs: &impl VaultFs, entry: FileEntry) -> Option<IndexedFile> {
    let metadata = if entry.path.is_markdown() {
        let bytes = fs.read(&entry.path).ok()?;
        // Invalid UTF-8 is replaced rather than skipping the note, so its links still count.
        Some(extract_metadata(&String::from_utf8_lossy(&bytes)))
    } else {
        None
    };
    Some(IndexedFile {
        path: entry.path,
        stamp: entry.stamp,
        metadata,
    })
}

/// Map an I/O error, turning "exists" and "not found" into their own variants.
fn io_error(path: &VaultPath, error: io::Error) -> VaultError {
    match error.kind() {
        io::ErrorKind::AlreadyExists => VaultError::AlreadyExists(path.clone()),
        io::ErrorKind::NotFound => VaultError::NotFound(path.clone()),
        _ => VaultError::io(path, error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::memory::MemoryFs;
    use crate::settings::{AttachmentFolder, LinkFormat};

    fn path(text: &str) -> VaultPath {
        VaultPath::new(text).unwrap()
    }

    fn vault(files: &[(&str, &str)]) -> Vault<MemoryFs> {
        Vault::load(MemoryFs::with_files(files), None).unwrap()
    }

    fn backlinks(vault: &Vault<MemoryFs>, note: &str) -> Vec<String> {
        let index = vault.index();
        let mut paths: Vec<_> = index
            .backlinks(index.id(&path(note)).unwrap())
            .iter()
            .map(|&id| index.path(id).unwrap().to_string())
            .collect();
        paths.sort();
        paths
    }

    #[test]
    fn load_indexes_notes_and_attachments_but_not_hidden_files() {
        let vault = vault(&[
            ("a.md", "[[b]] ![[c.png]]"),
            ("b.md", ""),
            ("c.png", "png"),
            (".obsidian/x.md", "[[a]]"),
        ]);

        assert_eq!(vault.index().len(), 3);
        assert_eq!(backlinks(&vault, "b.md"), vec!["a.md"]);
        assert_eq!(backlinks(&vault, "c.png"), vec!["a.md"]);
        assert!(backlinks(&vault, "a.md").is_empty());
    }

    #[test]
    fn folders_lists_empty_and_nested_folders_but_not_hidden_or_excluded() {
        let vault = vault(&[
            (".brainforge/settings.toml", "excluded_folders = [\"Old\"]"),
            ("A/B/x.md", ""),
            ("Old/y.md", ""),
        ]);
        vault.create_folder(&path("Empty")).unwrap();

        let mut folders: Vec<String> = vault
            .folders()
            .unwrap()
            .iter()
            .map(ToString::to_string)
            .collect();
        folders.sort();

        assert_eq!(folders, ["A", "A/B", "Empty"]);
    }

    #[test]
    fn load_skips_excluded_folders() {
        let vault = vault(&[
            (".brainforge/settings.toml", "excluded_folders = [\"Old\"]"),
            ("Old/x.md", ""),
            ("y.md", ""),
        ]);

        assert_eq!(vault.index().len(), 1);
    }

    #[test]
    fn load_reuses_cached_metadata_when_stamp_matches() {
        let folder = tempfile::tempdir().unwrap();
        let cache_file = folder.path().join("cache.bin");
        let memory = MemoryFs::with_files(&[("a.md", "[[b]]"), ("b.md", "")]);
        let first = Vault::load(memory, None).unwrap();
        first.save_cache(&cache_file).unwrap();
        let memory = first.fs;
        // Replace the text without going through the vault; the stamp changes, so the
        // cache entry must be ignored for this note.
        memory.write_atomic(&path("a.md"), b"no links").unwrap();

        let second = Vault::load(memory, Some(MetadataCache::load(&cache_file).unwrap())).unwrap();

        assert!(backlinks(&second, "b.md").is_empty());
    }

    #[test]
    fn create_write_and_read_notes() {
        let mut vault = vault(&[("b.md", "")]);

        vault.create_note(&path("New/a.md"), "[[b]]").unwrap();
        let duplicate = vault.create_note(&path("New/a.md"), "x");
        vault.write_note(&path("b.md"), "[[a]]").unwrap();

        assert!(matches!(duplicate, Err(VaultError::AlreadyExists(_))));
        assert_eq!(vault.read_text(&path("New/a.md")).unwrap(), "[[b]]");
        assert_eq!(backlinks(&vault, "b.md"), vec!["New/a.md"]);
        assert_eq!(backlinks(&vault, "New/a.md"), vec!["b.md"]);
    }

    #[test]
    fn delete_moves_to_trash_and_unresolves_links() {
        let mut vault = vault(&[("a.md", "[[b]]"), ("b.md", "")]);

        vault.delete(&path("b.md")).unwrap();

        assert_eq!(vault.fs().trashed(), vec![path("b.md")]);
        assert_eq!(vault.index().unresolved_links().count(), 1);
        assert!(matches!(
            vault.delete(&path("b.md")),
            Err(VaultError::NotFound(_))
        ));
    }

    #[test]
    fn rename_rewrites_links_keeping_subpath_alias_and_embed() {
        let mut vault = vault(&[
            (
                "Home.md",
                "[[Plan]] and [[Plan#Goals|goals]] and ![[Plan#^b1]] and [x](Plan.md) and [[Other]]",
            ),
            ("Plan.md", "Self [[#Goals]] ^b1"),
            ("Other.md", ""),
        ]);

        let report = vault
            .rename(&path("Plan.md"), &path("Projects/Road Map.md"))
            .unwrap();

        assert_eq!(
            vault.fs().text("Home.md"),
            "[[Road Map]] and [[Road Map#Goals|goals]] and ![[Road Map#^b1]] and [x](Road%20Map.md) and [[Other]]"
        );
        assert_eq!(
            vault.fs().text("Projects/Road Map.md"),
            "Self [[#Goals]] ^b1"
        );
        assert_eq!(
            (
                report.files_moved(),
                report.notes_updated(),
                report.links_updated()
            ),
            (1, 1, 4)
        );
        assert_eq!(backlinks(&vault, "Projects/Road Map.md"), vec!["Home.md"]);
        assert_eq!(vault.index().unresolved_links().count(), 0);
    }

    #[test]
    fn rename_uses_full_path_when_name_is_ambiguous() {
        let mut vault = vault(&[("a.md", "[[x]]"), ("x.md", ""), ("Other/y.md", "")]);

        vault.rename(&path("x.md"), &path("Notes/y.md")).unwrap();

        assert_eq!(vault.fs().text("a.md"), "[[Notes/y]]");
        assert_eq!(backlinks(&vault, "Notes/y.md"), vec!["a.md"]);
    }

    #[test]
    fn rename_folder_moves_all_files_and_updates_links() {
        let mut vault = vault(&[
            ("Home.md", "[[Old/A]] ![[Old/img.png]]"),
            ("Old/A.md", "[[Home]]"),
            ("Old/img.png", "png"),
        ]);
        let mut settings = vault.settings().clone();
        settings.set_link_format(LinkFormat::Absolute);
        vault.set_settings(settings).unwrap();

        let report = vault.rename(&path("Old"), &path("New")).unwrap();

        assert_eq!(report.files_moved(), 2);
        assert_eq!(vault.fs().text("Home.md"), "[[New/A]] ![[New/img.png]]");
        assert_eq!(backlinks(&vault, "Home.md"), vec!["New/A.md"]);
    }

    #[test]
    fn rename_onto_existing_path_fails_without_changes() {
        let mut vault = vault(&[("a.md", "[[b]]"), ("b.md", ""), ("c.md", "")]);

        let error = vault.rename(&path("b.md"), &path("c.md")).unwrap_err();

        assert!(matches!(error, VaultError::AlreadyExists(_)));
        assert_eq!(vault.fs().text("a.md"), "[[b]]");
    }

    #[test]
    fn attachment_path_follows_setting_and_avoids_collisions() {
        let mut vault = vault(&[
            ("Notes/n.md", ""),
            ("Notes/assets/img.png", "x"),
            ("Notes/assets/img 1.png", "x"),
        ]);
        let mut settings = vault.settings().clone();
        settings.set_attachment_folder(AttachmentFolder::SubfolderOfNote("assets".into()));
        vault.set_settings(settings).unwrap();

        let free = vault
            .attachment_path(&path("Notes/n.md"), "img.png")
            .unwrap();

        assert_eq!(free, path("Notes/assets/img 2.png"));
    }

    #[test]
    fn create_file_writes_bytes_and_indexes_them() {
        let mut vault = vault(&[("n.md", "![[pic.png]]")]);

        let id = vault
            .create_file(&path("pic.png"), &[0x89, b'P', b'N', b'G'])
            .unwrap();

        assert_eq!(vault.index().path(id), Some(&path("pic.png")));
        let note = vault.index().id(&path("n.md")).unwrap();
        assert_eq!(vault.index().outgoing(note).next().unwrap().1, Some(id));
    }

    #[test]
    fn refresh_handles_external_create_change_and_delete() {
        let mut vault = vault(&[("a.md", "[[b]]")]);
        vault.fs().create_new(&path("Sub/b.md"), b"[[a]]").unwrap();

        vault.refresh(&path("Sub")).unwrap();
        assert_eq!(backlinks(&vault, "Sub/b.md"), vec!["a.md"]);

        vault.fs().write_atomic(&path("a.md"), b"").unwrap();
        vault.refresh(&path("a.md")).unwrap();
        assert!(backlinks(&vault, "Sub/b.md").is_empty());

        vault.fs().trash(&path("Sub")).unwrap();
        vault.refresh(&path("Sub")).unwrap();
        assert_eq!(vault.index().len(), 1);
    }

    #[test]
    fn rescan_picks_up_all_external_changes() {
        let mut vault = vault(&[("a.md", ""), ("gone.md", "")]);
        vault.fs().create_new(&path("b.md"), b"[[a]]").unwrap();
        vault.fs().trash(&path("gone.md")).unwrap();

        vault.rescan().unwrap();

        assert_eq!(vault.index().len(), 2);
        assert_eq!(backlinks(&vault, "a.md"), vec!["b.md"]);
    }
}
