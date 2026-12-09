//! Synthetic vault generator for BrainForge tests and benchmarks.
//!
//! A [`VaultSpec`] describes a vault (note count, folders, links, words, tags, seed).
//! [`VaultSpec::render_note`] produces one note's Markdown deterministically, and
//! [`generate_vault`] renders and writes every note in parallel through a [`VaultWriter`],
//! so tests can use an in-memory writer and real runs use [`FsVaultWriter`].
//!
//! # Examples
//!
//! ```
//! use std::num::NonZeroUsize;
//! use brainforge_testkit::VaultSpec;
//!
//! let spec = VaultSpec::new(NonZeroUsize::new(100).expect("non-zero")).with_seed(7);
//! let note = spec.render_note(3);
//! assert!(note.starts_with("---\ntags: ["));
//! assert_eq!(note.matches("[[").count(), 5);
//! ```

use std::fmt::{self, Write as _};
use std::fs;
use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

// `rayon::prelude` brings the parallel-iterator traits into scope, e.g. `into_par_iter()`.
use rayon::prelude::*;
use thiserror::Error;

/// Words that note bodies are built from.
const VOCABULARY: &[&str] = &[
    "anvil",
    "forge",
    "brain",
    "note",
    "idea",
    "link",
    "graph",
    "vault",
    "spark",
    "iron",
    "ember",
    "hammer",
    "thought",
    "memory",
    "concept",
    "topic",
    "theory",
    "draft",
    "insight",
    "pattern",
    "system",
    "method",
    "signal",
    "context",
    "source",
    "outline",
    "summary",
    "question",
    "answer",
    "project",
    "task",
    "review",
    "research",
    "archive",
    "index",
    "atlas",
    "map",
    "path",
    "branch",
    "root",
    "leaf",
    "seed",
    "garden",
    "river",
    "stone",
    "metal",
    "fire",
    "light",
    "shadow",
    "structure",
    "model",
    "reason",
    "evidence",
    "claim",
    "detail",
    "example",
    "lesson",
    "habit",
    "focus",
    "craft",
    "tool",
    "design",
    "build",
    "learn",
];

/// Number of distinct tags (`tag-0` .. `tag-31`) that notes draw from.
const TAG_POOL_SIZE: usize = 32;

/// Words per paragraph before a blank line is inserted.
const WORDS_PER_PARAGRAPH: usize = 50;

/// Odd 64-bit constant (the golden ratio) that spreads note indices across RNG seeds.
const SEED_MIX: u64 = 0x9E37_79B9_7F4A_7C15;

/// Shape of a synthetic vault.
///
/// Built with [`VaultSpec::new`] and the `with_*` methods. Note and folder counts are
/// [`NonZeroUsize`], so an empty vault cannot be described.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultSpec {
    note_count: NonZeroUsize,
    folder_count: NonZeroUsize,
    links_per_note: usize,
    words_per_note: usize,
    tags_per_note: usize,
    seed: u64,
}

impl VaultSpec {
    /// Create a spec for `note_count` notes in one folder, with 5 links, 200 words and
    /// 2 tags per note, and seed 0.
    ///
    /// # Arguments
    ///
    /// * `note_count` - Number of notes in the vault
    pub fn new(note_count: NonZeroUsize) -> Self {
        Self {
            note_count,
            folder_count: NonZeroUsize::MIN,
            links_per_note: 5,
            words_per_note: 200,
            tags_per_note: 2,
            seed: 0,
        }
    }

    /// Spread notes round-robin across `folder_count` folders.
    ///
    /// # Arguments
    ///
    /// * `folder_count` - Number of folders (only the first `note_count` are used)
    #[must_use]
    pub fn with_folder_count(mut self, folder_count: NonZeroUsize) -> Self {
        self.folder_count = folder_count;
        self
    }

    /// Set the number of `[[wikilinks]]` in each note.
    ///
    /// # Arguments
    ///
    /// * `links_per_note` - Links per note, spread evenly through the body
    #[must_use]
    pub fn with_links_per_note(mut self, links_per_note: usize) -> Self {
        self.links_per_note = links_per_note;
        self
    }

