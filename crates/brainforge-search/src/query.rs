//! The search query language, compatible with Obsidian's.
//!
//! | Syntax | Meaning |
//! | --- | --- |
//! | `meet notes` | Both words, each matching at a word start (`meet` finds "meeting") |
//! | `"exact phrase"` | The phrase, starting at a word start |
//! | `/regex/` | A regular expression |
//! | `a OR b`, `-a`, `(a b)` | Either, not, grouping (space means AND) |
//! | `file:`, `path:`, `content:` | Match only the file name, the path, or the text |
//! | `tag:#work`, `#work` | Notes tagged `work` or a nested `work/...` tag |
//! | `line:`, `block:`, `section:` | All terms in one line, paragraph or heading section |
//! | `task:`, `task-todo:`, `task-done:` | All terms in one task (any, open, done) |
//! | `[status]`, `[status:done]` | Notes with the property, or whose value matches |
//!
//! Matching ignores case. Operators apply to the term or parenthesized group after them.

use regex::{Regex, RegexBuilder};
use thiserror::Error;

/// Why a query could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ParseError {
    /// A `(` or `[` without its closing bracket.
    #[error("missing closing `{0}`")]
    Unclosed(char),
    /// A `)` or `]` without an opening one.
    #[error("unexpected `{0}`")]
    Unexpected(char),
    /// A `"` without its closing quote.
    #[error("missing closing quote")]
    UnclosedQuote,
    /// A `/` regex without its closing `/`.
    #[error("missing closing `/` in regex")]
    UnclosedRegex,
    /// The regex is not valid.
    #[error("invalid regex: {0}")]
    InvalidRegex(String),
    /// An operator such as `-` or `line:` with nothing after it.
    #[error("`{0}` needs a term after it")]
    MissingOperand(String),
}

/// Which text of a note a pattern is matched against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    /// The file name or the content (plain terms).
    Any,
    /// The note's text (`content:`).
    Content,
    /// The file name with its extension (`file:`).
    File,
    /// The vault-relative path (`path:`).
    Path,
}

/// The pieces of a note that `line:`-style operators look inside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    /// One line.
    Line,
    /// One paragraph or other block, separated by blank lines.
    Block,
    /// A heading and the text up to the next heading.
    Section,
    /// A task list item, open or done.
    Task,
    /// An open task (`- [ ]`).
    TaskTodo,
    /// A done task (any status other than a space).
    TaskDone,
}

/// How a pattern was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatternKind {
    /// A bare word: matches where a word starts with it.
    Word,
    /// A quoted phrase: matches where a word starts with it.
    Phrase,
    /// A `/regex/`.
    Regex,
}

/// A word, phrase or regex, compiled for case-insensitive matching.
#[derive(Debug, Clone)]
pub struct Pattern {
    kind: PatternKind,
    /// The word or phrase in lowercase, or the regex source.
    text: String,
    regex: Regex,
}

impl PartialEq for Pattern {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind && self.text == other.text
    }
}

impl Pattern {
    /// Compile a pattern.
    ///
    /// # Arguments
    ///
    /// * `kind` - How it was written
    /// * `text` - The word, the phrase without quotes, or the regex without slashes
    ///
    /// # Errors
    ///
    /// Returns [`ParseError::InvalidRegex`] if a regex does not compile.
    pub fn new(kind: PatternKind, text: &str) -> Result<Self, ParseError> {
        let source = match kind {
            PatternKind::Regex => text.to_owned(),
            PatternKind::Word | PatternKind::Phrase => {
                // `\b` anchors the match to a word start when the text starts with a
                // word character; "#tag" or "-x" match wherever they appear.
                let anchor = text
                    .chars()
                    .next()
                    .is_some_and(|first| first.is_alphanumeric() || first == '_');
                format!("{}{}", if anchor { r"\b" } else { "" }, regex::escape(text))
            }
        };
        let regex = RegexBuilder::new(&source)
            .case_insensitive(true)
            .build()
            .map_err(|error| ParseError::InvalidRegex(error.to_string()))?;
        let text = match kind {
            PatternKind::Regex => text.to_owned(),
            PatternKind::Word | PatternKind::Phrase => text.to_lowercase(),
        };
        Ok(Self { kind, text, regex })
    }

