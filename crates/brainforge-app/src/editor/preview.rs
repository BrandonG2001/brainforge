//! Live preview: lines the cursor is not on are shown rendered (markers hidden,
//! headings large, links as their text), and lines inside code blocks, frontmatter
//! and display math keep their source with a code style.

use std::ops::Range;

use brainforge_markdown::{Block, BlockKind, Destination, Inline, InlineKind, parse_document};
use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId, Stroke};

/// Colors and fonts the editor draws with, taken from the current egui theme.
#[derive(Debug, Clone, PartialEq)]
pub struct EditorStyle {
    /// Body text font.
    pub body: FontId,
    /// Code font.
    pub mono: FontId,
    /// Normal text.
    pub text: Color32,
    /// Markers and other de-emphasized text.
    pub weak: Color32,
    /// Bold text and headings.
    pub strong: Color32,
    /// Links and tags.
    pub link: Color32,
    /// Code background.
    pub code_bg: Color32,
    /// `==highlight==` background.
    pub highlight_bg: Color32,
    /// Selection background.
    pub selection: Color32,
    /// Find-match background.
    pub find_match: Color32,
    /// Cursor and misspelling colors.
    pub cursor: Color32,
    /// Misspelled-word underline.
    pub error: Color32,
}

impl EditorStyle {
    /// Derive the editor style from egui visuals.
    ///
    /// # Arguments
    ///
    /// * `visuals` - Current egui visuals
    /// * `font_size` - Body font size in points
    pub fn from_visuals(visuals: &egui::Visuals, font_size: f32) -> Self {
        let highlight = if visuals.dark_mode {
            Color32::from_rgba_unmultiplied(0xc8, 0xa8, 0x2c, 0x70)
        } else {
            Color32::from_rgba_unmultiplied(0xff, 0xe0, 0x4a, 0xa0)
        };
        Self {
            body: FontId::proportional(font_size),
            mono: FontId::monospace(font_size * 0.9),
            text: visuals.text_color(),
            weak: visuals.weak_text_color(),
            strong: visuals.strong_text_color(),
            link: visuals.hyperlink_color,
            code_bg: visuals.extreme_bg_color,
            highlight_bg: highlight,
            selection: visuals.selection.bg_fill,
            find_match: Color32::from_rgba_unmultiplied(0xff, 0xa5, 0x00, 0x60),
            cursor: visuals.text_cursor.stroke.color,
            error: visuals.error_fg_color,
        }
    }

    /// Format for plain body text.
    pub fn plain(&self) -> TextFormat {
        TextFormat::simple(self.body.clone(), self.text)
    }

    /// Format for source code.
    pub fn code(&self) -> TextFormat {
        let mut format = TextFormat::simple(self.mono.clone(), self.text);
        format.background = self.code_bg;
        format
    }

    /// Font size for a heading level (1 is largest).
    pub fn heading_size(&self, level: u8) -> f32 {
        let scale = match level {
            1 => 1.8,
            2 => 1.5,
            3 => 1.3,
            4 => 1.15,
            5 => 1.05,
            _ => 1.0,
        };
        self.body.size * scale
    }
}

/// How a line is shown, from the block it belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    /// Ordinary Markdown; rendered in live preview when inactive.
    Text,
    /// Inside a code block.
    Code,
    /// A code fence line (```` ``` ````).
    Fence,
    /// YAML frontmatter.
    Frontmatter,
    /// Display math (`$$`).
    Math,
}

/// A fenced Mermaid block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagramBlock {
    /// Lines from the opening to the closing fence, inclusive.
    pub lines: Range<usize>,
    /// The diagram source.
    pub code: String,
}

/// Per-line block information for one revision of the text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BlockContext {
    kinds: Vec<LineKind>,
    diagrams: Vec<DiagramBlock>,
}

/// Scanner state while walking a note's lines.
enum Scan {
    Text,
    Frontmatter,
    /// Inside a fenced code block opened by `length` copies of `marker`.
    Fence {
        marker: char,
        length: usize,
        first: usize,
        /// Source of a Mermaid block; `None` for other languages (nothing to keep).
        mermaid: Option<String>,
    },
    Math,
}

