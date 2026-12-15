//! Vault-wide search for the app: a background indexer that keeps the search index in
//! step with the vault, background query runs, result rendering, and the cache behind
//! embedded `query` code blocks.
//!
//! The index lives next to the metadata cache (outside the vault) and survives
//! restarts; on open, only files whose modification time or size changed are re-read.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::thread::JoinHandle;

use anyhow::{Context as _, Result};
use brainforge_core::{FileStamp, Vault, VaultPath};
use brainforge_search::{
    Indexer, LineMatch, NoteInput, Query, SearchError, SearchIndex, line_matches,
};
use egui::text::LayoutJob;
use egui::{Button, Context, FontId, RichText, TextFormat, Ui};
// `prelude::*` brings rayon's parallel-iterator traits (`par_iter`) into scope.
use rayon::prelude::*;

/// Files shown (and given snippets) per search; the rest are only counted.
pub const SHOWN_FILES: usize = 200;
/// Matching lines shown per file.
const LINES_PER_FILE: usize = 5;
/// Files read at once while indexing (bounds memory during a full re-index).
const INDEX_CHUNK: usize = 1024;
/// Query blocks remembered before the cache is emptied.
const QUERY_CACHE_LIMIT: usize = 64;

/// The index stamp for a file: changes whenever its modification time or size does.
fn stamp_of(stamp: FileStamp) -> u64 {
    stamp.modified_nanos() ^ stamp.size().rotate_left(40)
}

/// Text of the note at a vault-relative path, read from disk (`None` for attachments
/// and unreadable files).
fn read_note(root: &Path, path: &str) -> Option<String> {
    let path = VaultPath::new(path).ok()?;
    if !path.is_markdown() {
        return None;
    }
    std::fs::read_to_string(path.to_fs_path(root)).ok()
}

/// Work for the indexer thread.
enum IndexJob {
    /// The vault's complete file list with stamps: index what changed, drop the rest.
    Sync(Vec<(String, u64)>),
    /// Re-index these files.
    Upsert(Vec<(String, u64)>),
    /// Drop these paths (files, or folders with everything below them).
    Remove(Vec<String>),
    /// Reply once everything sent before is committed (tests wait on it).
    #[cfg(test)]
    Flush(Sender<()>),
}

/// What background searches need: the index, the vault folder and the index version.
#[derive(Debug, Clone)]
pub struct SearchHandle {
    index: Arc<SearchIndex>,
    root: Arc<Path>,
    version: Arc<AtomicU64>,
}

impl SearchHandle {
    /// Bumps after every commit of the index, so cached results know they are stale.
    pub fn version(&self) -> u64 {
        // `Acquire` pairs with the indexer's `Release`: a reader that sees the new
        // version also sees the reloaded index.
        self.version.load(Ordering::Acquire)
    }

    /// Run `query` on a background thread.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Repainted when the search finishes
    /// * `query` - The parsed query
    ///
    /// # Returns
    ///
    /// Receives the results, or an error message
    pub fn spawn_search(&self, ctx: &Context, query: Query) -> Receiver<Result<Arc<Hits>, String>> {
        let handle = self.clone();
        spawn_job(ctx, move || handle.search(&query).map(Arc::new))
    }

    /// Every file matching `query`, sorted by path (blocks while it searches).
    ///
    /// # Errors
    ///
    /// Returns the index error as text.
    pub fn paths(&self, query: &Query) -> Result<Vec<String>, String> {
        let root = &*self.root;
        let texts = |path: &str| read_note(root, path);
        self.index
            .search(query, &texts)
            .map_err(|error| error.to_string())
    }

    /// Run `query` now: the matching files, with snippets for the first ones.
    ///
    /// # Errors
    ///
    /// Returns the index error as text.
    fn search(&self, query: &Query) -> Result<Hits, String> {
        let root = &*self.root;
        let paths = self.paths(query)?;
        let highlights = query.highlights();
        let files = paths
            .par_iter()
            .take(SHOWN_FILES)
            .filter_map(|path| {
                let lines = read_note(root, path)
                    .map(|text| line_matches(&highlights, &text, LINES_PER_FILE))
                    .unwrap_or_default();
                Some(FileHits {
                    path: VaultPath::new(path).ok()?,
                    lines,
                })
            })
            .collect();
        Ok(Hits {
            total: paths.len(),
            files,
        })
    }
}