    /// Set the number of body words in each note.
    ///
    /// # Arguments
    ///
    /// * `words_per_note` - Words per note, excluding links and frontmatter
    #[must_use]
    pub fn with_words_per_note(mut self, words_per_note: usize) -> Self {
        self.words_per_note = words_per_note;
        self
    }

    /// Set the number of frontmatter tags in each note.
    ///
    /// # Arguments
    ///
    /// * `tags_per_note` - Tags per note, drawn from a pool of 32
    #[must_use]
    pub fn with_tags_per_note(mut self, tags_per_note: usize) -> Self {
        self.tags_per_note = tags_per_note;
        self
    }

    /// Set the seed; the same spec and seed always produce the same vault.
    ///
    /// # Arguments
    ///
    /// * `seed` - Random seed
    #[must_use]
    pub fn with_seed(mut self, seed: u64) -> Self {
        self.seed = seed;
        self
    }

    /// Number of notes in the vault.
    ///
    /// # Returns
    ///
    /// The note count given to [`VaultSpec::new`]
    pub fn note_count(&self) -> usize {
        self.note_count.get()
    }

    /// Vault-relative path of a note, e.g. `folder-002/note-000042.md`.
    ///
    /// # Arguments
    ///
    /// * `index` - Note index in `0..note_count`
    ///
    /// # Returns
    ///
    /// The note's path relative to the vault root
    pub fn note_path(&self, index: usize) -> PathBuf {
        folder_path(index % self.folder_count).join(format!("note-{index:06}.md"))
    }

    /// Render one note's Markdown: YAML frontmatter with tags, a heading, then body
    /// paragraphs with `[[note-NNNNNN]]` links to other notes spread evenly through them.
    ///
    /// The output depends only on the spec and `index`, so notes can be rendered in
    /// any order or in parallel.
    ///
    /// # Arguments
    ///
    /// * `index` - Note index in `0..note_count`
    ///
    /// # Returns
    ///
    /// The note's full Markdown text
    pub fn render_note(&self, index: usize) -> String {
        // `as u64` is a plain integer widening here; `usize` is at most 64 bits on all targets.
        let mut rng = fastrand::Rng::with_seed(self.seed ^ (index as u64).wrapping_mul(SEED_MIX));
        // Pre-size the buffer: average word is about 7 bytes, a link about 18.
        let mut out = String::with_capacity(
            64 + self.tags_per_note * 8 + self.words_per_note * 7 + self.links_per_note * 18,
        );

        out.push_str("---\ntags: [");
        for tag_index in 0..self.tags_per_note {
            if tag_index > 0 {
                out.push_str(", ");
            }
            push_fmt(&mut out, format_args!("tag-{}", rng.usize(..TAG_POOL_SIZE)));
        }
        push_fmt(&mut out, format_args!("]\n---\n# Note {index:06}\n\n"));

        let mut links_written = 0;
        for word_index in 0..self.words_per_note {
            if word_index > 0 {
                let separator = if word_index % WORDS_PER_PARAGRAPH == 0 {
                    "\n\n"
                } else {
                    " "
                };
                out.push_str(separator);
            }
            out.push_str(VOCABULARY[rng.usize(..VOCABULARY.len())]);
            // Link k follows word `k * words / links`, spreading links evenly.
            while links_written < self.links_per_note
                && links_written * self.words_per_note / self.links_per_note == word_index
            {
                self.push_link(&mut out, &mut rng, index);
                links_written += 1;
            }
        }
        // Only reached when there are no words to attach links to.
        for _ in links_written..self.links_per_note {
            self.push_link(&mut out, &mut rng, index);
        }
        out.push('\n');
        out
    }

    /// Append ` [[note-NNNNNN]]` pointing at a random note other than `index`
    /// (or itself in a one-note vault).
    fn push_link(&self, out: &mut String, rng: &mut fastrand::Rng, index: usize) {
        let note_count = self.note_count.get();
        let target = if note_count == 1 {
            index
        } else {
            (index + 1 + rng.usize(..note_count - 1)) % note_count
        };
        push_fmt(out, format_args!(" [[note-{target:06}]]"));
    }
}

/// Append formatted text to a `String` without allocating a temporary.
fn push_fmt(out: &mut String, args: fmt::Arguments<'_>) {
    out.write_fmt(args)
        .expect("formatting into a String cannot fail");
}