impl BlockContext {
    /// Classify every line of a note in one pass over its lines.
    ///
    /// A line scanner rather than a full Markdown parse: this runs after every edit,
    /// and only fences, frontmatter and `$$` math change how lines are drawn.
    ///
    /// # Arguments
    ///
    /// * `lines` - The note's lines, without line endings
    pub fn new<S: AsRef<str>>(lines: impl IntoIterator<Item = S>) -> Self {
        let mut context = Self::default();
        let mut scan = Scan::Text;
        for (index, line) in lines.into_iter().enumerate() {
            let line = line.as_ref();
            // Fences and math may sit inside quotes and list items.
            let body = line.trim_start_matches([' ', '\t', '>']);
            let (kind, next) = match scan {
                Scan::Text if index == 0 && line.trim_end() == "---" => {
                    (LineKind::Frontmatter, Scan::Frontmatter)
                }
                Scan::Frontmatter => {
                    let closed = matches!(line.trim_end(), "---" | "...");
                    let next = if closed {
                        Scan::Text
                    } else {
                        Scan::Frontmatter
                    };
                    (LineKind::Frontmatter, next)
                }
                Scan::Text => match opening_fence(body) {
                    Some((marker, length, language)) => (
                        LineKind::Fence,
                        Scan::Fence {
                            marker,
                            length,
                            first: index,
                            mermaid: (language == "mermaid").then(String::new),
                        },
                    ),
                    None if body.starts_with("$$") => {
                        let single = body.len() > 2 && body.trim_end().ends_with("$$");
                        (LineKind::Math, if single { Scan::Text } else { Scan::Math })
                    }
                    None => (LineKind::Text, Scan::Text),
                },
                Scan::Fence {
                    marker,
                    length,
                    first,
                    mut mermaid,
                } => {
                    let run = body.chars().take_while(|&char| char == marker).count();
                    if run >= length && body[run * marker.len_utf8()..].trim().is_empty() {
                        if let Some(code) = mermaid {
                            context.diagrams.push(DiagramBlock {
                                lines: first..index + 1,
                                code,
                            });
                        }
                        (LineKind::Fence, Scan::Text)
                    } else {
                        if let Some(code) = &mut mermaid {
                            code.push_str(line.trim_start_matches('>').trim_start());
                            code.push('\n');
                        }
                        let next = Scan::Fence {
                            marker,
                            length,
                            first,
                            mermaid,
                        };
                        (LineKind::Code, next)
                    }
                }
                Scan::Math => {
                    let next = if body.trim_end().ends_with("$$") {
                        Scan::Text
                    } else {
                        Scan::Math
                    };
                    (LineKind::Math, next)
                }
            };
            context.kinds.push(kind);
            scan = next;
        }
        // An unclosed fence runs to the end of the note.
        if let Scan::Fence {
            first,
            mermaid: Some(code),
            ..
        } = scan
        {
            context.diagrams.push(DiagramBlock {
                lines: first..context.kinds.len(),
                code,
            });
        }
        context
    }

    /// Kind of line `line` (lines past the end are text).
    pub fn kind(&self, line: usize) -> LineKind {
        self.kinds.get(line).copied().unwrap_or(LineKind::Text)
    }

    /// Mermaid blocks in the note.
    pub fn diagrams(&self) -> &[DiagramBlock] {
        &self.diagrams
    }
}

/// If `body` opens a code fence: its marker, length and language word.
fn opening_fence(body: &str) -> Option<(char, usize, &str)> {
    let marker = body
        .chars()
        .next()
        .filter(|char| matches!(char, '`' | '~'))?;
    let length = body.chars().take_while(|&char| char == marker).count();
    let info = body[length..].trim();
    // A backtick fence's info string cannot contain backticks (CommonMark).
    let valid = length >= 3 && !(marker == '`' && info.contains('`'));
    valid.then(|| (marker, length, info.split_whitespace().next().unwrap_or("")))
}

