//! The editor's text model: a rope with multiple selections and undo/redo.
//!
//! All positions are *char* indices (Unicode scalar values), which is what `ropey`
//! and egui's text cursors use. Byte offsets only appear when talking to the
//! Markdown parser, which works on `&str`.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::ops::Range;
use std::time::{Duration, Instant};

use ropey::Rope;

/// Typing or deleting within this time of the previous edit joins its undo step.
const UNDO_GROUP_WINDOW: Duration = Duration::from_millis(1_000);
/// Line splices kept for views that have not drawn since; older views relayout fully.
const SPLICE_LOG_LIMIT: usize = 1_024;

/// One view (editor pane) of a shared buffer. Each view keeps its own selections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ViewId(pub u64);

/// Selections of a view that is not the active one, kept in step with edits.
#[derive(Debug, Clone)]
struct ParkedView {
    view: ViewId,
    selections: Vec<Selection>,
    primary: usize,
}

/// A selection: `anchor` stays put while `head` (the visible cursor) moves.
/// An empty selection (`anchor == head`) is a plain cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Selection {
    /// Where the selection started.
    pub anchor: usize,
    /// Where the cursor is.
    pub head: usize,
}

impl Selection {
    /// A cursor with nothing selected.
    pub fn cursor(position: usize) -> Self {
        Self {
            anchor: position,
            head: position,
        }
    }

    /// A selection from `anchor` to `head`.
    pub fn new(anchor: usize, head: usize) -> Self {
        Self { anchor, head }
    }

    /// The smaller end.
    pub fn start(self) -> usize {
        self.anchor.min(self.head)
    }

    /// The larger end.
    pub fn end(self) -> usize {
        self.anchor.max(self.head)
    }

    /// The selected char range.
    pub fn range(self) -> Range<usize> {
        self.start()..self.end()
    }

    /// True for a plain cursor.
    pub fn is_empty(self) -> bool {
        self.anchor == self.head
    }
}

/// Replace `range` with `text`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    /// Char range to replace (empty to insert).
    pub range: Range<usize>,
    /// Replacement text.
    pub text: String,
}

impl Edit {
    /// Build an edit.
    pub fn new(range: Range<usize>, text: impl Into<String>) -> Self {
        Self {
            range,
            text: text.into(),
        }
    }
}

/// Where the selections go after a set of edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum After {
    /// One cursor at the end of each edit's inserted text.
    CursorAtEnds,
    /// Each edit's inserted text selected.
    SelectInserted,
    /// Existing selections shifted to follow the text around them.
    MapSelections,
    /// These selections, in post-edit positions.
    Select(Vec<Selection>),
}

/// What kind of edit this is, for grouping undo steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditKind {
    /// Typing characters; consecutive typing undoes together.
    Typing,
    /// Backspace/Delete; consecutive deletes undo together.
    Deleting,
    /// Anything else (paste, commands, replace): always its own undo step.
    Other,
}

/// Lines replaced by one change, so views can update per-line caches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineSplice {
    /// First affected line.
    pub start: usize,
    /// Lines there before the change.
    pub removed: usize,
    /// Lines there after the change.
    pub inserted: usize,
}

/// One primitive change, recorded so it can be undone.
#[derive(Debug, Clone)]
struct Change {
    start: usize,
    removed: String,
    inserted: String,
}

/// An undo step.
#[derive(Debug, Clone)]
struct Transaction {
    /// Changes in the order they were applied.
    changes: Vec<Change>,
    before: Vec<Selection>,
    after: Vec<Selection>,
    kind: EditKind,
    at: Instant,
}

