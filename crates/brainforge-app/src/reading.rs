//! Reading view: a note's syntax tree rendered with egui widgets.
//!
//! Links are clickable, task boxes toggle the source, embeds show images and other
//! notes (or one of their sections), code is highlighted and Mermaid blocks become
//! diagrams, and `query` blocks show live search results.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;

use brainforge_markdown::{
    Block, BlockKind, Callout, CalloutFold, CodeTheme, Destination, Document, Frontmatter, HtmlRun,
    Inline, InlineKind, PropertyValue, Subpath, highlight_code, html_runs, parse_document,
};
use egui::text::{LayoutJob, TextFormat};
use egui::{
    Color32, CursorIcon, FontId, Frame, Grid, Image, Label, Margin, RichText, Role, Sense, Stroke,
    Ui, Vec2, WidgetInfo, vec2,
};

use crate::diagrams::DiagramCache;
use crate::editor::HitTarget;
use crate::editor::preview::{EditorStyle, is_image_path};
use crate::search::{QueryBlock, show_hits};

/// Embedded notes nest at most this deep (stops embed loops).
const MAX_EMBED_DEPTH: usize = 3;
/// Tallest an embedded image is drawn.
const MAX_IMAGE_HEIGHT: f32 = 600.0;

/// Looks up what embeds point at.
pub trait ReadingResolver {
    /// A `file://` URI for an embedded image.
    fn image_uri(&self, target: &str) -> Option<String>;
    /// Text of an embedded note.
    fn note_text(&self, target: &str) -> Option<String>;
    /// Results of an embedded `query` block, searched in the background.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Repainted when a search finishes
    /// * `source` - The block's text (the query)
    fn query(&self, ctx: &egui::Context, source: &str) -> QueryBlock;
}

/// Something the reader did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadingAction {
    /// A link was clicked.
    Open(HitTarget),
    /// A link is hovered with Ctrl held.
    Hover(HitTarget),
    /// A task box was clicked; byte offset of the char inside `[ ]` in the source.
    ToggleTask(usize),
}

/// Highlighted code blocks, cached by content.
#[derive(Debug, Default)]
pub struct CodeCache {
    jobs: HashMap<u64, Arc<LayoutJob>>,
}

impl CodeCache {
    fn job(
        &mut self,
        code: &str,
        language: Option<&str>,
        theme: CodeTheme,
        font: &FontId,
        fallback: Color32,
    ) -> Arc<LayoutJob> {
        let mut hasher = DefaultHasher::new();
        (
            code,
            language,
            theme == CodeTheme::Dark,
            font.size.to_bits(),
        )
            .hash(&mut hasher);
        let key = hasher.finish();
        if self.jobs.len() > 512 {
            self.jobs.clear();
        }
        Arc::clone(self.jobs.entry(key).or_insert_with(|| {
            let mut job = LayoutJob::default();
            let spans = language.and_then(|language| highlight_code(code, language, theme));
            match spans {
                Some(spans) => {
                    for span in spans {
                        let [red, green, blue, alpha] = span.color();
                        let mut format = TextFormat::simple(
                            font.clone(),
                            Color32::from_rgba_unmultiplied(red, green, blue, alpha),
                        );
                        format.italics = span.is_italic();
                        job.append(&code[span.range()], 0.0, format);
                    }
                }
                None => job.append(code, 0.0, TextFormat::simple(font.clone(), fallback)),
            }
            Arc::new(job)
        }))
    }
}

/// Shared state for rendering one note.
pub struct ReadingEnv<'a> {
    /// The note's Markdown (spans index into it).
    pub source: &'a str,
    /// Embed lookups.
    pub resolver: &'a dyn ReadingResolver,
    /// Rendered diagrams.
    pub diagrams: &'a mut DiagramCache,
    /// Highlighted code.
    pub code: &'a mut CodeCache,
    /// Diagram and code colors.
    pub code_theme: CodeTheme,
    /// Collected actions.
    pub actions: Vec<ReadingAction>,
    /// Current embed nesting.
    depth: usize,
    style: EditorStyle,
}

