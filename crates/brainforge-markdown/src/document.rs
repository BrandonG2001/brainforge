//! Syntax tree of a note, for the reading view, live preview and export.
//!
//! Every block and inline carries the byte range it came from, so the editor can map
//! between rendered output and source. The tree is read-only: edits are made to the
//! source text and the tree is rebuilt, so unchanged notes are never reformatted.

use std::mem;
use std::ops::Range;

use percent_encoding::percent_decode_str;
use pulldown_cmark::{
    Alignment as MdAlignment, CodeBlockKind, Event, LinkType, MetadataBlockKind, Tag as MdTag,
    TagEnd,
};

use crate::events::events;
use crate::frontmatter::Frontmatter;
use crate::metadata::LinkKind;
use crate::syntax::{
    Subpath, find_tags, is_escaped, is_external, split_subpath, trailing_block_id,
};

/// A parsed note.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Document {
    frontmatter: Option<(Frontmatter, Range<usize>)>,
    blocks: Vec<Block>,
}

impl Document {
    /// Frontmatter properties, if the note has frontmatter.
    pub fn frontmatter(&self) -> Option<&Frontmatter> {
        self.frontmatter
            .as_ref()
            .map(|(frontmatter, _)| frontmatter)
    }

    /// Byte range of the frontmatter including its `---` fences.
    pub fn frontmatter_span(&self) -> Option<Range<usize>> {
        self.frontmatter.as_ref().map(|(_, span)| span.clone())
    }

    /// Top-level blocks in document order.
    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }
}

/// A block-level element.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    kind: BlockKind,
    span: Range<usize>,
    block_id: Option<String>,
}

impl Block {
    /// What kind of block this is, with its content.
    pub fn kind(&self) -> &BlockKind {
        &self.kind
    }

    /// Byte range in the source.
    pub fn span(&self) -> Range<usize> {
        self.span.clone()
    }

    /// The `^id` that ended this block, without `^` (removed from the content).
    pub fn block_id(&self) -> Option<&str> {
        self.block_id.as_deref()
    }
}

/// Kinds of block.
#[derive(Debug, Clone, PartialEq)]
pub enum BlockKind {
    /// A paragraph.
    Paragraph(Vec<Inline>),
    /// A heading of level 1 to 6.
    Heading {
        /// Level 1 to 6.
        level: u8,
        /// Heading text.
        content: Vec<Inline>,
    },
    /// A plain block quote.
    Quote(Vec<Block>),
    /// An Obsidian callout (`> [!type] Title`).
    Callout(Callout),
    /// A bullet or numbered list.
    List {
        /// First number for numbered lists, `None` for bullets.
        start: Option<u64>,
        /// Items in order.
        items: Vec<ListItem>,
    },
    /// A fenced or indented code block. `language` `mermaid` is a diagram.
    Code {
        /// First word of the fence info string, e.g. `rust`.
        language: Option<String>,
        /// Code text.
        code: String,
    },
    /// A table.
    Table(Table),
    /// A horizontal rule.
    Rule,
    /// Raw HTML, unsanitized.
    Html(String),
    /// A footnote definition (`[^label]: ...`).
    Footnote {
        /// Footnote label.
        label: String,
        /// Footnote content.
        blocks: Vec<Block>,
    },
}

/// A list item.
#[derive(Debug, Clone, PartialEq)]
pub struct ListItem {
    checked: Option<bool>,
    blocks: Vec<Block>,
    span: Range<usize>,
}

impl ListItem {
    /// `Some(done)` for task items (`- [ ]` / `- [x]`), `None` for plain items.
    pub fn checked(&self) -> Option<bool> {
        self.checked
    }

    /// Item content; tight items hold one paragraph, whose block ID is the item's.
    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    /// Byte range in the source.
    pub fn span(&self) -> Range<usize> {
        self.span.clone()
    }
}

/// Whether a callout can be collapsed and how it starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalloutFold {
    /// `+`: foldable, starts expanded.
    Expanded,
    /// `-`: foldable, starts collapsed.
    Collapsed,
}

/// An Obsidian callout.
#[derive(Debug, Clone, PartialEq)]
pub struct Callout {
    kind: String,
    fold: Option<CalloutFold>,
    title: Vec<Inline>,
    body: Vec<Block>,
}

impl Callout {
    /// Callout type in lowercase, e.g. `note`, `warning` or a custom type.
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// Folding behavior; `None` if the callout cannot be folded.
    pub fn fold(&self) -> Option<CalloutFold> {
        self.fold
    }

