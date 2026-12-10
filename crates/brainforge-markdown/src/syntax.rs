//! Obsidian syntax rules shared by the metadata extractor and the document parser.

use std::ops::Range;

use serde::{Deserialize, Serialize};

/// Part of a note a link points into.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Subpath {
    /// `#Heading` (nested headings stay joined, e.g. `A#B`).
    Heading(String),
    /// `#^block-id`, stored without `^`.
    Block(String),
}

/// True for URLs with a scheme (`https:`, `mailto:`, `obsidian:`). Single letters
/// are Windows drive letters, not schemes.
pub(crate) fn is_external(dest: &str) -> bool {
    dest.split_once(':').is_some_and(|(scheme, _)| {
        scheme.len() > 1
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    })
}

/// Split `Note#Heading` / `Note#^block` into the path and its subpath.
pub(crate) fn split_subpath(dest: &str) -> (&str, Option<Subpath>) {
    let Some((target, sub)) = dest.split_once('#') else {
        return (dest.trim(), None);
    };
    let subpath = match sub.strip_prefix('^') {
        Some(block) if !block.is_empty() => Some(Subpath::Block(block.to_owned())),
        Some(_) => None,
        None if sub.is_empty() => None,
        None => Some(Subpath::Heading(sub.to_owned())),
    };
    (target.trim(), subpath)
}

/// True if the text event starting at `offset` in `source` begins with a
/// backslash-escaped character (`\#not-tag`). Escapes always start their own text event
/// (see `events`), so only the first character of an event can be escaped.
pub(crate) fn is_escaped(source: &str, offset: usize) -> bool {
    source[..offset].ends_with('\\')
}

/// Find `#tags` in body text: `#` at the start of a word, then letters, digits,
/// `_`, `-` or `/`, with at least one character that is not a digit.
///
/// Yields the byte range of each tag including `#`, and its name without `#`.
pub(crate) fn find_tags(
    text: &str,
    escaped_start: bool,
) -> impl Iterator<Item = (Range<usize>, &str)> {
    let mut previous: Option<char> = None;
    text.char_indices().filter_map(move |(index, character)| {
        let starts_word =
            previous.is_none_or(char::is_whitespace) && !(index == 0 && escaped_start);
        previous = Some(character);
        if character != '#' || !starts_word {
            return None;
        }
        let rest = &text[index + 1..];
        let end = rest.find(|c: char| !is_tag_char(c)).unwrap_or(rest.len());
        let name = &rest[..end];
        name.chars()
            .any(|c| !c.is_ascii_digit())
            .then(|| (index..index + 1 + end, name))
    })
}

fn is_tag_char(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '_' | '-' | '/')
}

/// A trailing ` ^block-id` at the end of a block's last text.
///
/// # Returns
///
/// The byte offset where the marker (and the whitespace before it) starts, and the ID
/// without `^`.
pub(crate) fn trailing_block_id(text: &str) -> Option<(usize, &str)> {
    let trimmed = text.trim_end();
    let caret = trimmed.rfind('^')?;
    let id = &trimmed[caret + 1..];
    let before = &trimmed[..caret];
    let valid = !id.is_empty()
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && before.chars().next_back().is_none_or(char::is_whitespace);
    valid.then(|| (before.trim_end().len(), id))
}

/// Unicode-aware case-insensitive comparison without allocating.
pub(crate) fn eq_ignore_case(left: &str, right: &str) -> bool {
    left.chars()
        .flat_map(char::to_lowercase)
        .eq(right.chars().flat_map(char::to_lowercase))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_tags_reports_ranges_and_names() {
        let text = "a #one b#no #2024 #x/y-z";

        let tags: Vec<_> = find_tags(text, false).collect();

        assert_eq!(tags, vec![(2..6, "one"), (18..24, "x/y-z")]);
        assert_eq!(find_tags("#esc #ok", true).count(), 1);
    }

    #[test]
    fn trailing_block_id_rules() {
        assert_eq!(trailing_block_id("text ^abc-1 "), Some((4, "abc-1")));
        assert_eq!(trailing_block_id("^solo"), Some((0, "solo")));
        assert_eq!(trailing_block_id("x^2"), None);
        assert_eq!(trailing_block_id("text ^bad_id"), None);
    }

    #[test]
    fn windows_drive_path_is_not_external() {
        assert!(!is_external("C:/notes/a.md"));
        assert!(is_external("obsidian://open"));
    }
}