impl<'a> ReadingEnv<'a> {
    /// Prepare to render a note.
    ///
    /// # Arguments
    ///
    /// * `ui` - For colors and fonts
    /// * `source` - The note's Markdown
    /// * `resolver` - Embed lookups
    /// * `diagrams` - Diagram cache
    /// * `code` - Code highlighting cache
    /// * `code_theme` - Code and diagram colors
    pub fn new(
        ui: &Ui,
        source: &'a str,
        resolver: &'a dyn ReadingResolver,
        diagrams: &'a mut DiagramCache,
        code: &'a mut CodeCache,
        code_theme: CodeTheme,
    ) -> Self {
        Self {
            source,
            resolver,
            diagrams,
            code,
            code_theme,
            actions: Vec::new(),
            depth: 0,
            style: EditorStyle::from_visuals(ui.visuals(), crate::editor::view::FONT_SIZE),
        }
    }
}

/// Render a whole document: properties, then blocks.
///
/// # Arguments
///
/// * `ui` - Where to draw
/// * `document` - Parsed note
/// * `env` - Rendering state; actions are added to `env.actions`
pub fn show_document(ui: &mut Ui, document: &Document, env: &mut ReadingEnv<'_>) {
    if let Some(frontmatter) = document.frontmatter() {
        properties(ui, frontmatter, env);
    }
    show_blocks(ui, document.blocks(), env);
}

fn properties(ui: &mut Ui, frontmatter: &Frontmatter, env: &ReadingEnv<'_>) {
    if frontmatter.properties().is_empty() {
        return;
    }
    Frame::group(ui.style()).show(ui, |ui| {
        Grid::new(ui.next_auto_id())
            .num_columns(2)
            .spacing(vec2(16.0, 4.0))
            .show(ui, |ui| {
                for property in frontmatter.properties() {
                    ui.label(RichText::new(property.key()).color(env.style.weak));
                    ui.label(property_text(property.value()));
                    ui.end_row();
                }
            });
    });
    ui.add_space(8.0);
}

fn property_text(value: &PropertyValue) -> String {
    match value {
        PropertyValue::Empty => String::new(),
        PropertyValue::Text(text) | PropertyValue::Date(text) | PropertyValue::DateTime(text) => {
            text.clone()
        }
        PropertyValue::List(items) => items.join(", "),
        PropertyValue::Number(number) => number.to_string(),
        PropertyValue::Checkbox(checked) => if *checked { "Yes" } else { "No" }.to_owned(),
    }
}

/// Render blocks one after another.
///
/// # Arguments
///
/// * `ui` - Where to draw
/// * `blocks` - Blocks to draw: a slice, or the `Vec<&Block>` from [`section`]
/// * `env` - Rendering state
pub fn show_blocks<'b>(
    ui: &mut Ui,
    blocks: impl IntoIterator<Item = &'b Block>,
    env: &mut ReadingEnv<'_>,
) {
    for block in blocks {
        show_block(ui, block, env);
        ui.add_space(6.0);
    }
}