    /// How it was written.
    pub fn kind(&self) -> PatternKind {
        self.kind
    }

    /// The lowercase word or phrase, or the regex source.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The compiled matcher (case-insensitive).
    pub fn regex(&self) -> &Regex {
        &self.regex
    }

    /// True if `haystack` contains a match.
    pub fn is_match(&self, haystack: &str) -> bool {
        self.regex.is_match(haystack)
    }
}

/// A tag to find, with its matcher for text.
#[derive(Debug, Clone)]
pub struct TagPattern {
    /// Lowercase, without `#`, e.g. `work/sub`.
    name: String,
    /// Finds `#name` or `#name/...` in text.
    regex: Regex,
}

impl PartialEq for TagPattern {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl TagPattern {
    /// A tag query.
    ///
    /// # Arguments
    ///
    /// * `name` - The tag with or without `#` (case is ignored)
    ///
    /// # Errors
    ///
    /// Returns [`ParseError::MissingOperand`] for an empty tag.
    pub fn new(name: &str) -> Result<Self, ParseError> {
        let name = name.trim_start_matches('#').to_lowercase();
        if name.is_empty() {
            return Err(ParseError::MissingOperand("tag:".to_owned()));
        }
        let regex = RegexBuilder::new(&format!(r"#{}(?:/|\b|$)", regex::escape(&name)))
            .case_insensitive(true)
            .build()
            .map_err(|error| ParseError::InvalidRegex(error.to_string()))?;
        Ok(Self { name, regex })
    }

    /// The tag, lowercase, without `#`.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Finds the tag (or a nested one) in text.
    pub fn regex(&self) -> &Regex {
        &self.regex
    }
}

/// A parsed query.
#[derive(Debug, Clone, PartialEq)]
pub enum Query {
    /// Every part matches.
    And(Vec<Query>),
    /// At least one part matches.
    Or(Vec<Query>),
    /// The part does not match.
    Not(Box<Query>),
    /// A pattern found in a field.
    Match {
        /// Where to look.
        field: Field,
        /// What to find.
        pattern: Pattern,
    },
    /// The inner query matches within a single unit (line, block, section or task).
    Within {
        /// The unit.
        unit: Unit,
        /// The query every unit is tested against.
        query: Box<Query>,
    },
    /// The note has the tag or a tag nested under it.
    Tag(TagPattern),
    /// The note has the property (lowercase key); with `value`, a value matches it.
    Property {
        /// Property name, lowercase.
        key: String,
        /// Query matched against the property's value.
        value: Option<Box<Query>>,
    },
}

impl Query {
    /// Parse a query.
    ///
    /// # Arguments
    ///
    /// * `text` - What the user typed
    ///
    /// # Returns
    ///
    /// The query, or `None` if `text` has no terms
    ///
    /// # Errors
    ///
    /// Returns a [`ParseError`] for unbalanced brackets or quotes, invalid regexes and
    /// operators without a term.
    ///
    /// # Examples
    ///
    /// ```
    /// use brainforge_search::{Field, Query};
    ///
    /// let query = Query::parse("tag:#work -done").unwrap().unwrap();
    /// assert!(matches!(query, Query::And(ref parts) if parts.len() == 2));
    /// assert!(Query::parse("   ").unwrap().is_none());
    /// ```
    pub fn parse(text: &str) -> Result<Option<Self>, ParseError> {
        let mut parser = Parser { text, at: 0 };
        let query = parser.or(None)?;
        match parser.peek() {
            None => Ok(query),
            Some(close) => Err(ParseError::Unexpected(close)),
        }
    }

    /// The positive patterns and tags, for highlighting matches.
    ///
    /// # Returns
    ///
    /// Every pattern not under a `-` (tags as `#tag` regexes)
    pub fn highlights(&self) -> Vec<Regex> {
        let mut found = Vec::new();
        self.collect_highlights(&mut found);
        found
    }