/// Keeps the search index in step with the vault on a background thread.
#[derive(Debug)]
pub struct SearchService {
    handle: SearchHandle,
    jobs: Sender<IndexJob>,
    /// Asks the indexer to stop between chunks (set when the workspace closes).
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl SearchService {
    /// Open the index and start its indexer thread.
    ///
    /// # Arguments
    ///
    /// * `root` - The vault folder
    /// * `folder` - Where the index is kept (`None`: in memory, rebuilt every run)
    ///
    /// # Errors
    ///
    /// Returns an error if not even an in-memory index can be created.
    pub fn start(root: &Path, folder: Option<&Path>) -> Result<Self> {
        let on_disk = folder.and_then(|folder| {
            SearchIndex::open(Some(folder))
                .and_then(|index| Ok((index.writer()?, index)))
                .inspect_err(|error| {
                    // Another BrainForge window may hold the index: use a private one.
                    tracing::warn!(%error, "search index unavailable, keeping it in memory");
                })
                .ok()
        });
        let (writer, index) = match on_disk {
            Some(opened) => opened,
            None => {
                let index = SearchIndex::open(None).context("cannot create a search index")?;
                (index.writer()?, index)
            }
        };
        let handle = SearchHandle {
            index: Arc::new(index),
            root: Arc::from(root),
            version: Arc::new(AtomicU64::new(1)),
        };
        let stop = Arc::new(AtomicBool::new(false));
        let (jobs, receiver) = channel();
        let worker = Worker {
            handle: handle.clone(),
            writer,
            stop: Arc::clone(&stop),
        };
        let worker = std::thread::Builder::new()
            .name("brainforge-indexer".to_owned())
            .spawn(move || worker.run(&receiver))
            .context("cannot start the indexer thread")?;
        Ok(Self {
            handle,
            jobs,
            stop,
            worker: Some(worker),
        })
    }

    /// What background searches need.
    pub fn handle(&self) -> &SearchHandle {
        &self.handle
    }

    /// Bring the index up to date with every file in the vault.
    pub fn sync(&self, vault: &Vault) {
        let index = vault.index();
        let files = index
            .files()
            .map(|(id, path)| {
                let stamp = index.stamp(id).map_or(0, stamp_of);
                (path.as_str().to_owned(), stamp)
            })
            .collect();
        self.send(IndexJob::Sync(files));
    }

    /// Re-index changed paths; paths no longer in the vault are dropped.
    ///
    /// # Arguments
    ///
    /// * `vault` - The vault, already updated for the changes
    /// * `paths` - Changed files or folders
    // `'p` names how long the borrowed paths live; any iterator of `&VaultPath` works.
    pub fn update<'p>(&self, vault: &Vault, paths: impl IntoIterator<Item = &'p VaultPath>) {
        let index = vault.index();
        let (present, gone): (Vec<_>, Vec<_>) = paths
            .into_iter()
            .map(|path| (path, index.id(path).and_then(|id| index.stamp(id))))
            .partition(|(_, stamp)| stamp.is_some());
        if !present.is_empty() {
            let files = present
                .into_iter()
                .map(|(path, stamp)| (path.as_str().to_owned(), stamp.map_or(0, stamp_of)))
                .collect();
            self.send(IndexJob::Upsert(files));
        }
        if !gone.is_empty() {
            let paths = gone
                .into_iter()
                .map(|(path, _)| path.as_str().to_owned())
                .collect();
            self.send(IndexJob::Remove(paths));
        }
    }

    /// Wait until everything sent so far is indexed and visible to searches.
    #[cfg(test)]
    pub fn flush(&self) {
        let (done, wait) = channel();
        self.send(IndexJob::Flush(done));
        // An error means the indexer stopped; there is nothing left to wait for.
        let _ = wait.recv();
    }

    fn send(&self, job: IndexJob) {
        if self.jobs.send(job).is_err() {
            tracing::warn!("the search indexer stopped; search results may be stale");
        }
    }
}

impl Drop for SearchService {
    /// Stop the indexer and wait for it, so the index lock is free when this returns.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Swapping in a sender whose receiver is gone disconnects the indexer's channel,
        // which ends its wait for jobs.
        drop(std::mem::replace(&mut self.jobs, channel().0));
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            tracing::warn!("the search indexer panicked");
        }
    }
}

/// The indexer thread's state.
struct Worker {
    handle: SearchHandle,
    writer: Indexer,
    stop: Arc<AtomicBool>,
}

