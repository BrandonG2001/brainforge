//! Raw HTML in notes: sanitized to a safe subset, then turned into styled text runs a
//! native renderer can draw.
//!
//! Sanitizing removes scripts, styles, event handlers, frames, forms and unsafe URL
//! schemes. The remaining formatting tags become [`HtmlRun`]s; anything else keeps only
//! its text.

use std::sync::LazyLock;

use ammonia::Builder;

/// The sanitizer configuration, built once. Beyond `ammonia`'s defaults (formatting,
/// lists, tables, links and images with safe URLs), it allows `obsidian://` links.
static SANITIZER: LazyLock<Builder<'static>> = LazyLock::new(|| {
    let mut builder = Builder::default();
    builder.add_url_schemes(["obsidian"]);
    builder
});

/// Remove everything unsafe from HTML.
///
/// # Arguments
///
/// * `html` - Untrusted HTML from a note
///
/// # Returns
///
/// Well-formed HTML containing only allowlisted tags, attributes and URL schemes
///
/// # Examples
///
/// ```
/// use brainforge_markdown::sanitize_html;
///
/// let clean = sanitize_html("<b onclick='x()'>hi</b><script>evil()</script>");
/// assert_eq!(clean, "<b>hi</b>");
/// ```
pub fn sanitize_html(html: &str) -> String {
    SANITIZER.clean(html).to_string()
}

/// Text styling from enclosing HTML tags.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HtmlStyle {
    /// Inside `<b>` or `<strong>`.
    pub bold: bool,
    /// Inside `<i>` or `<em>`.
    pub italic: bool,
    /// Inside `<code>`, `<kbd>`, `<samp>` or `<pre>`.
    pub code: bool,
    /// Inside `<s>`, `<del>` or `<strike>`.
    pub strikethrough: bool,
    /// Inside `<u>` or `<ins>`.
    pub underline: bool,
    /// Inside `<mark>`.
    pub highlight: bool,
    /// Inside `<sub>` or `<sup>`.
    pub small: bool,
    /// Heading level 1 to 6 from `<h1>`..`<h6>`.
    pub heading: Option<u8>,
    /// Target of the enclosing `<a href>`.
    pub link: Option<String>,
}

/// One piece of rendered HTML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HtmlRun {
    /// Styled text.
    Text {
        /// The text, entities decoded.
        text: String,
        /// Its style.
        style: HtmlStyle,
    },
    /// A line break (`<br>` or a block boundary such as `</p>`).
    Break,
    /// An image.
    Image {
        /// Image URL or vault path.
        src: String,
        /// Alternative text.
        alt: String,
    },
}

/// Sanitize HTML and split it into styled runs.
///
/// # Arguments
///
/// * `html` - Untrusted HTML from a note
///
/// # Returns
///
/// Text runs, line breaks and images in document order
///
/// # Examples
///
/// ```
/// use brainforge_markdown::{HtmlRun, html_runs};
///
/// let runs = html_runs("<p>a <b>b</b></p>");
/// assert!(matches!(&runs[1], HtmlRun::Text { text, style } if text == "b" && style.bold));
/// ```
pub fn html_runs(html: &str) -> Vec<HtmlRun> {
    let clean = sanitize_html(html);
    let mut runs = Vec::new();
    let mut stack: Vec<(String, HtmlStyle)> = Vec::new();
    let mut style = HtmlStyle::default();
    let mut rest = clean.as_str();
    while !rest.is_empty() {
        let Some(tag_start) = rest.find('<') else {
            push_text(&mut runs, rest, &style);
            break;
        };
        push_text(&mut runs, &rest[..tag_start], &style);
        let tag_end = tag_start + tag_length(&rest[tag_start..]);
        let tag = &rest[tag_start + 1..tag_end - 1];
        rest = &rest[tag_end..];
        if let Some(name) = tag.strip_prefix('/') {
            let name = name.trim().to_ascii_lowercase();
            // Pop back to the matching open tag (the sanitizer output is well formed).
            if let Some(position) = stack.iter().rposition(|(open, _)| *open == name) {
                style = stack[position].1.clone();
                stack.truncate(position);
            }
            if is_block(&name) {
                push_break(&mut runs);
            }
            continue;
        }
        let (name, attributes) = tag.split_once(char::is_whitespace).unwrap_or((tag, ""));
        let name = name.trim_end_matches('/').to_ascii_lowercase();
        match name.as_str() {
            "br" | "hr" => push_break(&mut runs),
            "img" => runs.push(HtmlRun::Image {
                src: attribute(attributes, "src").unwrap_or_default(),
                alt: attribute(attributes, "alt").unwrap_or_default(),
            }),
            _ => {
                if is_block(&name) {
                    push_break(&mut runs);
                }
                if name == "li" {
                    push_text(&mut runs, "- ", &style);
                }
                stack.push((name.clone(), style.clone()));
                apply_tag(&mut style, &name, attributes);
            }
        }
    }
    if matches!(runs.last(), Some(HtmlRun::Break)) {
        runs.pop();
    }
    runs
}

fn apply_tag(style: &mut HtmlStyle, name: &str, attributes: &str) {
    match name {
        "b" | "strong" => style.bold = true,
        "i" | "em" | "cite" | "var" => style.italic = true,
        "code" | "kbd" | "samp" | "pre" | "tt" => style.code = true,
        "s" | "del" | "strike" => style.strikethrough = true,
        "u" | "ins" => style.underline = true,
        "mark" => style.highlight = true,
        "sub" | "sup" | "small" => style.small = true,
        "a" => style.link = attribute(attributes, "href"),
        _ => {
            if let Some(level) = heading_level(name) {
                style.heading = Some(level);
                style.bold = true;
            }
        }
    }
}

