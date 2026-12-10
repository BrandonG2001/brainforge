//! The editor widget: draws the visible lines of an [`EditBuffer`] and turns mouse and
//! keyboard input into edits.
//!
//! Only lines inside the scrolled-to area are laid out each frame. Line heights are
//! cached (and spliced when lines are added or removed) so the scroll bar stays right
//! without laying out the whole note.

use std::ops::Range;
use std::sync::Arc;

use brainforge_markdown::CodeTheme;
use egui::text::{CCursor, CharIndex, LayoutJob};
use egui::{
    CursorIcon, Event, EventFilter, Galley, Id, Image, Key, Modifiers, Pos2, Rect, Role,
    ScrollArea, Sense, Stroke, Ui, Vec2, WidgetInfo, pos2, vec2,
};

use super::buffer::{After, Edit, EditBuffer, EditKind, Selection, ViewId};
use super::commands;
use super::preview::{
    BlockContext, EditorStyle, Hit, HitTarget, LineKind, Preview, Segment, preview_line,
    shown_index, source_column,
};
use crate::diagrams::{DiagramCache, DiagramImage};

/// Body font size in points (before UI zoom).
pub const FONT_SIZE: f32 = 16.0;
/// Space around the text.
const PADDING: f32 = 12.0;
/// Extra space below each line.
const LINE_GAP: f32 = 3.0;
/// Most suggestions shown by autocomplete.
const COMPLETION_LIMIT: usize = 8;
/// Tallest an embedded image or diagram is drawn in live preview.
const MAX_EMBED_HEIGHT: f32 = 400.0;

/// How the editor shows text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EditorMode {
    /// Plain Markdown source.
    Source,
    /// Rendered, except on lines with a cursor or selection.
    #[default]
    LivePreview,
}

/// Finds misspelled words; plug in a dictionary to underline them.
pub trait SpellChecker {
    /// Byte ranges of misspelled words in `line`.
    fn misspelled(&self, line: &str) -> Vec<Range<usize>>;
}

/// What autocomplete is completing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKind {
    /// A note name after `[[`.
    Note,
    /// A tag after `#`.
    Tag,
}

/// Supplies autocomplete suggestions.
pub trait CompletionSource {
    /// Best matches for `query`, most relevant first, at most `limit`.
    fn complete(&self, kind: CompletionKind, query: &str, limit: usize) -> Vec<String>;
}

/// Turns embed targets into image URIs egui can load.
pub trait EmbedResolver {
    /// A `file://` URI for the image an embed points at, if it exists.
    fn image_uri(&self, target: &str) -> Option<String>;
}

/// Everything the editor needs from outside for one frame.
pub struct EditorEnv<'a> {
    /// Stable widget id (one per open note).
    pub id: Id,
    /// Source or live preview.
    pub mode: EditorMode,
    /// Optional spell checker.
    pub spell: Option<&'a dyn SpellChecker>,
    /// Autocomplete suggestions.
    pub completions: &'a dyn CompletionSource,
    /// Image lookup for embeds.
    pub embeds: &'a dyn EmbedResolver,
    /// Rendered Mermaid diagrams.
    pub diagrams: &'a mut DiagramCache,
    /// Diagram colors.
    pub code_theme: CodeTheme,
}

/// What happened in the editor this frame.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditorOutput {
    /// The text changed.
    pub changed: bool,
    /// A link was clicked (or Ctrl+clicked in source).
    pub open: Option<HitTarget>,
    /// A link is hovered with Ctrl held (show a preview).
    pub hover: Option<HitTarget>,
}

/// Find and replace bar state.
#[derive(Debug, Clone, Default)]
pub struct FindState {
    open: bool,
    replace_open: bool,
    query: String,
    replacement: String,
    case_sensitive: bool,
    matches: Vec<Range<usize>>,
    current: usize,
    computed_for: Option<(u64, String, bool)>,
    focus_query: bool,
}

/// An open autocomplete popup.
#[derive(Debug, Clone)]
struct Completion {
    kind: CompletionKind,
    /// Char position where the query starts (after `[[` or `#`).
    start: usize,
    query: String,
    items: Vec<String>,
    selected: usize,
}

/// A line as drawn last frame.
#[derive(Debug, Clone)]
struct DrawnLine {
    line: usize,
    /// Top, relative to the content's top.
    top: f32,
    height: f32,
    shape: Shape,
}

/// What a drawn line looks like.
#[derive(Debug, Clone)]
enum Shape {
    Text {
        galley: Arc<Galley>,
        /// `None` when shown chars are the source chars.
        segments: Option<Vec<Segment>>,
        hits: Vec<Hit>,
        kind: LineKind,
    },
    Image {
        uri: String,
        size: Vec2,
    },
    Diagram(DiagramImage, Vec2),
    Rule,
    Hidden,
}

/// An editing action run by the editor on its next frame, where line layout is
/// available (adding a cursor above needs to know where wrapped rows are).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorCommand {
    /// Toggle `**bold**`.
    Bold,
    /// Toggle `*italic*`.
    Italic,
    /// Toggle `` `code` ``.
    Code,
    /// Toggle `==highlight==`.
    Highlight,
    /// Toggle `~~strikethrough~~`.
    Strikethrough,
    /// Cycle a line between text, `- [ ]` and `- [x]`.
    ToggleTask,
    /// Set the heading level of the selected lines (0 removes the heading).
    Heading(u8),
    /// Indent the selected lines.
    Indent,
    /// Outdent the selected lines.
    Outdent,
    /// Undo the last change.
    Undo,
    /// Redo the last undone change.
    Redo,
    /// Select the whole note.
    SelectAll,
    /// Select the word at the cursor, or add the next match of the selection.
    SelectNextOccurrence,
    /// Add a cursor on the row above the primary cursor.
    AddCursorAbove,
    /// Add a cursor on the row below the primary cursor.
    AddCursorBelow,
    /// Open the find bar.
    Find,
    /// Open the find bar with the replace row.
    Replace,
    /// Go to the next find match.
    FindNext,
    /// Go to the previous find match.
    FindPrevious,
}