/// Vault-relative path of folder `folder_index`, e.g. `folder-002`.
fn folder_path(folder_index: usize) -> PathBuf {
    PathBuf::from(format!("folder-{folder_index:03}"))
}

/// Destination that a generated vault is written to.
///
/// `Sync` is required because notes are written from several threads at once.
pub trait VaultWriter: Sync {
    /// Create a folder (and its parents) at a vault-relative path.
    ///
    /// # Errors
    ///
    /// Returns the underlying I/O error if the folder cannot be created.
    fn create_dir(&self, relative: &Path) -> io::Result<()>;

    /// Write a note's contents to a vault-relative path, replacing any existing file.
    ///
    /// # Errors
    ///
    /// Returns the underlying I/O error if the note cannot be written.
    fn write_note(&self, relative: &Path, contents: &str) -> io::Result<()>;
}

/// [`VaultWriter`] that writes to a directory on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsVaultWriter {
    root: PathBuf,
}

impl FsVaultWriter {
    /// Create a writer rooted at `root`; nothing is touched until notes are written.
    ///
    /// # Arguments
    ///
    /// * `root` - Vault root directory
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
}

impl VaultWriter for FsVaultWriter {
    fn create_dir(&self, relative: &Path) -> io::Result<()> {
        fs::create_dir_all(self.root.join(relative))
    }

    fn write_note(&self, relative: &Path, contents: &str) -> io::Result<()> {
        fs::write(self.root.join(relative), contents)
    }
}

/// Totals from a completed [`generate_vault`] run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GenerationReport {
    notes_written: usize,
    bytes_written: u64,
}

impl GenerationReport {
    /// Number of notes written.
    pub fn notes_written(&self) -> usize {
        self.notes_written
    }

    /// Total bytes of Markdown written.
    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }
}

/// Errors from [`generate_vault`].
#[derive(Debug, Error)]
pub enum VaultGenError {
    /// A folder or note could not be written.
    #[error("failed to write {}", .path.display())]
    Io {
        /// Vault-relative path that failed.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: io::Error,
    },
}