    /// Custom title; empty means "use the type name".
    pub fn title(&self) -> &[Inline] {
        &self.title
    }

    /// Callout content.
    pub fn body(&self) -> &[Block] {
        &self.body
    }
}

/// Column alignment of a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alignment {
    /// No alignment given.
    None,
    /// `:---`.
    Left,
    /// `:---:`.
    Center,
    /// `---:`.
    Right,
}

/// A table: header cells, body rows, and per-column alignment.
#[derive(Debug, Clone, PartialEq)]
pub struct Table {
    alignments: Vec<Alignment>,
    header: Vec<Vec<Inline>>,
    rows: Vec<Vec<Vec<Inline>>>,
}

impl Table {
    /// Alignment of each column.
    pub fn alignments(&self) -> &[Alignment] {
        &self.alignments
    }

    /// Header cells.
    pub fn header(&self) -> &[Vec<Inline>] {
        &self.header
    }

    /// Body rows, each a list of cells.
    pub fn rows(&self) -> &[Vec<Vec<Inline>>] {
        &self.rows
    }
}

/// An inline element.
#[derive(Debug, Clone, PartialEq)]
pub struct Inline {
    kind: InlineKind,
    span: Range<usize>,
}

impl Inline {
    /// What kind of inline this is, with its content.
    pub fn kind(&self) -> &InlineKind {
        &self.kind
    }

    /// Byte range in the source (for text with escapes, the whole original run).
    pub fn span(&self) -> Range<usize> {
        self.span.clone()
    }
}

/// Kinds of inline.
#[derive(Debug, Clone, PartialEq)]
pub enum InlineKind {
    /// Plain text.
    Text(String),
    /// `` `code` ``.
    Code(String),
    /// `*emphasis*`.
    Emphasis(Vec<Inline>),
    /// `**strong**`.
    Strong(Vec<Inline>),
    /// `~~strikethrough~~`.
    Strikethrough(Vec<Inline>),
    /// `==highlight==`.
    Highlight(Vec<Inline>),
    /// A link or embed.
    Link(Link),
    /// `#tag`, stored without `#`.
    Tag(String),
    /// `$inline$` or `$$display$$` math (TeX source).
    Math {
        /// TeX source.
        tex: String,
        /// True for `$$...$$`.
        display: bool,
    },
    /// `[^label]` footnote reference.
    FootnoteRef(String),
    /// A line break inside a paragraph that renders as a space.
    SoftBreak,
    /// A forced line break.
    HardBreak,
    /// Inline HTML, unsanitized.
    Html(String),
}

/// Where a link points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Destination {
    /// A file in the vault.
    Internal {
        /// Syntax used.
        kind: LinkKind,
        /// Link path, percent-decoded, without subpath; empty for the same note.
        target: String,
        /// Heading or block in the target.
        subpath: Option<Subpath>,
    },
    /// A URL with a scheme (`https:`, `mailto:` ...).
    External(String),
}

/// A link (`[[...]]`, `[...](...)`, `<url>`) or embed (`![[...]]`, `![...](...)`).
#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    destination: Destination,
    embed: bool,
    content: Vec<Inline>,
}

impl Link {
    /// Where the link points.
    pub fn destination(&self) -> &Destination {
        &self.destination
    }

    /// True for embeds and images.
    pub fn is_embed(&self) -> bool {
        self.embed
    }

    /// Link text or image alt text; for wikilinks, the text after `|` or the target.
    pub fn content(&self) -> &[Inline] {
        &self.content
    }
}

/// Parse a note into a [`Document`]. `%%comments%%` are left out.
///
/// # Arguments
///
/// * `text` - The note's full Markdown source
///
/// # Returns
///
/// The syntax tree with source spans
///
/// # Examples
///
/// ```
/// use brainforge_markdown::{BlockKind, parse_document};
///
/// let document = parse_document("> [!tip]- Hint\n> Body ==marked==\n");
/// let BlockKind::Callout(callout) = document.blocks()[0].kind() else { panic!() };
/// assert_eq!(callout.kind(), "tip");
/// assert_eq!(callout.body().len(), 1);
/// ```
pub fn parse_document(text: &str) -> Document {
    let mut builder = Builder {
        source: text,
        frames: vec![Frame::new(Open::Document, 0)],
        frontmatter: None,
    };
    for (event, range) in events(text) {
        builder.handle(event, range);
    }
    let root = builder
        .frames
        .pop()
        .expect("document frame is never popped");
    Document {
        frontmatter: builder.frontmatter,
        blocks: root.blocks,
    }
}