/// One editor view of a note. The text lives in a shared [`EditBuffer`] passed to
/// [`show`], so several views (split panes) can edit one note.
#[derive(Debug, Clone)]
pub struct EditorState {
    view: ViewId,
    /// Holds the shared buffer only while [`show`] runs, so the drawing code can reach
    /// it as `state.buffer`; an empty placeholder otherwise. Swapping is O(1).
    buffer: EditBuffer,
    /// Buffer revision the line caches match; `None` until first drawn.
    seen_revision: Option<u64>,
    pending: Vec<EditorCommand>,
    scroll_offset: f32,
    restore_scroll: Option<f32>,
    heights: Vec<f32>,
    layout_key: Option<(u32, EditorMode, u32)>,
    context: Option<(u64, Arc<BlockContext>)>,
    drawn: Vec<DrawnLine>,
    preferred_x: Option<f32>,
    find: FindState,
    ime: Option<Range<usize>>,
    completion: Option<Completion>,
    dismissed_completion: Option<usize>,
    scroll_to_cursor: bool,
    focus_requested: bool,
}

impl EditorState {
    /// A new view with its own cursor and scroll position.
    ///
    /// # Arguments
    ///
    /// * `view` - Id unique among the views of one buffer
    pub fn new(view: ViewId) -> Self {
        Self {
            view,
            buffer: EditBuffer::new(""),
            seen_revision: None,
            pending: Vec::new(),
            scroll_offset: 0.0,
            restore_scroll: None,
            heights: Vec::new(),
            layout_key: None,
            context: None,
            drawn: Vec::new(),
            preferred_x: None,
            find: FindState::default(),
            ime: None,
            completion: None,
            dismissed_completion: None,
            scroll_to_cursor: false,
            focus_requested: false,
        }
    }

    /// This view's id in the shared buffer.
    pub fn view(&self) -> ViewId {
        self.view
    }

    /// Run `command` on the next frame and focus the editor.
    pub fn queue(&mut self, command: EditorCommand) {
        self.pending.push(command);
        self.focus_requested = true;
    }

    /// Vertical scroll position in points, as of the last frame.
    pub fn scroll_offset(&self) -> f32 {
        self.scroll_offset
    }

    /// Scroll to `offset` on the next frame (restoring a saved workspace).
    pub fn set_scroll_offset(&mut self, offset: f32) {
        self.restore_scroll = Some(offset);
    }

    /// Focus the editor on the next frame.
    pub fn request_focus(&mut self) {
        self.focus_requested = true;
    }

    /// Put this view's cursor at char `position` and scroll to it.
    ///
    /// # Arguments
    ///
    /// * `buffer` - The shared buffer this view shows
    /// * `position` - Char index
    pub fn go_to(&mut self, buffer: &mut EditBuffer, position: usize) {
        buffer.activate_view(self.view);
        buffer.set_selection(Selection::cursor(position));
        self.scroll_to_cursor = true;
        self.focus_requested = true;
    }

    /// Open the find bar (with the replace row if `replace`).
    fn open_find(&mut self, replace: bool) {
        self.find.open = true;
        self.find.replace_open |= replace;
        self.find.focus_query = true;
        let selected = self.buffer.selected_text();
        if !selected.is_empty() && !selected.contains('\n') {
            self.find.query = selected;
        }
    }
}

/// Draw the editor and handle its input.
///
/// # Arguments
///
/// * `ui` - Where to draw (fills the available space)
/// * `state` - This view's state
/// * `buffer` - The note's text, possibly shared with other views
/// * `env` - Mode, services and caches for this frame
///
/// # Returns
///
/// What happened (text changed, link clicked or hovered)
pub fn show(
    ui: &mut Ui,
    state: &mut EditorState,
    buffer: &mut EditBuffer,
    env: &mut EditorEnv<'_>,
) -> EditorOutput {
    buffer.activate_view(state.view);
    std::mem::swap(&mut state.buffer, buffer);
    let output = show_view(ui, state, env);
    std::mem::swap(&mut state.buffer, buffer);
    output
}

fn show_view(ui: &mut Ui, state: &mut EditorState, env: &mut EditorEnv<'_>) -> EditorOutput {
    let style = EditorStyle::from_visuals(ui.visuals(), FONT_SIZE);
    let mut output = EditorOutput::default();
    let revision = state.buffer.revision();
    if state.find.open {
        find_bar(ui, state);
    }
    let mut scroll = ScrollArea::vertical()
        .id_salt(env.id.with("scroll"))
        .auto_shrink(false);
    if let Some(offset) = state.restore_scroll.take() {
        scroll = scroll.vertical_scroll_offset(offset);
    }
    let shown = scroll.show_viewport(ui, |ui, viewport| {
        body(ui, state, env, &style, viewport, &mut output);
    });
    state.scroll_offset = shown.state.clamped_offset().y;
    output.changed = state.buffer.revision() != revision;
    output
}

fn body(
    ui: &mut Ui,
    state: &mut EditorState,
    env: &mut EditorEnv<'_>,
    style: &EditorStyle,
    viewport: Rect,
    output: &mut EditorOutput,
) {
    let width = ui.available_width();
    let wrap_width = (width - 2.0 * PADDING).max(40.0);
    let estimate = style.body.size * 1.3 + LINE_GAP;
    let total: f32 = state
        .heights
        .iter()
        .map(|height| if height.is_nan() { estimate } else { *height })
        .sum::<f32>()
        + 2.0 * PADDING;
    let (rect, _) =
        ui.allocate_exact_size(vec2(width, total.max(viewport.height())), Sense::hover());
    let response = ui.interact(rect, env.id, Sense::click_and_drag());
    response.widget_info(|| WidgetInfo::labeled(Role::MultilineTextInput, true, "Note editor"));
    if state.focus_requested {
        state.focus_requested = false;
        response.request_focus();
    }

    handle_pointer(ui, state, &response, rect, output);
    let layout = RawLayout {
        ui,
        style,
        wrap_width,
    };
    for command in std::mem::take(&mut state.pending) {
        run_command(state, &layout, command);
    }
    if response.has_focus() {
        handle_keys(ui, state, env, &layout);
        update_completion(state, env);
    } else if !ui.memory(|memory| memory.has_focus(env.id)) {
        state.completion = None;
    }

    // Keep caches in step with edits (this view's and other views').
    // Borrow the two fields separately so the splice iterator (borrowing `buffer`)
    // can be read while `heights` is changed.
    let (buffer, heights) = (&state.buffer, &mut state.heights);
    match state
        .seen_revision
        .and_then(|seen| buffer.splices_since(seen))
    {
        Some(splices) => {
            for splice in splices {
                let end = (splice.start + splice.removed).min(heights.len());
                heights.splice(
                    splice.start.min(end)..end,
                    std::iter::repeat_n(f32::NAN, splice.inserted),
                );
            }
        }
        None => heights.clear(),
    }
    state.seen_revision = Some(state.buffer.revision());
    state.heights.resize(state.buffer.len_lines(), f32::NAN);
    let revision = state.buffer.revision();
    if state.context.as_ref().map(|(seen, _)| *seen) != Some(revision) {
        let buffer = &state.buffer;
        let lines = (0..buffer.len_lines()).map(|line| buffer.line_text(line));
        state.context = Some((revision, Arc::new(BlockContext::new(lines))));
    }
    let key = (wrap_width.to_bits(), env.mode, style.body.size.to_bits());
    if state.layout_key != Some(key) {
        state.layout_key = Some(key);
        state.heights.fill(f32::NAN);
    }

    layout_visible(ui, state, env, style, wrap_width, rect, viewport);
    paint(ui, state, env, style, rect, response.has_focus());
    if response.has_focus() {
        completion_popup(ui, state, rect);
    }
}