impl Worker {
    /// Apply jobs in batches, committing once per batch, until the service is dropped.
    fn run(mut self, receiver: &Receiver<IndexJob>) {
        // `recv` blocks until a job arrives and fails once the service is dropped.
        while let Ok(first) = receiver.recv() {
            #[cfg(test)]
            let mut flushes = Vec::new();
            let mut changed = false;
            // Everything already queued joins the batch, so bursts commit once.
            for job in std::iter::once(first).chain(receiver.try_iter()) {
                let result = match job {
                    IndexJob::Sync(files) => self.sync(files),
                    IndexJob::Upsert(files) => self.index(&files),
                    IndexJob::Remove(paths) => self.remove(&paths),
                    #[cfg(test)]
                    IndexJob::Flush(done) => {
                        flushes.push(done);
                        Ok(false)
                    }
                };
                match result {
                    Ok(touched) => changed |= touched,
                    Err(error) => tracing::warn!(%error, "cannot update the search index"),
                }
            }
            if self.stopped() {
                return;
            }
            if changed {
                match self
                    .writer
                    .commit()
                    .and_then(|()| self.handle.index.reload())
                {
                    // `Release` publishes the reloaded index along with the new version.
                    Ok(()) => {
                        self.handle.version.fetch_add(1, Ordering::Release);
                    }
                    Err(error) => tracing::warn!(%error, "cannot commit the search index"),
                }
            }
            #[cfg(test)]
            for done in flushes {
                // The test may have stopped waiting; nothing to do then.
                let _ = done.send(());
            }
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Index files whose stamp differs from the index's and drop paths not in `files`.
    ///
    /// # Returns
    ///
    /// True if the index changed
    fn sync(&mut self, files: Vec<(String, u64)>) -> Result<bool, SearchError> {
        let mut indexed = self.handle.index.stamps()?;
        let stale: Vec<(String, u64)> = files
            .into_iter()
            .filter(|(path, stamp)| indexed.remove(path) != Some(*stamp))
            .collect();
        // What is left in `indexed` is no longer in the vault.
        for path in indexed.keys() {
            self.writer.remove(path);
        }
        Ok(self.index(&stale)? || !indexed.is_empty())
    }

    /// Read and index files, a chunk at a time with the reads spread over all cores.
    ///
    /// # Returns
    ///
    /// True if anything was indexed
    fn index(&mut self, files: &[(String, u64)]) -> Result<bool, SearchError> {
        let root = &*self.handle.root;
        for chunk in files.chunks(INDEX_CHUNK) {
            if self.stopped() {
                break;
            }
            let texts: Vec<Option<String>> = chunk
                .par_iter()
                .map(|(path, _)| read_note(root, path))
                .collect();
            for ((path, stamp), text) in chunk.iter().zip(texts) {
                self.writer.upsert(NoteInput {
                    path,
                    text: text.as_deref().unwrap_or(""),
                    stamp: *stamp,
                })?;
            }
        }
        Ok(!files.is_empty())
    }

    /// Drop paths from the index; a folder path drops everything below it.
    fn remove(&mut self, paths: &[String]) -> Result<bool, SearchError> {
        let folders: Vec<String> = paths.iter().map(|path| format!("{path}/")).collect();
        let nested: Vec<String> = self
            .handle
            .index
            .stamps()?
            .into_keys()
            .filter(|indexed| folders.iter().any(|folder| indexed.starts_with(folder)))
            .collect();
        for path in paths.iter().chain(&nested) {
            self.writer.remove(path);
        }
        Ok(true)
    }
}

/// Run `work` on a new thread and repaint when it is done.
///
/// # Returns
///
/// Receives the result; dropping it abandons the work's result.
pub fn spawn_job<T: Send + 'static>(
    ctx: &Context,
    // `impl FnOnce() -> T + Send + 'static`: a closure that can move to another thread
    // and owns everything it uses.
    work: impl FnOnce() -> T + Send + 'static,
) -> Receiver<T> {
    let (sender, result) = channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        // The receiver is gone if a newer job replaced this one.
        if sender.send(work()).is_ok() {
            ctx.request_repaint();
        }
    });
    result
}

/// The result of a background job if it is done; the job is cleared once it finished
/// (or died without a result).
pub fn take_result<T>(job: &mut Option<Receiver<T>>) -> Option<T> {
    let result = match job.as_ref()?.try_recv() {
        Ok(result) => Some(result),
        Err(TryRecvError::Empty) => return None,
        Err(TryRecvError::Disconnected) => None,
    };
    *job = None;
    result
}

/// Matching lines in one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHits {
    /// The file.
    pub path: VaultPath,
    /// Its matching lines with highlighted ranges (empty for name-only matches).
    pub lines: Vec<LineMatch>,
}

