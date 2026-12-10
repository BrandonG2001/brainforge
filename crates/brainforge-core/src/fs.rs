//! File-system access for a vault, behind the [`VaultFs`] trait so the index can be
//! tested against an in-memory file system.

use std::fs::{self, Metadata, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::UNIX_EPOCH;

use ignore::{WalkBuilder, WalkState};
use serde::{Deserialize, Serialize};

use crate::path::VaultPath;

/// Modification time and size of a file, used to tell whether it changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FileStamp {
    modified_nanos: u64,
    size: u64,
}

impl FileStamp {
    /// Create a stamp from a modification time (nanoseconds since the Unix epoch) and size.
    ///
    /// # Arguments
    ///
    /// * `modified_nanos` - Modification time in nanoseconds since 1970-01-01 UTC
    /// * `size` - File size in bytes
    pub fn new(modified_nanos: u64, size: u64) -> Self {
        Self {
            modified_nanos,
            size,
        }
    }

    /// Stamp from OS metadata; an unavailable modification time counts as 0.
    fn from_metadata(metadata: &Metadata) -> Self {
        let modified_nanos = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            // Nanoseconds since 1970 fit in a u64 until the year 2554.
            .map_or(0, |since| {
                u64::try_from(since.as_nanos()).unwrap_or(u64::MAX)
            });
        Self::new(modified_nanos, metadata.len())
    }

    /// Modification time in nanoseconds since 1970-01-01 UTC (0 if unknown).
    pub fn modified_nanos(&self) -> u64 {
        self.modified_nanos
    }

    /// File size in bytes.
    pub fn size(&self) -> u64 {
        self.size
    }
}

/// A file found while listing a vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    /// Vault-relative path.
    pub path: VaultPath,
    /// Modification time and size.
    pub stamp: FileStamp,
}

/// What a path currently is on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathKind {
    /// A regular file.
    File(FileStamp),
    /// A folder.
    Folder,
}

/// File-system operations a vault needs. Paths are vault-relative.
///
/// `Send + Sync` because files are read from several threads while indexing.
pub trait VaultFs: Send + Sync {
    /// List every file under `under` (or the whole vault), skipping hidden files and
    /// folders (names starting with `.`) and the `excluded` folders. Unreadable entries
    /// are skipped.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the listing cannot start.
    fn list_files(
        &self,
        under: Option<&VaultPath>,
        excluded: &[VaultPath],
    ) -> io::Result<Vec<FileEntry>>;

    /// List every folder in the vault, skipping hidden folders and the `excluded`
    /// ones (and everything inside them).
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the listing cannot start.
    fn list_folders(&self, excluded: &[VaultPath]) -> io::Result<Vec<VaultPath>>;

    /// What `path` is, or `None` if it does not exist.
    ///
    /// # Errors
    ///
    /// Returns an I/O error other than "not found".
    fn stat(&self, path: &VaultPath) -> io::Result<Option<PathKind>>;

    /// Read a whole file.
    ///
    /// # Errors
    ///
    /// Returns the underlying I/O error.
    fn read(&self, path: &VaultPath) -> io::Result<Vec<u8>>;

    /// Replace a file's contents atomically: readers see the old or the new contents,
    /// never a partial write.
    ///
    /// # Errors
    ///
    /// Returns the underlying I/O error.
    fn write_atomic(&self, path: &VaultPath, contents: &[u8]) -> io::Result<()>;

    /// Create a new file (and missing parent folders).
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::AlreadyExists`] if the file exists.
    fn create_new(&self, path: &VaultPath, contents: &[u8]) -> io::Result<()>;

    /// Move a file or folder (creating missing parent folders of `to`).
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::AlreadyExists`] if `to` exists, unless the move only
    /// changes letter case.
    fn rename(&self, from: &VaultPath, to: &VaultPath) -> io::Result<()>;

    /// Create a folder and its parents.
    ///
    /// # Errors
    ///
    /// Returns the underlying I/O error.
    fn create_dir_all(&self, path: &VaultPath) -> io::Result<()>;

    /// Move a file or folder to the system trash.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the trash is unavailable or the move fails.
    fn trash(&self, path: &VaultPath) -> io::Result<()>;
}