/// Lays out lines as plain source (for cursor movement, which happens on raw lines).
struct RawLayout<'a> {
    ui: &'a Ui,
    style: &'a EditorStyle,
    wrap_width: f32,
}

impl RawLayout<'_> {
    fn galley(&self, buffer: &EditBuffer, line: usize) -> Arc<Galley> {
        let mut job =
            LayoutJob::single_section(buffer.line_text(line).into_owned(), self.style.plain());
        job.wrap.max_width = self.wrap_width;
        self.ui.fonts_mut(|fonts| fonts.layout_job(job))
    }
}

/// Lay out the lines inside (or near) the viewport and remember them for painting and
/// for mapping next frame's clicks.
fn layout_visible(
    ui: &Ui,
    state: &mut EditorState,
    env: &mut EditorEnv<'_>,
    style: &EditorStyle,
    wrap_width: f32,
    rect: Rect,
    viewport: Rect,
) {
    let estimate = style.body.size * 1.3 + LINE_GAP;
    let margin = viewport.height() * 0.5;
    let (view_top, view_bottom) = (viewport.min.y - margin, viewport.max.y + margin);
    let active = state.buffer.selected_lines();
    let is_active = |line: usize| active.binary_search(&line).is_ok();
    let context = state
        .context
        .as_ref()
        .map(|(_, context)| Arc::clone(context))
        .unwrap_or_default();
    let mut drawn = Vec::new();
    let mut top = PADDING;
    for line in 0..state.buffer.len_lines() {
        let cached = state.heights[line];
        let height = if cached.is_nan() { estimate } else { cached };
        if top + height >= view_top && top <= view_bottom {
            let shape = line_shape(
                ui,
                &state.buffer,
                env,
                style,
                &context,
                line,
                &is_active,
                wrap_width,
            );
            let height = shape_height(&shape);
            state.heights[line] = height;
            drawn.push(DrawnLine {
                line,
                top,
                height,
                shape,
            });
            top += height;
        } else {
            top += height;
        }
        if top > view_bottom {
            break;
        }
    }
    if state.scroll_to_cursor {
        state.scroll_to_cursor = false;
        let head = state.buffer.primary().head;
        let line = state.buffer.line_of(head);
        let line_top: f32 = PADDING
            + state.heights[..line]
                .iter()
                .map(|height| if height.is_nan() { estimate } else { *height })
                .sum::<f32>();
        let x = drawn
            .iter()
            .find(|drawn| drawn.line == line)
            .and_then(|drawn| match &drawn.shape {
                Shape::Text { galley, .. } => {
                    Some(galley.pos_from_cursor(CCursor::new(head - state.buffer.line_start(line))))
                }
                _ => None,
            });
        let target = x.map_or_else(
            || {
                Rect::from_min_size(
                    pos2(rect.left(), rect.top() + line_top),
                    vec2(1.0, estimate),
                )
            },
            |cursor| cursor.translate(vec2(rect.left() + PADDING, rect.top() + line_top)),
        );
        ui.scroll_to_rect(target.expand(estimate), None);
    }
    state.drawn = drawn;
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper; values come from one frame"
)]
fn line_shape(
    ui: &Ui,
    buffer: &EditBuffer,
    env: &mut EditorEnv<'_>,
    style: &EditorStyle,
    context: &BlockContext,
    line: usize,
    is_active: &impl Fn(usize) -> bool,
    wrap_width: f32,
) -> Shape {
    let kind = context.kind(line);
    let preview = env.mode == EditorMode::LivePreview;
    if preview
        && matches!(kind, LineKind::Code | LineKind::Fence)
        && let Some(diagram) = context
            .diagrams()
            .iter()
            .find(|diagram| diagram.lines.contains(&line))
            .filter(|diagram| !diagram.lines.clone().any(is_active))
    {
        if line != diagram.lines.start {
            return Shape::Hidden;
        }
        if let Ok(image) = env.diagrams.get(&diagram.code, env.code_theme) {
            return Shape::Diagram(image.clone(), fit(image.size, wrap_width));
        }
    }
    let text = buffer.line_text(line);
    if preview && kind == LineKind::Text && !is_active(line) {
        match preview_line(&text, style) {
            Preview::Text {
                mut job,
                segments,
                hits,
            } => {
                job.wrap.max_width = wrap_width;
                let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
                return Shape::Text {
                    galley,
                    segments: Some(segments),
                    hits,
                    kind,
                };
            }
            Preview::Rule => return Shape::Rule,
            Preview::Image { target, width } => {
                if let Some(uri) = env.embeds.image_uri(&target) {
                    let max = vec2(
                        width.unwrap_or(wrap_width).min(wrap_width),
                        MAX_EMBED_HEIGHT,
                    );
                    let size = Image::new(uri.clone())
                        .max_size(max)
                        .load_and_calc_size(ui, max)
                        .unwrap_or(vec2(max.x.min(64.0), style.body.size * 1.3));
                    return Shape::Image { uri, size };
                }
            }
        }
    }
    let mut format = match kind {
        LineKind::Text => style.plain(),
        LineKind::Code | LineKind::Frontmatter | LineKind::Math | LineKind::Fence => style.code(),
    };
    if kind == LineKind::Fence {
        format.color = style.weak;
    }
    let mut job = LayoutJob::single_section(text.into_owned(), format);
    job.wrap.max_width = wrap_width;
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    Shape::Text {
        galley,
        segments: None,
        hits: Vec::new(),
        kind,
    }
}

/// Scale `size` down to fit `width` and [`MAX_EMBED_HEIGHT`].
fn fit(size: Vec2, width: f32) -> Vec2 {
    let scale = (width / size.x).min(MAX_EMBED_HEIGHT / size.y).min(1.0);
    size * scale
}