    fn collect_highlights(&self, found: &mut Vec<Regex>) {
        match self {
            Self::And(parts) | Self::Or(parts) => {
                parts.iter().for_each(|part| part.collect_highlights(found));
            }
            Self::Not(_) | Self::Property { .. } => {}
            Self::Match { field, pattern } => {
                if matches!(field, Field::Any | Field::Content) {
                    found.push(pattern.regex().clone());
                }
            }
            Self::Within { query, .. } => query.collect_highlights(found),
            Self::Tag(tag) => found.push(tag.regex().clone()),
        }
    }

    /// Apply `field` to every plain (`Any`) match inside, as `file:(a b)` does.
    fn in_field(self, field: Field) -> Self {
        match self {
            Self::And(parts) => {
                Self::And(parts.into_iter().map(|part| part.in_field(field)).collect())
            }
            Self::Or(parts) => {
                Self::Or(parts.into_iter().map(|part| part.in_field(field)).collect())
            }
            Self::Not(inner) => Self::Not(Box::new(inner.in_field(field))),
            Self::Match {
                field: Field::Any,
                pattern,
            } => Self::Match { field, pattern },
            other => other,
        }
    }
}

/// Characters that end a bare word.
fn ends_word(char: char) -> bool {
    char.is_whitespace() || matches!(char, '(' | ')' | '[' | ']' | '"')
}

/// The prefix operators and what they build.
#[derive(Debug, Clone, Copy)]
enum Operator {
    Field(Field),
    Within(Unit),
    Tag,
}

const OPERATORS: [(&str, Operator); 10] = [
    ("file:", Operator::Field(Field::File)),
    ("path:", Operator::Field(Field::Path)),
    ("content:", Operator::Field(Field::Content)),
    ("tag:", Operator::Tag),
    ("line:", Operator::Within(Unit::Line)),
    ("block:", Operator::Within(Unit::Block)),
    ("section:", Operator::Within(Unit::Section)),
    ("task:", Operator::Within(Unit::Task)),
    ("task-todo:", Operator::Within(Unit::TaskTodo)),
    ("task-done:", Operator::Within(Unit::TaskDone)),
];

/// A recursive-descent parser over the query text.
struct Parser<'a> {
    text: &'a str,
    /// Byte offset of the next unread character.
    at: usize,
}