/// Text plus selections plus history.
#[derive(Debug, Clone)]
pub struct EditBuffer {
    rope: Rope,
    /// Sorted by position, never overlapping, never empty.
    selections: Vec<Selection>,
    primary: usize,
    undo: Vec<Transaction>,
    redo: Vec<Transaction>,
    /// False after a cursor move, so typing after it starts a new undo step.
    group_open: bool,
    revision: u64,
    /// Line splices stamped with the revision they produced, oldest first.
    splices: VecDeque<(u64, LineSplice)>,
    /// The view whose selections are in `selections`.
    active_view: ViewId,
    parked: Vec<ParkedView>,
}

impl EditBuffer {
    /// A buffer holding `text`, cursor at the start.
    pub fn new(text: &str) -> Self {
        Self {
            rope: Rope::from_str(text),
            selections: vec![Selection::cursor(0)],
            primary: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            group_open: false,
            revision: 0,
            splices: VecDeque::new(),
            active_view: ViewId::default(),
            parked: Vec::new(),
        }
    }

    /// The text as one string (allocates; use [`EditBuffer::rope`] to avoid that).
    pub fn text(&self) -> String {
        self.rope.to_string()
    }

    /// The underlying rope.
    pub fn rope(&self) -> &Rope {
        &self.rope
    }