/// A container being built.
#[derive(Debug)]
enum Open {
    Document,
    Paragraph,
    Heading(u8),
    Quote,
    List(Option<u64>),
    Item,
    Code(Option<String>),
    Html,
    Table(Vec<Alignment>),
    TableHead,
    TableRow,
    TableCell,
    Emphasis,
    Strong,
    Strikethrough,
    Link(Destination, bool),
    Footnote(String),
    Frontmatter,
    /// Constructs not enabled in the parser options; their content is kept inline.
    Transparent,
}

#[derive(Debug)]
struct Frame {
    open: Open,
    start: usize,
    blocks: Vec<Block>,
    inlines: Vec<Inline>,
    items: Vec<ListItem>,
    cells: Vec<Vec<Inline>>,
    header: Vec<Vec<Inline>>,
    rows: Vec<Vec<Vec<Inline>>>,
    checked: Option<bool>,
    text: String,
}

impl Frame {
    fn new(open: Open, start: usize) -> Self {
        Self {
            open,
            start,
            blocks: Vec::new(),
            inlines: Vec::new(),
            items: Vec::new(),
            cells: Vec::new(),
            header: Vec::new(),
            rows: Vec::new(),
            checked: None,
            text: String::new(),
        }
    }

    /// Wrap inlines collected directly in a container (tight list items) in a paragraph.
    fn flush_inlines(&mut self, source: &str) {
        if self.inlines.is_empty() {
            return;
        }
        let inlines = finish_inlines(mem::take(&mut self.inlines), source, true);
        let span = inlines.first().map_or(0, |first| first.span.start)
            ..inlines.last().map_or(0, |last| last.span.end);
        self.blocks.push(paragraph(inlines, span));
    }
}

struct Builder<'a> {
    source: &'a str,
    frames: Vec<Frame>,
    frontmatter: Option<(Frontmatter, Range<usize>)>,
}