fn shape_height(shape: &Shape) -> f32 {
    match shape {
        Shape::Text { galley, .. } => galley.size().y + LINE_GAP,
        Shape::Image { size, .. } | Shape::Diagram(_, size) => size.y + LINE_GAP,
        Shape::Rule => FONT_SIZE + LINE_GAP,
        Shape::Hidden => 0.0,
    }
}

/// Char position under a point, using last frame's lines.
fn position_at(
    state: &EditorState,
    rect: Rect,
    pointer: Pos2,
) -> Option<(usize, Option<HitTarget>)> {
    let y = pointer.y - rect.top();
    let drawn = state
        .drawn
        .iter()
        .find(|drawn| y < drawn.top + drawn.height)
        .or_else(|| state.drawn.last())?;
    let buffer = &state.buffer;
    let line_start = buffer.line_start(drawn.line);
    let Shape::Text {
        galley,
        segments,
        hits,
        ..
    } = &drawn.shape
    else {
        return Some((line_start, None));
    };
    let local = pointer - pos2(rect.left() + PADDING, rect.top() + drawn.top);
    let shown = galley.cursor_from_pos(local).index.0;
    let hit = hits
        .iter()
        .find(|hit| hit.shown.contains(&shown) && galley.rect.contains(local.to_pos2()))
        .map(|hit| hit.target.clone());
    let column = segments
        .as_ref()
        .map_or(shown, |segments| source_column(segments, shown));
    Some(((line_start + column).min(buffer.line_end(drawn.line)), hit))
}

fn handle_pointer(
    ui: &Ui,
    state: &mut EditorState,
    response: &egui::Response,
    rect: Rect,
    output: &mut EditorOutput,
) {
    let modifiers = ui.input(|input| input.modifiers);
    if let Some(hover) = response.hover_pos()
        && let Some((position, hit)) = position_at(state, rect, hover)
    {
        let link =
            hit.or_else(|| raw_link_at(&state.buffer, position).filter(|_| modifiers.command));
        match &link {
            Some(target) => {
                ui.set_cursor_icon(CursorIcon::PointingHand);
                if modifiers.command && !matches!(target, HitTarget::Task(_)) {
                    output.hover = Some(target.clone());
                }
            }
            None => ui.set_cursor_icon(CursorIcon::Text),
        }
    }
    let Some(pointer) = response.interact_pointer_pos() else {
        return;
    };
    let Some((position, hit)) = position_at(state, rect, pointer) else {
        return;
    };
    let pressed = ui.input(|input| input.pointer.primary_pressed());
    if pressed {
        response.request_focus();
    }
    // Clickable parts of rendered lines act on click and never move the cursor.
    if let Some(target) = hit {
        if response.clicked() {
            click_hit(state, target, output);
        }
        return;
    }
    if response.clicked()
        && modifiers.command
        && let Some(target) = raw_link_at(&state.buffer, position)
    {
        output.open = Some(target);
        return;
    }
    state.preferred_x = None;
    state.completion = None;
    if response.triple_clicked() {
        let line = state.buffer.line_of(position);
        let end = if line + 1 < state.buffer.len_lines() {
            state.buffer.line_start(line + 1)
        } else {
            state.buffer.len_chars()
        };
        state
            .buffer
            .set_selection(Selection::new(state.buffer.line_start(line), end));
    } else if response.double_clicked() {
        let word = state.buffer.word_at(position);
        state
            .buffer
            .set_selection(Selection::new(word.start, word.end));
    } else if pressed {
        if modifiers.alt {
            state.buffer.add_selection(Selection::cursor(position));
        } else if modifiers.shift {
            let anchor = state.buffer.primary().anchor;
            state.buffer.set_selection(Selection::new(anchor, position));
        } else {
            state.buffer.set_selection(Selection::cursor(position));
        }
    } else if response.dragged() && !modifiers.alt {
        let anchor = state.buffer.primary().anchor;
        state.buffer.set_selection(Selection::new(anchor, position));
    }
}

fn click_hit(state: &mut EditorState, target: HitTarget, output: &mut EditorOutput) {
    match target {
        HitTarget::Task(column) => {
            // Which line? The one under the pointer, found again from the last frame.
            let Some(position) = state.drawn.iter().find_map(|drawn| match &drawn.shape {
                Shape::Text { hits, .. }
                    if hits.iter().any(|hit| hit.target == HitTarget::Task(column)) =>
                {
                    Some(state.buffer.line_start(drawn.line) + column)
                }
                _ => None,
            }) else {
                return;
            };
            let current = state.buffer.rope().char(position);
            let mark = if current == ' ' { "x" } else { " " };
            state.buffer.apply(
                vec![Edit::new(position..position + 1, mark)],
                After::MapSelections,
                EditKind::Other,
            );
        }
        link => output.open = Some(link),
    }
}

/// The link around char `position` in the source (for Ctrl+click on raw lines).
fn raw_link_at(buffer: &EditBuffer, position: usize) -> Option<HitTarget> {
    let line = buffer.line_of(position);
    let text = buffer.line_text(line);
    let column = position - buffer.line_start(line);
    let byte = text
        .char_indices()
        .nth(column)
        .map_or(text.len(), |(byte, _)| byte);
    let open = text[..byte].rfind("[[")?;
    let close = open + text[open..].find("]]")?;
    if byte > close + 2 {
        return None;
    }
    let inner = &text[open + 2..close];
    let target = inner.split(['|', '#']).next().unwrap_or("").trim();
    (!target.is_empty()).then(|| HitTarget::Note(target.to_owned()))
}

/// Move the head of every selection one visual row up or down.
fn vertical(
    layout: &RawLayout<'_>,
    buffer: &EditBuffer,
    head: usize,
    preferred: Option<f32>,
    down: bool,
) -> (usize, f32) {
    let line = buffer.line_of(head);
    let line_start = buffer.line_start(line);
    let galley = layout.galley(buffer, line);
    let cursor = CCursor::new(head - line_start);
    let row = galley.layout_from_cursor(cursor).row;
    let x = preferred.unwrap_or_else(|| galley.pos_from_cursor(cursor).center().x);
    let at_row = |galley: &Galley, row: usize| {
        let placed = &galley.rows[row];
        galley
            .cursor_from_pos(vec2(x, placed.pos.y + placed.row.size.y * 0.5))
            .index
            .0
    };
    let target = if down {
        if row + 1 < galley.rows.len() {
            line_start + at_row(&galley, row + 1)
        } else if line + 1 < buffer.len_lines() {
            buffer.line_start(line + 1) + at_row(&layout.galley(buffer, line + 1), 0)
        } else {
            buffer.len_chars()
        }
    } else if row > 0 {
        line_start + at_row(&galley, row - 1)
    } else if line > 0 {
        let previous = layout.galley(buffer, line - 1);
        buffer.line_start(line - 1) + at_row(&previous, previous.rows.len() - 1)
    } else {
        0
    };
    (target, x)
}