    /// Number of chars.
    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
    }

    /// Number of lines (an empty buffer has one).
    pub fn len_lines(&self) -> usize {
        self.rope.len_lines()
    }

    /// Increases on every text change; views use it to invalidate caches.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Line `line` without its line break, borrowed when the rope stores it in one piece.
    pub fn line_text(&self, line: usize) -> Cow<'_, str> {
        let slice = self.rope.line(line);
        let text: Cow<'_, str> = slice
            .as_str()
            .map_or_else(|| slice.to_string().into(), Cow::from);
        match text {
            Cow::Borrowed(text) => Cow::Borrowed(trim_line_break(text)),
            Cow::Owned(mut text) => {
                text.truncate(trim_line_break(&text).len());
                Cow::Owned(text)
            }
        }
    }

    /// Char index where `line` starts.
    pub fn line_start(&self, line: usize) -> usize {
        self.rope.line_to_char(line)
    }

    /// Char index where `line`'s text ends (before its line break).
    pub fn line_end(&self, line: usize) -> usize {
        self.line_start(line) + self.line_text(line).chars().count()
    }

    /// Line containing char `position`.
    pub fn line_of(&self, position: usize) -> usize {
        self.rope.char_to_line(position.min(self.len_chars()))
    }

    /// All selections, sorted.
    pub fn selections(&self) -> &[Selection] {
        &self.selections
    }

    /// The main selection (the one the view scrolls to).
    pub fn primary(&self) -> Selection {
        self.selections[self.primary]
    }

    /// Selected text of every selection, joined with newlines.
    pub fn selected_text(&self) -> String {
        self.selections
            .iter()
            .filter(|selection| !selection.is_empty())
            .map(|selection| self.rope.slice(selection.range()).to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Lines touched by any selection, sorted and unique.
    pub fn selected_lines(&self) -> Vec<usize> {
        let mut lines: Vec<usize> = Vec::new();
        for selection in &self.selections {
            let first = self.line_of(selection.start());
            let mut last = self.line_of(selection.end());
            // A selection ending at the very start of a line does not include it.
            if last > first && self.line_start(last) == selection.end() {
                last -= 1;
            }
            let from = lines
                .last()
                .map_or(first, |&previous| first.max(previous + 1));
            lines.extend(from..=last);
        }
        lines
    }

    /// Replace all selections with one.
    pub fn set_selection(&mut self, selection: Selection) {
        self.set_selections(vec![selection], 0);
    }

    /// Replace all selections; `primary` indexes into `selections`.
    pub fn set_selections(&mut self, selections: Vec<Selection>, primary: usize) {
        let len = self.len_chars();
        let clamp = |selection: Selection| {
            Selection::new(selection.anchor.min(len), selection.head.min(len))
        };
        let primary_head = selections
            .get(primary)
            .map(|&selection| clamp(selection).head);
        self.selections = selections.into_iter().map(clamp).collect();
        if self.selections.is_empty() {
            self.selections.push(Selection::cursor(0));
        }
        self.normalize(primary_head);
        self.group_open = false;
    }

    /// Add a selection (Alt+click, add cursor above/below); it becomes primary.
    pub fn add_selection(&mut self, selection: Selection) {
        let mut selections = self.selections.clone();
        selections.push(selection);
        let primary = selections.len() - 1;
        self.set_selections(selections, primary);
    }

    /// Move every head with `motion`; anchors follow unless `extend` is set.
    ///
    /// # Arguments
    ///
    /// * `extend` - Keep anchors in place (Shift held)
    /// * `motion` - New head for a selection
    pub fn move_heads(&mut self, extend: bool, motion: impl Fn(&Self, Selection) -> usize) {
        let moved: Vec<Selection> = self
            .selections
            .iter()
            .map(|&selection| {
                let head = motion(self, selection);
                Selection::new(if extend { selection.anchor } else { head }, head)
            })
            .collect();
        let primary = self.primary;
        self.set_selections(moved, primary);
    }

    /// Apply edits as one undo step.
    ///
    /// # Arguments
    ///
    /// * `edits` - Non-overlapping edits in current positions, any order
    /// * `after` - Where selections go
    /// * `kind` - Undo grouping
    pub fn apply(&mut self, mut edits: Vec<Edit>, after: After, kind: EditKind) {
        edits.retain(|edit| !(edit.range.is_empty() && edit.text.is_empty()));
        if edits.is_empty() {
            return;
        }
        edits.sort_by_key(|edit| edit.range.start);
        let before = self.selections.clone();
        let primary = self.primary;
        let selections = match after {
            After::CursorAtEnds | After::SelectInserted => {
                let mut shift = 0_isize;
                edits
                    .iter()
                    .map(|edit| {
                        let start = offset(edit.range.start, shift);
                        let inserted = edit.text.chars().count();
                        shift += signed(inserted) - signed(edit.range.len());
                        if after == After::SelectInserted {
                            Selection::new(start, start + inserted)
                        } else {
                            Selection::cursor(start + inserted)
                        }
                    })
                    .collect()
            }
            After::MapSelections => before
                .iter()
                .map(|selection| {
                    Selection::new(
                        map_position(selection.anchor, &edits),
                        map_position(selection.head, &edits),
                    )
                })
                .collect(),
            After::Select(selections) => selections,
        };
        let mut changes = Vec::with_capacity(edits.len());
        // Last to first, so earlier edits' positions stay valid.
        for edit in edits.into_iter().rev() {
            changes.push(self.replace(edit.range.start, edit.range.end, edit.text));
        }
        let primary = primary.min(selections.len().saturating_sub(1));
        // Setting selections closes the undo group (it is also how cursor moves end
        // one); an edit's own new selections must not.
        let group_open = self.group_open;
        self.set_selections(selections, primary);
        self.group_open = group_open;
        self.record(changes, before, kind);
    }

    /// Replace every selection with `text` (typing or pasting). When pasting several
    /// lines into the same number of cursors, each cursor gets one line.
    ///
    /// # Arguments
    ///
    /// * `text` - Text to insert
    /// * `kind` - Undo grouping
    pub fn insert(&mut self, text: &str, kind: EditKind) {
        let lines: Vec<&str> = text.lines().collect();
        let per_cursor = self.selections.len() > 1 && lines.len() == self.selections.len();
        let edits = self
            .selections
            .iter()
            .enumerate()
            .map(|(index, selection)| {
                Edit::new(
                    selection.range(),
                    if per_cursor { lines[index] } else { text },
                )
            })
            .collect();
        self.apply(edits, After::CursorAtEnds, kind);
    }

    /// Delete each selection, or for plain cursors the char/word before or after it.
    ///
    /// # Arguments
    ///
    /// * `forward` - Delete after the cursor (Delete key) instead of before (Backspace)
    /// * `word` - Delete a whole word (Ctrl held)
    pub fn delete(&mut self, forward: bool, word: bool) {
        let edits = self
            .selections
            .iter()
            .map(|&selection| {
                if !selection.is_empty() {
                    return Edit::new(selection.range(), "");
                }
                let head = selection.head;
                let target = match (forward, word) {
                    (false, false) => head.saturating_sub(1),
                    (true, false) => (head + 1).min(self.len_chars()),
                    (false, true) => self.word_left(head),
                    (true, true) => self.word_right(head),
                };
                Edit::new(head.min(target)..head.max(target), "")
            })
            .collect::<Vec<_>>();
        let edits = merge_overlapping(edits);
        self.apply(edits, After::CursorAtEnds, EditKind::Deleting);
    }

    /// Undo the last step; returns false if there was nothing to undo.
    pub fn undo(&mut self) -> bool {
        let Some(transaction) = self.undo.pop() else {
            return false;
        };
        for change in transaction.changes.iter().rev() {
            let end = change.start + change.inserted.chars().count();
            self.replace(change.start, end, change.removed.clone());
        }
        self.restore(transaction.before.clone());
        self.redo.push(transaction);
        true
    }

    /// Redo the last undone step; returns false if there was nothing to redo.
    pub fn redo(&mut self) -> bool {
        let Some(transaction) = self.redo.pop() else {
            return false;
        };
        for change in &transaction.changes {
            let end = change.start + change.removed.chars().count();
            self.replace(change.start, end, change.inserted.clone());
        }
        self.restore(transaction.after.clone());
        self.undo.push(transaction);
        true
    }

    /// Replace the whole text as one undoable step (e.g. loading the disk version).
    /// Cursors keep their positions where possible.
    ///
    /// # Arguments
    ///
    /// * `text` - New text
    pub fn replace_all(&mut self, text: &str) {
        let edits = vec![Edit::new(0..self.len_chars(), text)];
        let selections = self
            .selections
            .iter()
            .map(|selection| Selection::cursor(selection.head))
            .collect();
        self.apply(edits, After::Select(selections), EditKind::Other);
    }

    /// Line splices made after `revision`, oldest first, so a view can update its
    /// per-line caches.
    ///
    /// # Arguments
    ///
    /// * `revision` - The revision the view last drew
    ///
    /// # Returns
    ///
    /// The splices, or `None` if the log no longer reaches back that far (the view
    /// should then rebuild its caches)
    pub fn splices_since(&self, revision: u64) -> Option<impl Iterator<Item = LineSplice> + '_> {
        let reaches = revision >= self.revision
            || self
                .splices
                .front()
                .is_some_and(|&(stamp, _)| stamp <= revision + 1);
        reaches.then(|| {
            self.splices
                .iter()
                .filter(move |&&(stamp, _)| stamp > revision)
                .map(|&(_, splice)| splice)
        })
    }

    /// Make `view` the one whose selections editing and cursor movement use. The
    /// previous view's selections are kept and follow later edits.
    ///
    /// # Arguments
    ///
    /// * `view` - The view about to draw or handle input
    pub fn activate_view(&mut self, view: ViewId) {
        if view == self.active_view {
            return;
        }
        let restored = self
            .parked
            .iter()
            .position(|parked| parked.view == view)
            .map(|index| self.parked.swap_remove(index));
        self.parked.push(ParkedView {
            view: self.active_view,
            selections: std::mem::take(&mut self.selections),
            primary: self.primary,
        });
        self.active_view = view;
        match restored {
            Some(parked) => self.set_selections(parked.selections, parked.primary),
            None => self.set_selection(Selection::cursor(0)),
        }
    }

    /// Drop the kept selections of a closed view.
    ///
    /// # Arguments
    ///
    /// * `view` - The closed view
    pub fn forget_view(&mut self, view: ViewId) {
        self.parked.retain(|parked| parked.view != view);
    }

    /// Char index of the start of the word at or before `position` (Ctrl+Left).
    pub fn word_left(&self, position: usize) -> usize {
        let mut chars = self.rope.chars_at(position);
        let mut index = position;
        // Skip whitespace, then a run of one character class.
        let mut class = None;
        while let Some(character) = chars.prev() {
            let current = char_class(character);
            match class {
                None if current == CharClass::Space => {}
                None => class = Some(current),
                Some(run) if run != current => break,
                Some(_) => {}
            }
            index -= 1;
        }
        index
    }

    /// Char index of the end of the word at or after `position` (Ctrl+Right).
    pub fn word_right(&self, position: usize) -> usize {
        let mut index = position;
        let mut class = None;
        for character in self.rope.chars_at(position) {
            let current = char_class(character);
            match class {
                None if current == CharClass::Space => {}
                None => class = Some(current),
                Some(run) if run != current => break,
                Some(_) => {}
            }
            index += 1;
        }
        index
    }

    /// The word around `position` (double-click), or an empty range at it.
    pub fn word_at(&self, position: usize) -> Range<usize> {
        let class_at =
            |index: usize| (index < self.len_chars()).then(|| char_class(self.rope.char(index)));
        let Some(class) = class_at(position)
            .filter(|class| *class != CharClass::Space)
            .or_else(|| {
                position
                    .checked_sub(1)
                    .and_then(class_at)
                    .filter(|class| *class != CharClass::Space)
            })
        else {
            return position..position;
        };
        let mut start = position;
        while start > 0 && class_at(start - 1) == Some(class) {
            start -= 1;
        }
        let mut end = position;
        while class_at(end) == Some(class) {
            end += 1;
        }
        start..end
    }

    /// Every match of `query` as char ranges.
    ///
    /// # Arguments
    ///
    /// * `query` - Text to find
    /// * `case_sensitive` - Match letter case exactly
    pub fn find_all(&self, query: &str, case_sensitive: bool) -> Vec<Range<usize>> {
        if query.is_empty() {
            return Vec::new();
        }
        let text = self.text();
        let byte_matches: Vec<Range<usize>> = if case_sensitive {
            text.match_indices(query)
                .map(|(start, found)| start..start + found.len())
                .collect()
        } else {
            find_ignore_case(&text, query)
        };
        byte_matches
            .into_iter()
            .map(|range| self.rope.byte_to_char(range.start)..self.rope.byte_to_char(range.end))
            .collect()
    }

    /// Replace one char range of text in the buffer and return the change record.
    fn replace(&mut self, start: usize, end: usize, inserted: String) -> Change {
        let first_line = self.rope.char_to_line(start);
        let removed = self.rope.slice(start..end).to_string();
        self.rope.remove(start..end);
        self.rope.insert(start, &inserted);
        self.revision += 1;
        if self.splices.len() == SPLICE_LOG_LIMIT {
            self.splices.pop_front();
        }
        let splice = LineSplice {
            start: first_line,
            removed: line_count(&removed),
            inserted: line_count(&inserted),
        };
        self.splices.push_back((self.revision, splice));
        if !self.parked.is_empty() {
            let inserted_chars = inserted.chars().count();
            // Positions after the change shift; positions inside it move to its end.
            let map = |position: usize| match position {
                _ if position <= start => position,
                _ if position >= end => position - (end - start) + inserted_chars,
                _ => start + inserted_chars,
            };
            for selection in self
                .parked
                .iter_mut()
                .flat_map(|parked| &mut parked.selections)
            {
                *selection = Selection::new(map(selection.anchor), map(selection.head));
            }
        }
        Change {
            start,
            removed,
            inserted,
        }
    }

    fn record(&mut self, changes: Vec<Change>, before: Vec<Selection>, kind: EditKind) {
        let now = Instant::now();
        self.redo.clear();
        let after = self.selections.clone();
        if let Some(last) = self.undo.last_mut()
            && self.group_open
            && kind != EditKind::Other
            && last.kind == kind
            && now.duration_since(last.at) < UNDO_GROUP_WINDOW
        {
            last.changes.extend(changes);
            last.after = after;
            last.at = now;
        } else {
            self.undo.push(Transaction {
                changes,
                before,
                after,
                kind,
                at: now,
            });
        }
        self.group_open = kind != EditKind::Other;
    }

    fn restore(&mut self, selections: Vec<Selection>) {
        let primary = selections.len().saturating_sub(1).min(self.primary);
        self.set_selections(selections, primary);
    }

    /// Sort and merge overlapping selections, keeping track of the primary one.
    fn normalize(&mut self, primary_head: Option<usize>) {
        self.selections
            .sort_by_key(|selection| (selection.start(), selection.end()));
        let mut merged: Vec<Selection> = Vec::with_capacity(self.selections.len());
        for &selection in &self.selections {
            match merged.last_mut() {
                Some(last)
                    if selection.start() < last.end()
                        || (selection.start() == last.end()
                            && (selection.is_empty() || last.is_empty())) =>
                {
                    let (start, end) = (last.start(), last.end().max(selection.end()));
                    // Keep the direction of the earlier selection.
                    *last = if last.head >= last.anchor {
                        Selection::new(start, end)
                    } else {
                        Selection::new(end, start)
                    };
                }
                _ => merged.push(selection),
            }
        }
        self.primary = primary_head
            .and_then(|head| {
                merged
                    .iter()
                    .position(|selection| selection.start() <= head && head <= selection.end())
            })
            .unwrap_or(merged.len() - 1);
        self.selections = merged;
    }
}

