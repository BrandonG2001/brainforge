//! Exact evaluation of a query against one note, and match highlighting for snippets.

use std::cell::OnceCell;
use std::ops::Range;

use brainforge_markdown::{Frontmatter, PropertyValue, extract_metadata};
use regex::Regex;

use crate::query::{Field, Query, Unit};

/// Tags and properties of a note, as search sees them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NoteFacts {
    /// Lowercase tags, each nested tag also listed under its parents
    /// (`a/b` gives `a` and `a/b`).
    pub tags: Vec<String>,
    /// Lowercase property names with their values as text.
    pub properties: Vec<(String, String)>,
}

impl NoteFacts {
    /// Read the tags and properties of a note.
    ///
    /// # Arguments
    ///
    /// * `text` - The note's Markdown
    pub fn from_text(text: &str) -> Self {
        let metadata = extract_metadata(text);
        let mut tags = Vec::with_capacity(metadata.tags().len());
        for tag in metadata.tags() {
            let tag = tag.as_str().to_lowercase();
            // Every `/` marks a parent tag that also matches.
            tags.extend(tag.match_indices('/').map(|(at, _)| tag[..at].to_owned()));
            tags.push(tag);
        }
        tags.sort_unstable();
        tags.dedup();
        let properties = metadata
            .frontmatter()
            .map(|yaml| {
                Frontmatter::parse(yaml)
                    .properties()
                    .iter()
                    .map(|property| (property.key().to_lowercase(), value_text(property.value())))
                    .collect()
            })
            .unwrap_or_default();
        Self { tags, properties }
    }
}

/// A property value as searchable text.
fn value_text(value: &PropertyValue) -> String {
    match value {
        PropertyValue::Empty => String::new(),
        PropertyValue::Text(text) | PropertyValue::Date(text) | PropertyValue::DateTime(text) => {
            text.clone()
        }
        PropertyValue::List(items) => items.join(", "),
        PropertyValue::Number(number) => number.to_string(),
        PropertyValue::Checkbox(checked) => checked.to_string(),
    }
}

/// A note being tested: its path, and its text and facts when they are needed.
#[derive(Debug)]
pub struct Subject<'a> {
    path: &'a str,
    text: &'a str,
    /// Built on first use; `OnceCell` lets `&self` methods fill it lazily.
    facts: OnceCell<NoteFacts>,
}

impl<'a> Subject<'a> {
    /// A note to test.
    ///
    /// # Arguments
    ///
    /// * `path` - Vault-relative path, e.g. `folder/Note.md`
    /// * `text` - Its contents (empty when the query does not look at text)
    pub fn new(path: &'a str, text: &'a str) -> Self {
        Self {
            path,
            text,
            facts: OnceCell::new(),
        }
    }

    /// The file name with its extension.
    fn file_name(&self) -> &str {
        self.path
            .rsplit_once('/')
            .map_or(self.path, |(_, name)| name)
    }

    /// The file name without its extension (what plain terms match, like the index).
    fn stem(&self) -> &str {
        let name = self.file_name();
        name.rsplit_once('.').map_or(name, |(stem, _)| stem)
    }

    fn facts(&self) -> &NoteFacts {
        self.facts.get_or_init(|| NoteFacts::from_text(self.text))
    }

    /// True if the note matches `query`.
    pub fn matches(&self, query: &Query) -> bool {
        self.test(query, None)
    }

    /// Test `query` against the whole note, or against `unit` text inside it.
    fn test(&self, query: &Query, unit: Option<&str>) -> bool {
        match query {
            Query::And(parts) => parts.iter().all(|part| self.test(part, unit)),
            Query::Or(parts) => parts.iter().any(|part| self.test(part, unit)),
            Query::Not(inner) => !self.test(inner, unit),
            Query::Match { field, pattern } => match field {
                Field::Any => match unit {
                    Some(text) => pattern.is_match(text),
                    None => pattern.is_match(self.stem()) || pattern.is_match(self.text),
                },
                Field::Content => pattern.is_match(unit.unwrap_or(self.text)),
                Field::File => pattern.is_match(self.file_name()),
                Field::Path => pattern.is_match(self.path),
            },
            Query::Within { unit: kind, query } => {
                units(unit.unwrap_or(self.text), *kind).any(|piece| self.test(query, Some(piece)))
            }
            Query::Tag(tag) => match unit {
                Some(text) => tag.regex().is_match(text),
                None => self
                    .facts()
                    .tags
                    .binary_search_by(|known| known.as_str().cmp(tag.name()))
                    .is_ok(),
            },
            Query::Property { key, value } => self
                .facts()
                .properties
                .iter()
                .filter(|(name, _)| name == key)
                .any(|(_, text)| {
                    value
                        .as_ref()
                        .is_none_or(|value| self.test(value, Some(text)))
                }),
        }
    }
}

