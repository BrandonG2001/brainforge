//! Syntax highlighting for code blocks with `syntect`'s built-in grammars and themes.

use std::ops::Range;
use std::sync::LazyLock;

use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, Theme, ThemeSet};
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

/// Grammars and themes load once, on first use (`LazyLock` is Rust's thread-safe
/// lazily initialized global, like a module-level cached value in Python).
static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);
static THEMES: LazyLock<ThemeSet> = LazyLock::new(ThemeSet::load_defaults);

/// Color scheme for highlighted code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CodeTheme {
    /// Colors for dark backgrounds.
    #[default]
    Dark,
    /// Colors for light backgrounds.
    Light,
}

impl CodeTheme {
    fn theme(self) -> &'static Theme {
        let name = match self {
            Self::Dark => "base16-ocean.dark",
            Self::Light => "InspiredGitHub",
        };
        &THEMES.themes[name]
    }
}

/// A run of code with one style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyledSpan {
    range: Range<usize>,
    color: [u8; 4],
    bold: bool,
    italic: bool,
}

impl StyledSpan {
    /// Byte range in the code.
    pub fn range(&self) -> Range<usize> {
        self.range.clone()
    }

    /// Text color as RGBA.
    pub fn color(&self) -> [u8; 4] {
        self.color
    }

    /// True for bold text.
    pub fn is_bold(&self) -> bool {
        self.bold
    }

    /// True for italic text.
    pub fn is_italic(&self) -> bool {
        self.italic
    }
}

/// Highlight code in a language given by name or extension (`rust`, `rs`, `py`, `js` ...).
///
/// # Arguments
///
/// * `code` - Code block text
/// * `language` - Language token from the code fence
/// * `theme` - Color scheme
///
/// # Returns
///
/// Styled spans covering the whole code, or `None` if the language is unknown.
///
/// # Examples
///
/// ```
/// use brainforge_markdown::{CodeTheme, highlight_code};
///
/// let spans = highlight_code("fn main() {}\n", "rust", CodeTheme::Dark).expect("rust is known");
/// assert_eq!(spans.last().map(|span| span.range().end), Some(13));
/// ```
pub fn highlight_code(code: &str, language: &str, theme: CodeTheme) -> Option<Vec<StyledSpan>> {
    let syntax = SYNTAXES.find_syntax_by_token(language)?;
    let mut highlighter = HighlightLines::new(syntax, theme.theme());
    let mut spans = Vec::new();
    let mut offset = 0;
    for line in LinesWithEndings::from(code) {
        // A grammar error only loses colors for the rest of the block, so fall back to
        // one plain span instead of failing.
        let Ok(regions) = highlighter.highlight_line(line, &SYNTAXES) else {
            break;
        };
        for (style, text) in regions {
            let color = style.foreground;
            spans.push(StyledSpan {
                range: offset..offset + text.len(),
                color: [color.r, color.g, color.b, color.a],
                bold: style.font_style.contains(FontStyle::BOLD),
                italic: style.font_style.contains(FontStyle::ITALIC),
            });
            offset += text.len();
        }
    }
    if offset < code.len() {
        let color = theme
            .theme()
            .settings
            .foreground
            .map_or([255; 4], |c| [c.r, c.g, c.b, c.a]);
        spans.push(StyledSpan {
            range: offset..code.len(),
            color,
            bold: false,
            italic: false,
        });
    }
    Some(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_cover_the_code_without_gaps() {
        let code = "def f(x):\n    return x  # note\n";

        let spans = highlight_code(code, "py", CodeTheme::Light).unwrap();

        assert_eq!(spans.first().unwrap().range().start, 0);
        assert!(
            spans
                .windows(2)
                .all(|pair| pair[0].range().end == pair[1].range().start)
        );
        assert_eq!(spans.last().unwrap().range().end, code.len());
        assert!(
            spans
                .iter()
                .map(StyledSpan::color)
                .collect::<std::collections::HashSet<_>>()
                .len()
                > 1
        );
    }

    #[test]
    fn unknown_language_is_none() {
        assert!(highlight_code("x", "no-such-language", CodeTheme::Dark).is_none());
    }
}