impl Builder<'_> {
    fn top(&mut self) -> &mut Frame {
        self.frames
            .last_mut()
            .expect("document frame is always open")
    }

    fn push_inline(&mut self, kind: InlineKind, span: Range<usize>) {
        self.top().inlines.push(Inline { kind, span });
    }

    fn handle(&mut self, event: Event<'_>, range: Range<usize>) {
        match event {
            Event::Start(tag) => self.start(tag, range),
            Event::End(tag) => self.end(tag, range),
            Event::Text(text) => {
                let top = self.top();
                if matches!(top.open, Open::Code(_) | Open::Html | Open::Frontmatter) {
                    top.text.push_str(&text);
                } else {
                    self.push_inline(InlineKind::Text(text.into_string()), range);
                }
            }
            Event::Html(html) => self.top().text.push_str(&html),
            Event::Code(code) => self.push_inline(InlineKind::Code(code.into_string()), range),
            Event::InlineMath(tex) => self.push_inline(
                InlineKind::Math {
                    tex: tex.into_string(),
                    display: false,
                },
                range,
            ),
            Event::DisplayMath(tex) => self.push_inline(
                InlineKind::Math {
                    tex: tex.into_string(),
                    display: true,
                },
                range,
            ),
            Event::InlineHtml(html) => {
                self.push_inline(InlineKind::Html(html.into_string()), range)
            }
            Event::FootnoteReference(label) => {
                self.push_inline(InlineKind::FootnoteRef(label.into_string()), range)
            }
            Event::SoftBreak => self.push_inline(InlineKind::SoftBreak, range),
            Event::HardBreak => self.push_inline(InlineKind::HardBreak, range),
            Event::Rule => {
                let source = self.source;
                let top = self.top();
                top.flush_inlines(source);
                top.blocks.push(Block {
                    kind: BlockKind::Rule,
                    span: range,
                    block_id: None,
                });
            }
            Event::TaskListMarker(done) => {
                if let Some(item) = self
                    .frames
                    .iter_mut()
                    .rev()
                    .find(|frame| matches!(frame.open, Open::Item))
                {
                    item.checked = Some(done);
                }
            }
        }
    }

    fn start(&mut self, tag: MdTag<'_>, range: Range<usize>) {
        let open = match tag {
            MdTag::Paragraph => Open::Paragraph,
            // `level as u8` converts the H1..H6 enum to 1..6.
            MdTag::Heading { level, .. } => Open::Heading(level as u8),
            MdTag::BlockQuote(_) => Open::Quote,
            MdTag::CodeBlock(kind) => Open::Code(match kind {
                CodeBlockKind::Fenced(info) => info.split_whitespace().next().map(str::to_owned),
                CodeBlockKind::Indented => None,
            }),
            MdTag::HtmlBlock => Open::Html,
            MdTag::List(start) => Open::List(start),
            MdTag::Item => Open::Item,
            MdTag::FootnoteDefinition(label) => Open::Footnote(label.into_string()),
            MdTag::Table(alignments) => {
                Open::Table(alignments.into_iter().map(alignment).collect())
            }
            MdTag::TableHead => Open::TableHead,
            MdTag::TableRow => Open::TableRow,
            MdTag::TableCell => Open::TableCell,
            MdTag::Emphasis => Open::Emphasis,
            MdTag::Strong => Open::Strong,
            MdTag::Strikethrough => Open::Strikethrough,
            MdTag::Link {
                link_type,
                dest_url,
                ..
            } => Open::Link(destination(link_type, &dest_url), false),
            MdTag::Image {
                link_type,
                dest_url,
                ..
            } => Open::Link(destination(link_type, &dest_url), true),
            MdTag::MetadataBlock(MetadataBlockKind::YamlStyle) => Open::Frontmatter,
            MdTag::MetadataBlock(MetadataBlockKind::PlusesStyle)
            | MdTag::DefinitionList
            | MdTag::DefinitionListTitle
            | MdTag::DefinitionListDefinition
            | MdTag::Superscript
            | MdTag::Subscript => Open::Transparent,
        };
        let is_block = matches!(
            open,
            Open::Paragraph
                | Open::Heading(_)
                | Open::Quote
                | Open::Code(_)
                | Open::Html
                | Open::List(_)
                | Open::Footnote(_)
                | Open::Table(_)
        );
        if is_block {
            let source = self.source;
            self.top().flush_inlines(source);
        }
        self.frames.push(Frame::new(open, range.start));
    }

    fn end(&mut self, _tag: TagEnd, range: Range<usize>) {
        let mut frame = self.frames.pop().expect("every end event has a start");
        let span = frame.start..range.end;
        let source = self.source;
        // Containers that hold blocks wrap loose inline content (tight list items) in a
        // paragraph before they close. This borrows `frame` mutably, so it runs before
        // the `match` below moves fields out of it.
        if matches!(frame.open, Open::Quote | Open::Item | Open::Footnote(_)) {
            frame.flush_inlines(source);
        }
        let block = |kind| Block {
            kind,
            span: span.clone(),
            block_id: None,
        };
        match frame.open {
            Open::Document => unreachable!("the document frame has no end event"),
            Open::Paragraph => {
                let inlines = finish_inlines(frame.inlines, source, true);
                self.top().blocks.push(paragraph(inlines, span));
            }
            Open::Heading(level) => {
                let content = finish_inlines(frame.inlines, source, true);
                self.top()
                    .blocks
                    .push(block(BlockKind::Heading { level, content }));
            }
            Open::Quote => {
                let kind =
                    callout(frame.blocks, source).map_or_else(BlockKind::Quote, BlockKind::Callout);
                self.top().blocks.push(block(kind));
            }
            Open::Code(language) => self.top().blocks.push(block(BlockKind::Code {
                language,
                code: frame.text,
            })),
            Open::Html => self.top().blocks.push(block(BlockKind::Html(frame.text))),
            Open::List(start) => self.top().blocks.push(block(BlockKind::List {
                start,
                items: frame.items,
            })),
            Open::Item => {
                self.top().items.push(ListItem {
                    checked: frame.checked,
                    blocks: frame.blocks,
                    span,
                });
            }
            Open::Footnote(label) => {
                self.top().blocks.push(block(BlockKind::Footnote {
                    label,
                    blocks: frame.blocks,
                }));
            }
            Open::Table(alignments) => {
                let table = Table {
                    alignments,
                    header: frame.header,
                    rows: frame.rows,
                };
                self.top().blocks.push(block(BlockKind::Table(table)));
            }
            Open::TableHead => self.top().header = frame.cells,
            Open::TableRow => self.top().rows.push(frame.cells),
            Open::TableCell => {
                let cell = finish_inlines(frame.inlines, source, true);
                self.top().cells.push(cell);
            }
            Open::Emphasis => self.wrap(InlineKind::Emphasis, frame.inlines, span),
            Open::Strong => self.wrap(InlineKind::Strong, frame.inlines, span),
            Open::Strikethrough => self.wrap(InlineKind::Strikethrough, frame.inlines, span),
            Open::Link(destination, embed) => {
                // Text inside links is not scanned for tags, as in Obsidian.
                let content = finish_inlines(frame.inlines, source, false);
                self.push_inline(
                    InlineKind::Link(Link {
                        destination,
                        embed,
                        content,
                    }),
                    span,
                );
            }
            Open::Frontmatter => self.frontmatter = Some((Frontmatter::parse(&frame.text), span)),
            Open::Transparent => {
                let top = self.top();
                top.blocks.append(&mut frame.blocks);
                top.inlines.append(&mut frame.inlines);
            }
        }
    }

    fn wrap(
        &mut self,
        kind: fn(Vec<Inline>) -> InlineKind,
        inlines: Vec<Inline>,
        span: Range<usize>,
    ) {
        let content = finish_inlines(inlines, self.source, true);
        self.push_inline(kind(content), span);
    }
}

