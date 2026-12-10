//! An open note's text and save state, shared by every tab that shows it.

use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use brainforge_core::{Vault, VaultFs, VaultPath};
use brainforge_markdown::{Document, parse_document};

use super::util::{atx_heading, count_text, text_hash, unique_path};
use crate::editor::buffer::{After, Edit, EditBuffer, EditKind};
use crate::editor::preview::{BlockContext, LineKind};

/// Quiet time after the last keystroke before a note is saved.
const AUTOSAVE_IDLE: Duration = Duration::from_secs(2);
/// Longest a note stays unsaved while typing continues.
const AUTOSAVE_MAX: Duration = Duration::from_secs(10);

/// A heading in a note's outline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineEntry {
    /// 1 to 6.
    pub level: u8,
    /// Heading text.
    pub text: String,
    /// Char position of the heading line.
    pub position: usize,
}

/// Word and character counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextCounts {
    /// Runs of non-whitespace.
    pub words: usize,
    /// Unicode scalar values.
    pub chars: usize,
}

/// An open note.
#[derive(Debug)]
pub struct NoteDoc {
    /// The text, with undo history and per-view selections.
    pub buffer: EditBuffer,
    /// Hash of the file's text as last read or written.
    disk_hash: u64,
    /// Buffer revision that matches the disk.
    saved_revision: u64,
    first_unsaved_edit: Option<Instant>,
    last_edit: Option<Instant>,
    /// The file changed on disk while there were unsaved edits.
    pub conflict: bool,
    /// The file was deleted on disk.
    pub deleted: bool,
    rendered: Option<(u64, String, Document)>,
    outline: Option<(u64, Vec<OutlineEntry>)>,
    counts: Option<(u64, TextCounts)>,
}

impl NoteDoc {
    /// A note loaded from disk with `text`.
    pub fn new(text: &str) -> Self {
        let buffer = EditBuffer::new(text);
        let saved_revision = buffer.revision();
        Self {
            buffer,
            disk_hash: text_hash(text),
            saved_revision,
            first_unsaved_edit: None,
            last_edit: None,
            conflict: false,
            deleted: false,
            rendered: None,
            outline: None,
            counts: None,
        }
    }

    /// True if the text differs from what was last saved or loaded.
    pub fn is_dirty(&self) -> bool {
        self.buffer.revision() != self.saved_revision
    }

    /// Record an edit for the autosave timer.
    pub fn touch(&mut self) {
        let now = Instant::now();
        self.first_unsaved_edit.get_or_insert(now);
        self.last_edit = Some(now);
    }

    /// True when the note should be autosaved now.
    pub fn autosave_due(&self, now: Instant) -> bool {
        if !self.is_dirty() || self.conflict || self.deleted {
            return false;
        }
        let idle = self
            .last_edit
            .is_none_or(|last| now - last >= AUTOSAVE_IDLE);
        let overdue = self
            .first_unsaved_edit
            .is_some_and(|first| now - first >= AUTOSAVE_MAX);
        idle || overdue
    }

    fn mark_saved(&mut self, disk_hash: u64) {
        self.disk_hash = disk_hash;
        self.saved_revision = self.buffer.revision();
        self.first_unsaved_edit = None;
        self.last_edit = None;
        self.conflict = false;
        self.deleted = false;
    }

    /// Write the text unless the file changed on disk since it was last seen; then
    /// flag a conflict instead.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be inspected, read or written.
    pub fn save(&mut self, vault: &mut Vault, path: &VaultPath) -> Result<()> {
        let text = self.buffer.text();
        let exists = vault
            .fs()
            .stat(path)
            .with_context(|| format!("cannot inspect {path}"))?;
        if exists.is_some() {
            let disk = vault.read_text(path)?;
            if text_hash(&disk) != self.disk_hash {
                self.conflict = true;
                return Ok(());
            }
        }
        vault.write_note(path, &text)?;
        self.mark_saved(text_hash(&text));
        Ok(())
    }

    /// Keep both versions: write this text to a new `... (conflicted copy).md`.
    ///
    /// # Errors
    ///
    /// Returns an error if the copy cannot be created.
    pub fn save_conflicted_copy(&mut self, vault: &mut Vault, path: &VaultPath) -> Result<()> {
        let text = self.buffer.text();
        let base = format!("{} (conflicted copy)", path.stem());
        let copy = unique_path(vault, path.parent(), &base, "md")?;
        vault.create_note(&copy, &text)?;
        let disk = vault.read_text(path).unwrap_or_default();
        self.mark_saved(text_hash(&disk));
        Ok(())
    }

    /// Resolve a conflict by saving this version over the one on disk.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read or written.
    pub fn keep_mine(&mut self, vault: &mut Vault, path: &VaultPath) -> Result<()> {
        let disk = vault.read_text(path)?;
        self.disk_hash = text_hash(&disk);
        self.conflict = false;
        self.save(vault, path)
    }

    /// Resolve a conflict by loading the version on disk (undoable).
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read.
    pub fn load_disk(&mut self, vault: &Vault, path: &VaultPath) -> Result<()> {
        let disk = vault.read_text(path)?;
        self.load_text(&disk);
        Ok(())
    }

    /// Write the text back after the file was deleted on disk.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be written.
    pub fn recreate(&mut self, vault: &mut Vault, path: &VaultPath) -> Result<()> {
        let text = self.buffer.text();
        vault.write_note(path, &text)?;
        self.mark_saved(text_hash(&text));
        Ok(())
    }