/// Character classes for word movement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Space,
    Word,
    Punctuation,
}

fn char_class(character: char) -> CharClass {
    if character.is_whitespace() {
        CharClass::Space
    } else if character.is_alphanumeric() || character == '_' {
        CharClass::Word
    } else {
        CharClass::Punctuation
    }
}

/// Where `position` ends up after `edits` (sorted, in pre-edit positions). Text
/// inserted exactly at `position` pushes it right.
fn map_position(position: usize, edits: &[Edit]) -> usize {
    let mut shift = 0_isize;
    for edit in edits {
        let inserted = edit.text.chars().count();
        if edit.range.end <= position {
            shift += signed(inserted) - signed(edit.range.len());
        } else if edit.range.start < position {
            // Inside replaced text: clamp into the replacement.
            return offset(edit.range.start, shift) + inserted.min(position - edit.range.start);
        } else {
            break;
        }
    }
    offset(position, shift)
}

/// Join edits whose ranges overlap (e.g. two cursors deleting the same char).
fn merge_overlapping(mut edits: Vec<Edit>) -> Vec<Edit> {
    edits.sort_by_key(|edit| edit.range.start);
    let mut merged: Vec<Edit> = Vec::with_capacity(edits.len());
    for edit in edits {
        match merged.last_mut() {
            Some(last) if edit.range.start < last.range.end => {
                last.range.end = last.range.end.max(edit.range.end);
            }
            _ => merged.push(edit),
        }
    }
    merged
}