/// Maps a run of displayed chars back to the source line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// Char range in the displayed text.
    pub shown: Range<usize>,
    /// Char range in the source line; when lengths differ, every shown char maps to
    /// `source.start`.
    pub source: Range<usize>,
}

/// Something clickable on a rendered line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HitTarget {
    /// A wikilink or Markdown link to a vault file.
    Note(String),
    /// A URL.
    External(String),
    /// A task checkbox; the char column of the box's inner character.
    Task(usize),
}

/// A clickable range of displayed chars.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// Char range in the displayed text.
    pub shown: Range<usize>,
    /// What it does.
    pub target: HitTarget,
}

/// How an inactive text line is shown in live preview.
#[derive(Debug, Clone, PartialEq)]
pub enum Preview {
    /// Styled text.
    Text {
        /// Layout to draw.
        job: LayoutJob,
        /// Displayed-to-source mapping.
        segments: Vec<Segment>,
        /// Clickable ranges.
        hits: Vec<Hit>,
    },
    /// A horizontal rule.
    Rule,
    /// An embedded image (`![[pic.png|300]]` alone on the line).
    Image {
        /// Embed target as written.
        target: String,
        /// Requested width in points.
        width: Option<f32>,
    },
}

/// Render one inactive line of ordinary Markdown.
///
/// # Arguments
///
/// * `line` - The line's text without its line break
/// * `style` - Fonts and colors
///
/// # Returns
///
/// How to show it
pub fn preview_line(line: &str, style: &EditorStyle) -> Preview {
    let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
    let rest = &line[indent..];
    let document = parse_document(rest);
    if let [block] = document.blocks() {
        match block.kind() {
            BlockKind::Rule => return Preview::Rule,
            BlockKind::Paragraph(inlines) => {
                if let Some(image) = lone_image(inlines) {
                    return image;
                }
            }
            _ => {}
        }
    }
    let mut builder = Builder {
        line,
        offset: indent,
        style,
        job: LayoutJob::default(),
        segments: Vec::new(),
        hits: Vec::new(),
        shown: 0,
    };
    builder.verbatim(0..indent, &style.plain());
    for block in document.blocks() {
        builder.block(block, &style.plain());
    }
    if builder.job.sections.is_empty() {
        builder.verbatim(0..0, &style.plain());
    }
    Preview::Text {
        job: builder.job,
        segments: builder.segments,
        hits: builder.hits,
    }
}

/// An image embed that is the only thing on its line.
fn lone_image(inlines: &[Inline]) -> Option<Preview> {
    let [inline] = inlines else {
        return None;
    };
    let InlineKind::Link(link) = inline.kind() else {
        return None;
    };
    let Destination::Internal { target, .. } = link.destination() else {
        return None;
    };
    if !link.is_embed() || !is_image_path(target) {
        return None;
    }
    let width = link
        .content()
        .iter()
        .find_map(|content| match content.kind() {
            InlineKind::Text(text) => text.split('x').next()?.trim().parse::<f32>().ok(),
            _ => None,
        });
    Some(Preview::Image {
        target: target.clone(),
        width,
    })
}

/// True for file names with an image extension.
pub fn is_image_path(path: &str) -> bool {
    let extension = path
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase());
    matches!(
        extension.as_deref(),
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg")
    )
}

/// Accumulates a layout job and its source mapping.
struct Builder<'a> {
    line: &'a str,
    /// Byte offset of the parsed text in `line` (the stripped indent).
    offset: usize,
    style: &'a EditorStyle,
    job: LayoutJob,
    segments: Vec<Segment>,
    hits: Vec<Hit>,
    /// Chars appended so far.
    shown: usize,
}