fn show_block(ui: &mut Ui, block: &Block, env: &mut ReadingEnv<'_>) {
    match block.kind() {
        BlockKind::Paragraph(inlines) => paragraph(ui, inlines, env, &env.style.plain()),
        BlockKind::Heading { level, content } => {
            let mut format = env.style.plain();
            format.font_id.size = env.style.heading_size(*level);
            format.color = env.style.strong;
            ui.add_space(4.0);
            paragraph(ui, content, env, &format);
        }
        BlockKind::Quote(children) => {
            let response = Frame::new()
                .inner_margin(Margin {
                    left: 12,
                    right: 4,
                    top: 2,
                    bottom: 2,
                })
                .show(ui, |ui| show_blocks(ui, children, env))
                .response;
            let rect = response.rect;
            ui.painter().vline(
                rect.left() + 2.0,
                rect.y_range(),
                Stroke::new(3.0, env.style.weak),
            );
        }
        BlockKind::Callout(callout) => show_callout(ui, callout, env),
        BlockKind::List { start, items } => {
            for (index, item) in items.iter().enumerate() {
                ui.horizontal_top(|ui| {
                    match (item.checked(), start) {
                        (Some(checked), _) => {
                            let mut value = checked;
                            let name =
                                item.blocks()
                                    .first()
                                    .map_or_else(String::new, |block| match block.kind() {
                                        BlockKind::Paragraph(inlines) => plain_text(inlines),
                                        _ => String::new(),
                                    });
                            let response = ui.checkbox(&mut value, "");
                            response.widget_info(|| {
                                WidgetInfo::selected(Role::CheckBox, true, checked, &name)
                            });
                            if response.clicked()
                                && let Some(offset) = task_offset(env.source, item.span())
                            {
                                env.actions.push(ReadingAction::ToggleTask(offset));
                            }
                        }
                        (None, Some(first)) => {
                            ui.label(format!("{}.", first + index as u64));
                        }
                        (None, None) => {
                            let (rect, _) = ui.allocate_exact_size(
                                vec2(14.0, env.style.body.size),
                                Sense::hover(),
                            );
                            ui.painter()
                                .circle_filled(rect.center(), 2.5, env.style.text);
                        }
                    }
                    ui.vertical(|ui| show_blocks_tight(ui, item.blocks(), env));
                });
            }
        }
        BlockKind::Code { language, code } => code_block(ui, language.as_deref(), code, env),
        BlockKind::Table(table) => {
            Frame::group(ui.style()).show(ui, |ui| {
                Grid::new(ui.next_auto_id())
                    .striped(true)
                    .spacing(vec2(16.0, 6.0))
                    .show(ui, |ui| {
                        let mut header = env.style.plain();
                        header.color = env.style.strong;
                        for cell in table.header() {
                            inline_label(ui, cell, env, &header);
                        }
                        ui.end_row();
                        for row in table.rows() {
                            for cell in row {
                                inline_label(ui, cell, env, &env.style.plain());
                            }
                            ui.end_row();
                        }
                    });
            });
        }
        BlockKind::Rule => {
            ui.separator();
        }
        BlockKind::Html(html) => show_html(ui, html, env),
        BlockKind::Footnote { label, blocks } => {
            ui.horizontal_top(|ui| {
                ui.label(
                    RichText::new(format!("[{label}]"))
                        .color(env.style.link)
                        .small(),
                );
                ui.vertical(|ui| show_blocks_tight(ui, blocks, env));
            });
        }
    }
}

/// List item content: no extra space between paragraphs.
fn show_blocks_tight(ui: &mut Ui, blocks: &[Block], env: &mut ReadingEnv<'_>) {
    for block in blocks {
        show_block(ui, block, env);
    }
}

/// Byte offset of the mark inside a task item's `[ ]`.
fn task_offset(source: &str, span: Range<usize>) -> Option<usize> {
    let text = source.get(span.clone())?;
    let open = text.find('[')?;
    matches!(text.get(open + 1..open + 3), Some(" ]" | "x]" | "X]"))
        .then_some(span.start + open + 1)
}

fn show_callout(ui: &mut Ui, callout: &Callout, env: &mut ReadingEnv<'_>) {
    let color = callout_color(callout.kind());
    let id = ui.next_auto_id();
    Frame::new()
        .fill(color.gamma_multiply(0.12))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.6)))
        .corner_radius(4.0)
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let mut title = env.style.plain();
            title.color = color;
            let title_inlines = callout.title();
            let header = |ui: &mut Ui, env: &mut ReadingEnv<'_>| {
                if title_inlines.is_empty() {
                    ui.label(
                        RichText::new(capitalize(callout.kind()))
                            .color(color)
                            .strong(),
                    );
                } else {
                    paragraph(ui, title_inlines, env, &title);
                }
            };
            match callout.fold() {
                None => {
                    header(ui, env);
                    show_blocks(ui, callout.body(), env);
                }
                Some(fold) => {
                    let open = fold == CalloutFold::Expanded;
                    egui::collapsing_header::CollapsingState::load_with_default_open(
                        ui.ctx(),
                        id,
                        open,
                    )
                    .show_header(ui, |ui| header(ui, env))
                    .body(|ui| show_blocks(ui, callout.body(), env));
                }
            }
        });
}