// `'a` ties returned slices to the query text rather than to the parser, so the parser
// can advance while a slice is still in use.
impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    fn skip_space(&mut self) {
        let trimmed = self.rest().trim_start();
        self.at = self.text.len() - trimmed.len();
    }

    /// The next non-space character, without consuming it.
    fn peek(&mut self) -> Option<char> {
        self.skip_space();
        self.rest().chars().next()
    }

    /// `and ("OR" and)*`, stopping before `close`.
    fn or(&mut self, close: Option<char>) -> Result<Option<Query>, ParseError> {
        let mut parts = Vec::new();
        loop {
            if let Some(part) = self.and(close)? {
                parts.push(part);
            }
            if !self.take_or() {
                break;
            }
        }
        Ok(match parts.len() {
            0 => None,
            1 => parts.pop(),
            _ => Some(Query::Or(parts)),
        })
    }

    /// True if an `OR` keyword is next (after spaces were skipped).
    fn at_or(&self) -> bool {
        let rest = self.rest();
        rest.starts_with("OR")
            && rest[2..]
                .chars()
                .next()
                .is_none_or(|after| after.is_whitespace() || after == '(')
    }

    /// Consume an `OR` keyword if one is next.
    fn take_or(&mut self) -> bool {
        self.skip_space();
        let is_or = self.at_or();
        if is_or {
            self.at += 2;
        }
        is_or
    }

    /// Terms side by side, all required.
    fn and(&mut self, close: Option<char>) -> Result<Option<Query>, ParseError> {
        let mut parts = Vec::new();
        loop {
            match self.peek() {
                None => break,
                Some(next) if Some(next) == close => break,
                Some(next @ (')' | ']')) => return Err(ParseError::Unexpected(next)),
                Some(_) => {}
            }
            if self.at_or() {
                break;
            }
            parts.push(self.unary()?);
        }
        Ok(match parts.len() {
            0 => None,
            1 => parts.pop(),
            _ => Some(Query::And(parts)),
        })
    }

    /// `-term` or a term.
    fn unary(&mut self) -> Result<Query, ParseError> {
        if self.rest().starts_with('-') {
            self.at += 1;
            if self.rest().chars().next().is_none_or(char::is_whitespace) {
                return Err(ParseError::MissingOperand("-".to_owned()));
            }
            return Ok(Query::Not(Box::new(self.unary()?)));
        }
        let lower = self.rest().to_ascii_lowercase();
        if let Some((name, operator)) = OPERATORS.iter().find(|(name, _)| lower.starts_with(name)) {
            self.at += name.len();
            return self.operand(name, *operator);
        }
        self.primary()
    }

    /// The term after an operator.
    fn operand(&mut self, name: &str, operator: Operator) -> Result<Query, ParseError> {
        if self.rest().chars().next().is_none_or(char::is_whitespace) {
            return Err(ParseError::MissingOperand(name.to_owned()));
        }
        match operator {
            Operator::Tag => Ok(Query::Tag(TagPattern::new(self.word())?)),
            Operator::Field(field) => Ok(self.primary()?.in_field(field)),
            Operator::Within(unit) => Ok(Query::Within {
                unit,
                query: Box::new(self.primary()?),
            }),
        }
    }

    /// A group, property, phrase, regex or word.
    fn primary(&mut self) -> Result<Query, ParseError> {
        let rest = self.rest();
        if rest.starts_with('(') {
            self.at += 1;
            let inner = self.or(Some(')'))?;
            if self.peek() != Some(')') {
                return Err(ParseError::Unclosed(')'));
            }
            self.at += 1;
            return inner.ok_or_else(|| ParseError::MissingOperand("()".to_owned()));
        }
        if rest.starts_with('[') {
            return self.property();
        }
        if let Some(quoted) = rest.strip_prefix('"') {
            let end = quoted.find('"').ok_or(ParseError::UnclosedQuote)?;
            let phrase = &quoted[..end];
            self.at += end + 2;
            return Ok(Query::Match {
                field: Field::Any,
                pattern: Pattern::new(PatternKind::Phrase, phrase)?,
            });
        }
        if let Some(body) = rest.strip_prefix('/')
            && let Some(end) = closing_slash(body)
        {
            let source = body[..end].replace(r"\/", "/");
            self.at += end + 2;
            return Ok(Query::Match {
                field: Field::Any,
                pattern: Pattern::new(PatternKind::Regex, &source)?,
            });
        }
        if rest.starts_with('/') && rest.len() > 1 && !rest[1..].starts_with(char::is_whitespace) {
            return Err(ParseError::UnclosedRegex);
        }
        let word = self.word();
        if word.len() > 1 && word.starts_with('#') {
            return Ok(Query::Tag(TagPattern::new(word)?));
        }
        Ok(Query::Match {
            field: Field::Any,
            pattern: Pattern::new(PatternKind::Word, word)?,
        })
    }

    /// `[key]` or `[key:value]`.
    fn property(&mut self) -> Result<Query, ParseError> {
        self.at += 1;
        let rest = self.rest();
        let key_end = rest.find([':', ']']).ok_or(ParseError::Unclosed(']'))?;
        let key = rest[..key_end].trim().to_lowercase();
        if key.is_empty() {
            return Err(ParseError::MissingOperand("[]".to_owned()));
        }
        self.at += key_end;
        let value = if self.rest().starts_with(':') {
            self.at += 1;
            self.or(Some(']'))?.map(Box::new)
        } else {
            None
        };
        if self.peek() != Some(']') {
            return Err(ParseError::Unclosed(']'));
        }
        self.at += 1;
        Ok(Query::Property { key, value })
    }

    /// A run of characters up to a space or bracket.
    fn word(&mut self) -> &'a str {
        let rest = self.rest();
        let end = rest.find(ends_word).unwrap_or(rest.len());
        self.at += end;
        &rest[..end]
    }
}