fn heading_level(name: &str) -> Option<u8> {
    match name.as_bytes() {
        [b'h', level @ b'1'..=b'6'] => Some(level - b'0'),
        _ => None,
    }
}

fn is_block(name: &str) -> bool {
    matches!(
        name,
        "p" | "div"
            | "li"
            | "ul"
            | "ol"
            | "blockquote"
            | "pre"
            | "table"
            | "tr"
            | "details"
            | "summary"
            | "section"
            | "article"
            | "figure"
            | "figcaption"
            | "dl"
            | "dt"
            | "dd"
    ) || heading_level(name).is_some()
}

/// Length of the tag at the start of `text` (which starts with `<`), including `>`.
/// `>` inside quoted attribute values does not end the tag.
fn tag_length(text: &str) -> usize {
    let mut quote: Option<u8> = None;
    for (index, byte) in text.bytes().enumerate() {
        match (quote, byte) {
            (Some(open), _) if byte == open => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(byte),
            (None, b'>') => return index + 1,
            (None, _) => {}
        }
    }
    text.len()
}

/// Value of a double-quoted attribute (the sanitizer always uses double quotes).
fn attribute(attributes: &str, name: &str) -> Option<String> {
    let mut rest = attributes;
    while let Some(equals) = rest.find("=\"") {
        let key = rest[..equals].trim();
        let value_start = equals + 2;
        let value_end = value_start + rest[value_start..].find('"')?;
        if key.eq_ignore_ascii_case(name) {
            return Some(decode_entities(&rest[value_start..value_end]));
        }
        rest = &rest[value_end + 1..];
    }
    None
}

fn push_text(runs: &mut Vec<HtmlRun>, text: &str, style: &HtmlStyle) {
    if text.is_empty() {
        return;
    }
    let text = decode_entities(text);
    if let Some(HtmlRun::Text {
        text: previous,
        style: previous_style,
    }) = runs.last_mut()
        && previous_style == style
    {
        previous.push_str(&text);
        return;
    }
    runs.push(HtmlRun::Text {
        text,
        style: style.clone(),
    });
}

/// Add a break unless the output already ends with one (or is empty).
fn push_break(runs: &mut Vec<HtmlRun>) {
    if !runs.is_empty() && !matches!(runs.last(), Some(HtmlRun::Break)) {
        runs.push(HtmlRun::Break);
    }
}

/// Decode the entities the sanitizer emits, plus numeric references.
fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        output.push_str(&rest[..start]);
        rest = &rest[start..];
        let decoded = rest.find(';').and_then(|end| {
            let character = match &rest[1..end] {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                entity => entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                    .map(|hex| u32::from_str_radix(hex, 16))
                    .or_else(|| entity.strip_prefix('#').map(str::parse))
                    .and_then(Result::ok)
                    .and_then(char::from_u32),
            }?;
            Some((character, end + 1))
        });
        match decoded {
            Some((character, length)) => {
                output.push(character);
                rest = &rest[length..];
            }
            None => {
                output.push('&');
                rest = &rest[1..];
            }
        }
    }
    output.push_str(rest);
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(runs: &[HtmlRun]) -> String {
        runs.iter()
            .map(|run| match run {
                HtmlRun::Text { text, .. } => text.as_str(),
                HtmlRun::Break => "|",
                HtmlRun::Image { .. } => "[img]",
            })
            .collect()
    }

    #[test]
    fn unsafe_content_is_removed() {
        let clean = sanitize_html(
            "<a href=\"javascript:alert(1)\">x</a><iframe src=\"https://e.com\"></iframe>\
             <img src=\"https://e.com/a.png\" onerror=\"x()\"><style>p{}</style>",
        );

        assert!(!clean.contains("javascript"));
        assert!(!clean.contains("iframe"));
        assert!(!clean.contains("onerror"));
        assert!(!clean.contains("style"));
        assert!(clean.contains("https://e.com/a.png"));
    }

    #[test]
    fn runs_carry_nested_styles_and_breaks() {
        let runs = html_runs(
            "<p>Hi <b>bold <i>both</i></b> &amp; <a href=\"https://x.y?a=1&amp;b=2\">link</a></p>\
             <p>next<br>line</p>",
        );

        assert_eq!(text(&runs), "Hi bold both & link|next|line");
        let both = runs.iter().find_map(|run| match run {
            HtmlRun::Text { text, style } if text == "both" => Some(style),
            _ => None,
        });
        assert!(both.is_some_and(|style| style.bold && style.italic));
        let link = runs.iter().find_map(|run| match run {
            HtmlRun::Text { style, .. } => style.link.clone(),
            _ => None,
        });
        assert_eq!(link.as_deref(), Some("https://x.y?a=1&b=2"));
    }

    #[test]
    fn images_headings_and_lists() {
        let runs = html_runs("<h2>Title</h2><ul><li>one</li></ul><img src=\"a.png\" alt=\"A\">");

        assert_eq!(text(&runs), "Title|- one|[img]");
        assert!(matches!(&runs[0], HtmlRun::Text { style, .. } if style.heading == Some(2)));
        assert_eq!(
            runs.last(),
            Some(&HtmlRun::Image {
                src: "a.png".into(),
                alt: "A".into()
            })
        );
    }

    #[test]
    fn entities_decode() {
        assert_eq!(decode_entities("a&lt;b&#65;&#x42;&bogus;"), "a<bAB&bogus;");
    }
}
