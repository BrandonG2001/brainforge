//! The `pulldown-cmark` event stream both parsers consume, with Obsidian `%%comments%%`
//! removed.
//!
//! Comments can span several blocks, so they cannot be found by looking at one text
//! event at a time. When a note contains `%%`, a first pass records where code and
//! math are (where `%%` is literal), the comment ranges are computed from the source,
//! and events inside them are dropped or trimmed. Notes without `%%` take a single pass.

use std::collections::VecDeque;
use std::iter::Peekable;
use std::ops::Range;

use pulldown_cmark::{CowStr, Event, Options, Parser, Tag};

/// Parser options matching the Markdown dialect Obsidian accepts. GitHub alert syntax
/// is left off: Obsidian callouts (custom types, titles, folding) are detected instead.
pub(crate) const PARSER_OPTIONS: Options = Options::ENABLE_WIKILINKS
    .union(Options::ENABLE_YAML_STYLE_METADATA_BLOCKS)
    .union(Options::ENABLE_TABLES)
    .union(Options::ENABLE_FOOTNOTES)
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_TASKLISTS)
    .union(Options::ENABLE_MATH);

/// Events of `text` with byte ranges, adjacent text merged and comments removed.
pub(crate) fn events(text: &str) -> impl Iterator<Item = (Event<'_>, Range<usize>)> {
    let merged = TextMerge {
        inner: Parser::new_ext(text, PARSER_OPTIONS)
            .into_offset_iter()
            .peekable(),
    };
    CommentFilter {
        inner: merged,
        text,
        comments: comment_ranges(text),
        pending: VecDeque::new(),
    }
}

/// Byte ranges of `%%comments%%` (delimiters included). An unclosed `%%` comments out
/// the rest of the note, as in Obsidian.
pub(crate) fn comment_ranges(text: &str) -> Vec<Range<usize>> {
    if !text.contains("%%") {
        return Vec::new();
    }
    let literal = literal_ranges(text);
    let mut comments = Vec::new();
    let mut open: Option<usize> = None;
    let mut search_from = 0;
    while let Some(found) = text[search_from..].find("%%") {
        let position = search_from + found;
        search_from = position + 2;
        if inside(&literal, position) {
            continue;
        }
        match open.take() {
            Some(start) => comments.push(start..position + 2),
            None => open = Some(position),
        }
    }
    if let Some(start) = open {
        comments.push(start..text.len());
    }
    comments
}

/// Sorted ranges where `%%` is literal text: code, math and frontmatter.
fn literal_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = Parser::new_ext(text, PARSER_OPTIONS)
        .into_offset_iter()
        .filter(|(event, _)| {
            matches!(
                event,
                Event::Code(_)
                    | Event::InlineMath(_)
                    | Event::DisplayMath(_)
                    | Event::Start(Tag::CodeBlock(_) | Tag::MetadataBlock(_))
            )
        })
        .map(|(_, range)| range)
        .collect();
    ranges.sort_unstable_by_key(|range| range.start);
    ranges
}

/// True if `position` falls in one of the sorted, non-overlapping `ranges`.
fn inside(ranges: &[Range<usize>], position: usize) -> bool {
    let after = ranges.partition_point(|range| range.start <= position);
    after > 0 && ranges[after - 1].contains(&position)
}

/// Drops events inside comments and trims text that is partly commented out.
/// Joins text events that touch in the source, so a tag, `==` or `^id` the parser split
/// is seen whole. Unlike `pulldown_cmark::TextMergeWithOffset`, it does not merge across
/// a gap: the backslash of an escape (`\#not-tag`) is a gap, so escaped text always
/// starts its own event and [`crate::syntax::is_escaped`] can recognize it.
struct TextMerge<I: Iterator> {
    /// `Peekable` adds a one-item lookahead to any iterator, like `more_itertools.peekable`.
    inner: Peekable<I>,
}