/// Accent color by callout type, following Obsidian's groups.
fn callout_color(kind: &str) -> Color32 {
    match kind {
        "tip" | "hint" | "important" => Color32::from_rgb(0x00, 0xbf, 0xa5),
        "success" | "check" | "done" => Color32::from_rgb(0x08, 0xb9, 0x4e),
        "question" | "help" | "faq" | "warning" | "caution" | "attention" => {
            Color32::from_rgb(0xec, 0x75, 0x00)
        }
        "failure" | "fail" | "missing" | "danger" | "error" | "bug" => {
            Color32::from_rgb(0xe9, 0x31, 0x47)
        }
        "example" => Color32::from_rgb(0x78, 0x52, 0xee),
        "quote" | "cite" => Color32::from_rgb(0x9e, 0x9e, 0x9e),
        _ => Color32::from_rgb(0x08, 0x6d, 0xdd),
    }
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

fn code_block(ui: &mut Ui, language: Option<&str>, code: &str, env: &mut ReadingEnv<'_>) {
    if language == Some("query") {
        return query_block(ui, code, env);
    }
    if language == Some("mermaid") {
        match env.diagrams.get(code, env.code_theme) {
            Ok(image) => {
                let width = ui.available_width().min(image.size.x);
                ui.add(Image::from_bytes(image.uri.clone(), image.bytes.clone()).max_width(width));
                return;
            }
            Err(error) => {
                ui.label(RichText::new(error).color(env.style.error).small());
            }
        }
    }
    let job = env.code.job(
        code.trim_end_matches('\n'),
        language,
        env.code_theme,
        &env.style.mono,
        env.style.text,
    );
    Frame::new()
        .fill(env.style.code_bg)
        .corner_radius(4.0)
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let mut job = (*job).clone();
            job.wrap.max_width = ui.available_width();
            ui.label(job);
        });
}

/// An embedded search: its matching files and lines; clicking one opens the file.
fn query_block(ui: &mut Ui, code: &str, env: &mut ReadingEnv<'_>) {
    Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        match env.resolver.query(ui.ctx(), code.trim()) {
            QueryBlock::Pending => {
                ui.weak("Searching...");
            }
            QueryBlock::Error(error) => {
                ui.label(RichText::new(error).color(env.style.error).small());
            }
            QueryBlock::Results(hits) => {
                ui.weak(match hits.total {
                    1 => "1 result".to_owned(),
                    total => format!("{total} results"),
                });
                if let Some((path, _)) = show_hits(ui, &hits) {
                    let target = HitTarget::Note(path.as_str().to_owned());
                    env.actions.push(ReadingAction::Open(target));
                }
            }
        }
    });
}

fn show_html(ui: &mut Ui, html: &str, env: &mut ReadingEnv<'_>) {
    let mut job = LayoutJob::default();
    let mut links = Vec::new();
    let flush = |ui: &mut Ui,
                 job: &mut LayoutJob,
                 links: &mut Vec<(Range<usize>, HitTarget)>,
                 env: &mut ReadingEnv<'_>| {
        if !job.text.is_empty() {
            let full = std::mem::take(job);
            show_job(ui, full, std::mem::take(links), env);
        }
    };
    for run in html_runs(html) {
        match run {
            HtmlRun::Text { text, style } => {
                let mut format = env.style.plain();
                if style.bold || style.heading.is_some() {
                    format.color = env.style.strong;
                }
                if let Some(level) = style.heading {
                    format.font_id.size = env.style.heading_size(level);
                }
                format.italics = style.italic;
                if style.code {
                    format.font_id = env.style.mono.clone();
                    format.background = env.style.code_bg;
                }
                if style.strikethrough {
                    format.strikethrough = Stroke::new(1.0, format.color);
                }
                if style.underline {
                    format.underline = Stroke::new(1.0, format.color);
                }
                if style.highlight {
                    format.background = env.style.highlight_bg;
                }
                if style.small {
                    format.font_id.size *= 0.75;
                }
                if let Some(href) = &style.link {
                    format.color = env.style.link;
                    format.underline = Stroke::new(1.0, env.style.link);
                    let start = job.text.chars().count();
                    links.push((start..start + text.chars().count(), link_target(href)));
                }
                job.append(&text, 0.0, format);
            }
            HtmlRun::Break => job.append("\n", 0.0, env.style.plain()),
            HtmlRun::Image { src, alt } => {
                flush(ui, &mut job, &mut links, env);
                embedded_image(ui, &src, None, &alt, env);
            }
        }
    }
    flush(ui, &mut job, &mut links, env);
}

/// Internal path or URL to a click target.
fn link_target(href: &str) -> HitTarget {
    if href.contains("://") || href.starts_with("mailto:") {
        HitTarget::External(href.to_owned())
    } else {
        HitTarget::Note(href.to_owned())
    }
}