/// [`VaultFs`] on the real file system, rooted at a vault folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsFs {
    root: PathBuf,
}

impl OsFs {
    /// Create a file system rooted at `root`.
    ///
    /// # Arguments
    ///
    /// * `root` - Vault root folder
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The vault root folder.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn full(&self, path: &VaultPath) -> PathBuf {
        path.to_fs_path(&self.root)
    }
}

/// Create the parent folder of `path` if it is missing.
fn create_parent(path: &Path) -> io::Result<()> {
    path.parent().map_or(Ok(()), fs::create_dir_all)
}

impl VaultFs for OsFs {
    fn list_files(
        &self,
        under: Option<&VaultPath>,
        excluded: &[VaultPath],
    ) -> io::Result<Vec<FileEntry>> {
        let start = under.map_or_else(|| self.root.clone(), |folder| self.full(folder));
        if !start.is_dir() {
            return Ok(Vec::new());
        }
        let (sender, receiver) = mpsc::channel();
        let root = self.root.as_path();
        // `ignore` walks folders on several threads; each thread gets its own visitor
        // closure and its own clone of the channel sender.
        WalkBuilder::new(&start)
            .standard_filters(false)
            .hidden(true)
            .build_parallel()
            .run(|| {
                let sender = sender.clone();
                Box::new(move |entry| {
                    let Some(entry) = entry.ok() else {
                        return WalkState::Continue;
                    };
                    let path = entry
                        .path()
                        .strip_prefix(root)
                        .ok()
                        .and_then(|relative| VaultPath::from_relative(relative).ok());
                    let (Some(path), Some(file_type)) = (path, entry.file_type()) else {
                        return WalkState::Continue;
                    };
                    if file_type.is_dir() && excluded.iter().any(|folder| path.starts_with(folder))
                    {
                        return WalkState::Skip;
                    }
                    if file_type.is_file()
                        && let Ok(metadata) = entry.metadata()
                    {
                        // The receiver outlives the walk, so a send cannot fail.
                        let _ = sender.send(FileEntry {
                            path,
                            stamp: FileStamp::from_metadata(&metadata),
                        });
                    }
                    WalkState::Continue
                })
            });
        // Drop the original sender so the receiver iterator ends after the walk.
        drop(sender);
        Ok(receiver.into_iter().collect())
    }

    fn list_folders(&self, excluded: &[VaultPath]) -> io::Result<Vec<VaultPath>> {
        let (sender, receiver) = mpsc::channel();
        let root = self.root.as_path();
        WalkBuilder::new(root)
            .standard_filters(false)
            .hidden(true)
            .build_parallel()
            .run(|| {
                let sender = sender.clone();
                Box::new(move |entry| {
                    let Some(entry) = entry.ok() else {
                        return WalkState::Continue;
                    };
                    if !entry.file_type().is_some_and(|kind| kind.is_dir()) {
                        return WalkState::Continue;
                    }
                    let path = entry
                        .path()
                        .strip_prefix(root)
                        .ok()
                        .and_then(|relative| VaultPath::from_relative(relative).ok());
                    match path {
                        Some(path) if excluded.iter().any(|folder| path.starts_with(folder)) => {
                            WalkState::Skip
                        }
                        Some(path) => {
                            // The receiver outlives the walk, so a send cannot fail.
                            let _ = sender.send(path);
                            WalkState::Continue
                        }
                        // The root itself has no vault path.
                        None => WalkState::Continue,
                    }
                })
            });
        drop(sender);
        Ok(receiver.into_iter().collect())
    }

