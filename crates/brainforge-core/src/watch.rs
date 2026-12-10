//! Watching a vault folder for changes made outside BrainForge (other editors, sync
//! tools, file managers).
//!
//! [`VaultWatcher`] collects debounced events on a background thread; the owner of the
//! [`Vault`] drains them with [`VaultWatcher::poll`] (e.g. once per UI frame) and applies
//! them with [`Vault::apply_changes`], so the index is only touched from one thread.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use notify_debouncer_full::notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{DebounceEventResult, Debouncer, RecommendedCache, new_debouncer};

use crate::error::{VaultError, VaultResult};
use crate::fs::VaultFs;
use crate::path::VaultPath;
use crate::vault::Vault;

/// Changes collected since the last [`VaultWatcher::poll`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VaultChanges {
    paths: BTreeSet<VaultPath>,
    rescan: bool,
}

impl VaultChanges {
    /// Changed files and folders (created, modified, moved from or to, deleted).
    pub fn paths(&self) -> &BTreeSet<VaultPath> {
        &self.paths
    }

    /// True if events were lost and the whole vault must be rescanned.
    pub fn needs_rescan(&self) -> bool {
        self.rescan
    }

    /// True if nothing changed.
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && !self.rescan
    }
}

/// Watches a vault folder recursively on a background thread.
pub struct VaultWatcher {
    /// Kept alive for as long as the watcher; dropping it stops watching.
    _debouncer: Debouncer<RecommendedWatcher, RecommendedCache>,
    root: PathBuf,
    receiver: Receiver<DebounceEventResult>,
}

impl std::fmt::Debug for VaultWatcher {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VaultWatcher")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl VaultWatcher {
    /// Start watching `root`; bursts of events on a path within `debounce` become one.
    ///
    /// # Arguments
    ///
    /// * `root` - Vault folder
    /// * `debounce` - Quiet time before events are delivered (e.g. 200 ms)
    ///
    /// # Errors
    ///
    /// Returns [`VaultError::Io`] if the OS watcher cannot be started.
    pub fn start(root: &Path, debounce: Duration) -> VaultResult<Self> {
        let watch_error = |error: notify_debouncer_full::notify::Error| {
            VaultError::io(root.display(), std::io::Error::other(error))
        };
        let (sender, receiver) = mpsc::channel();
        // `std::sync::mpsc::Sender` implements the debouncer's event handler trait.
        let mut debouncer = new_debouncer(debounce, None, sender).map_err(watch_error)?;
        debouncer
            .watch(root, RecursiveMode::Recursive)
            .map_err(watch_error)?;
        Ok(Self {
            _debouncer: debouncer,
            root: root.to_path_buf(),
            receiver,
        })
    }

    /// Take every change delivered since the last call, without blocking.
    ///
    /// Paths outside the vault or not valid vault paths are dropped; hidden and
    /// excluded paths are filtered later by [`Vault::refresh`].
    pub fn poll(&self) -> VaultChanges {
        let mut changes = VaultChanges::default();
        for result in self.receiver.try_iter() {
            match result {
                Ok(events) => {
                    let paths = events.iter().flat_map(|event| event.paths.iter());
                    changes
                        .paths
                        .extend(paths.filter_map(|path| self.vault_path(path)));
                }
                Err(_) => changes.rescan = true,
            }
        }
        changes
    }

    fn vault_path(&self, path: &Path) -> Option<VaultPath> {
        VaultPath::from_relative(path.strip_prefix(&self.root).ok()?).ok()
    }
}

impl<F: VaultFs> Vault<F> {
    /// Apply changes from [`VaultWatcher::poll`] to the index.
    ///
    /// # Arguments
    ///
    /// * `changes` - Changed paths, or a rescan request
    ///
    /// # Errors
    ///
    /// Returns the first error from [`Vault::refresh`] or [`Vault::rescan`].
    pub fn apply_changes(&mut self, changes: &VaultChanges) -> VaultResult<()> {
        if changes.needs_rescan() {
            return self.rescan();
        }
        changes
            .paths()
            .iter()
            .try_for_each(|path| self.refresh(path))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::fs::OsFs;

    /// Poll until `done` holds or five seconds pass; returns whether it held.
    fn wait_until(
        vault: &mut Vault<OsFs>,
        watcher: &VaultWatcher,
        done: impl Fn(&Vault<OsFs>) -> bool,
    ) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            vault.apply_changes(&watcher.poll()).unwrap();
            if done(vault) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        false
    }

    #[test]
    fn external_edits_reach_the_index() {
        let folder = tempfile::tempdir().unwrap();
        // Canonical path, so event paths (which notify reports canonicalized on some
        // platforms) share the watched prefix.
        let root = folder.path().canonicalize().unwrap();
        std::fs::write(root.join("a.md"), "").unwrap();
        let mut vault = Vault::open(&root, None).unwrap();
        let watcher = VaultWatcher::start(&root, Duration::from_millis(50)).unwrap();
        let b = VaultPath::new("b.md").unwrap();

        std::fs::write(root.join("b.md"), "[[a]]").unwrap();
        let created = wait_until(&mut vault, &watcher, |vault| vault.index().id(&b).is_some());
        std::fs::remove_file(root.join("b.md")).unwrap();
        let deleted = wait_until(&mut vault, &watcher, |vault| vault.index().id(&b).is_none());

        assert!(created, "created note was not indexed");
        assert!(deleted, "deleted note stayed in the index");
    }

    #[test]
    fn changes_outside_root_are_dropped() {
        let folder = tempfile::tempdir().unwrap();
        let watcher = VaultWatcher::start(folder.path(), Duration::from_millis(50)).unwrap();

        assert!(watcher.vault_path(Path::new("/elsewhere/x.md")).is_none());
        assert!(watcher.poll().is_empty());
    }
}