fn handle_keys(ui: &Ui, state: &mut EditorState, env: &EditorEnv<'_>, layout: &RawLayout<'_>) {
    let filter = EventFilter {
        tab: true,
        horizontal_arrows: true,
        vertical_arrows: true,
        escape: true,
    };
    ui.memory_mut(|memory| memory.set_focus_lock_filter(env.id, filter));
    let events = ui.input(|input| input.filtered_events(&filter));
    for event in events {
        handle_event(ui, state, layout, event);
    }
}

fn handle_event(ui: &Ui, state: &mut EditorState, layout: &RawLayout<'_>, event: Event) {
    let buffer = &mut state.buffer;
    match event {
        Event::Copy => {
            let text = buffer.selected_text();
            if !text.is_empty() {
                ui.copy_text(text);
            }
        }
        Event::Cut => {
            let text = buffer.selected_text();
            if !text.is_empty() {
                ui.copy_text(text);
                buffer.delete(false, false);
            }
        }
        Event::Paste(text) => {
            if !text.is_empty() {
                buffer.insert(&text.replace("\r\n", "\n"), EditKind::Other);
            }
        }
        Event::Text(text) => {
            if text.is_empty() || text == "\n" || text == "\r" {
                return;
            }
            type_text(buffer, &text);
        }
        Event::Ime(ime) => handle_ime(state, ime),
        Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } => {
            handle_key(ui, state, layout, key, modifiers);
            return;
        }
        _ => return,
    }
    state.preferred_x = None;
    state.scroll_to_cursor = true;
}

/// Type text; a second `[` completes to `[[]]` with the cursor inside.
fn type_text(buffer: &mut EditBuffer, text: &str) {
    let primary = buffer.primary();
    let after_bracket = primary.head > 0 && buffer.rope().char(primary.head - 1) == '[';
    if text == "[" && buffer.selections().len() == 1 && primary.is_empty() && after_bracket {
        let at = primary.head;
        buffer.apply(
            vec![Edit::new(at..at, "[]]")],
            After::Select(vec![Selection::cursor(at + 1)]),
            EditKind::Typing,
        );
    } else {
        buffer.insert(text, EditKind::Typing);
    }
}

fn handle_ime(state: &mut EditorState, ime: egui::ImeEvent) {
    let buffer = &mut state.buffer;
    let replace = |buffer: &mut EditBuffer, range: Range<usize>, text: &str| {
        let start = range.start;
        let end = start + text.chars().count();
        buffer.apply(
            vec![Edit::new(range, text)],
            After::Select(vec![Selection::cursor(end)]),
            EditKind::Typing,
        );
        start..end
    };
    match ime {
        egui::ImeEvent::Preedit { text, .. } => {
            if text == "\n" || text == "\r" || (text.is_empty() && state.ime.is_none()) {
                return;
            }
            let range = state.ime.take().unwrap_or_else(|| buffer.primary().range());
            let inserted = replace(buffer, range, &text);
            state.ime = (!text.is_empty()).then_some(inserted);
        }
        egui::ImeEvent::Commit(text) => {
            if text == "\n" || text == "\r" {
                return;
            }
            let range = state.ime.take().unwrap_or_else(|| buffer.primary().range());
            if !(text.is_empty() && range.is_empty()) {
                replace(buffer, range, &text);
            }
        }
        _ => {}
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "one flat key map is easier to scan than split pieces"
)]
fn handle_key(
    ui: &Ui,
    state: &mut EditorState,
    layout: &RawLayout<'_>,
    key: Key,
    modifiers: Modifiers,
) {
    let command = modifiers.command;
    let shift = modifiers.shift;
    if let Some(completion) = &mut state.completion {
        match key {
            Key::ArrowDown => {
                completion.selected = (completion.selected + 1) % completion.items.len().max(1);
                return;
            }
            Key::ArrowUp => {
                let count = completion.items.len().max(1);
                completion.selected = (completion.selected + count - 1) % count;
                return;
            }
            Key::Enter | Key::Tab => {
                accept_completion(state);
                return;
            }
            Key::Escape => {
                state.dismissed_completion = Some(completion.start);
                state.completion = None;
                return;
            }
            _ => {}
        }
    }
    let buffer = &mut state.buffer;
    let mut keep_preferred_x = false;
    match key {
        Key::ArrowLeft | Key::ArrowRight => {
            let right = key == Key::ArrowRight;
            buffer.move_heads(shift, |buffer, selection| {
                if !shift && !command && !selection.is_empty() {
                    return if right {
                        selection.end()
                    } else {
                        selection.start()
                    };
                }
                match (right, command) {
                    (false, false) => selection.head.saturating_sub(1),
                    (true, false) => (selection.head + 1).min(buffer.len_chars()),
                    (false, true) => buffer.word_left(selection.head),
                    (true, true) => buffer.word_right(selection.head),
                }
            });
        }
        Key::ArrowUp | Key::ArrowDown if command => {
            let target = if key == Key::ArrowUp {
                0
            } else {
                buffer.len_chars()
            };
            buffer.move_heads(shift, |_, _| target);
        }
        Key::ArrowUp | Key::ArrowDown => {
            let down = key == Key::ArrowDown;
            let primary_head = buffer.primary().head;
            let preferred = state.preferred_x;
            let mut new_preferred = None;
            let moved: Vec<Selection> = buffer
                .selections()
                .iter()
                .map(|selection| {
                    let is_primary = selection.head == primary_head;
                    let (head, x) = vertical(
                        layout,
                        buffer,
                        selection.head,
                        preferred.filter(|_| is_primary),
                        down,
                    );
                    if is_primary {
                        new_preferred = Some(x);
                    }
                    Selection::new(if shift { selection.anchor } else { head }, head)
                })
                .collect();
            let primary_index = buffer
                .selections()
                .iter()
                .position(|s| s.head == primary_head)
                .unwrap_or(0);
            buffer.set_selections(moved, primary_index);
            state.preferred_x = new_preferred;
            keep_preferred_x = true;
        }
        Key::PageUp | Key::PageDown => {
            let lines = (ui.clip_rect().height() / (FONT_SIZE * 1.3)).max(1.0) as usize;
            buffer.move_heads(shift, |buffer, selection| {
                let line = buffer.line_of(selection.head);
                let column = selection.head - buffer.line_start(line);
                let target = if key == Key::PageUp {
                    line.saturating_sub(lines)
                } else {
                    (line + lines).min(buffer.len_lines() - 1)
                };
                (buffer.line_start(target) + column).min(buffer.line_end(target))
            });
        }
        Key::Home | Key::End if command => {
            let target = if key == Key::Home {
                0
            } else {
                buffer.len_chars()
            };
            buffer.move_heads(shift, |_, _| target);
        }
        Key::Home => buffer.move_heads(shift, |buffer, selection| {
            let line = buffer.line_of(selection.head);
            let start = buffer.line_start(line);
            let text = buffer.line_text(line);
            let first_word = start + text.chars().take_while(|c| c.is_whitespace()).count();
            if selection.head == first_word {
                start
            } else {
                first_word
            }
        }),
        Key::End => buffer.move_heads(shift, |buffer, selection| {
            buffer.line_end(buffer.line_of(selection.head))
        }),
        Key::Backspace | Key::Delete => buffer.delete(key == Key::Delete, command || modifiers.alt),
        Key::Enter => commands::newline(buffer),
        Key::Tab => {
            let has_selection = buffer
                .selections()
                .iter()
                .any(|selection| !selection.is_empty());
            if shift || has_selection || commands::on_list_item(buffer) {
                commands::indent(buffer, shift);
            } else {
                buffer.insert("\t", EditKind::Typing);
            }
        }
        Key::Escape => {
            if state.find.open {
                state.find.open = false;
            } else {
                let primary = buffer.primary();
                buffer.set_selection(primary);
            }
        }
        _ => return,
    }
    if !keep_preferred_x {
        state.preferred_x = None;
    }
    state.scroll_to_cursor = true;
}