/// The result of one search.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hits {
    /// Number of matching files.
    pub total: usize,
    /// The first [`SHOWN_FILES`] of them, sorted by path.
    pub files: Vec<FileHits>,
}

/// A text layout with `ranges` marked like selected text.
///
/// # Arguments
///
/// * `ui` - For colors and the wrap width
/// * `text` - The text
/// * `ranges` - Sorted, non-overlapping byte ranges to mark
pub fn highlighted_job(ui: &Ui, text: &str, ranges: &[std::ops::Range<usize>]) -> LayoutJob {
    let font = FontId::proportional(13.0);
    let normal = TextFormat::simple(font.clone(), ui.visuals().text_color());
    let marked = TextFormat {
        background: ui.visuals().selection.bg_fill,
        ..TextFormat::simple(font, ui.visuals().strong_text_color())
    };
    let mut job = LayoutJob::default();
    let mut at = 0;
    for range in ranges {
        job.append(&text[at..range.start], 0.0, normal.clone());
        job.append(&text[range.clone()], 0.0, marked.clone());
        at = range.end;
    }
    job.append(&text[at..], 0.0, normal);
    job.wrap.max_width = ui.available_width();
    job
}

/// Draw search results: each file's name, then its matching lines.
///
/// # Returns
///
/// The clicked file, with the clicked line if a line was clicked
pub fn show_hits(ui: &mut Ui, hits: &Hits) -> Option<(VaultPath, Option<usize>)> {
    let mut clicked = None;
    for file in &hits.files {
        let name = RichText::new(file.path.as_str().trim_end_matches(".md")).strong();
        if ui.add(Button::new(name).frame(false)).clicked() {
            clicked = Some((file.path.clone(), None));
        }
        for line in &file.lines {
            let text = line.text.trim_start();
            let offset = line.text.len() - text.len();
            let ranges: Vec<_> = line
                .ranges
                .iter()
                .filter(|range| range.start >= offset)
                .map(|range| range.start - offset..range.end - offset)
                .collect();
            let job = highlighted_job(ui, text, &ranges);
            if ui.add(Button::new(job).frame(false)).clicked() {
                clicked = Some((file.path.clone(), Some(line.line)));
            }
        }
        ui.add_space(4.0);
    }
    let hidden = hits.total.saturating_sub(hits.files.len());
    if hidden > 0 {
        ui.weak(format!("and {hidden} more files"));
    }
    clicked
}

/// What an embedded `query` block shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryBlock {
    /// The search is still running.
    Pending,
    /// The query is invalid (or search failed).
    Error(String),
    /// The results.
    Results(Arc<Hits>),
}

/// One cached `query` block.
struct QueryEntry {
    /// Index version the shown (or running) results are for.
    version: u64,
    shown: QueryBlock,
    job: Option<Receiver<Result<Arc<Hits>, String>>>,
}

/// Results of embedded `query` blocks, re-run in the background when the index changes.
pub struct QueryBlocks {
    handle: SearchHandle,
    /// `RefCell` lets lookups that only hold `&self` (the reading view's resolver)
    /// still update the cache.
    entries: RefCell<HashMap<String, QueryEntry>>,
}

impl std::fmt::Debug for QueryBlocks {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("QueryBlocks")
            .field("entries", &self.entries.borrow().len())
            .finish_non_exhaustive()
    }
}

impl QueryBlocks {
    /// An empty cache searching through `handle`.
    pub fn new(handle: SearchHandle) -> Self {
        Self {
            handle,
            entries: RefCell::default(),
        }
    }