impl Builder<'_> {
    /// Char column of byte `byte` in the line.
    fn column(&self, byte: usize) -> usize {
        self.line[..byte.min(self.line.len())].chars().count()
    }

    /// Show source bytes `range` (in line coordinates) as they are.
    fn verbatim(&mut self, range: Range<usize>, format: &TextFormat) {
        let text = &self.line[range.clone()];
        let start = self.column(range.start);
        self.push(text, start..start + text.chars().count(), format);
    }

    /// Show `text`, which stands for source bytes starting at `at`.
    fn substitute(&mut self, text: &str, at: usize, format: &TextFormat) {
        let column = self.column(at);
        self.push(text, column..column, format);
    }

    fn push(&mut self, text: &str, source: Range<usize>, format: &TextFormat) {
        let count = text.chars().count();
        self.job.append(text, 0.0, format.clone());
        self.segments.push(Segment {
            shown: self.shown..self.shown + count,
            source,
        });
        self.shown += count;
    }

    /// Parsed span to line byte range.
    fn span(&self, span: Range<usize>) -> Range<usize> {
        span.start + self.offset..span.end + self.offset
    }

    /// Show the source between two parsed offsets (a block's markers) de-emphasized.
    fn markers(&mut self, from: usize, to: usize) {
        if to > from {
            let mut format = self.style.plain();
            format.color = self.style.weak;
            self.verbatim(self.span(from..to), &format);
        }
    }

    fn block(&mut self, block: &Block, format: &TextFormat) {
        let span = block.span();
        let first_child_start =
            |blocks: &[Block]| blocks.first().map_or(span.end, |child| child.span().start);
        match block.kind() {
            BlockKind::Paragraph(inlines) => self.inlines(inlines, format),
            BlockKind::Heading { level, content } => {
                let mut heading = format.clone();
                heading.font_id.size = self.style.heading_size(*level);
                heading.color = self.style.strong;
                self.inlines(content, &heading);
            }
            BlockKind::Quote(children) => {
                self.markers(span.start, first_child_start(children));
                self.blocks(children, format);
            }
            BlockKind::Callout(callout) => {
                let title_start = callout
                    .title()
                    .first()
                    .map_or(span.end, |inline| inline.span().start);
                self.markers(span.start, title_start);
                let mut title = format.clone();
                title.color = self.style.strong;
                self.inlines(callout.title(), &title);
                self.blocks(callout.body(), format);
            }
            BlockKind::List { start, items } => {
                for item in items {
                    let item_span = item.span();
                    let content_start = first_child_start(item.blocks()).max(item_span.start);
                    let mut marker = format.clone();
                    marker.color = self.style.weak;
                    match item.checked() {
                        Some(checked) => {
                            let source = &self.line[self.span(item_span.start..content_start)];
                            let box_at = source
                                .find('[')
                                .map_or(item_span.start, |at| item_span.start + at + 1);
                            let shown_start = self.shown;
                            marker.color = self.style.link;
                            self.substitute(
                                if checked { "[x] " } else { "[ ] " },
                                box_at - 1 + self.offset,
                                &marker,
                            );
                            let column = self.column(box_at + self.offset);
                            self.hits.push(Hit {
                                shown: shown_start..self.shown,
                                target: HitTarget::Task(column),
                            });
                        }
                        None if start.is_none() => {
                            self.substitute("\u{2022} ", item_span.start + self.offset, &marker)
                        }
                        None => self.verbatim(self.span(item_span.start..content_start), &marker),
                    }
                    let mut content = format.clone();
                    if item.checked() == Some(true) {
                        content.color = self.style.weak;
                        content.strikethrough = Stroke::new(1.0, self.style.weak);
                    }
                    self.blocks(item.blocks(), &content);
                }
            }
            BlockKind::Footnote { blocks, .. } => {
                self.markers(span.start, first_child_start(blocks));
                self.blocks(blocks, format);
            }
            BlockKind::Code { .. } | BlockKind::Table(_) | BlockKind::Html(_) | BlockKind::Rule => {
                let end = span.end.min(self.line.len() - self.offset);
                let trimmed = self.line[self.span(span.start..end)].trim_end().len();
                self.verbatim(
                    self.span(span.start..span.start + trimmed),
                    &self.style.code(),
                );
            }
        }
    }

    fn blocks(&mut self, blocks: &[Block], format: &TextFormat) {
        for block in blocks {
            self.block(block, format);
        }
    }

    fn inlines(&mut self, inlines: &[Inline], format: &TextFormat) {
        for inline in inlines {
            self.inline(inline, format);
        }
    }

    fn inline(&mut self, inline: &Inline, format: &TextFormat) {
        let span = self.span(inline.span());
        let mut styled = format.clone();
        match inline.kind() {
            InlineKind::Text(text) => self.text(text, span, format),
            InlineKind::Code(code) => self.text(code, span, &self.code_format(format)),
            InlineKind::Math { tex, .. } => {
                let mut math = self.code_format(format);
                math.italics = true;
                self.text(tex, span, &math);
            }
            InlineKind::Emphasis(children) => {
                styled.italics = true;
                self.inlines(children, &styled);
            }
            InlineKind::Strong(children) => {
                styled.color = self.style.strong;
                self.inlines(children, &styled);
            }
            InlineKind::Strikethrough(children) => {
                styled.strikethrough = Stroke::new(1.0, format.color);
                self.inlines(children, &styled);
            }
            InlineKind::Highlight(children) => {
                styled.background = self.style.highlight_bg;
                self.inlines(children, &styled);
            }
            InlineKind::Tag(_) => {
                styled.color = self.style.link;
                self.verbatim(span, &styled);
            }
            InlineKind::Link(link) => {
                styled.color = self.style.link;
                styled.underline = Stroke::new(1.0, self.style.link);
                let shown_start = self.shown;
                let (target, label) = match link.destination() {
                    Destination::Internal {
                        target, subpath, ..
                    } => {
                        let label = match subpath {
                            Some(brainforge_markdown::Subpath::Heading(heading))
                                if target.is_empty() =>
                            {
                                heading.clone()
                            }
                            Some(brainforge_markdown::Subpath::Heading(heading)) => {
                                format!("{target} > {heading}")
                            }
                            _ => target.clone(),
                        };
                        (HitTarget::Note(target.clone()), label)
                    }
                    Destination::External(url) => (HitTarget::External(url.clone()), url.clone()),
                };
                if link.content().is_empty() {
                    self.substitute(&label, span.start, &styled);
                } else {
                    self.inlines(link.content(), &styled);
                }
                self.hits.push(Hit {
                    shown: shown_start..self.shown,
                    target,
                });
            }
            InlineKind::FootnoteRef(label) => {
                styled.color = self.style.link;
                styled.font_id.size *= 0.75;
                self.substitute(&format!("[{label}]"), span.start, &styled);
            }
            InlineKind::Html(_) => {
                styled.color = self.style.weak;
                self.verbatim(span, &styled);
            }
            InlineKind::SoftBreak | InlineKind::HardBreak => {}
        }
    }

    fn code_format(&self, format: &TextFormat) -> TextFormat {
        let mut code = self.style.code();
        code.color = format.color;
        code
    }

    /// Show `text`, verbatim if it appears literally inside `span`.
    fn text(&mut self, text: &str, span: Range<usize>, format: &TextFormat) {
        let source = &self.line[span.clone()];
        match source.find(text) {
            Some(at) => self.verbatim(span.start + at..span.start + at + text.len(), format),
            None => self.substitute(text, span.start, format),
        }
    }
}