/// Byte ranges of case-insensitive matches.
fn find_ignore_case(text: &str, query: &str) -> Vec<Range<usize>> {
    if query.is_ascii() {
        // ASCII bytes never occur inside multi-byte UTF-8 sequences, so a byte-wise
        // comparison only ever matches on char boundaries.
        let needle = query.as_bytes();
        let haystack = text.as_bytes();
        let mut matches = Vec::new();
        let mut start = 0;
        while start + needle.len() <= haystack.len() {
            if haystack[start..start + needle.len()].eq_ignore_ascii_case(needle) {
                matches.push(start..start + needle.len());
                start += needle.len();
            } else {
                start += 1;
            }
        }
        return matches;
    }
    let needle: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut matches = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let mut matched = 0;
        let mut cursor = index;
        while matched < needle.len() && cursor < chars.len() {
            let lowered: Vec<char> = chars[cursor].1.to_lowercase().collect();
            if needle[matched..].starts_with(&lowered) {
                matched += lowered.len();
                cursor += 1;
            } else {
                break;
            }
        }
        if matched == needle.len() {
            let end = chars.get(cursor).map_or(text.len(), |&(byte, _)| byte);
            matches.push(chars[index].0..end);
            index = cursor;
        } else {
            index += 1;
        }
    }
    matches
}