    /// The results for a block's query, starting a search when they are missing or stale.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Repainted when a search finishes
    /// * `source` - The block's text (the query)
    pub fn get(&self, ctx: &Context, source: &str) -> QueryBlock {
        let version = self.handle.version();
        let mut entries = self.entries.borrow_mut();
        if entries.len() > QUERY_CACHE_LIMIT && !entries.contains_key(source) {
            entries.clear();
        }
        let entry = entries
            .entry(source.to_owned())
            .or_insert_with(|| QueryEntry {
                version: 0,
                shown: QueryBlock::Pending,
                job: None,
            });
        if let Some(result) = take_result(&mut entry.job) {
            entry.shown = result.map_or_else(QueryBlock::Error, QueryBlock::Results);
        }
        if entry.version != version && entry.job.is_none() {
            entry.version = version;
            match Query::parse(source) {
                Ok(Some(query)) => entry.job = Some(self.handle.spawn_search(ctx, query)),
                Ok(None) => entry.shown = QueryBlock::Results(Arc::default()),
                Err(error) => entry.shown = QueryBlock::Error(error.to_string()),
            }
        }
        entry.shown.clone()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{Duration, Instant};

    use super::*;

    fn vault_with(files: &[(&str, &str)]) -> (tempfile::TempDir, Vault) {
        let folder = tempfile::tempdir().unwrap();
        for (name, text) in files {
            let path = folder.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let vault = Vault::open(folder.path(), None).unwrap();
        (folder, vault)
    }

    fn search(service: &SearchService, query: &str) -> Vec<String> {
        let query = Query::parse(query).unwrap().unwrap();
        let hits = service.handle().search(&query).unwrap();
        hits.files
            .iter()
            .map(|file| file.path.as_str().to_owned())
            .collect()
    }

    #[test]
    fn sync_indexes_the_vault_and_updates_follow_changes() {
        // Arrange
        let (folder, mut vault) = vault_with(&[
            ("Alpha.md", "forge anvil"),
            ("sub/Beta.md", "brain #tool"),
            ("picture.png", ""),
        ]);
        let service = SearchService::start(folder.path(), None).unwrap();

        // Act
        service.sync(&vault);
        service.flush();
        let initial = search(&service, "anvil OR tag:tool");
        let attachment = search(&service, "file:picture");
        let gamma = VaultPath::new("sub/Gamma.md").unwrap();
        vault.create_note(&gamma, "anvil again").unwrap();
        let beta = VaultPath::new("sub/Beta.md").unwrap();
        vault.delete(&beta).unwrap();
        service.update(&vault, &[gamma, beta]);
        service.flush();

        // Assert
        assert_eq!(initial, ["Alpha.md", "sub/Beta.md"]);
        assert_eq!(attachment, ["picture.png"]);
        assert_eq!(search(&service, "anvil"), ["Alpha.md", "sub/Gamma.md"]);
        assert!(search(&service, "brain").is_empty());
    }

    #[test]
    fn sync_on_reopen_reindexes_only_changed_files_and_drops_missing_ones() {
        // Arrange
        let (folder, vault) = vault_with(&[("A.md", "one"), ("B.md", "two")]);
        let cache = tempfile::tempdir().unwrap();
        let service = SearchService::start(folder.path(), Some(cache.path())).unwrap();
        service.sync(&vault);
        service.flush();
        // Dropping the service joins the indexer, which frees the index lock.
        drop(service);
        fs::remove_file(folder.path().join("B.md")).unwrap();
        fs::write(folder.path().join("C.md"), "three").unwrap();
        let vault = Vault::open(folder.path(), None).unwrap();

        // Act
        let service = SearchService::start(folder.path(), Some(cache.path())).unwrap();
        service.sync(&vault);
        service.flush();

        // Assert
        assert_eq!(search(&service, "one OR two OR three"), ["A.md", "C.md"]);
    }

    #[test]
    fn removing_a_folder_drops_the_files_inside() {
        // Arrange
        let (folder, vault) =
            vault_with(&[("dir/A.md", "x"), ("dir/sub/B.md", "x"), ("C.md", "x")]);
        let service = SearchService::start(folder.path(), None).unwrap();
        service.sync(&vault);
        service.flush();

        // Act
        service.update(&vault, &[VaultPath::new("dir").unwrap()]);
        service.flush();

        // Assert
        assert_eq!(search(&service, "x"), ["C.md"]);
    }

    #[test]
    fn query_blocks_run_in_the_background_and_report_errors() {
        // Arrange
        let (folder, vault) = vault_with(&[("A.md", "needle here"), ("B.md", "hay")]);
        let service = SearchService::start(folder.path(), None).unwrap();
        service.sync(&vault);
        service.flush();
        let blocks = QueryBlocks::new(service.handle().clone());
        let ctx = Context::default();

        // Act
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut found = blocks.get(&ctx, "needle");
        while found == QueryBlock::Pending && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            found = blocks.get(&ctx, "needle");
        }
        let invalid = blocks.get(&ctx, "(open");

        // Assert
        let QueryBlock::Results(hits) = found else {
            panic!("expected results, got {found:?}");
        };
        assert_eq!(hits.total, 1);
        assert_eq!(hits.files[0].path.as_str(), "A.md");
        assert_eq!(hits.files[0].lines[0].text, "needle here");
        assert!(matches!(invalid, QueryBlock::Error(_)));
    }
}
