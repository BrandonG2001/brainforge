//! Find and replace across notes: plan the edits for a preview, then apply them.

use std::ops::Range;

use regex::{Regex, RegexBuilder};

use crate::query::ParseError;

/// How the find text is interpreted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FindOptions {
    /// The find text is a regular expression (`$1` in the replacement inserts groups).
    pub regex: bool,
    /// Upper and lower case must match.
    pub match_case: bool,
    /// Only whole words match.
    pub whole_word: bool,
}

/// One planned replacement in a note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replacement {
    /// Byte range replaced in the note.
    pub range: Range<usize>,
    /// The text put there.
    pub with: String,
    /// Zero-based line of the match.
    pub line: usize,
    /// The line before the change, for the preview.
    pub before: String,
    /// The line after this change alone, for the preview.
    pub after: String,
}

/// A compiled find pattern.
#[derive(Debug, Clone)]
pub struct Finder {
    regex: Regex,
    /// Literal replacements must not expand `$` groups.
    literal: bool,
}

impl Finder {
    /// Compile the find text.
    ///
    /// # Arguments
    ///
    /// * `find` - Text or regex to find (must not be empty)
    /// * `options` - Regex, case and whole-word options
    ///
    /// # Returns
    ///
    /// The finder, or `None` for empty find text
    ///
    /// # Errors
    ///
    /// Returns [`ParseError::InvalidRegex`] if the regex does not compile.
    pub fn new(find: &str, options: FindOptions) -> Result<Option<Self>, ParseError> {
        if find.is_empty() {
            return Ok(None);
        }
        let body = if options.regex {
            find.to_owned()
        } else {
            regex::escape(find)
        };
        let source = if options.whole_word {
            format!(r"\b(?:{body})\b")
        } else {
            body
        };
        let regex = RegexBuilder::new(&source)
            .case_insensitive(!options.match_case)
            .build()
            .map_err(|error| ParseError::InvalidRegex(error.to_string()))?;
        Ok(Some(Self {
            regex,
            literal: !options.regex,
        }))
    }

    /// Every replacement in `text`, in order.
    ///
    /// # Arguments
    ///
    /// * `text` - The note
    /// * `replace` - The replacement (`$1`, `${name}` insert groups of a regex)
    pub fn plan(&self, text: &str, replace: &str) -> Vec<Replacement> {
        let mut line = 0;
        let mut counted_to = 0;
        self.regex
            .captures_iter(text)
            .filter(|captures| captures.get(0).is_some_and(|found| !found.is_empty()))
            .filter_map(|captures| {
                let found = captures.get(0)?;
                let mut with = String::new();
                if self.literal {
                    with.push_str(replace);
                } else {
                    captures.expand(replace, &mut with);
                }
                // Count newlines incrementally: matches come in order.
                line += text[counted_to..found.start()].matches('\n').count();
                counted_to = found.start();
                let line_start = text[..found.start()].rfind('\n').map_or(0, |at| at + 1);
                let line_end = text[found.end()..]
                    .find('\n')
                    .map_or(text.len(), |at| found.end() + at);
                let before = text[line_start..line_end].trim_end_matches('\r');
                let after = format!(
                    "{}{with}{}",
                    &text[line_start..found.start()],
                    text[found.end()..line_end].trim_end_matches('\r')
                );
                Some(Replacement {
                    range: found.range(),
                    with,
                    line,
                    before: before.to_owned(),
                    after,
                })
            })
            .collect()
    }
}

/// Apply planned replacements to the text they were planned on.
///
/// # Arguments
///
/// * `text` - The note, unchanged since planning
/// * `replacements` - Non-overlapping replacements in order (a subset of a plan)
///
/// # Returns
///
/// The new text
pub fn apply(text: &str, replacements: &[Replacement]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for replacement in replacements {
        out.push_str(&text[copied..replacement.range.start]);
        out.push_str(&replacement.with);
        copied = replacement.range.end;
    }
    out.push_str(&text[copied..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_find_ignores_case_and_previews_each_line() {
        // Arrange
        let finder = Finder::new("cat", FindOptions::default())
            .expect("valid")
            .expect("non-empty");
        let text = "A cat.\r\nCATS and dogs\n";

        // Act
        let plan = finder.plan(text, "$1dog");

        // Assert
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[1].line, 1);
        assert_eq!(plan[0].before, "A cat.");
        assert_eq!(plan[0].after, "A $1dog.");
        assert_eq!(apply(text, &plan), "A $1dog.\r\n$1dogS and dogs\n");
    }

    #[test]
    fn regex_whole_word_and_case_options_apply() {
        // Arrange
        let options = FindOptions {
            regex: true,
            match_case: true,
            whole_word: true,
        };
        let finder = Finder::new(r"(\w+)@(\w+)", options)
            .expect("valid")
            .expect("non-empty");

        // Act
        let plan = finder.plan("me@home Me@Work", "$2 at $1");

        // Assert
        assert_eq!(apply("me@home Me@Work", &plan), "home at me Work at Me");
        assert!(Finder::new("", options).expect("valid").is_none());
        assert!(Finder::new("(", options).is_err());
    }

    #[test]
    fn applying_a_subset_keeps_the_rest() {
        // Arrange
        let finder = Finder::new("a", FindOptions::default())
            .expect("valid")
            .expect("non-empty");
        let plan = finder.plan("a a a", "b");

        // Act
        let text = apply("a a a", &plan[1..2]);

        // Assert
        assert_eq!(text, "a b a");
    }
}