/// Run a queued [`EditorCommand`].
fn run_command(state: &mut EditorState, layout: &RawLayout<'_>, command: EditorCommand) {
    let buffer = &mut state.buffer;
    match command {
        EditorCommand::Bold => commands::toggle_inline(buffer, "**"),
        EditorCommand::Italic => commands::toggle_inline(buffer, "*"),
        EditorCommand::Code => commands::toggle_inline(buffer, "`"),
        EditorCommand::Highlight => commands::toggle_inline(buffer, "=="),
        EditorCommand::Strikethrough => commands::toggle_inline(buffer, "~~"),
        EditorCommand::ToggleTask => commands::toggle_task(buffer),
        EditorCommand::Heading(level) => commands::set_heading(buffer, level),
        EditorCommand::Indent => commands::indent(buffer, false),
        EditorCommand::Outdent => commands::indent(buffer, true),
        EditorCommand::Undo => {
            buffer.undo();
        }
        EditorCommand::Redo => {
            buffer.redo();
        }
        EditorCommand::SelectAll => {
            let len = buffer.len_chars();
            buffer.set_selection(Selection::new(0, len));
        }
        EditorCommand::SelectNextOccurrence => select_next_occurrence(buffer),
        EditorCommand::AddCursorAbove | EditorCommand::AddCursorBelow => {
            let down = command == EditorCommand::AddCursorBelow;
            let primary = buffer.primary().head;
            let (target, _) = vertical(layout, buffer, primary, None, down);
            buffer.add_selection(Selection::cursor(target));
        }
        EditorCommand::Find => state.open_find(false),
        EditorCommand::Replace => state.open_find(true),
        EditorCommand::FindNext => step_find(state, true),
        EditorCommand::FindPrevious => step_find(state, false),
    }
    state.preferred_x = None;
    state.scroll_to_cursor = true;
}

/// Ctrl+D: select the word at the cursor, or add the next match of the selection.
fn select_next_occurrence(buffer: &mut EditBuffer) {
    let primary = buffer.primary();
    if primary.is_empty() {
        let word = buffer.word_at(primary.head);
        buffer.set_selection(Selection::new(word.start, word.end));
        return;
    }
    let needle = buffer.rope().slice(primary.range()).to_string();
    let after = buffer
        .selections()
        .last()
        .map_or(0, |selection| selection.end());
    let matches = buffer.find_all(&needle, true);
    let next = matches
        .iter()
        .find(|range| range.start >= after)
        .or_else(|| matches.first())
        .filter(|range| {
            !buffer
                .selections()
                .iter()
                .any(|selection| selection.range() == **range)
        });
    if let Some(range) = next.cloned() {
        buffer.add_selection(Selection::new(range.start, range.end));
    }
}

/// Look for `[[query` or `#query` right before the primary cursor and refresh
/// suggestions.
fn update_completion(state: &mut EditorState, env: &EditorEnv<'_>) {
    let primary = state.buffer.primary();
    let trigger = if primary.is_empty() && state.buffer.selections().len() == 1 {
        completion_trigger(&state.buffer, primary.head)
    } else {
        None
    };
    let Some((kind, start, query)) = trigger else {
        state.completion = None;
        state.dismissed_completion = None;
        return;
    };
    if state.dismissed_completion == Some(start) {
        return;
    }
    if let Some(open) = &state.completion
        && open.start == start
        && open.query == query
    {
        return;
    }
    let items = env.completions.complete(kind, &query, COMPLETION_LIMIT);
    state.completion = (!items.is_empty()).then_some(Completion {
        kind,
        start,
        query,
        items,
        selected: 0,
    });
}

/// `(kind, query start, query)` if the text before `head` on its line ends with an
/// open `[[query` or a `#query` at a word start.
fn completion_trigger(buffer: &EditBuffer, head: usize) -> Option<(CompletionKind, usize, String)> {
    let line = buffer.line_of(head);
    let line_start = buffer.line_start(line);
    let text = buffer.line_text(line);
    let column = head - line_start;
    let before: String = text.chars().take(column).collect();
    if let Some(open) = before.rfind("[[") {
        let query = &before[open + 2..];
        if !query.contains("]]") && !query.contains('|') && !query.contains('#') {
            let start = line_start + before[..open + 2].chars().count();
            return Some((CompletionKind::Note, start, query.to_owned()));
        }
    }
    let hash = before.rfind('#')?;
    let query = &before[hash + 1..];
    let at_word_start = before[..hash]
        .chars()
        .next_back()
        .is_none_or(char::is_whitespace);
    let tag_chars = query
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '/'));
    (at_word_start && tag_chars).then(|| {
        let start = line_start + before[..hash + 1].chars().count();
        (CompletionKind::Tag, start, query.to_owned())
    })
}