/// Source column for displayed char `shown`.
///
/// # Arguments
///
/// * `segments` - Mapping from [`preview_line`]
/// * `shown` - Char index in the displayed text
pub fn source_column(segments: &[Segment], shown: usize) -> usize {
    // First segment ending after `shown`; it contains `shown` unless `shown` is in a gap.
    let index = segments.partition_point(|segment| segment.shown.end <= shown);
    match segments.get(index) {
        Some(segment) if segment.shown.start <= shown => {
            if segment.shown.len() == segment.source.len() {
                segment.source.start + (shown - segment.shown.start)
            } else {
                segment.source.start
            }
        }
        Some(segment) => segment.source.start,
        None => segments.last().map_or(0, |segment| segment.source.end),
    }
}

/// Displayed char for source column `column` (for drawing find matches).
///
/// # Arguments
///
/// * `segments` - Mapping from [`preview_line`]
/// * `column` - Char column in the source line
pub fn shown_index(segments: &[Segment], column: usize) -> usize {
    segments
        .iter()
        .find(|segment| segment.source.start <= column && column <= segment.source.end)
        .map_or_else(
            || {
                segments
                    .iter()
                    .take_while(|segment| segment.source.end < column)
                    .last()
                    .map_or(0, |segment| segment.shown.end)
            },
            |segment| {
                if segment.shown.len() == segment.source.len() {
                    segment.shown.start + (column - segment.source.start)
                } else {
                    segment.shown.start
                }
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style() -> EditorStyle {
        EditorStyle::from_visuals(&egui::Visuals::dark(), 16.0)
    }

    fn shown_text(preview: &Preview) -> String {
        match preview {
            Preview::Text { job, .. } => job.text.clone(),
            other => format!("{other:?}"),
        }
    }

    #[test]
    fn markers_are_hidden_and_columns_map_back() {
        let line = "## Big **bold** [[Note|alias]] #tag";

        let preview = preview_line(line, &style());

        assert_eq!(shown_text(&preview), "Big bold alias #tag");
        let Preview::Text { segments, hits, .. } = &preview else {
            panic!("text expected")
        };
        // "b" of "bold" is shown at 4 and lives at column 9 in the source.
        assert_eq!(source_column(segments, 4), 9);
        assert_eq!(shown_index(segments, 9), 4);
        assert_eq!(hits[0].target, HitTarget::Note("Note".into()));
        assert_eq!(&shown_text(&preview)[hits[0].shown.clone()], "alias");
    }

    #[test]
    fn tasks_are_clickable_and_bullets_replaced() {
        let preview = preview_line("  - [ ] todo", &style());

        assert_eq!(shown_text(&preview), "  [ ] todo");
        let Preview::Text { hits, .. } = &preview else {
            panic!("text expected")
        };
        assert_eq!(hits[0].target, HitTarget::Task(5));
        assert_eq!(
            shown_text(&preview_line("* item", &style())),
            "\u{2022} item"
        );
    }

    #[test]
    fn rules_and_lone_images() {
        assert_eq!(preview_line("---", &style()), Preview::Rule);
        assert_eq!(
            preview_line("![[pics/cat.png|300]]", &style()),
            Preview::Image {
                target: "pics/cat.png".into(),
                width: Some(300.0)
            }
        );
        assert!(matches!(
            preview_line("![[Note]]", &style()),
            Preview::Text { .. }
        ));
    }

    #[test]
    fn block_context_marks_code_frontmatter_math_and_diagrams() {
        let text = "---\na: 1\n---\ntext\n```mermaid\ngraph TD\n```\n$$\nx\n$$\n";

        let context = BlockContext::new(text.lines());

        let kinds: Vec<_> = (0..10).map(|line| context.kind(line)).collect();
        assert_eq!(
            kinds,
            [
                LineKind::Frontmatter,
                LineKind::Frontmatter,
                LineKind::Frontmatter,
                LineKind::Text,
                LineKind::Fence,
                LineKind::Code,
                LineKind::Fence,
                LineKind::Math,
                LineKind::Math,
                LineKind::Math,
            ]
        );
        assert_eq!(context.diagrams()[0].lines, 4..7);
        assert_eq!(context.diagrams()[0].code, "graph TD\n");
    }

    #[test]
    fn block_context_handles_nested_fences_and_inline_math() {
        let text = "> ~~~~mermaid\n> a\n> ~~~\n> ~~~~\n$$x$$\n````\n```\n";

        let context = BlockContext::new(text.lines());

        let kinds: Vec<_> = (0..7).map(|line| context.kind(line)).collect();
        assert_eq!(
            kinds,
            [
                LineKind::Fence,
                LineKind::Code,
                LineKind::Code,
                LineKind::Fence,
                LineKind::Math,
                LineKind::Fence,
                LineKind::Code,
            ]
        );
        assert_eq!(context.diagrams()[0].code, "a\n~~~\n");
        assert_eq!(context.diagrams()[0].lines, 0..4);
    }
}