    fn stat(&self, path: &VaultPath) -> io::Result<Option<PathKind>> {
        match fs::metadata(self.full(path)) {
            Ok(metadata) if metadata.is_dir() => Ok(Some(PathKind::Folder)),
            Ok(metadata) => Ok(Some(PathKind::File(FileStamp::from_metadata(&metadata)))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn read(&self, path: &VaultPath) -> io::Result<Vec<u8>> {
        fs::read(self.full(path))
    }

    fn write_atomic(&self, path: &VaultPath, contents: &[u8]) -> io::Result<()> {
        let target = self.full(path);
        // A hidden temporary file in the same folder, so the final rename stays on one
        // volume and the vault scan never picks it up.
        let temporary = target.with_file_name(format!(".{}.brainforge-tmp", path.file_name()));
        let mut file = fs::File::create(&temporary)?;
        file.write_all(contents)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, &target).inspect_err(|_| {
            let _ = fs::remove_file(&temporary);
        })
    }

    fn create_new(&self, path: &VaultPath, contents: &[u8]) -> io::Result<()> {
        let target = self.full(path);
        create_parent(&target)?;
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)?
            .write_all(contents)
    }

    fn rename(&self, from: &VaultPath, to: &VaultPath) -> io::Result<()> {
        let (source, target) = (self.full(from), self.full(to));
        let case_only = from.as_str().eq_ignore_ascii_case(to.as_str());
        if !case_only && target.try_exists()? {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{to} already exists"),
            ));
        }
        create_parent(&target)?;
        fs::rename(source, target)
    }

    fn create_dir_all(&self, path: &VaultPath) -> io::Result<()> {
        fs::create_dir_all(self.full(path))
    }

    fn trash(&self, path: &VaultPath) -> io::Result<()> {
        trash::delete(self.full(path)).map_err(io::Error::other)
    }
}

/// In-memory [`VaultFs`] for unit tests.
#[cfg(test)]
pub(crate) mod memory {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::RwLock;

    use super::*;

    #[derive(Debug, Default)]
    struct State {
        files: BTreeMap<VaultPath, (Vec<u8>, FileStamp)>,
        folders: BTreeSet<VaultPath>,
        clock: u64,
        trashed: Vec<VaultPath>,
    }

    /// Thread-safe in-memory vault. Every write advances a fake clock, so stamps change.
    #[derive(Debug, Default)]
    pub(crate) struct MemoryFs {
        state: RwLock<State>,
    }

    fn not_found(path: &VaultPath) -> io::Error {
        io::Error::new(io::ErrorKind::NotFound, path.to_string())
    }

    fn is_hidden(path: &VaultPath) -> bool {
        path.as_str()
            .split('/')
            .any(|segment| segment.starts_with('.'))
    }

    impl MemoryFs {
        /// Build a file system holding `files`.
        pub(crate) fn with_files(files: &[(&str, &str)]) -> Self {
            let memory = Self::default();
            for (path, contents) in files {
                memory
                    .create_new(&VaultPath::new(path).unwrap(), contents.as_bytes())
                    .unwrap();
            }
            memory
        }

        /// File contents as text.
        pub(crate) fn text(&self, path: &str) -> String {
            let state = self.state.read().unwrap();
            String::from_utf8(state.files[&VaultPath::new(path).unwrap()].0.clone()).unwrap()
        }

        /// Paths moved to the trash, in order.
        pub(crate) fn trashed(&self) -> Vec<VaultPath> {
            self.state.read().unwrap().trashed.clone()
        }

        fn put(state: &mut State, path: &VaultPath, contents: &[u8]) {
            state.clock += 1;
            let stamp = FileStamp::new(state.clock, contents.len() as u64);
            state.files.insert(path.clone(), (contents.to_vec(), stamp));
            let mut parent = path.parent();
            while !parent.is_empty() {
                state.folders.insert(VaultPath::new(parent).unwrap());
                parent = parent.rsplit_once('/').map_or("", |(above, _)| above);
            }
        }
    }