fn accept_completion(state: &mut EditorState) {
    let Some(completion) = state.completion.take() else {
        return;
    };
    let Some(item) = completion.items.get(completion.selected) else {
        return;
    };
    let buffer = &mut state.buffer;
    let head = buffer.primary().head;
    let edit_end = head.max(completion.start);
    match completion.kind {
        CompletionKind::Note => {
            let closed = buffer.len_chars() >= edit_end + 2
                && buffer.rope().slice(edit_end..edit_end + 2) == "]]";
            let text = if closed {
                item.clone()
            } else {
                format!("{item}]]")
            };
            let cursor = completion.start + item.chars().count() + 2;
            buffer.apply(
                vec![Edit::new(completion.start..edit_end, text)],
                After::Select(vec![Selection::cursor(cursor)]),
                EditKind::Other,
            );
        }
        CompletionKind::Tag => {
            buffer.apply(
                vec![Edit::new(completion.start..edit_end, format!("{item} "))],
                After::CursorAtEnds,
                EditKind::Other,
            );
        }
    }
    state.dismissed_completion = None;
}

fn completion_popup(ui: &Ui, state: &mut EditorState, rect: Rect) {
    let Some(completion) = &state.completion else {
        return;
    };
    let head = state.buffer.primary().head;
    let line = state.buffer.line_of(head);
    let Some(anchor) = state
        .drawn
        .iter()
        .find(|drawn| drawn.line == line)
        .map(|drawn| {
            let x = match &drawn.shape {
                Shape::Text { galley, .. } => galley
                    .pos_from_cursor(CCursor::new(head - state.buffer.line_start(line)))
                    .left(),
                _ => 0.0,
            };
            pos2(
                rect.left() + PADDING + x,
                rect.top() + drawn.top + drawn.height,
            )
        })
    else {
        return;
    };
    let mut clicked = None;
    egui::Area::new(Id::unique("brainforge-completion"))
        .order(egui::Order::Foreground)
        .fixed_pos(anchor)
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_min_width(220.0);
                for (index, item) in completion.items.iter().enumerate() {
                    if ui
                        .selectable_label(index == completion.selected, item)
                        .clicked()
                    {
                        clicked = Some(index);
                    }
                }
            });
        });
    if let Some(index) = clicked {
        if let Some(completion) = &mut state.completion {
            completion.selected = index;
        }
        accept_completion(state);
        state.focus_requested = true;
    }
}

/// Recompute find matches if the text, query or case setting changed.
fn refresh_matches(state: &mut EditorState) {
    let key = (
        state.buffer.revision(),
        state.find.query.clone(),
        state.find.case_sensitive,
    );
    if state.find.computed_for.as_ref() != Some(&key) {
        state.find.matches = state
            .buffer
            .find_all(&state.find.query, state.find.case_sensitive);
        state.find.current = state
            .find
            .current
            .min(state.find.matches.len().saturating_sub(1));
        state.find.computed_for = Some(key);
    }
}

/// Select the next (or previous) match after the cursor.
fn step_find(state: &mut EditorState, forward: bool) {
    refresh_matches(state);
    let matches = &state.find.matches;
    if matches.is_empty() {
        return;
    }
    let head = state.buffer.primary().end();
    let start = state.buffer.primary().start();
    let index = if forward {
        matches
            .iter()
            .position(|range| range.start >= head)
            .unwrap_or(0)
    } else {
        matches
            .iter()
            .rposition(|range| range.end <= start)
            .unwrap_or(matches.len() - 1)
    };
    state.find.current = index;
    let range = matches[index].clone();
    state
        .buffer
        .set_selection(Selection::new(range.start, range.end));
    state.scroll_to_cursor = true;
}

fn find_bar(ui: &mut Ui, state: &mut EditorState) {
    refresh_matches(state);
    let mut step = None;
    let mut replace_one = false;
    let mut replace_all = false;
    ui.horizontal(|ui| {
        let query = ui.add(
            egui::TextEdit::singleline(&mut state.find.query)
                .hint_text("Find")
                .desired_width(220.0),
        );
        if state.find.focus_query {
            state.find.focus_query = false;
            query.request_focus();
        }
        if query.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter)) {
            step = Some(!ui.input(|input| input.modifiers.shift));
            query.request_focus();
        }
        ui.toggle_value(&mut state.find.case_sensitive, "Aa")
            .on_hover_text("Match case");
        let count = state.find.matches.len();
        ui.label(if count == 0 {
            "No results".to_owned()
        } else {
            format!("{} of {count}", state.find.current + 1)
        });
        if ui.button("Previous").clicked() {
            step = Some(false);
        }
        if ui.button("Next").clicked() {
            step = Some(true);
        }
        ui.toggle_value(&mut state.find.replace_open, "Replace");
        if ui.button("Close").clicked() {
            state.find.open = false;
        }
    });
    if state.find.replace_open {
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut state.find.replacement)
                    .hint_text("Replace with")
                    .desired_width(220.0),
            );
            replace_one = ui.button("Replace").clicked();
            replace_all = ui.button("Replace all").clicked();
        });
    }
    if replace_one {
        let current = state.find.matches.get(state.find.current).cloned();
        if let Some(range) = current.filter(|range| state.buffer.primary().range() == *range) {
            let replacement = state.find.replacement.clone();
            state.buffer.apply(
                vec![Edit::new(range, replacement)],
                After::CursorAtEnds,
                EditKind::Other,
            );
        }
        step = Some(true);
    }
    if replace_all && !state.find.matches.is_empty() {
        let edits = state
            .find
            .matches
            .iter()
            .map(|range| Edit::new(range.clone(), state.find.replacement.clone()))
            .collect();
        state
            .buffer
            .apply(edits, After::CursorAtEnds, EditKind::Other);
        let last = state
            .buffer
            .selections()
            .last()
            .copied()
            .unwrap_or(Selection::cursor(0));
        state.buffer.set_selection(last);
    }
    if let Some(forward) = step {
        step_find(state, forward);
    }
    ui.separator();
}