/// A paragraph: text runs as wrapped labels, embeds as their own widgets.
fn paragraph(ui: &mut Ui, inlines: &[Inline], env: &mut ReadingEnv<'_>, format: &TextFormat) {
    let mut start = 0;
    for (index, inline) in inlines.iter().enumerate() {
        if let InlineKind::Link(link) = inline.kind()
            && link.is_embed()
        {
            if start < index {
                inline_label(ui, &inlines[start..index], env, format);
            }
            embed(ui, link, env);
            start = index + 1;
        }
    }
    if start < inlines.len() || inlines.is_empty() {
        inline_label(ui, &inlines[start..], env, format);
    }
}

fn embed(ui: &mut Ui, link: &brainforge_markdown::Link, env: &mut ReadingEnv<'_>) {
    let (target, subpath) = match link.destination() {
        Destination::Internal {
            target, subpath, ..
        } => (target.clone(), subpath.clone()),
        Destination::External(url) => {
            embedded_image(ui, url, None, url, env);
            return;
        }
    };
    let size_hint = link
        .content()
        .iter()
        .find_map(|inline| match inline.kind() {
            InlineKind::Text(text) => text.split('x').next()?.trim().parse::<f32>().ok(),
            _ => None,
        });
    if is_image_path(&target) {
        embedded_image(ui, &target, size_hint, &target, env);
        return;
    }
    let is_note =
        target.is_empty() || !target.contains('.') || target.to_ascii_lowercase().ends_with(".md");
    let text = is_note.then(|| env.resolver.note_text(&target)).flatten();
    let title = if target.is_empty() {
        "this note".to_owned()
    } else {
        target.clone()
    };
    Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        if ui
            .link(RichText::new(&title).color(env.style.link))
            .clicked()
        {
            env.actions
                .push(ReadingAction::Open(HitTarget::Note(target.clone())));
        }
        match text {
            Some(_) if env.depth >= MAX_EMBED_DEPTH => {
                ui.label(RichText::new("Embed nested too deeply").color(env.style.weak));
            }
            Some(text) => {
                let document = parse_document(&text);
                let blocks = section(document.blocks(), subpath.as_ref());
                let mut nested = ReadingEnv {
                    source: &text,
                    resolver: env.resolver,
                    diagrams: env.diagrams,
                    code: env.code,
                    code_theme: env.code_theme,
                    actions: Vec::new(),
                    depth: env.depth + 1,
                    style: env.style.clone(),
                };
                show_blocks(ui, blocks, &mut nested);
                // Task toggles inside an embed refer to the other note's text; only
                // navigation is passed up.
                env.actions.extend(
                    nested
                        .actions
                        .into_iter()
                        .filter(|action| !matches!(action, ReadingAction::ToggleTask(_))),
                );
            }
            None => {
                ui.label(
                    RichText::new(format!("{target} (not found or not a note)"))
                        .color(env.style.weak),
                );
            }
        }
    });
}

fn embedded_image(ui: &mut Ui, target: &str, width: Option<f32>, alt: &str, env: &ReadingEnv<'_>) {
    match env.resolver.image_uri(target) {
        Some(uri) => {
            let max_width = width.unwrap_or(f32::INFINITY).min(ui.available_width());
            ui.add(
                Image::new(uri)
                    .max_width(max_width)
                    .max_height(MAX_IMAGE_HEIGHT),
            );
        }
        None => {
            ui.label(RichText::new(format!("[image: {alt}]")).color(env.style.weak));
        }
    }
}

/// The blocks a subpath selects: a heading's section, or one block by ID.
///
/// # Arguments
///
/// * `blocks` - All top-level blocks of a note
/// * `subpath` - `#Heading` or `#^block-id`, or `None` for the whole note
pub fn section<'b>(blocks: &'b [Block], subpath: Option<&Subpath>) -> Vec<&'b Block> {
    match subpath {
        None => blocks.iter().collect(),
        Some(Subpath::Heading(wanted)) => {
            let found = blocks.iter().position(|block| match block.kind() {
                BlockKind::Heading { content, .. } => plain_text(content)
                    .trim()
                    .eq_ignore_ascii_case(wanted.trim()),
                _ => false,
            });
            let Some(start) = found else {
                return Vec::new();
            };
            let level = match blocks[start].kind() {
                BlockKind::Heading { level, .. } => *level,
                _ => 0,
            };
            let end = blocks[start + 1..]
                .iter()
                .position(|block| matches!(block.kind(), BlockKind::Heading { level: other, .. } if *other <= level))
                .map_or(blocks.len(), |offset| start + 1 + offset);
            blocks[start..end].iter().collect()
        }
        Some(Subpath::Block(id)) => find_block(blocks, id).into_iter().collect(),
    }
}