    impl VaultFs for MemoryFs {
        fn list_files(
            &self,
            under: Option<&VaultPath>,
            excluded: &[VaultPath],
        ) -> io::Result<Vec<FileEntry>> {
            let state = self.state.read().unwrap();
            Ok(state
                .files
                .iter()
                .filter(|(path, _)| under.is_none_or(|folder| path.starts_with(folder)))
                .filter(|(path, _)| {
                    !is_hidden(path) && !excluded.iter().any(|folder| path.starts_with(folder))
                })
                .map(|(path, (_, stamp))| FileEntry {
                    path: path.clone(),
                    stamp: *stamp,
                })
                .collect())
        }

        fn list_folders(&self, excluded: &[VaultPath]) -> io::Result<Vec<VaultPath>> {
            let state = self.state.read().unwrap();
            Ok(state
                .folders
                .iter()
                .filter(|path| {
                    !is_hidden(path) && !excluded.iter().any(|folder| path.starts_with(folder))
                })
                .cloned()
                .collect())
        }

        fn stat(&self, path: &VaultPath) -> io::Result<Option<PathKind>> {
            let state = self.state.read().unwrap();
            if let Some((_, stamp)) = state.files.get(path) {
                return Ok(Some(PathKind::File(*stamp)));
            }
            Ok(state.folders.contains(path).then_some(PathKind::Folder))
        }

        fn read(&self, path: &VaultPath) -> io::Result<Vec<u8>> {
            let state = self.state.read().unwrap();
            state
                .files
                .get(path)
                .map(|(contents, _)| contents.clone())
                .ok_or_else(|| not_found(path))
        }

        fn write_atomic(&self, path: &VaultPath, contents: &[u8]) -> io::Result<()> {
            Self::put(&mut self.state.write().unwrap(), path, contents);
            Ok(())
        }