fn trim_line_break(text: &str) -> &str {
    text.strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .or_else(|| text.strip_suffix('\r'))
        .unwrap_or(text)
}

/// Lines a piece of text spans (one more than its line breaks).
fn line_count(text: &str) -> usize {
    // '\r' alone and "\r\n" both end lines, as in ropey with `cr_lines`.
    let bytes = text.as_bytes();
    let mut lines = 1;
    for (index, &byte) in bytes.iter().enumerate() {
        if byte == b'\n' || (byte == b'\r' && bytes.get(index + 1) != Some(&b'\n')) {
            lines += 1;
        }
    }
    lines
}

/// `usize` to `isize`; buffer sizes are far below `isize::MAX`.
fn signed(value: usize) -> isize {
    isize::try_from(value).expect("buffer sizes fit in isize")
}

fn offset(position: usize, shift: isize) -> usize {
    position.saturating_add_signed(shift)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer_with_cursors(text: &str, cursors: &[usize]) -> EditBuffer {
        let mut buffer = EditBuffer::new(text);
        buffer.set_selections(cursors.iter().map(|&at| Selection::cursor(at)).collect(), 0);
        buffer
    }

    #[test]
    fn typing_at_several_cursors_and_undo_as_one_step() {
        let mut buffer = buffer_with_cursors("ab\ncd", &[1, 4]);

        buffer.insert("X", EditKind::Typing);
        buffer.insert("Y", EditKind::Typing);

        assert_eq!(buffer.text(), "aXYb\ncXYd");
        let heads: Vec<_> = buffer.selections().iter().map(|s| s.head).collect();
        assert_eq!(heads, [3, 8]);
        assert!(buffer.undo());
        assert_eq!(buffer.text(), "ab\ncd");
        assert_eq!(buffer.selections()[1], Selection::cursor(4));
        assert!(buffer.redo());
        assert_eq!(buffer.text(), "aXYb\ncXYd");
    }

    #[test]
    fn a_cursor_move_starts_a_new_undo_step() {
        let mut buffer = EditBuffer::new("");
        buffer.insert("a", EditKind::Typing);
        buffer.set_selection(Selection::cursor(0));
        buffer.insert("b", EditKind::Typing);

        buffer.undo();

        assert_eq!(buffer.text(), "a");
    }

    #[test]
    fn delete_merges_overlapping_ranges_and_words() {
        let mut buffer = buffer_with_cursors("abc", &[1, 2]);
        buffer.delete(false, false);
        assert_eq!(buffer.text(), "c");

        let mut words = EditBuffer::new("hello big  world");
        words.set_selection(Selection::cursor(16));
        words.delete(false, true);
        assert_eq!(words.text(), "hello big  ");
        words.set_selection(Selection::cursor(0));
        words.delete(true, true);
        assert_eq!(words.text(), " big  ");
    }

    #[test]
    fn multi_line_paste_spreads_over_matching_cursors() {
        let mut buffer = buffer_with_cursors("a\nb", &[1, 3]);

        buffer.insert("1\n2", EditKind::Other);

        assert_eq!(buffer.text(), "a1\nb2");
    }

    #[test]
    fn overlapping_selections_merge_and_primary_follows() {
        let mut buffer = EditBuffer::new("abcdef");

        buffer.set_selections(
            vec![
                Selection::new(0, 3),
                Selection::new(2, 5),
                Selection::cursor(6),
            ],
            1,
        );

        assert_eq!(
            buffer.selections(),
            [Selection::new(0, 5), Selection::cursor(6)]
        );
        assert_eq!(buffer.primary(), Selection::new(0, 5));
    }

    #[test]
    fn map_selections_moves_cursors_with_inserted_prefix() {
        let mut buffer = buffer_with_cursors("a\nb", &[0, 3]);

        buffer.apply(
            vec![Edit::new(0..0, "\t"), Edit::new(2..2, "\t")],
            After::MapSelections,
            EditKind::Other,
        );

        assert_eq!(buffer.text(), "\ta\n\tb");
        let heads: Vec<_> = buffer.selections().iter().map(|s| s.head).collect();
        assert_eq!(heads, [1, 5]);
    }

    #[test]
    fn find_all_handles_case_and_multibyte() {
        let buffer = EditBuffer::new("Café cafÉ CAFE");

        assert_eq!(buffer.find_all("café", false), [0..4, 5..9]);
        assert_eq!(buffer.find_all("CAFE", false), vec![10..14]);
        assert_eq!(buffer.find_all("caf", true), vec![5..8]);
    }

    #[test]
    fn line_helpers_and_splices() {
        let mut buffer = EditBuffer::new("one\r\ntwo\nthree");
        assert_eq!(buffer.len_lines(), 3);
        assert_eq!(buffer.line_text(0), "one");
        assert_eq!(buffer.line_end(1), 8);

        buffer.set_selection(Selection::new(5, 9));
        buffer.insert("x\ny\nz", EditKind::Other);

        assert_eq!(buffer.text(), "one\r\nx\ny\nzthree");
        assert_eq!(
            buffer.splices_since(0).unwrap().collect::<Vec<_>>(),
            [LineSplice {
                start: 1,
                removed: 2,
                inserted: 3
            }]
        );
        assert_eq!(buffer.splices_since(buffer.revision()).unwrap().count(), 0);
    }

    #[test]
    fn splice_log_is_bounded() {
        let mut buffer = EditBuffer::new("");
        for _ in 0..=SPLICE_LOG_LIMIT {
            buffer.insert("a", EditKind::Other);
        }

        assert!(buffer.splices_since(0).is_none());
        assert_eq!(buffer.splices_since(1).unwrap().count(), SPLICE_LOG_LIMIT);
    }

    #[test]
    fn views_keep_their_own_selections_through_edits() {
        let mut buffer = EditBuffer::new("hello world");
        buffer.set_selection(Selection::cursor(6));
        buffer.activate_view(ViewId(1));
        assert_eq!(buffer.primary(), Selection::cursor(0));

        buffer.insert("> ", EditKind::Typing);
        buffer.activate_view(ViewId(0));

        assert_eq!(buffer.text(), "> hello world");
        assert_eq!(buffer.primary(), Selection::cursor(8));
        buffer.activate_view(ViewId(1));
        assert_eq!(buffer.primary(), Selection::cursor(2));
        buffer.forget_view(ViewId(0));
        buffer.activate_view(ViewId(0));
        assert_eq!(buffer.primary(), Selection::cursor(0));
    }

    #[test]
    fn word_at_and_selected_lines() {
        let mut buffer = EditBuffer::new("foo bar_baz.\nnext");
        assert_eq!(buffer.word_at(5), 4..11);
        assert_eq!(buffer.word_at(3), 0..3);

        buffer.set_selections(vec![Selection::new(0, 13), Selection::cursor(15)], 0);

        assert_eq!(buffer.selected_lines(), [0, 1]);
    }

    #[test]
    fn replace_all_is_undoable() {
        let mut buffer = EditBuffer::new("mine");
        buffer.replace_all("theirs");

        assert_eq!(buffer.text(), "theirs");
        buffer.undo();
        assert_eq!(buffer.text(), "mine");
    }
}