fn alignment(alignment: MdAlignment) -> Alignment {
    match alignment {
        MdAlignment::None => Alignment::None,
        MdAlignment::Left => Alignment::Left,
        MdAlignment::Center => Alignment::Center,
        MdAlignment::Right => Alignment::Right,
    }
}

fn destination(link_type: LinkType, dest: &str) -> Destination {
    let internal = |kind, dest: &str| {
        let (target, subpath) = split_subpath(dest);
        Destination::Internal {
            kind,
            target: target.to_owned(),
            subpath,
        }
    };
    match link_type {
        LinkType::WikiLink { .. } => internal(LinkKind::Wiki, dest),
        LinkType::Autolink | LinkType::Email => Destination::External(dest.to_owned()),
        _ if is_external(dest) || dest.is_empty() => Destination::External(dest.to_owned()),
        _ => internal(
            LinkKind::Markdown,
            &percent_decode_str(dest).decode_utf8_lossy(),
        ),
    }
}

/// A paragraph block, with a trailing `^id` moved from its text to the block.
fn paragraph(mut inlines: Vec<Inline>, span: Range<usize>) -> Block {
    let mut block_id = None;
    if let Some(Inline {
        kind: InlineKind::Text(text),
        span: text_span,
    }) = inlines.last_mut()
        && let Some((cut, id)) = trailing_block_id(text)
    {
        block_id = Some(id.to_owned());
        let removed = text.len() - cut;
        text.truncate(cut);
        text_span.end = text_span.end.saturating_sub(removed).max(text_span.start);
        if text.is_empty() {
            inlines.pop();
        }
    }
    Block {
        kind: BlockKind::Paragraph(inlines),
        span,
        block_id,
    }
}

/// Split tags out of text (when `scan_tags`) and pair `==` highlight markers.
fn finish_inlines(inlines: Vec<Inline>, source: &str, scan_tags: bool) -> Vec<Inline> {
    let mut pieces = Vec::with_capacity(inlines.len());
    for inline in inlines {
        match inline.kind {
            InlineKind::Text(text) => {
                split_text(&text, inline.span, source, scan_tags, &mut pieces)
            }
            kind => pieces.push(Piece::Node(Inline {
                kind,
                span: inline.span,
            })),
        }
    }
    pair_highlights(pieces)
}

/// Text split into nodes and `==` markers before highlight pairing.
enum Piece {
    Node(Inline),
    Marker {
        span: Range<usize>,
        can_open: bool,
        can_close: bool,
    },
}