/// Byte offset of the `/` closing a regex body (escaped `\/` does not close it).
fn closing_slash(body: &str) -> Option<usize> {
    let mut escaped = false;
    for (at, char) in body.char_indices() {
        match char {
            '\\' if !escaped => escaped = true,
            '/' if !escaped => return Some(at),
            _ => escaped = false,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Query {
        Query::parse(text)
            .expect("valid query")
            .expect("non-empty query")
    }

    fn word(field: Field, text: &str) -> Query {
        Query::Match {
            field,
            pattern: Pattern::new(PatternKind::Word, text).expect("valid word"),
        }
    }

    #[test]
    fn words_are_and_ed_and_or_binds_looser() {
        // Arrange
        let text = "alpha beta OR gamma";

        // Act
        let query = parse(text);

        // Assert
        assert_eq!(
            query,
            Query::Or(vec![
                Query::And(vec![word(Field::Any, "alpha"), word(Field::Any, "beta")]),
                word(Field::Any, "gamma"),
            ])
        );
    }

    #[test]
    fn operators_apply_to_terms_and_groups() {
        // Act
        let query = parse("file:(a -b) tag:#Work/Sub #idea line:(x y) [status:done] [due]");

        // Assert
        let Query::And(parts) = query else {
            panic!("expected AND");
        };
        assert_eq!(
            parts[0],
            Query::And(vec![
                word(Field::File, "a"),
                Query::Not(Box::new(word(Field::File, "b")))
            ])
        );
        assert_eq!(
            parts[1],
            Query::Tag(TagPattern::new("work/sub").expect("valid tag"))
        );
        assert_eq!(
            parts[2],
            Query::Tag(TagPattern::new("#IDEA").expect("valid tag"))
        );
        assert!(matches!(
            parts[3],
            Query::Within {
                unit: Unit::Line,
                ..
            }
        ));
        assert_eq!(
            parts[4],
            Query::Property {
                key: "status".to_owned(),
                value: Some(Box::new(word(Field::Any, "done"))),
            }
        );
        assert_eq!(
            parts[5],
            Query::Property {
                key: "due".to_owned(),
                value: None
            }
        );
    }

    #[test]
    fn phrases_and_regexes_match_case_insensitively() {
        // Act
        let phrase = parse("\"Quick Brown\"");
        let regex = parse(r"/fo+\/bar/");

        // Assert
        let Query::Match { pattern, .. } = phrase else {
            panic!("expected a match");
        };
        assert_eq!(pattern.kind(), PatternKind::Phrase);
        assert!(pattern.is_match("the QUICK brown fox"));
        assert!(!pattern.is_match("aquick brown"));
        let Query::Match { pattern, .. } = regex else {
            panic!("expected a match");
        };
        assert!(pattern.is_match("FOOO/bar"));
    }

    #[test]
    fn words_match_at_word_starts_only() {
        // Arrange
        let pattern = Pattern::new(PatternKind::Word, "meet").expect("valid word");

        // Assert
        assert!(pattern.is_match("Meeting notes"));
        assert!(!pattern.is_match("unmeetable"));
    }

    #[test]
    fn malformed_queries_are_reported() {
        assert_eq!(Query::parse("(a b"), Err(ParseError::Unclosed(')')));
        assert_eq!(Query::parse("a )"), Err(ParseError::Unexpected(')')));
        assert_eq!(Query::parse("\"open"), Err(ParseError::UnclosedQuote));
        assert_eq!(Query::parse("/abc"), Err(ParseError::UnclosedRegex));
        assert!(matches!(
            Query::parse("/(/"),
            Err(ParseError::InvalidRegex(_))
        ));
        assert_eq!(
            Query::parse("line: x"),
            Err(ParseError::MissingOperand("line:".to_owned()))
        );
        assert_eq!(Query::parse(""), Ok(None));
    }

    #[test]
    fn highlights_skip_negated_terms() {
        // Act
        let highlights = parse("keep -drop #tag").highlights();

        // Assert
        let sources: Vec<&str> = highlights.iter().map(Regex::as_str).collect();
        assert_eq!(sources, [r"\bkeep", r"#tag(?:/|\b|$)"]);
    }
}