fn find_block<'b>(blocks: &'b [Block], id: &str) -> Option<&'b Block> {
    blocks.iter().find_map(|block| {
        if block.block_id() == Some(id) {
            return Some(block);
        }
        match block.kind() {
            BlockKind::Quote(children)
            | BlockKind::Footnote {
                blocks: children, ..
            } => find_block(children, id),
            BlockKind::Callout(callout) => find_block(callout.body(), id),
            BlockKind::List { items, .. } => {
                items.iter().find_map(|item| find_block(item.blocks(), id))
            }
            _ => None,
        }
    })
}

/// The visible text of inlines (for headings and outlines).
pub fn plain_text(inlines: &[Inline]) -> String {
    let mut text = String::new();
    for inline in inlines {
        match inline.kind() {
            InlineKind::Text(value) | InlineKind::Code(value) => text.push_str(value),
            InlineKind::Math { tex, .. } => text.push_str(tex),
            InlineKind::Tag(tag) => {
                text.push('#');
                text.push_str(tag);
            }
            InlineKind::Emphasis(children)
            | InlineKind::Strong(children)
            | InlineKind::Strikethrough(children)
            | InlineKind::Highlight(children) => text.push_str(&plain_text(children)),
            InlineKind::Link(link) => text.push_str(&plain_text(link.content())),
            InlineKind::SoftBreak | InlineKind::HardBreak => text.push(' '),
            InlineKind::FootnoteRef(_) | InlineKind::Html(_) => {}
        }
    }
    text
}

/// Inlines as one wrapped, clickable label.
fn inline_label(ui: &mut Ui, inlines: &[Inline], env: &mut ReadingEnv<'_>, format: &TextFormat) {
    let mut job = LayoutJob::default();
    let mut links = Vec::new();
    append_inlines(&mut job, &mut links, inlines, &env.style, format);
    show_job(ui, job, links, env);
}

/// Draw a layout job and handle clicks and Ctrl+hover on its link ranges.
fn show_job(
    ui: &mut Ui,
    mut job: LayoutJob,
    links: Vec<(Range<usize>, HitTarget)>,
    env: &mut ReadingEnv<'_>,
) {
    job.wrap.max_width = ui.available_width();
    let sense = if links.is_empty() {
        Sense::hover()
    } else {
        Sense::click()
    };
    let (position, galley, response) = Label::new(job).sense(sense).layout_in_ui(ui);
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, galley.text()));
    ui.painter()
        .galley(position, Arc::clone(&galley), env.style.text);
    if links.is_empty() {
        return;
    }
    let Some(pointer) = response.hover_pos() else {
        return;
    };
    let index = galley.cursor_from_pos(pointer - position).index.0;
    let Some((_, target)) = links.iter().find(|(range, _)| range.contains(&index)) else {
        return;
    };
    ui.set_cursor_icon(CursorIcon::PointingHand);
    if response.clicked() {
        env.actions.push(ReadingAction::Open(target.clone()));
    } else if ui.input(|input| input.modifiers.command) {
        env.actions.push(ReadingAction::Hover(target.clone()));
    }
}