fn paint(
    ui: &Ui,
    state: &EditorState,
    env: &EditorEnv<'_>,
    style: &EditorStyle,
    rect: Rect,
    focused: bool,
) {
    let painter = ui.painter_at(ui.clip_rect());
    let buffer = &state.buffer;
    let selection_color = if focused {
        style.selection
    } else {
        style.selection.gamma_multiply(0.5)
    };
    let mut ime_rect = None;
    for drawn in &state.drawn {
        let origin = pos2(rect.left() + PADDING, rect.top() + drawn.top);
        let line_start = buffer.line_start(drawn.line);
        let line_end = buffer.line_end(drawn.line);
        match &drawn.shape {
            Shape::Text {
                galley,
                segments,
                kind,
                ..
            } => {
                let shown = |column: usize| {
                    segments
                        .as_ref()
                        .map_or(column, |segments| shown_index(segments, column))
                };
                for found in state
                    .find
                    .open
                    .then_some(&state.find.matches)
                    .into_iter()
                    .flatten()
                {
                    if found.end >= line_start && found.start <= line_end && found.start < found.end
                    {
                        let from = shown(found.start.max(line_start) - line_start);
                        let to = shown(found.end.min(line_end) - line_start);
                        for area in range_rects(galley, from..to, false) {
                            painter.rect_filled(
                                area.translate(origin.to_vec2()),
                                2.0,
                                style.find_match,
                            );
                        }
                    }
                }
                if segments.is_none() {
                    for selection in buffer.selections() {
                        if selection.is_empty()
                            || selection.end() < line_start
                            || selection.start() > line_end
                        {
                            continue;
                        }
                        let from = selection.start().max(line_start) - line_start;
                        let to = selection.end().min(line_end) - line_start;
                        let past_end = selection.end() > line_end;
                        for area in range_rects(galley, from..to, past_end) {
                            painter.rect_filled(
                                area.translate(origin.to_vec2()),
                                0.0,
                                selection_color,
                            );
                        }
                    }
                }
                painter.galley(origin, Arc::clone(galley), style.text);
                if segments.is_none()
                    && *kind == LineKind::Text
                    && let Some(spell) = env.spell
                {
                    let text = buffer.line_text(drawn.line);
                    for misspelled in spell.misspelled(&text) {
                        let from = text[..misspelled.start].chars().count();
                        let to = from + text[misspelled.clone()].chars().count();
                        for area in range_rects(galley, from..to, false) {
                            let area = area.translate(origin.to_vec2());
                            painter.line_segment(
                                [area.left_bottom(), area.right_bottom()],
                                Stroke::new(1.5, style.error),
                            );
                        }
                    }
                }
                if focused && segments.is_none() {
                    for selection in buffer.selections() {
                        if (line_start..=line_end).contains(&selection.head) {
                            let cursor = galley
                                .pos_from_cursor(CCursor::new(selection.head - line_start))
                                .translate(origin.to_vec2());
                            painter.line_segment(
                                [cursor.center_top(), cursor.center_bottom()],
                                Stroke::new(2.0, style.cursor),
                            );
                            if *selection == buffer.primary() {
                                ime_rect = Some(cursor);
                            }
                        }
                    }
                }
            }
            Shape::Image { uri, size } => {
                Image::new(uri.clone()).paint_at(ui, Rect::from_min_size(origin, *size));
            }
            Shape::Diagram(image, size) => {
                Image::from_bytes(image.uri.clone(), image.bytes.clone())
                    .paint_at(ui, Rect::from_min_size(origin, *size));
            }
            Shape::Rule => {
                let y = origin.y + drawn.height * 0.5;
                painter.hline(
                    origin.x..=rect.right() - PADDING,
                    y,
                    Stroke::new(1.0, style.weak),
                );
            }
            Shape::Hidden => {}
        }
    }
    if let Some(cursor) = ime_rect {
        let to_global = ui
            .ctx()
            .layer_transform_to_global(ui.layer_id())
            .unwrap_or_default();
        ui.ctx().output_mut(|output| {
            output.ime = Some(egui::output::IMEOutput {
                purpose: egui::IMEPurpose::Normal,
                rect: to_global * rect,
                cursor_rect: to_global * cursor,
                should_interrupt_composition: false,
            });
        });
    }
}

/// Rectangles covering chars `range` of a galley, one per row (relative to the galley).
fn range_rects(galley: &Galley, range: Range<usize>, past_end: bool) -> Vec<Rect> {
    let mut rects = Vec::new();
    let mut row_start = 0;
    let last_row = galley.rows.len().saturating_sub(1);
    for (index, placed) in galley.rows.iter().enumerate() {
        let row_chars = placed.row.char_count_excluding_newline().0;
        let row_end = row_start + row_chars;
        let from = range.start.max(row_start);
        let to = range.end.min(row_end);
        let extend = past_end && index == last_row;
        if from < to || (extend && from <= to) {
            let left = placed.pos.x + placed.row.x_offset(CharIndex(from - row_start));
            let mut right = placed.pos.x + placed.row.x_offset(CharIndex(to - row_start));
            if extend {
                right += FONT_SIZE * 0.3;
            }
            rects.push(Rect::from_min_max(
                pos2(left, placed.pos.y),
                pos2(right, placed.pos.y + placed.row.size.y),
            ));
        }
        row_start += placed.char_count_including_newline().0;
    }
    rects
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_trigger_finds_links_and_tags() {
        let buffer = EditBuffer::new("see [[Pro and #ta\n#x/y [[a]] ");

        assert_eq!(
            completion_trigger(&buffer, 9),
            Some((CompletionKind::Note, 6, "Pro".into()))
        );
        assert_eq!(
            completion_trigger(&buffer, 17),
            Some((CompletionKind::Tag, 15, "ta".into()))
        );
        assert_eq!(
            completion_trigger(&buffer, 22),
            Some((CompletionKind::Tag, 19, "x/y".into()))
        );
        assert_eq!(completion_trigger(&buffer, 29), None);
    }

    #[test]
    fn raw_link_at_finds_wikilinks() {
        let buffer = EditBuffer::new("a [[Note#H|x]] b");

        assert_eq!(
            raw_link_at(&buffer, 5),
            Some(HitTarget::Note("Note".into()))
        );
        assert_eq!(raw_link_at(&buffer, 15), None);
        assert_eq!(raw_link_at(&buffer, 0), None);
    }

    #[test]
    fn select_next_occurrence_adds_matches() {
        let mut buffer = EditBuffer::new("ab x ab y ab");
        buffer.set_selection(Selection::cursor(1));

        select_next_occurrence(&mut buffer);
        select_next_occurrence(&mut buffer);
        select_next_occurrence(&mut buffer);

        let ranges: Vec<_> = buffer.selections().iter().map(|s| s.range()).collect();
        assert_eq!(ranges, [0..2, 5..7, 10..12]);
    }

    #[test]
    fn fit_scales_down_only() {
        assert_eq!(fit(Vec2::new(100.0, 50.0), 400.0), Vec2::new(100.0, 50.0));
        assert_eq!(fit(Vec2::new(800.0, 100.0), 400.0), Vec2::new(400.0, 50.0));
    }
}