/// Split one text node at tags and `==` markers.
fn split_text(
    text: &str,
    span: Range<usize>,
    source: &str,
    scan_tags: bool,
    pieces: &mut Vec<Piece>,
) {
    // Offsets inside `text` map to the source only when the text is a verbatim slice
    // (no escapes or entities); otherwise every piece gets the whole span.
    let exact = source.get(span.clone()) == Some(text);
    let piece_span = |range: Range<usize>| {
        if exact {
            span.start + range.start..span.start + range.end
        } else {
            span.clone()
        }
    };
    let mut cuts: Vec<(Range<usize>, Option<&str>)> = Vec::new();
    if scan_tags {
        let escaped = is_escaped(source, span.start);
        cuts.extend(find_tags(text, escaped).map(|(range, name)| (range, Some(name))));
    }
    let mut search = 0;
    while let Some(found) = text[search..].find("==") {
        let start = search + found;
        // `===` and longer runs are not markers.
        let run_end = start
            + text[start..]
                .bytes()
                .take_while(|&byte| byte == b'=')
                .count();
        if run_end - start == 2 {
            cuts.push((start..start + 2, None));
        }
        search = run_end;
    }
    cuts.sort_unstable_by_key(|(range, _)| range.start);
    let mut position = 0;
    let push_text = |pieces: &mut Vec<Piece>, range: Range<usize>| {
        if !range.is_empty() {
            pieces.push(Piece::Node(Inline {
                kind: InlineKind::Text(text[range.clone()].to_owned()),
                span: piece_span(range),
            }));
        }
    };
    for (range, tag) in cuts {
        if range.start < position {
            continue;
        }
        push_text(pieces, position..range.start);
        match tag {
            Some(name) => pieces.push(Piece::Node(Inline {
                kind: InlineKind::Tag(name.to_owned()),
                span: piece_span(range.clone()),
            })),
            None => pieces.push(Piece::Marker {
                span: piece_span(range.clone()),
                // Look at the neighbors in the whole source when offsets are exact, so a
                // marker next to another inline (`==**bold**==`) still sees it.
                can_open: if exact {
                    &source[span.start + range.end..]
                } else {
                    &text[range.end..]
                }
                .chars()
                .next()
                .is_some_and(|c| !c.is_whitespace()),
                can_close: if exact {
                    &source[..span.start + range.start]
                } else {
                    &text[..range.start]
                }
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_whitespace()),
            }),
        }
        position = range.end;
    }
    push_text(pieces, position..text.len());
}

/// Pair `==` markers left to right into highlights; unpaired markers stay text.
fn pair_highlights(pieces: Vec<Piece>) -> Vec<Inline> {
    let marker_text = |span: Range<usize>| Inline {
        kind: InlineKind::Text("==".to_owned()),
        span,
    };
    let mut output: Vec<Inline> = Vec::with_capacity(pieces.len());
    let mut open: Option<(usize, Range<usize>)> = None;
    for piece in pieces {
        match piece {
            Piece::Node(inline) => output.push(inline),
            Piece::Marker {
                span,
                can_open,
                can_close,
            } => match open.take() {
                Some((index, open_span)) if can_close && index < output.len() => {
                    let content = output.split_off(index);
                    output.push(Inline {
                        kind: InlineKind::Highlight(content),
                        span: open_span.start..span.end,
                    });
                }
                previous => {
                    if let Some((index, open_span)) = previous {
                        output.insert(index, marker_text(open_span));
                    }
                    if can_open {
                        open = Some((output.len(), span));
                    } else {
                        output.push(marker_text(span));
                    }
                }
            },
        }
    }
    if let Some((index, span)) = open {
        output.insert(index, marker_text(span));
    }
    output
}

/// Turn a quote whose first line is `[!type]` into a callout; otherwise return the blocks.
fn callout(mut blocks: Vec<Block>, source: &str) -> Result<Callout, Vec<Block>> {
    let Some(Block {
        kind: BlockKind::Paragraph(inlines),
        ..
    }) = blocks.first()
    else {
        return Err(blocks);
    };
    let Some(Inline {
        kind: InlineKind::Text(first),
        ..
    }) = inlines.first()
    else {
        return Err(blocks);
    };
    let Some((kind, fold, title_start)) = callout_marker(first) else {
        return Err(blocks);
    };
    // The title is a suffix of the first text, so when that text is a verbatim source
    // slice the title's span can be narrowed to the title alone.
    let verbatim = source.get(inlines[0].span.clone()) == Some(first.as_str());
    let (kind, title_start) = (kind.to_lowercase(), title_start.trim_start().to_owned());
    let first_block = blocks.remove(0);
    let (BlockKind::Paragraph(mut inlines), span) = (first_block.kind, first_block.span) else {
        unreachable!("checked above");
    };
    let first_span = inlines[0].span.clone();
    inlines.remove(0);
    let line_end = inlines
        .iter()
        .position(|inline| matches!(inline.kind, InlineKind::SoftBreak | InlineKind::HardBreak))
        .unwrap_or(inlines.len());
    let mut body_inlines = inlines.split_off(line_end);
    let mut title = Vec::with_capacity(inlines.len() + 1);
    if !title_start.is_empty() {
        let span = if verbatim {
            first_span.end - title_start.len()..first_span.end
        } else {
            first_span
        };
        title.push(Inline {
            kind: InlineKind::Text(title_start),
            span,
        });
    }
    title.append(&mut inlines);
    if !body_inlines.is_empty() {
        body_inlines.remove(0);
    }
    let mut body = Vec::with_capacity(blocks.len() + 1);
    if !body_inlines.is_empty() {
        let body_span = body_inlines[0].span.start..span.end;
        body.push(Block {
            kind: BlockKind::Paragraph(body_inlines),
            span: body_span,
            block_id: first_block.block_id,
        });
    }
    body.append(&mut blocks);
    Ok(Callout {
        kind,
        fold,
        title,
        body,
    })
}