fn append_inlines(
    job: &mut LayoutJob,
    links: &mut Vec<(Range<usize>, HitTarget)>,
    inlines: &[Inline],
    style: &EditorStyle,
    format: &TextFormat,
) {
    // Inline HTML tags arrive as separate siblings; open formatting tags style the
    // inlines after them until closed. The tag text itself is never shown.
    let mut open_tags: Vec<String> = Vec::new();
    for inline in inlines {
        let base = html_format(format, &open_tags, style);
        let format = &base;
        let mut styled = format.clone();
        match inline.kind() {
            InlineKind::Text(text) => job.append(text, 0.0, format.clone()),
            InlineKind::Code(code) => {
                styled.font_id = style.mono.clone();
                styled.background = style.code_bg;
                job.append(code, 0.0, styled);
            }
            InlineKind::Math { tex, .. } => {
                styled.font_id = style.mono.clone();
                styled.italics = true;
                job.append(tex, 0.0, styled);
            }
            InlineKind::Emphasis(children) => {
                styled.italics = true;
                append_inlines(job, links, children, style, &styled);
            }
            InlineKind::Strong(children) => {
                styled.color = style.strong;
                append_inlines(job, links, children, style, &styled);
            }
            InlineKind::Strikethrough(children) => {
                styled.strikethrough = Stroke::new(1.0, format.color);
                append_inlines(job, links, children, style, &styled);
            }
            InlineKind::Highlight(children) => {
                styled.background = style.highlight_bg;
                append_inlines(job, links, children, style, &styled);
            }
            InlineKind::Tag(tag) => {
                styled.color = style.link;
                job.append(&format!("#{tag}"), 0.0, styled);
            }
            InlineKind::Link(link) => {
                styled.color = style.link;
                styled.underline = Stroke::new(1.0, style.link);
                let start = job.text.chars().count();
                let target = match link.destination() {
                    Destination::Internal { target, .. } => HitTarget::Note(target.clone()),
                    Destination::External(url) => HitTarget::External(url.clone()),
                };
                if link.content().is_empty() {
                    let label = match link.destination() {
                        Destination::Internal {
                            target,
                            subpath: Some(Subpath::Heading(heading)),
                            ..
                        } => {
                            if target.is_empty() {
                                heading.clone()
                            } else {
                                format!("{target} > {heading}")
                            }
                        }
                        Destination::Internal { target, .. } => target.clone(),
                        Destination::External(url) => url.clone(),
                    };
                    job.append(&label, 0.0, styled);
                } else {
                    append_inlines(job, links, link.content(), style, &styled);
                }
                links.push((start..job.text.chars().count(), target));
            }
            InlineKind::FootnoteRef(label) => {
                styled.color = style.link;
                styled.font_id.size *= 0.75;
                job.append(&format!("[{label}]"), 0.0, styled);
            }
            InlineKind::SoftBreak => job.append(" ", 0.0, format.clone()),
            InlineKind::HardBreak => job.append("\n", 0.0, format.clone()),
            InlineKind::Html(html) => {
                let tag = html.trim().trim_start_matches('<');
                let closing = tag.starts_with('/');
                let name: String = tag
                    .trim_start_matches('/')
                    .chars()
                    .take_while(char::is_ascii_alphanumeric)
                    .collect::<String>()
                    .to_ascii_lowercase();
                if name == "br" {
                    job.append("\n", 0.0, format.clone());
                } else if closing {
                    if let Some(position) = open_tags.iter().rposition(|open| *open == name) {
                        open_tags.truncate(position);
                    }
                } else if !tag.ends_with("/>") && !name.is_empty() {
                    open_tags.push(name);
                }
            }
        }
    }
}

/// `format` with the styling of the open inline HTML tags applied.
fn html_format(format: &TextFormat, open_tags: &[String], style: &EditorStyle) -> TextFormat {
    let mut styled = format.clone();
    for tag in open_tags {
        match tag.as_str() {
            "b" | "strong" => styled.color = style.strong,
            "i" | "em" | "cite" => styled.italics = true,
            "u" | "ins" => styled.underline = Stroke::new(1.0, styled.color),
            "s" | "del" | "strike" => styled.strikethrough = Stroke::new(1.0, styled.color),
            "mark" => styled.background = style.highlight_bg,
            "code" | "kbd" => {
                styled.font_id = style.mono.clone();
                styled.background = style.code_bg;
            }
            "sub" | "sup" | "small" => styled.font_id.size *= 0.75,
            _ => {}
        }
    }
    styled
}

/// Size a hover preview window gets.
pub const HOVER_PREVIEW_SIZE: Vec2 = Vec2::new(420.0, 320.0);

#[cfg(test)]
mod tests {
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    use brainforge_search::Query;

    use super::*;
    use crate::search::{FileHits, Hits};

    struct Notes;

    impl ReadingResolver for Notes {
        fn image_uri(&self, _target: &str) -> Option<String> {
            None
        }