impl<'a, I: Iterator<Item = (Event<'a>, Range<usize>)>> Iterator for TextMerge<I> {
    type Item = (Event<'a>, Range<usize>);

    fn next(&mut self) -> Option<Self::Item> {
        let (event, mut range) = self.inner.next()?;
        let Event::Text(first) = event else {
            return Some((event, range));
        };
        let mut merged: Option<String> = None;
        while let Some((Event::Text(next), next_range)) = self.inner.peek() {
            if next_range.start != range.end {
                break;
            }
            // Only allocate once a second piece shows up; a lone event stays borrowed.
            merged
                .get_or_insert_with(|| first.to_string())
                .push_str(next);
            range.end = next_range.end;
            self.inner.next();
        }
        let text = merged.map_or(first, CowStr::from);
        Some((Event::Text(text), range))
    }
}

struct CommentFilter<'a, I> {
    inner: I,
    text: &'a str,
    comments: Vec<Range<usize>>,
    /// Text pieces left over when a comment splits one text event.
    pending: VecDeque<(Event<'a>, Range<usize>)>,
}

impl<'a, I: Iterator<Item = (Event<'a>, Range<usize>)>> Iterator for CommentFilter<'a, I> {
    type Item = (Event<'a>, Range<usize>);

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(piece) = self.pending.pop_front() {
            return Some(piece);
        }
        loop {
            let (event, range) = self.inner.next()?;
            if self.comments.is_empty() {
                return Some((event, range));
            }
            // First comment ending after this event starts; it is the only one that
            // can cover the event's start.
            let first = self
                .comments
                .partition_point(|comment| comment.end <= range.start);
            // Comments are sorted and disjoint, so those overlapping the event are a
            // contiguous run `first..last`.
            let last =
                first + self.comments[first..].partition_point(|comment| comment.start < range.end);
            if first == last {
                return Some((event, range));
            }
            // A block's range includes its line ending, so trailing whitespace does not
            // count when deciding whether a comment hides the whole event.
            let content_end = range.start + self.text[range.clone()].trim_end().len();
            let covered = &self.comments[first];
            if covered.start <= range.start && covered.end >= content_end {
                continue;
            }
            if !matches!(event, Event::Text(_)) {
                // Containers partly inside a comment are kept; their commented content
                // is removed event by event.
                return Some((event, range));
            }
            let mut position = range.start;
            for index in first..last {
                // Copy the bounds out so `self` is free for the mutable `push_piece` call.
                let (start, end) = (self.comments[index].start, self.comments[index].end);
                if start > position {
                    self.push_piece(position..start);
                }
                position = position.max(end);
            }
            if position < range.end {
                self.push_piece(position..range.end);
            }
            if let Some(piece) = self.pending.pop_front() {
                return Some(piece);
            }
        }
    }
}

impl<'a, I> CommentFilter<'a, I> {
    fn push_piece(&mut self, range: Range<usize>) {
        self.pending.push_back((
            Event::Text(CowStr::Borrowed(&self.text[range.clone()])),
            range,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(source: &str) -> Vec<String> {
        events(source)
            .filter_map(|(event, _)| match event {
                Event::Text(text) => Some(text.into_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn inline_comment_is_removed() {
        assert_eq!(texts("keep %%hide%% this"), vec!["keep ", " this"]);
    }

    #[test]
    fn comment_spanning_blocks_removes_whole_blocks() {
        let source = "one %%start\n\n# Hidden\n\nend%% two\n";

        let all = texts(source);

        assert_eq!(all, vec!["one ", " two"]);
        assert!(
            !events(source).any(|(event, _)| matches!(event, Event::Start(Tag::Heading { .. })))
        );
    }

    #[test]
    fn percent_signs_in_code_are_literal() {
        let source = "`%%` and\n\n```\n%%\n```\n\nafter %%x%%";

        let comments = comment_ranges(source);

        assert_eq!(comments.len(), 1);
        assert_eq!(&source[comments[0].clone()], "%%x%%");
    }

    #[test]
    fn unclosed_comment_runs_to_the_end() {
        assert_eq!(texts("visible %% rest\n\nmore"), vec!["visible "]);
    }

    #[test]
    fn no_comments_means_no_change() {
        assert!(comment_ranges("50% off").is_empty());
        assert_eq!(texts("a *b* c"), vec!["a ", "b", " c"]);
    }
}