/// Parse `[!type]`, `[!type]+` or `[!type]-` at the start of text.
fn callout_marker(text: &str) -> Option<(&str, Option<CalloutFold>, &str)> {
    let rest = text.strip_prefix("[!")?;
    let close = rest.find(']')?;
    let kind = &rest[..close];
    if kind.is_empty()
        || !kind
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
    {
        return None;
    }
    let after = &rest[close + 1..];
    Some(match after.chars().next() {
        Some('+') => (kind, Some(CalloutFold::Expanded), &after[1..]),
        Some('-') => (kind, Some(CalloutFold::Collapsed), &after[1..]),
        _ => (kind, None, after),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &str) -> InlineKind {
        InlineKind::Text(value.to_owned())
    }

    fn kinds(inlines: &[Inline]) -> Vec<&InlineKind> {
        inlines.iter().map(Inline::kind).collect()
    }

    fn first_paragraph(document: &Document) -> &[Inline] {
        match document.blocks()[0].kind() {
            BlockKind::Paragraph(inlines) => inlines,
            other => panic!("expected paragraph, got {other:?}"),
        }
    }

    #[test]
    fn tags_and_highlights_become_inlines_with_exact_spans() {
        let source = "a #tag ==lit **bold**== b";
        let document = parse_document(source);

        let inlines = first_paragraph(&document);

        assert_eq!(inlines[0].kind(), &text("a "));
        assert_eq!(inlines[1].kind(), &InlineKind::Tag("tag".into()));
        assert_eq!(&source[inlines[1].span()], "#tag");
        let InlineKind::Highlight(content) = inlines[3].kind() else {
            panic!("no highlight")
        };
        assert_eq!(&source[inlines[3].span()], "==lit **bold**==");
        assert!(matches!(content[1].kind(), InlineKind::Strong(_)));
    }

    #[test]
    fn unpaired_or_spaced_markers_stay_text() {
        let document = parse_document("a == b and ==open and x===y");

        let all: String = first_paragraph(&document)
            .iter()
            .map(|inline| match inline.kind() {
                InlineKind::Text(value) => value.as_str(),
                other => panic!("unexpected {other:?}"),
            })
            .collect();

        assert_eq!(all, "a == b and ==open and x===y");
    }

    #[test]
    fn tags_inside_links_and_code_are_text() {
        let document = parse_document("[#no](x.md) `#no` #yes");

        let tags = first_paragraph(&document)
            .iter()
            .filter(|inline| matches!(inline.kind(), InlineKind::Tag(_)))
            .count();

        assert_eq!(tags, 1);
    }

    #[test]
    fn callout_with_type_fold_title_and_body() {
        let document =
            parse_document("> [!Warning]- Be **careful**\n> First line\n>\n> Second para\n");

        let BlockKind::Callout(callout) = document.blocks()[0].kind() else {
            panic!("no callout")
        };
        assert_eq!(callout.kind(), "warning");
        assert_eq!(callout.fold(), Some(CalloutFold::Collapsed));
        assert_eq!(kinds(callout.title())[0], &text("Be "));
        assert!(matches!(callout.title()[1].kind(), InlineKind::Strong(_)));
        assert_eq!(callout.body().len(), 2);
    }

    #[test]
    fn callout_without_title_and_nested_callout() {
        let document = parse_document("> [!note]\n> > [!custom-type]+ Inner\n> > text\n");

        let BlockKind::Callout(outer) = document.blocks()[0].kind() else {
            panic!("no callout")
        };
        assert!(outer.title().is_empty());
        let BlockKind::Callout(inner) = outer.body()[0].kind() else {
            panic!("no inner callout")
        };
        assert_eq!(inner.kind(), "custom-type");
        assert_eq!(inner.fold(), Some(CalloutFold::Expanded));
    }

    #[test]
    fn plain_quote_stays_a_quote() {
        let document = parse_document("> [not a callout]\n> [!bad type]\n");

        assert!(matches!(document.blocks()[0].kind(), BlockKind::Quote(_)));
    }

    #[test]
    fn block_ids_move_from_text_to_block() {
        let document = parse_document("Para ^p1\n\n- task item ^i1\n");

        assert_eq!(document.blocks()[0].block_id(), Some("p1"));
        assert_eq!(kinds(first_paragraph(&document)), vec![&text("Para")]);
        let BlockKind::List { items, .. } = document.blocks()[1].kind() else {
            panic!("no list")
        };
        assert_eq!(items[0].blocks()[0].block_id(), Some("i1"));
    }

    #[test]
    fn lists_tasks_and_nesting() {
        let document = parse_document("3. [x] done\n4. [ ] open\n   - child\n");

        let BlockKind::List { start, items } = document.blocks()[0].kind() else {
            panic!("no list")
        };
        assert_eq!(*start, Some(3));
        assert_eq!(items[0].checked(), Some(true));
        assert_eq!(items[1].checked(), Some(false));
        assert!(matches!(
            items[1].blocks()[1].kind(),
            BlockKind::List { start: None, .. }
        ));
    }

    #[test]
    fn links_embeds_and_external_urls() {
        let document = parse_document(
            "[[Note#H|shown]] ![[img.png|200]] [site](https://x.y) <https://a.b> ![](pic%201.png)",
        );

        let links: Vec<&Link> = first_paragraph(&document)
            .iter()
            .filter_map(|inline| match inline.kind() {
                InlineKind::Link(link) => Some(link),
                _ => None,
            })
            .collect();

        assert_eq!(
            links[0].destination(),
            &Destination::Internal {
                kind: LinkKind::Wiki,
                target: "Note".into(),
                subpath: Some(Subpath::Heading("H".into()))
            }
        );
        assert_eq!(kinds(links[0].content()), vec![&text("shown")]);
        assert!(links[1].is_embed());
        assert_eq!(
            links[2].destination(),
            &Destination::External("https://x.y".into())
        );
        assert_eq!(
            links[3].destination(),
            &Destination::External("https://a.b".into())
        );
        assert!(
            matches!(links[4].destination(), Destination::Internal { target, .. } if target == "pic 1.png")
        );
    }

    #[test]
    fn code_math_table_footnote_rule_html() {
        let source = "```mermaid extra\ngraph TD\n```\n\n$$x^2$$ and $y$\n\n| a | b |\n|:--|--:|\n| 1 | 2 |\n\nref[^n]\n\n[^n]: note\n\n---\n\n<div>hi</div>\n";

        let blocks = parse_document(source).blocks().to_vec();

        assert_eq!(
            blocks[0].kind(),
            &BlockKind::Code {
                language: Some("mermaid".into()),
                code: "graph TD\n".into()
            }
        );
        let BlockKind::Paragraph(math) = blocks[1].kind() else {
            panic!("no math paragraph")
        };
        assert_eq!(
            math[0].kind(),
            &InlineKind::Math {
                tex: "x^2".into(),
                display: true
            }
        );
        let BlockKind::Table(table) = blocks[2].kind() else {
            panic!("no table")
        };
        assert_eq!(table.alignments(), [Alignment::Left, Alignment::Right]);
        assert_eq!(table.header().len(), 2);
        assert_eq!(table.rows().len(), 1);
        assert!(blocks.iter().any(
            |block| matches!(block.kind(), BlockKind::Footnote { label, .. } if label == "n")
        ));
        assert!(blocks.iter().any(|block| block.kind() == &BlockKind::Rule));
        assert!(
            blocks
                .iter()
                .any(|block| block.kind() == &BlockKind::Html("<div>hi</div>\n".into()))
        );
    }

    #[test]
    fn frontmatter_is_parsed_and_comments_dropped() {
        let source = "---\ntitle: T\n---\nvisible %%hidden%% text\n\n%%\n# gone\n%%\n";

        let document = parse_document(source);

        assert!(
            document
                .frontmatter()
                .and_then(|frontmatter| frontmatter.get("title"))
                .is_some()
        );
        assert_eq!(
            &source[document.frontmatter_span().unwrap()],
            "---\ntitle: T\n---"
        );
        assert_eq!(document.blocks().len(), 1);
        assert_eq!(
            kinds(first_paragraph(&document)),
            vec![&text("visible "), &text(" text")]
        );
    }

    #[test]
    fn top_level_spans_are_ordered_and_in_bounds() {
        let source = "# H\n\npara\n\n- a\n- b\n\n> q\n\n```\nc\n```\n";

        let blocks = parse_document(source).blocks().to_vec();

        assert!(
            blocks
                .windows(2)
                .all(|pair| pair[0].span().end <= pair[1].span().start)
        );
        assert!(blocks.iter().all(|block| block.span().end <= source.len()));
    }
}