/// Render and write every note of `spec` through `writer`, in parallel.
///
/// # Arguments
///
/// * `spec` - Shape of the vault
/// * `writer` - Destination for folders and notes
///
/// # Returns
///
/// Note and byte totals
///
/// # Errors
///
/// Returns [`VaultGenError::Io`] for the first folder or note that cannot be written.
pub fn generate_vault<W: VaultWriter>(
    spec: &VaultSpec,
    writer: &W,
) -> Result<GenerationReport, VaultGenError> {
    let note_count = spec.note_count.get();
    (0..spec.folder_count.get().min(note_count)).try_for_each(|folder_index| {
        let path = folder_path(folder_index);
        writer
            .create_dir(&path)
            .map_err(|source| VaultGenError::Io { path, source })
    })?;

    let bytes_written = (0..note_count)
        .into_par_iter()
        .map(|index| {
            let path = spec.note_path(index);
            let contents = spec.render_note(index);
            match writer.write_note(&path, &contents) {
                Ok(()) => Ok(contents.len() as u64),
                Err(source) => Err(VaultGenError::Io { path, source }),
            }
        })
        .try_reduce(|| 0, |left, right| Ok(left + right))?;

    Ok(GenerationReport {
        notes_written: note_count,
        bytes_written,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// In-memory writer that records every folder and note.
    #[derive(Default)]
    struct MemoryWriter {
        dirs: Mutex<Vec<PathBuf>>,
        notes: Mutex<HashMap<PathBuf, String>>,
    }

    impl VaultWriter for MemoryWriter {
        fn create_dir(&self, relative: &Path) -> io::Result<()> {
            self.dirs.lock().unwrap().push(relative.to_path_buf());
            Ok(())
        }

        fn write_note(&self, relative: &Path, contents: &str) -> io::Result<()> {
            self.notes
                .lock()
                .unwrap()
                .insert(relative.to_path_buf(), contents.to_owned());
            Ok(())
        }
    }

    /// Writer whose note writes always fail.
    struct FailingWriter;

    impl VaultWriter for FailingWriter {
        fn create_dir(&self, _relative: &Path) -> io::Result<()> {
            Ok(())
        }

        fn write_note(&self, _relative: &Path, _contents: &str) -> io::Result<()> {
            Err(io::Error::other("disk full"))
        }
    }

    fn spec(note_count: usize) -> VaultSpec {
        VaultSpec::new(NonZeroUsize::new(note_count).unwrap())
    }

    fn link_targets(note: &str) -> Vec<usize> {
        note.split("[[note-")
            .skip(1)
            .map(|rest| rest[..6].parse().unwrap())
            .collect()
    }

    #[test]
    fn render_note_is_deterministic() {
        let spec = spec(50).with_seed(9);

        let first = spec.render_note(17);
        let second = spec.render_note(17);

        assert_eq!(first, second);
    }

    #[test]
    fn different_seeds_produce_different_notes() {
        let base = spec(50);

        let seeded_one = base.clone().with_seed(1).render_note(3);
        let seeded_two = base.with_seed(2).render_note(3);

        assert_ne!(seeded_one, seeded_two);
    }

    #[test]
    fn render_note_has_requested_links_to_other_notes() {
        let spec = spec(20).with_links_per_note(7);

        let targets = link_targets(&spec.render_note(4));

        assert_eq!(targets.len(), 7);
        assert!(targets.iter().all(|&target| target < 20 && target != 4));
    }

    #[test]
    fn render_note_has_requested_words_and_tags() {
        let spec = spec(5)
            .with_words_per_note(120)
            .with_links_per_note(0)
            .with_tags_per_note(3);

        let note = spec.render_note(0);
        let (frontmatter, body) = note.rsplit_once("---\n").unwrap();
        let body_words = body.lines().skip(1).flat_map(str::split_whitespace).count();

        assert_eq!(frontmatter.matches("tag-").count(), 3);
        assert_eq!(body_words, 120);
        assert_eq!(body.matches("\n\n").count(), 3);
    }

    #[test]
    fn render_note_without_words_still_writes_links() {
        let spec = spec(3).with_words_per_note(0).with_links_per_note(2);

        let targets = link_targets(&spec.render_note(1));

        assert_eq!(targets.len(), 2);
    }

    #[test]
    fn single_note_vault_links_to_itself() {
        let spec = spec(1).with_links_per_note(2);

        let targets = link_targets(&spec.render_note(0));

        assert_eq!(targets, vec![0, 0]);
    }

    #[test]
    fn note_path_spreads_notes_across_folders() {
        let spec = spec(10).with_folder_count(NonZeroUsize::new(3).unwrap());

        let path = spec.note_path(7);

        assert_eq!(path, Path::new("folder-001").join("note-000007.md"));
    }

    #[test]
    fn generate_vault_writes_every_note_and_used_folder() {
        let spec = spec(25).with_folder_count(NonZeroUsize::new(40).unwrap());
        let writer = MemoryWriter::default();

        let report = generate_vault(&spec, &writer).unwrap();

        let notes = writer.notes.into_inner().unwrap();
        let total_bytes: u64 = notes.values().map(|note| note.len() as u64).sum();
        assert_eq!(report.notes_written(), 25);
        assert_eq!(notes.len(), 25);
        assert_eq!(report.bytes_written(), total_bytes);
        assert_eq!(writer.dirs.into_inner().unwrap().len(), 25);
        assert_eq!(notes[&spec.note_path(12)], spec.render_note(12));
    }

    #[test]
    fn generate_vault_reports_failed_note_path() {
        let spec = spec(1);

        let error = generate_vault(&spec, &FailingWriter).unwrap_err();

        let VaultGenError::Io { path, .. } = error;
        assert_eq!(path, spec.note_path(0));
    }

    #[test]
    fn fs_writer_creates_notes_on_disk() {
        let root = tempfile::tempdir().unwrap();
        let spec = spec(4).with_folder_count(NonZeroUsize::new(2).unwrap());

        generate_vault(&spec, &FsVaultWriter::new(root.path())).unwrap();

        let written = fs::read_to_string(root.path().join(spec.note_path(3))).unwrap();
        assert_eq!(written, spec.render_note(3));
    }
}