    /// React to the file changing on disk: reload if clean, flag a conflict if not.
    pub fn sync_from_disk(&mut self, vault: &Vault, path: &VaultPath) {
        match vault.fs().stat(path) {
            Ok(Some(_)) => {}
            Ok(None) => {
                self.deleted = true;
                return;
            }
            Err(error) => {
                tracing::warn!(%error, "cannot inspect an open note");
                return;
            }
        }
        let Ok(disk) = vault.read_text(path) else {
            return;
        };
        self.deleted = false;
        if text_hash(&disk) == self.disk_hash {
            return;
        }
        if self.is_dirty() {
            self.conflict = true;
        } else {
            self.load_text(&disk);
        }
    }

    fn load_text(&mut self, text: &str) {
        self.buffer.replace_all(text);
        self.mark_saved(text_hash(text));
    }

    /// The text and its parsed document for the reading view (cached by revision).
    pub fn rendered(&mut self) -> (&str, &Document) {
        let revision = self.buffer.revision();
        if self
            .rendered
            .as_ref()
            .is_none_or(|(seen, ..)| *seen != revision)
        {
            let text = self.buffer.text();
            let document = parse_document(&text);
            self.rendered = Some((revision, text, document));
        }
        let (_, text, document) = self
            .rendered
            .as_ref()
            .expect("rendered was filled just above");
        (text, document)
    }

    /// Flip the task box whose inner char is at byte `byte` of the text.
    pub fn toggle_task(&mut self, byte: usize) {
        let rope = self.buffer.rope();
        if byte >= rope.len_bytes() {
            return;
        }
        let position = rope.byte_to_char(byte);
        let mark = if rope.char(position) == ' ' { "x" } else { " " };
        self.buffer.apply(
            vec![Edit::new(position..position + 1, mark)],
            After::MapSelections,
            EditKind::Other,
        );
        self.touch();
    }

    /// The note's ATX headings (cached by revision).
    pub fn outline(&mut self) -> &[OutlineEntry] {
        let revision = self.buffer.revision();
        if self
            .outline
            .as_ref()
            .is_none_or(|(seen, _)| *seen != revision)
        {
            let buffer = &self.buffer;
            let lines = || (0..buffer.len_lines()).map(|line| buffer.line_text(line));
            // Headings inside code blocks, frontmatter and math are not headings.
            let context = BlockContext::new(lines());
            let entries = lines()
                .enumerate()
                .filter(|(line, _)| context.kind(*line) == LineKind::Text)
                .filter_map(|(line, text)| {
                    let (level, heading) = atx_heading(&text)?;
                    Some(OutlineEntry {
                        level,
                        text: heading.to_owned(),
                        position: buffer.line_start(line),
                    })
                })
                .collect();
            self.outline = Some((revision, entries));
        }
        self.outline.as_ref().map_or(&[], |(_, entries)| entries)
    }

    /// The last heading at or above char `position`.
    pub fn heading_at(&mut self, position: usize) -> Option<String> {
        self.outline()
            .iter()
            .take_while(|entry| entry.position <= position)
            .last()
            .map(|entry| entry.text.clone())
    }

    /// Word and character counts (cached by revision).
    pub fn counts(&mut self) -> TextCounts {
        let revision = self.buffer.revision();
        match self.counts {
            Some((seen, counts)) if seen == revision => counts,
            _ => {
                let counts = count_text(self.buffer.rope().chunks());
                self.counts = Some((revision, counts));
                counts
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn vault_with(text: &str) -> (tempfile::TempDir, Vault, VaultPath) {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("a.md"), text).unwrap();
        let vault = Vault::open(folder.path(), None).unwrap();
        (folder, vault, VaultPath::new("a.md").unwrap())
    }

    #[test]
    fn save_writes_unless_the_disk_changed() {
        let (folder, mut vault, path) = vault_with("one");
        let mut doc = NoteDoc::new("one");
        doc.buffer.insert("x", EditKind::Typing);

        doc.save(&mut vault, &path).unwrap();
        assert_eq!(
            fs::read_to_string(folder.path().join("a.md")).unwrap(),
            "xone"
        );
        assert!(!doc.is_dirty());

        doc.buffer.insert("y", EditKind::Typing);
        fs::write(folder.path().join("a.md"), "theirs").unwrap();
        doc.save(&mut vault, &path).unwrap();
        assert!(doc.conflict);
        assert_eq!(
            fs::read_to_string(folder.path().join("a.md")).unwrap(),
            "theirs"
        );
    }

    #[test]
    fn outline_skips_code_and_finds_heading_at_cursor() {
        let mut doc = NoteDoc::new("# A\n```\n# not\n```\n## B\ntext\n");

        let levels: Vec<_> = doc
            .outline()
            .iter()
            .map(|e| (e.level, e.text.clone()))
            .collect();

        assert_eq!(levels, [(1, "A".to_owned()), (2, "B".to_owned())]);
        assert_eq!(doc.heading_at(25).as_deref(), Some("B"));
        assert_eq!(doc.heading_at(0).as_deref(), Some("A"));
        assert_eq!(doc.counts().words, 9);
    }

    #[test]
    fn toggle_task_flips_the_box() {
        let mut doc = NoteDoc::new("- [ ] a\n");

        doc.toggle_task(3);

        assert_eq!(doc.buffer.text(), "- [x] a\n");
        assert!(doc.is_dirty());
    }
}