/// True if evaluating `query` reads the note's text (not just its path).
pub fn needs_text(query: &Query) -> bool {
    match query {
        Query::And(parts) | Query::Or(parts) => parts.iter().any(needs_text),
        Query::Not(inner) => needs_text(inner),
        Query::Match { field, .. } => matches!(field, Field::Any | Field::Content),
        Query::Within { .. } | Query::Tag(_) | Query::Property { .. } => true,
    }
}

/// Byte ranges of the lines of `text`, without line endings.
fn line_ranges(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut start = 0;
    // `split_inclusive` keeps each `\n`, so offsets add up exactly.
    text.split_inclusive('\n').map(move |line| {
        let range = start..start + line.trim_end_matches(['\n', '\r']).len();
        start += line.len();
        range
    })
}

/// The task status character of a list item line (`- [x] ...` gives `'x'`).
fn task_status(line: &str) -> Option<char> {
    let item = line.trim_start();
    let rest = item.strip_prefix(['-', '*', '+']).or_else(|| {
        let digits = item.len()
            - item
                .trim_start_matches(|char: char| char.is_ascii_digit())
                .len();
        (digits > 0)
            .then(|| item[digits..].strip_prefix(['.', ')']))
            .flatten()
    })?;
    let mut chars = rest.strip_prefix(' ')?.trim_start().chars();
    match (chars.next(), chars.next(), chars.next()) {
        (Some('['), Some(status), Some(']')) => Some(status),
        _ => None,
    }
}

/// True if `line` is an ATX heading (`# Title`).
fn is_heading(line: &str) -> bool {
    let hashes = line.len() - line.trim_start_matches('#').len();
    (1..=6).contains(&hashes)
        && line[hashes..]
            .chars()
            .next()
            .is_none_or(char::is_whitespace)
}

/// The pieces of `text` that a unit operator tests one at a time.
fn units(text: &str, unit: Unit) -> Box<dyn Iterator<Item = &str> + '_> {
    let lines = line_ranges(text).map(move |range| &text[range]);
    match unit {
        Unit::Line => Box::new(lines),
        Unit::Task => Box::new(lines.filter(|line| task_status(line).is_some())),
        Unit::TaskTodo => Box::new(lines.filter(|line| task_status(line) == Some(' '))),
        Unit::TaskDone => {
            Box::new(lines.filter(|line| task_status(line).is_some_and(|status| status != ' ')))
        }
        Unit::Block => Box::new(groups(text, |line| line.trim().is_empty(), false)),
        Unit::Section => Box::new(groups(text, is_heading, true)),
    }
}

/// Split `text` into runs of lines at `boundary` lines. A boundary line either starts
/// the next run (`keep`, as headings do) or is dropped (blank lines between blocks).
fn groups(
    text: &str,
    boundary: impl Fn(&str) -> bool + 'static,
    keep: bool,
) -> impl Iterator<Item = &str> + '_ {
    let mut lines = line_ranges(text).peekable();
    std::iter::from_fn(move || {
        loop {
            let first = lines.next()?;
            if !keep && boundary(&text[first.clone()]) {
                continue;
            }
            let mut end = first.end;
            while let Some(next) = lines.next_if(|next| !boundary(&text[next.clone()])) {
                end = next.end;
            }
            return Some(&text[first.start..end]);
        }
    })
}

/// A line of a note with highlighted matches, for showing in results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineMatch {
    /// Zero-based line number.
    pub line: usize,
    /// The line, or a window around its first match when it is long.
    pub text: String,
    /// Byte ranges of matches within `text`.
    pub ranges: Vec<Range<usize>>,
}

/// Longest snippet shown for one line, in bytes (lines are cut around the first match).
const SNIPPET_BYTES: usize = 240;
/// Bytes kept before the first match when a line is cut.
const SNIPPET_LEAD: usize = 60;