        fn note_text(&self, target: &str) -> Option<String> {
            (target == "Other")
                .then(|| "# Intro\nskip\n## Part\nEmbedded part text\n# Next\nno".to_owned())
        }

        fn query(&self, _ctx: &egui::Context, source: &str) -> QueryBlock {
            if source != "needle" {
                return QueryBlock::Error(format!("bad query {source}"));
            }
            let hits = Hits {
                total: 1,
                files: vec![FileHits {
                    path: brainforge_core::VaultPath::new("dir/Found.md").unwrap(),
                    lines: brainforge_search::line_matches(
                        &Query::parse("needle").unwrap().unwrap().highlights(),
                        "a needle line",
                        5,
                    ),
                }],
            };
            QueryBlock::Results(Arc::new(hits))
        }
    }

    fn render(source: &'static str, steps: impl FnOnce(&mut Harness<'_>)) -> Vec<ReadingAction> {
        let document = parse_document(source);
        let mut diagrams = DiagramCache::default();
        let mut code = CodeCache::default();
        let mut actions = Vec::new();
        {
            let mut harness = Harness::builder()
                .with_size(vec2(600.0, 800.0))
                .build_ui(|ui| {
                    let mut env = ReadingEnv::new(
                        ui,
                        source,
                        &Notes,
                        &mut diagrams,
                        &mut code,
                        CodeTheme::Dark,
                    );
                    show_document(ui, &document, &mut env);
                    actions.extend(env.actions);
                });
            harness.run();
            steps(&mut harness);
        }
        actions
    }

    #[test]
    fn renders_blocks_and_embeds() {
        let source = "---\nstatus: draft\n---\n# Title\n\n> [!tip] Remember\n> Body text\n\n\
                      | A | B |\n|---|---|\n| one | two |\n\n![[Other#Part]]\n\n<b>bold html</b>\n";

        render(source, |harness| {
            harness.get_by_label("Title");
            harness.get_by_label("status");
            harness.get_by_label("Remember");
            harness.get_by_label("Body text");
            harness.get_by_label("one");
            harness.get_by_label("Embedded part text");
            harness.get_by_label("bold html");
            assert!(harness.query_by_label("skip").is_none());
        });
    }

    #[test]
    fn query_blocks_list_results_and_open_them() {
        let source = "```query\nneedle\n```\n\n```query\nbroken\n```\n";

        let actions = render(source, |harness| {
            harness.get_by_label("1 result");
            harness.get_by_label("a needle line");
            harness.get_by_label("bad query broken");
            harness.get_by_label("dir/Found").click();
            harness.run();
        });

        assert_eq!(
            actions,
            [ReadingAction::Open(HitTarget::Note(
                "dir/Found.md".to_owned()
            ))]
        );
    }

    #[test]
    fn task_box_click_reports_source_offset() {
        let source = "- [ ] first\n- [x] second\n";

        let actions = render(source, |harness| {
            harness
                .get_all_by_role(egui::accesskit::Role::CheckBox)
                .next()
                .unwrap()
                .click();
            harness.run();
        });

        assert!(actions.contains(&ReadingAction::ToggleTask(3)));
    }

    #[test]
    fn section_by_heading_and_block_id() {
        let document = parse_document("# A\none\n## B\ntwo ^id\n# C\nthree\n");

        let heading = section(document.blocks(), Some(&Subpath::Heading("a".into())));
        let block = section(document.blocks(), Some(&Subpath::Block("id".into())));

        assert_eq!(heading.len(), 4);
        assert_eq!(block.len(), 1);
        assert_eq!(block[0].block_id(), Some("id"));
        assert!(section(document.blocks(), Some(&Subpath::Heading("zzz".into()))).is_empty());
    }

    #[test]
    fn task_offset_points_inside_brackets() {
        assert_eq!(task_offset("x - [ ] a", 2..9), Some(5));
        assert_eq!(task_offset("- a", 0..3), None);
    }

    #[test]
    fn plain_text_flattens_inlines() {
        let document = parse_document("# Hi **there** `x` [[A|b]] #t");

        let BlockKind::Heading { content, .. } = document.blocks()[0].kind() else {
            panic!("heading expected")
        };

        assert_eq!(plain_text(content), "Hi there x b #t");
    }
}