        fn create_new(&self, path: &VaultPath, contents: &[u8]) -> io::Result<()> {
            let mut state = self.state.write().unwrap();
            if state.files.contains_key(path) {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    path.to_string(),
                ));
            }
            Self::put(&mut state, path, contents);
            Ok(())
        }

        fn rename(&self, from: &VaultPath, to: &VaultPath) -> io::Result<()> {
            let mut state = self.state.write().unwrap();
            if state.files.contains_key(to) || state.folders.contains(to) {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, to.to_string()));
            }
            let moved: Vec<_> = state
                .files
                .keys()
                .filter(|path| path.starts_with(from))
                .cloned()
                .collect();
            if moved.is_empty() && !state.folders.contains(from) {
                return Err(not_found(from));
            }
            for old in moved {
                let (contents, _) = state.files.remove(&old).unwrap();
                Self::put(&mut state, &old.rebase(from, to).unwrap(), &contents);
            }
            let folders: Vec<_> = state
                .folders
                .iter()
                .filter(|path| path.starts_with(from))
                .cloned()
                .collect();
            for old in folders {
                state.folders.remove(&old);
                state.folders.insert(old.rebase(from, to).unwrap());
            }
            Ok(())
        }

        fn create_dir_all(&self, path: &VaultPath) -> io::Result<()> {
            let mut state = self.state.write().unwrap();
            let mut current = Some(path.clone());
            while let Some(folder) = current {
                current = VaultPath::new(folder.parent()).ok();
                state.folders.insert(folder);
            }
            Ok(())
        }

        fn trash(&self, path: &VaultPath) -> io::Result<()> {
            let mut state = self.state.write().unwrap();
            let before = state.files.len() + state.folders.len();
            state.files.retain(|file, _| !file.starts_with(path));
            state.folders.retain(|folder| !folder.starts_with(path));
            if before == state.files.len() + state.folders.len() {
                return Err(not_found(path));
            }
            state.trashed.push(path.clone());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(text: &str) -> VaultPath {
        VaultPath::new(text).unwrap()
    }

    #[test]
    fn os_fs_lists_folders_skipping_hidden_and_excluded() {
        let root = tempfile::tempdir().unwrap();
        for folder in ["A/B", "Empty", ".obsidian/plugins", "Old/Inner"] {
            fs::create_dir_all(root.path().join(folder)).unwrap();
        }
        let vault = OsFs::new(root.path());

        let mut folders: Vec<String> = vault
            .list_folders(&[VaultPath::new("Old").unwrap()])
            .unwrap()
            .iter()
            .map(ToString::to_string)
            .collect();
        folders.sort();

        assert_eq!(folders, ["A", "A/B", "Empty"]);
    }

    #[test]
    fn os_list_files_skips_hidden_and_excluded() {
        let root = tempfile::tempdir().unwrap();
        let vault = OsFs::new(root.path());
        for file in [
            "a.md",
            "Sub/b.md",
            "Skip/c.md",
            ".obsidian/app.json",
            "Sub/.hidden.md",
        ] {
            vault.create_new(&path(file), b"x").unwrap();
        }

        let mut listed: Vec<_> = vault
            .list_files(None, &[path("Skip")])
            .unwrap()
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        listed.sort();

        assert_eq!(listed, vec![path("Sub/b.md"), path("a.md")]);
    }

    #[test]
    fn os_list_files_under_folder() {
        let root = tempfile::tempdir().unwrap();
        let vault = OsFs::new(root.path());
        vault.create_new(&path("a.md"), b"x").unwrap();
        vault.create_new(&path("Sub/b.md"), b"x").unwrap();

        let listed = vault.list_files(Some(&path("Sub")), &[]).unwrap();

        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, path("Sub/b.md"));
        assert!(
            vault
                .list_files(Some(&path("Missing")), &[])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn os_write_atomic_replaces_contents_and_changes_stamp() {
        let root = tempfile::tempdir().unwrap();
        let vault = OsFs::new(root.path());
        let note = path("n.md");
        vault.create_new(&note, b"old").unwrap();
        let Some(PathKind::File(before)) = vault.stat(&note).unwrap() else {
            panic!("not a file")
        };

        vault.write_atomic(&note, b"newer").unwrap();

        let Some(PathKind::File(after)) = vault.stat(&note).unwrap() else {
            panic!("not a file")
        };
        assert_eq!(vault.read(&note).unwrap(), b"newer");
        assert_ne!(before, after);
        assert_eq!(
            fs::read_dir(root.path()).unwrap().count(),
            1,
            "temporary file left behind"
        );
    }

    #[test]
    fn os_create_new_refuses_existing_file() {
        let root = tempfile::tempdir().unwrap();
        let vault = OsFs::new(root.path());
        vault.create_new(&path("n.md"), b"x").unwrap();

        let error = vault.create_new(&path("n.md"), b"y").unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn os_rename_refuses_existing_target_but_allows_case_change() {
        let root = tempfile::tempdir().unwrap();
        let vault = OsFs::new(root.path());
        vault.create_new(&path("a.md"), b"a").unwrap();
        vault.create_new(&path("b.md"), b"b").unwrap();

        let error = vault.rename(&path("a.md"), &path("b.md")).unwrap_err();
        vault.rename(&path("a.md"), &path("A.md")).unwrap();
        vault.rename(&path("A.md"), &path("New/A.md")).unwrap();

        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(vault.read(&path("New/A.md")).unwrap(), b"a");
    }

    #[test]
    fn os_stat_reports_kind() {
        let root = tempfile::tempdir().unwrap();
        let vault = OsFs::new(root.path());
        vault.create_new(&path("Sub/n.md"), b"abc").unwrap();

        assert!(matches!(
            vault.stat(&path("Sub")).unwrap(),
            Some(PathKind::Folder)
        ));
        assert!(
            matches!(vault.stat(&path("Sub/n.md")).unwrap(), Some(PathKind::File(stamp)) if stamp.size() == 3)
        );
        assert!(vault.stat(&path("missing.md")).unwrap().is_none());
    }
}