/// Lines of `text` containing a highlight, up to `limit` of them.
///
/// # Arguments
///
/// * `highlights` - Patterns to mark (see [`Query::highlights`])
/// * `text` - The note
/// * `limit` - Most lines returned
///
/// # Returns
///
/// Matching lines in order, each with its matched ranges
pub fn line_matches(highlights: &[Regex], text: &str, limit: usize) -> Vec<LineMatch> {
    if highlights.is_empty() {
        return Vec::new();
    }
    line_ranges(text)
        .enumerate()
        .filter_map(|(number, range)| {
            let line = &text[range];
            let mut ranges: Vec<Range<usize>> = highlights
                .iter()
                .flat_map(|regex| regex.find_iter(line).map(|found| found.range()))
                .filter(|found| !found.is_empty())
                .collect();
            if ranges.is_empty() {
                return None;
            }
            ranges.sort_unstable_by_key(|found| found.start);
            // Merge overlapping matches of different patterns.
            ranges.dedup_by(|later, earlier| {
                let overlaps = later.start <= earlier.end;
                if overlaps {
                    earlier.end = earlier.end.max(later.end);
                }
                overlaps
            });
            Some(snippet(number, line, ranges))
        })
        .take(limit)
        .collect()
}

/// Cut a long line to a window around its first match.
fn snippet(line: usize, text: &str, ranges: Vec<Range<usize>>) -> LineMatch {
    if text.len() <= SNIPPET_BYTES {
        return LineMatch {
            line,
            text: text.to_owned(),
            ranges,
        };
    }
    let floor = |mut at: usize| {
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        at
    };
    let start = floor(ranges[0].start.saturating_sub(SNIPPET_LEAD));
    let end = floor((start + SNIPPET_BYTES).min(text.len()));
    let ranges = ranges
        .into_iter()
        .filter(|found| found.start >= start && found.end <= end)
        .map(|found| found.start - start..found.end - start)
        .collect();
    LineMatch {
        line,
        text: text[start..end].to_owned(),
        ranges,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(text: &str) -> Query {
        Query::parse(text)
            .expect("valid query")
            .expect("non-empty query")
    }

    const NOTE: &str = "---\nstatus: In progress\ntags: [work/q4]\n---\n# Plan\nShip the alpha release.\n\n- [ ] write docs\n- [x] fix bug #urgent\n\n## Later\nBeta ideas and more ideas\n";

    #[test]
    fn notes_match_words_fields_tags_and_properties() {
        // Arrange
        let note = Subject::new("Projects/Plan.md", NOTE);

        // Assert
        assert!(note.matches(&query("ship alpha")));
        assert!(note.matches(&query("plan -gamma")));
        assert!(!note.matches(&query("ship gamma")));
        assert!(note.matches(&query("file:plan path:projects")));
        assert!(!note.matches(&query("file:projects")));
        assert!(note.matches(&query("tag:#work tag:work/q4 #urgent")));
        assert!(!note.matches(&query("tag:q4")));
        assert!(note.matches(&query("[status] [status:progress]")));
        assert!(!note.matches(&query("[status:done] OR [owner]")));
    }

    #[test]
    fn unit_operators_need_all_terms_in_one_unit() {
        // Arrange
        let note = Subject::new("Plan.md", NOTE);

        // Assert
        assert!(note.matches(&query("line:(ship alpha)")));
        assert!(!note.matches(&query("line:(ship docs)")));
        assert!(note.matches(&query("block:(docs bug)")));
        assert!(!note.matches(&query("block:(alpha docs)")));
        assert!(note.matches(&query("section:(beta ideas)")));
        assert!(!note.matches(&query("section:(ship beta)")));
        assert!(note.matches(&query("task-todo:docs task-done:(bug #urgent)")));
        assert!(!note.matches(&query("task-done:docs")));
        assert!(!note.matches(&query("task:ship")));
    }

    #[test]
    fn facts_list_parent_tags_and_property_text() {
        // Act
        let facts = NoteFacts::from_text(NOTE);

        // Assert
        assert_eq!(facts.tags, ["urgent", "work", "work/q4"]);
        assert!(
            facts
                .properties
                .contains(&("status".to_owned(), "In progress".to_owned()))
        );
    }

    #[test]
    fn line_matches_mark_each_hit_and_cut_long_lines() {
        // Arrange
        let highlights = query("idea beta").highlights();
        let long = format!("{}idea{}", "x ".repeat(200), " y".repeat(200));

        // Act
        let lines = line_matches(&highlights, NOTE, 10);
        let cut = line_matches(&highlights, &long, 10);

        // Assert
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].line, 11);
        assert_eq!(lines[0].ranges, [0..4, 5..9, 20..24]);
        assert!(cut[0].text.len() <= SNIPPET_BYTES);
        assert_eq!(&cut[0].text[cut[0].ranges[0].clone()], "idea");
    }

    #[test]
    fn path_only_queries_do_not_need_text() {
        assert!(!needs_text(&query("file:a OR path:b")));
        assert!(needs_text(&query("file:a word")));
    }
}
