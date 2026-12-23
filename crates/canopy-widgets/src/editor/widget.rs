use std::{
    collections::HashMap,
    mem::{self, size_of},
};

use canopy::{
    Context, EventOutcome, Register, Setup, ViewContext, Widget, derive_commands,
    error::Result,
    geom::{Line, Point, Rect, Size},
    input::{Event, Intent, key, mouse},
    layout::{CanvasContext, MeasureConstraints, Measurement, RevealAlign, ScrollAxis, ScrollMark},
    render::{
        Render,
        cursor::{self, CursorRequest},
    },
    runtime::WidgetSemantics,
    style::Style,
    text,
    tree::FocusDirection,
};

use super::{
    EditMode, EditorConfig, LineNumbers, WrapMode,
    layout::{
        LayoutCache, LineLayout, Wrap, WrapSegment, layout_line, metrics, point_for_position,
    },
    search::{PromptState, SearchDirection, SearchState},
    vi::{Entry, InsertKey, Motion, Press, Target, ViMode, ViState},
};
use crate::{
    CLEAR_INTENT,
    click::ClickTracker,
    highlight::{HighlightSpan, Highlighter, SpanWalk},
    regex_search::{CompiledQuery, SearchQuery, match_ranges},
    register_clear_intent, run_paint,
    text_buffer::{Selection, TextBuffer, TextPosition, TextRange, single_line},
    view_search::{self, Keep, SearchStatus, Searchable},
};

/// One text-entry action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextCommand {
    /// Insert one character.
    Insert(char),
    /// Delete backward.
    Backspace,
    /// Delete forward.
    Delete,
    /// Move the caret.
    Move(TextMove),
    /// Insert a newline.
    Newline,
}

/// A text-entry caret movement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextMove {
    /// Move left.
    Left,
    /// Move right.
    Right,
    /// Move up a display row.
    Up,
    /// Move down a display row.
    Down,
    /// Move to the line start.
    Home,
    /// Move to the line end.
    End,
}

/// Editor widget implementation.
///
/// An editable editor consumes [`CLEAR_INTENT`]: it clears the field of an
/// open search or replace prompt, or else the whole text, as one edit that
/// undo reverses. A read-only editor leaves the intent to its ancestors.
///
/// A frame snapshot gives the role `editor` and the label of
/// [`Editor::with_label`], and never the text. Each frame publishes a snapshot
/// that any script can read, and a text can be large or private. A host whose
/// scripts need the text gives them a command that returns [`Editor::text`].
pub struct Editor {
    /// Editor configuration.
    pub(super) config: EditorConfig,
    /// Text buffer backing the editor.
    pub(super) buffer: TextBuffer,
    /// Layout cache for wrapping and mapping.
    pub(super) layout: LayoutCache,
    /// Cached cursor position in view coordinates.
    pub(super) cursor_view_point: Option<Point>,
    /// Preferred display column for vertical movement.
    pub(super) preferred_column: usize,
    /// Column in the display row that consecutive row moves keep, from the
    /// first of them until the cursor moves another way.
    pub(super) row_goal: Option<usize>,
    /// Vi mode state when enabled.
    pub(super) vi: ViState,
    /// Yank register for vi operations.
    pub(super) yank: String,
    /// Whether the yank register represents a full line range.
    pub(super) yank_linewise: bool,
    /// Search state.
    pub(super) search: SearchState,
    /// Prompt state for search and replace.
    pub(super) prompt: Option<PromptState>,
    /// Mouse interaction state.
    pub(super) mouse: MouseState,
    /// Optional syntax highlighter.
    pub(super) highlighter: Option<Box<dyn Highlighter>>,
    /// Cached syntax highlight spans.
    pub(super) highlight_cache: HighlightCache,
    /// Fixed geometry of a prepared view until its next publication.
    prepared_width: Option<u32>,
    /// The ranges that the host marks, and the revision of the text that
    /// they address.
    marks: (Vec<TextRange>, u64),
    /// Optional semantic label.
    label: Option<String>,
}

/// The style of the ranges that a host marks with [`Editor::set_marks`].
pub const MARK_STYLE: &str = "editor/mark";

/// Owned text and wrapping prepared before publication to a read-only editor.
///
/// Construct this on a worker when scanning or wrapping a large source would
/// interrupt interaction. The width includes the line-number gutter.
#[derive(Debug)]
pub struct PreparedEditorView {
    /// Owned text and initial cursor state for the next publication.
    buffer: TextBuffer,
    /// Prepared logical lines and soft-wrap segments.
    layout: LayoutCache,
    /// Editor preferences captured by the preparation.
    config: EditorConfig,
    /// Allocated content width, including any line-number gutter.
    width: u32,
    /// Conservative retained-storage estimate computed on the worker.
    derived_bytes: usize,
}

impl PreparedEditorView {
    /// Conservative retained storage estimate, computed during preparation.
    /// Includes rope text/tree storage, wrapping, and the mounted Editor value.
    pub fn derived_bytes(&self) -> usize {
        self.derived_bytes
    }
}

/// Highlight spans prepared off the render path, one list per logical line.
struct PreparedSpans(Vec<Vec<HighlightSpan>>);

impl Highlighter for PreparedSpans {
    fn highlight_line(&self, line: usize, _text: &str) -> Vec<HighlightSpan> {
        self.0.get(line).cloned().unwrap_or_default()
    }
}

/// Mouse selection tracking state.
#[derive(Debug, Clone)]
pub(super) struct MouseState {
    /// The selection that a drag extends, only while the button is down.
    drag: Option<Drag>,
    /// Whether the editor captured the pointer at a press, and has neither
    /// released it nor seen that another node took it. A drag that ends for
    /// another reason than a release leaves this until the next mouse event.
    captured: bool,
    /// Multi-click tracking state.
    click_state: ClickTracker,
}

/// What a drag extends.
#[derive(Clone, Copy, Debug)]
enum Drag {
    /// A plain range from this anchor.
    Range(TextPosition),
    /// The selection of normal and visual modes of vi.
    Vi(Press),
}

/// Render context for a single editor line.
struct RenderLineContext<'a, 'b> {
    /// Renderer used for drawing.
    r: &'a mut Render<'b>,
    /// View rectangle for the editor.
    view_rect: Rect,
    /// Content origin for the editor.
    origin: Point,
    /// Width of the line-number gutter.
    gutter_width: u32,
    /// Cell styles for plain text, the selection, the search matches, and the
    /// marks of the host. The effect stack is constant for one widget render,
    /// so these resolve once per frame.
    styles: CellStyles,
    /// The logical line the last display row drew, which the line's other
    /// rows reuse.
    line: Option<LineText>,
    /// What the frame paints as selected.
    selection: SelectionPaint,
}

/// What one frame paints as selected.
struct SelectionPaint {
    /// The selected range.
    range: TextRange,
    /// In visual mode, the span of positions whose line breaks are
    /// selected, both ends included. The end of a line in the span paints
    /// one selected cell after the text.
    breaks: Option<(TextPosition, TextPosition)>,
}

/// The text of one logical line.
struct LineText {
    /// Index of the line.
    index: usize,
    /// Text of the line, without its separator.
    text: String,
    /// Length of the text in chars.
    chars: usize,
}

impl LineText {
    /// Return the text of chars `start..end`.
    fn chars(&self, start: usize, end: usize) -> &str {
        if self.chars == self.text.len() {
            return &self.text[start.min(self.chars)..end.min(self.chars)];
        }
        let byte = |char: usize| {
            self.text
                .char_indices()
                .nth(char)
                .map_or(self.text.len(), |(byte, _)| byte)
        };
        &self.text[byte(start)..byte(end.max(start))]
    }
}

/// The cell styles a display line draws with, with the effects applied.
struct CellStyles {
    /// Style for unhighlighted text.
    text: Style,
    /// Style for selected text.
    selection: Style,
    /// Style for the current search match.
    search_current: Style,
    /// Style for other search matches.
    search_match: Style,
    /// Style for the ranges that the host marks.
    mark: Style,
}

impl<'a, 'b> RenderLineContext<'a, 'b> {
    /// Construct a new render context, resolving the fixed cell styles once.
    fn new(
        r: &'a mut Render<'b>,
        view_rect: Rect,
        origin: Point,
        gutter_width: u32,
        selection: SelectionPaint,
    ) -> Self {
        let styles = CellStyles {
            text: r.resolve_style("text"),
            selection: r.resolve_style("selection"),
            search_current: r.resolve_style(view_search::CURRENT),
            search_match: r.resolve_style(view_search::MATCH),
            mark: r.resolve_style(MARK_STYLE),
        };
        Self {
            r,
            view_rect,
            origin,
            gutter_width,
            styles,
            line: None,
            selection,
        }
    }
}

/// Cache of syntax highlight spans keyed by buffer revision and line index.
#[derive(Debug, Clone)]
pub(super) struct HighlightCache {
    /// Prepared buffer revision, or `None` when preparation is pending.
    revision: Option<u64>,
    /// Cached spans per line.
    lines: HashMap<usize, Vec<HighlightSpan>>,
}

impl HighlightCache {
    /// Construct an empty highlight cache.
    fn new() -> Self {
        Self {
            revision: None,
            lines: HashMap::new(),
        }
    }

    /// Invalidate preparation and cached spans.
    fn clear(&mut self) {
        self.revision = None;
        self.lines.clear();
    }

    /// Reset the cache when the buffer revision changes, reporting whether it
    /// did.
    fn sync_revision(&mut self, revision: u64) -> bool {
        if self.revision == Some(revision) {
            return false;
        }
        self.revision = Some(revision);
        self.lines.clear();
        true
    }

    /// Return cached spans for a line or compute and store them.
    fn spans_for_line(
        &mut self,
        line: usize,
        compute: impl FnOnce() -> Vec<HighlightSpan>,
    ) -> &[HighlightSpan] {
        self.lines.entry(line).or_insert_with(compute)
    }
}

#[derive_commands]
impl Editor {
    /// Construct an editor with a configuration.
    pub fn new(text: impl Into<String>, config: EditorConfig) -> Self {
        let mut buffer = TextBuffer::new(text);
        buffer.set_cursor(TextPosition::new(0, 0));
        let preferred_column = buffer.column_for_position(buffer.cursor(), config.tab_stop);
        Self {
            config,
            buffer,
            layout: LayoutCache::new(),
            cursor_view_point: None,
            preferred_column,
            row_goal: None,
            vi: ViState::new(),
            yank: String::new(),
            yank_linewise: false,
            search: SearchState::new(),
            prompt: None,
            mouse: MouseState::new(),
            highlighter: None,
            highlight_cache: HighlightCache::new(),
            prepared_width: None,
            marks: (Vec::new(), 0),
            label: None,
        }
    }

    /// Set the semantic label.
    #[must_use]
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Mark `ranges` of the text with [`MARK_STYLE`], under the selection
    /// and the search matches. A host marks text that it put in place, or
    /// text that it is about to change. The marks last until the editor takes
    /// a key, its text changes, or the host marks other ranges. A key that
    /// the editor declines, such as a chord that the host binds, leaves them.
    /// A range may span lines.
    pub fn set_marks(&mut self, ranges: Vec<TextRange>) {
        self.marks = (ranges, self.buffer.revision());
    }

    /// Return the ranges that the host marks, or none once the marks end.
    pub fn marks(&self) -> &[TextRange] {
        if self.marks.1 == self.buffer.revision() {
            &self.marks.0
        } else {
            &[]
        }
    }

    /// Return the current editor configuration.
    pub fn config(&self) -> &EditorConfig {
        &self.config
    }

    /// Replace the editor configuration.
    ///
    /// A change of edit mode ends the entry of the old mode: an open prompt
    /// closes, a pointer drag ends, text mode commits its typing, and a vi
    /// editor leaves for normal mode. A configuration that keeps the mode keeps
    /// the prompt.
    pub fn set_config(&mut self, config: EditorConfig) {
        if config.mode != self.config.mode {
            self.close_prompt();
            self.mouse.end_drag();
            match self.config.mode {
                EditMode::Text => self.buffer.commit_transaction(),
                EditMode::Vi => self.set_vi_mode(ViMode::Normal),
            }
        }
        self.prepared_width = None;
        self.config = config;
        self.update_preferred_column();
    }

    /// Return the buffer contents.
    pub fn text(&self) -> String {
        self.buffer.text()
    }

    /// Return the revision of the text. It rises with each change, an undo,
    /// a redo, [`Self::set_text`], or [`Self::publish_view`], and never
    /// repeats, so a caller can cache work on the text by its revision.
    pub fn revision(&self) -> u64 {
        self.buffer.revision()
    }

    /// Replace the buffer contents.
    ///
    /// An open prompt closes, and a waiting vi prefix and a pointer drag end.
    /// The mode stays, and the typing of an insert ends. The search matches go,
    /// and [`Searchable`] says what waits for the next search.
    pub fn set_text(&mut self, text: impl Into<String>) {
        self.close_prompt();
        self.end_prefix();
        self.mouse.end_drag();
        self.end_entry();
        self.prepared_width = None;
        self.search.update(&self.buffer);
        let revision = self.buffer.revision();
        self.buffer = TextBuffer::new(text);
        self.buffer.follow_revision(revision);
        self.buffer.set_cursor(TextPosition::new(0, 0));
        self.update_preferred_column();
        self.highlight_cache.clear();
        self.layout = LayoutCache::new();
        self.search.leave_text(self.buffer.revision());
    }

    /// Prepare text and wrapping without a mounted editor or UI context.
    pub fn prepare_view(
        text: impl Into<String>,
        config: EditorConfig,
        width: u32,
    ) -> PreparedEditorView {
        let mut editor = Self::new(text, config);
        let wrap = editor.wrap(width);
        editor.layout.sync(&mut editor.buffer, wrap);
        let derived_bytes = size_of::<Self>()
            .saturating_add(editor.buffer.storage_bytes())
            .saturating_add(editor.layout.storage_bytes());
        PreparedEditorView {
            buffer: editor.buffer,
            layout: editor.layout,
            config: editor.config,
            width,
            derived_bytes,
        }
    }

    /// Publish prepared text without requesting focus or revealing the cursor.
    ///
    /// With `preserve`, selection and interaction state survive. The caller
    /// must preserve the selected prefix or remap the selection afterwards.
    /// Undo history belongs to the replaced buffer and is discarded. An open
    /// prompt closes either way.
    pub fn publish_view(&mut self, prepared: PreparedEditorView, preserve: bool) {
        self.close_prompt();
        self.end_entry();
        self.search.update(&self.buffer);
        let selection = self.buffer.selection();
        let revision = self.buffer.revision();
        self.buffer = prepared.buffer;
        self.buffer.follow_revision(revision);
        self.layout = prepared.layout;
        self.layout.follow_revision(self.buffer.revision());
        self.config = prepared.config;
        self.prepared_width = Some(prepared.width);
        if preserve {
            self.buffer.set_selection(selection);
            self.snap_visual_ends();
        } else {
            self.vi = ViState::new();
            self.mouse.end_drag();
            self.mouse.click_state = ClickTracker::default();
            self.yank.clear();
            self.yank_linewise = false;
        }
        self.search.leave_text(self.buffer.revision());
        self.highlighter = None;
        self.highlight_cache.clear();
        self.cursor_view_point = None;
        self.update_preferred_column();
    }

    /// Return the selection endpoints in logical character coordinates.
    ///
    /// The range of the selection is half-open. In vi visual mode it holds
    /// what Vim's inclusive selection holds: a character selection holds
    /// the characters at both ends, so a new selection holds the character
    /// at the cursor. An end on the end of a line holds the line break, if
    /// one follows. A line selection runs from the start of its first line
    /// to the end of its last line, without the line break after it. The
    /// head is the end at the cursor, so it lies after the cursor when the
    /// cursor follows the anchor.
    pub fn selection(&self) -> Selection {
        match self.visual_mode() {
            Some(mode) => self.visual_selection(mode),
            None => self.buffer.selection(),
        }
    }

    /// Replace selection endpoints without scrolling or taking focus.
    ///
    /// In vi visual mode, the selection names the range to select, in the
    /// form that [`Self::selection`] returns, so the two round-trip. A
    /// character selection then holds the characters of the range, or the
    /// character at an empty range. A line selection holds the lines of the
    /// range, and its ends keep their columns.
    ///
    /// The typing before the call commits as one undo step, and a vi insert
    /// repeats only the typing after it. A new selection ends a waiting vi
    /// prefix, which was typed for the old one.
    pub fn set_selection(&mut self, selection: Selection) {
        if selection != self.selection() {
            self.end_prefix();
        }
        self.end_entry();
        match self.visual_mode() {
            Some(mode) => self.set_visual_selection(mode, selection),
            None => self.buffer.set_selection(selection),
        }
        self.update_preferred_column();
    }

    /// Return whether the pointer currently owns an unfinished selection.
    pub fn selection_drag_active(&self) -> bool {
        self.mouse.drag.is_some()
    }

    /// End an unfinished pointer gesture, retaining its selected text, and
    /// release the pointer, which the editor captured at the press.
    pub fn end_selection_drag(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.mouse.lose_capture(ctx.has_mouse_capture());
        self.mouse.end_drag();
        if mem::take(&mut self.mouse.captured) {
            ctx.release_mouse()?;
        }
        Ok(())
    }

    /// Map a prepared content point to a logical text position.
    ///
    /// The point includes the line-number gutter. Prepare or render a view
    /// before using this mapping.
    pub fn position_at(&self, point: Point) -> TextPosition {
        self.layout.position_in_row(
            &self.buffer,
            point.y as usize,
            point.x.saturating_sub(self.gutter_width()) as usize,
        )
    }

    /// Map a logical text position to its prepared content point.
    pub fn point_at(&self, position: TextPosition) -> Point {
        let mut point = self.layout.point_for_position(&self.buffer, position);
        point.x = point.x.saturating_add(self.gutter_width());
        point
    }

    /// Install already prepared highlighting without a whole-source render
    /// scan. Each entry holds the spans of one line of the present text. They
    /// stay as they are through an edit, so a host that changes the text
    /// installs the spans of the new one.
    pub fn set_highlight_spans(&mut self, lines: Vec<Vec<HighlightSpan>>) {
        self.highlighter = Some(Box::new(PreparedSpans(lines)));
        self.highlight_cache.clear();
        self.highlight_cache.revision = Some(self.buffer.revision());
    }

    /// Highlight matches that a caller found in the prepared text, without
    /// moving the view or the cursor. The first at or after the cursor becomes
    /// current. They arrive in ascending order without spanning lines, and go
    /// with the next edit. Any other host searches through [`Searchable`].
    pub fn set_matches(&mut self, matches: Vec<TextRange>) {
        let cursor = self.buffer.cursor();
        self.search.set_matches(&self.buffer, matches, Some(cursor));
    }

    /// Clear what the editor edits, for [`CLEAR_INTENT`]: the field of an
    /// open prompt, or else the whole text, as one edit that undo reverses.
    /// A waiting vi prefix and visual mode end, and insert mode stays. A
    /// read-only editor changes nothing.
    fn clear(&mut self, ctx: &mut dyn Context) {
        if self.config.interaction.read_only() || self.clear_prompt() {
            return;
        }
        self.end_prefix();
        if let Some(ViMode::Visual(_)) = self.vi_mode() {
            self.exit_visual();
        }
        // The clear stands alone in the history, and the typing after it
        // starts a new step.
        self.end_entry();
        let last = self.buffer.line_count().saturating_sub(1);
        let end = TextPosition::new(last, self.buffer.line_char_len(last));
        if end != TextPosition::new(0, 0) {
            self.replace_range(TextRange::new(TextPosition::new(0, 0), end), "");
        }
        self.update_preferred_column();
        self.ensure_cursor_visible(ctx);
    }

    /// Install a syntax highlighter.
    ///
    /// Preparation is deferred until the next render, using the latest buffer
    /// contents. Repeated changes before rendering prepare only the final
    /// state.
    pub fn set_highlighter(&mut self, highlighter: Option<Box<dyn Highlighter>>) {
        self.highlighter = highlighter;
        self.highlight_cache.clear();
    }

    /// Return a reference to the internal buffer.
    #[cfg(test)]
    pub(crate) fn buffer(&self) -> &TextBuffer {
        &self.buffer
    }

    /// Return the buffer for editing, or `None` when the editor is read-only.
    ///
    /// Every path that changes buffer contents goes through this accessor, so
    /// read-only is decided in one place instead of at each call site.
    pub(super) fn editable(&mut self) -> Option<&mut TextBuffer> {
        if self.config.interaction.read_only() {
            return None;
        }
        Some(&mut self.buffer)
    }

    /// Replace `range` with `text`, reporting whether the edit was applied.
    ///
    /// Does nothing when the editor is read-only.
    pub(super) fn replace_range(&mut self, range: TextRange, text: &str) -> bool {
        let Some(buffer) = self.editable() else {
            return false;
        };
        buffer.replace_range(range, text);
        true
    }

    /// Undo the last edit unless the editor is read-only, and return
    /// whether an edit went. An open undo group commits first, so its edits
    /// are the ones that go, and an insert session stays open with a new
    /// group from its next key.
    pub(super) fn undo_edit(&mut self) -> bool {
        let undone = self.editable().is_some_and(TextBuffer::undo);
        if undone {
            self.history_moved();
        }
        undone
    }

    /// Redo the last undone edit unless the editor is read-only, as
    /// [`Self::undo_edit`] undoes.
    pub(super) fn redo_edit(&mut self) -> bool {
        let redone = self.editable().is_some_and(TextBuffer::redo);
        if redone {
            self.history_moved();
        }
        redone
    }

    /// Follow an undo or a redo that moved the history: an open prompt
    /// closes, a waiting prefix ends, and an insert session repeats only the
    /// typing after it.
    fn history_moved(&mut self) {
        self.close_prompt();
        self.end_prefix();
        self.vi.restart_segment();
    }

    /// Close an open prompt, whose state was built from the text. The
    /// replacements of a confirmation do not close it.
    pub(super) fn close_prompt(&mut self) {
        self.prompt = None;
    }

    /// End a waiting vi prefix at a relocation of the cursor or a change of
    /// the text that came from no key. The prefix was typed for the text and
    /// the cursor before it, and a call of the host is no input that would end
    /// it.
    pub(super) fn end_prefix(&mut self) {
        self.vi.pending = None;
    }

    /// End the text entry at a relocation of the cursor or a change of the
    /// text from outside: the typing before it commits as one undo step, as
    /// in Vim, and a vi insert session repeats only the typing after it.
    pub(super) fn end_entry(&mut self) {
        self.buffer.commit_transaction();
        if self.config.mode == EditMode::Vi {
            self.vi.end_segment();
        }
    }

    /// Compute the line-number gutter width.
    pub(super) fn gutter_width(&self) -> u32 {
        match self.config.line_numbers {
            LineNumbers::None => 0,
            LineNumbers::Absolute => {
                let digits = self.buffer.line_count().max(1).to_string().len() as u32;
                digits.saturating_add(1)
            }
        }
    }

    /// Return the width that shows every line without wrapping: the widest
    /// line's display width, with tabs expanded, plus the line-number gutter
    /// and the caret column of a soft-wrapped editor that accepts focus.
    ///
    /// A host that sizes the editor to this width shows the text as one
    /// unbroken block, such as a column centred in a wider pane.
    pub fn natural_width(&self) -> u32 {
        let tab_stop = self.config.tab_stop;
        // Line widths ignore wrapping, so a scan without wrapping finds the
        // widest line.
        let widest = self
            .layout
            .widest_for(&self.buffer, tab_stop)
            .unwrap_or_else(|| {
                metrics(&self.buffer, Wrap::new(WrapMode::None, 1, tab_stop, false)).1
            });
        u32::try_from(widest)
            .unwrap_or(u32::MAX)
            .saturating_add(self.gutter_width())
            .saturating_add(self.caret_column())
    }

    /// Return the columns that a soft-wrapped row keeps after its text for
    /// the caret: one for an editor that accepts focus, so a caret after a
    /// word at the wrap width still shows, and none for a display.
    fn caret_column(&self) -> u32 {
        u32::from(self.config.wrap.wraps() && self.config.interaction.focusable())
    }

    /// Return how the layout wraps lines for a content width. The text
    /// fills the width less the gutter and the caret column.
    pub(super) fn wrap(&self, width: u32) -> Wrap {
        let width = self.prepared_width.unwrap_or(width);
        let caret = self.caret_column();
        let text_width = width
            .saturating_sub(self.gutter_width())
            .saturating_sub(caret);
        Wrap::new(
            self.config.wrap,
            text_width as usize,
            self.config.tab_stop,
            caret > 0,
        )
    }

    /// Return `(display_line_count, max_line_width)` for wrap parameters.
    /// The layout cache serves the answer when it is current; otherwise the
    /// buffer is scanned directly.
    fn display_metrics(&self, wrap: Wrap) -> (usize, usize) {
        self.layout
            .metrics_for(&self.buffer, wrap)
            .unwrap_or_else(|| metrics(&self.buffer, wrap))
    }

    /// Synchronize layout and cache the cursor position in view coordinates.
    pub(super) fn update_layout(&mut self, view_rect: Rect) {
        let wrap = self.wrap(view_rect.w);
        self.layout.sync(&mut self.buffer, wrap);
        let cursor = self.buffer.cursor();
        let point = self.layout.point_for_position(&self.buffer, cursor);
        let cursor_point = Point {
            x: point.x.saturating_add(self.gutter_width()),
            y: point.y,
        };
        self.cursor_view_point = view_rect.contains_point(cursor_point).then(|| Point {
            x: cursor_point.x - view_rect.tl.x,
            y: cursor_point.y - view_rect.tl.y,
        });
    }

    /// Synchronize the wrap layout and reveal the cursor once layout settles.
    ///
    /// The reveal reads the cursor from [`Widget::reveal_anchor`] with the
    /// final content width, so edits and resizes in the same turn count.
    pub(super) fn ensure_cursor_visible(&mut self, ctx: &mut dyn Context) {
        let view_rect = ctx.view().view_rect();
        self.update_layout(view_rect);
        ctx.reveal_anchor(RevealAlign::Nearest);
    }

    /// Return the cursor cell in content coordinates for a content width.
    ///
    /// A current layout cache answers directly. Otherwise the position is
    /// computed without changing the cache.
    fn cursor_point(&self, width: u32) -> Point {
        let wrap = self.wrap(width);
        let cursor = self.buffer.cursor();
        let point = if self.layout.metrics_for(&self.buffer, wrap).is_some() {
            self.layout.point_for_position(&self.buffer, cursor)
        } else {
            point_for_position(&self.buffer, cursor, wrap)
        };
        Point {
            x: point.x.saturating_add(self.gutter_width()),
            y: point.y,
        }
    }

    /// Refresh the preferred display column from the cursor position.
    pub(super) fn update_preferred_column(&mut self) {
        self.preferred_column = self
            .buffer
            .column_for_position(self.buffer.cursor(), self.config.tab_stop);
        self.row_goal = None;
    }

    /// Keep to the column of `cell`, in content coordinates without the
    /// gutter, in the vertical moves that follow. As in Vim, the cell can lie
    /// past the end of its line, where the cursor does not go.
    fn prefer_cell(&mut self, cell: Point) {
        let column = cell.x as usize;
        self.preferred_column = self.layout.column_in_row(cell.y as usize, column);
        self.row_goal = Some(column);
    }

    /// Move vertically by logical lines, preserving preferred column.
    pub(super) fn move_vertical(&mut self, delta: isize) {
        self.row_goal = None;
        let cursor = self.buffer.cursor();
        let line_count = self.buffer.line_count().max(1);
        let line =
            (cursor.line as isize + delta).clamp(0, line_count.saturating_sub(1) as isize) as usize;
        if line == cursor.line {
            return;
        }
        let target =
            self.buffer
                .position_for_column(line, self.preferred_column, self.config.tab_stop);
        self.buffer.set_cursor(target);
    }

    /// Move the cursor by display rows. Consecutive row moves keep the
    /// column of the first one, also through rows too short for it. Falls back
    /// to logical lines when wrapping is disabled or the view has no width yet.
    pub(super) fn move_row(&mut self, delta: isize, ctx: &dyn Context) {
        let view_rect = ctx.view().view_rect();
        if !self.config.wrap.wraps() || view_rect.w == 0 {
            if self.row_goal == Some(usize::MAX) {
                self.preferred_column = usize::MAX;
            }
            self.move_vertical(delta);
            return;
        }
        self.update_layout(view_rect);
        let point = self
            .layout
            .point_for_position(&self.buffer, self.buffer.cursor());
        let current = point.y as usize;
        let last = self.layout.total_lines().saturating_sub(1);
        let row = current.saturating_add_signed(delta).min(last);
        if row == current {
            return;
        }
        let goal = *self
            .row_goal
            .get_or_insert(if self.preferred_column == usize::MAX {
                usize::MAX
            } else {
                point.x as usize
            });
        let target = self.layout.position_in_row(&self.buffer, row, goal);
        self.buffer.set_cursor(target);
        if self.preferred_column != usize::MAX {
            self.preferred_column = self
                .buffer
                .column_for_position(target, self.config.tab_stop);
        }
    }

    /// Synchronize layout for `ctx` and return the display row, logical line,
    /// and wrap segment holding the cursor when wrapping is active on a
    /// non-zero view width.
    pub(super) fn current_row_segment(
        &mut self,
        ctx: &dyn Context,
    ) -> Option<(usize, usize, WrapSegment)> {
        let view_rect = ctx.view().view_rect();
        if !self.config.wrap.wraps() || view_rect.w == 0 {
            return None;
        }
        self.update_layout(view_rect);
        let point = self
            .layout
            .point_for_position(&self.buffer, self.buffer.cursor());
        let row = point.y as usize;
        let line = self.layout.line_for_display(row);
        let seg_idx = row.saturating_sub(self.layout.line_offset(line));
        let segment = self.layout.line(line)?.segment(seg_idx)?.clone();
        Some((row, line, segment))
    }

    /// Return whether a history takes a row move by `delta` for a content
    /// `width`: with history arrows, Up on the top row and Down on the
    /// bottom row leave the text.
    fn history_takes_row_move(&self, delta: isize, width: u32) -> bool {
        if !self.config.history_arrows {
            return false;
        }
        let row = self.cursor_point(width).y as usize;
        if delta < 0 {
            return row == 0;
        }
        row.saturating_add(1) >= self.display_metrics(self.wrap(width)).0
    }

    /// Insert text at the cursor, respecting read-only state. Returns the
    /// normalized text that was inserted, or an empty string when read-only.
    pub(super) fn handle_insert_text(&mut self, text: &str) -> String {
        let content = self.normalize_insert_text(text);
        let Some(buffer) = self.editable() else {
            return String::new();
        };
        buffer.insert_text(&content);
        self.update_preferred_column();
        content
    }

    /// Normalize inserted text for single-line editors.
    pub(super) fn normalize_insert_text(&self, text: &str) -> String {
        if self.config.multiline {
            text.to_string()
        } else {
            single_line(text)
        }
    }

    /// Delete backward respecting selection and multiline rules.
    pub(super) fn handle_delete_backward(&mut self) -> bool {
        let multiline = self.config.multiline;
        let Some(buffer) = self.editable() else {
            return false;
        };
        let deleted = buffer.delete_backward(multiline);
        if deleted {
            self.update_preferred_column();
        }
        deleted
    }

    /// Delete forward respecting selection and multiline rules.
    pub(super) fn handle_delete_forward(&mut self) -> bool {
        let multiline = self.config.multiline;
        let Some(buffer) = self.editable() else {
            return false;
        };
        let deleted = buffer.delete_forward(multiline);
        if deleted {
            self.update_preferred_column();
        }
        deleted
    }

    /// Delete the grapheme under the cursor and update yank register.
    pub(super) fn delete_char_forward(&mut self) -> bool {
        if self.config.interaction.read_only() {
            return false;
        }
        let cursor = self.buffer.cursor();
        let Some(range) = self
            .buffer
            .forward_delete_range(cursor, self.config.multiline)
        else {
            return false;
        };
        self.set_yank(range, false);
        self.replace_range(range, "");
        self.update_preferred_column();
        true
    }

    /// Return whether `key` edits text in text-entry mode.
    fn is_text_edit_key(key: key::Key) -> bool {
        matches!(
            key.key,
            key::KeyCode::Char(_)
                | key::KeyCode::Backspace
                | key::KeyCode::Delete
                | key::KeyCode::Enter
        )
    }

    /// Classify one text-entry key for a content `width` without running its
    /// edit.
    fn text_command(&self, key: key::Key, width: u32) -> Option<TextCommand> {
        if self.config.interaction.read_only() && Self::is_text_edit_key(key) {
            return None;
        }
        Some(match key.key {
            key::KeyCode::Char(character) if !key.mods.ctrl && !key.mods.alt => {
                TextCommand::Insert(character)
            }
            key::KeyCode::Backspace => TextCommand::Backspace,
            key::KeyCode::Delete => TextCommand::Delete,
            key::KeyCode::Left => TextCommand::Move(TextMove::Left),
            key::KeyCode::Right => TextCommand::Move(TextMove::Right),
            key::KeyCode::Up if !self.history_takes_row_move(-1, width) => {
                TextCommand::Move(TextMove::Up)
            }
            key::KeyCode::Down if !self.history_takes_row_move(1, width) => {
                TextCommand::Move(TextMove::Down)
            }
            key::KeyCode::Home => TextCommand::Move(TextMove::Home),
            key::KeyCode::End => TextCommand::Move(TextMove::End),
            key::KeyCode::Enter if self.enter_adds_line(key) => TextCommand::Newline,
            _ => return None,
        })
    }

    /// Return whether `key` is an Enter that adds a line: a plain or shifted
    /// Enter in a multi-line editor whose Enter adds lines. A Ctrl or Alt
    /// chord reaches the application's bindings instead.
    pub(super) fn enter_adds_line(&self, key: key::Key) -> bool {
        self.config.multiline && self.config.enter_newline && !key.mods.ctrl && !key.mods.alt
    }

    /// Run one classified text-entry command.
    fn execute_text(&mut self, command: TextCommand, ctx: &mut dyn Context) {
        // Typing joins the open undo step, and every other command ends it.
        if matches!(command, TextCommand::Insert(_)) {
            self.buffer.begin_transaction();
        } else {
            self.end_entry();
        }
        let acted = match command {
            TextCommand::Insert(character) => {
                self.handle_insert_text(character.encode_utf8(&mut [0; 4]));
                true
            }
            TextCommand::Newline => {
                self.handle_insert_text("\n");
                true
            }
            TextCommand::Backspace => self.handle_delete_backward(),
            TextCommand::Delete => self.handle_delete_forward(),
            TextCommand::Move(movement) => self.execute_text_move(movement, ctx),
        };
        if acted {
            self.ensure_cursor_visible(ctx);
        }
    }

    /// Run one text-entry cursor move. Return false when a sideways move
    /// finds the end of the text.
    fn execute_text_move(&mut self, movement: TextMove, ctx: &dyn Context) -> bool {
        let moved = match movement {
            TextMove::Up => {
                self.move_row(-1, ctx);
                return true;
            }
            TextMove::Down => {
                self.move_row(1, ctx);
                return true;
            }
            TextMove::Left => self.buffer.move_left(self.config.multiline),
            TextMove::Right => self.buffer.move_right(self.config.multiline),
            TextMove::Home => {
                self.buffer.move_line_start();
                true
            }
            TextMove::End => {
                self.buffer.move_line_end();
                true
            }
        };
        if moved {
            self.update_preferred_column();
        }
        moved
    }

    /// Handle an event that is not a key in text-entry mode, and return
    /// whether the editor took it.
    ///
    /// A read-only editor ignores a paste, so the application sees it. Any
    /// other event ends the typing, except a pointer that only passes.
    fn handle_text_entry_event(&mut self, event: &Event, ctx: &mut dyn Context) -> bool {
        use mouse::Action::{Drag, Leave, Moved, Up};

        let content = match event {
            Event::Paste(content) => content,
            Event::Mouse(mouse) if matches!(mouse.action, Moved | Leave | Drag | Up) => {
                return false;
            }
            _ => {
                self.end_entry();
                return false;
            }
        };
        if self.config.interaction.read_only() {
            return false;
        }
        self.buffer.begin_transaction();
        self.handle_insert_text(content);
        self.ensure_cursor_visible(ctx);
        true
    }

    /// Handle mouse interactions for selection and cursor movement, and
    /// return whether the editor took the event. A drag or a release of a
    /// press elsewhere is not the editor's, and an editor that declines the
    /// focus takes no event.
    ///
    /// The editor captures the pointer at a press until the release, so a drag
    /// goes on outside it, where it scrolls.
    fn handle_mouse_event(
        &mut self,
        event: &mouse::MouseEvent,
        ctx: &mut dyn Context,
    ) -> Result<bool> {
        self.mouse.lose_capture(ctx.has_mouse_capture());
        if self.prompt.is_some() || !self.config.interaction.focusable() {
            self.mouse.end_drag();
        }
        if self.mouse.captured && self.mouse.drag.is_none() {
            // Something other than the pointer ended the drag, such as a new
            // text. The rest of the gesture selects nothing.
            self.end_selection_drag(ctx)?;
            if matches!(event.action, mouse::Action::Drag | mouse::Action::Up) {
                return Ok(true);
            }
        }
        if !self.config.interaction.focusable() {
            return Ok(false);
        }
        let view = ctx.view();
        let view_rect = view.view_rect();
        let gutter_width = self.gutter_width();
        self.update_layout(view_rect);
        // A drag beyond the top or left edge selects toward the start.
        let content_point = view.viewport_to_content(event.location).to_point();
        let mut text_point = content_point;
        text_point.x = text_point.x.saturating_sub(gutter_width);
        let pos =
            self.layout
                .position_in_row(&self.buffer, text_point.y as usize, text_point.x as usize);

        Ok(match event.action {
            mouse::Action::Down if event.button == mouse::Button::Left => {
                ctx.set_focus(ctx.node_id())?;
                if self.prompt.is_some() {
                    // The answer to the prompt works from the cursor, so the
                    // cursor stays.
                    return Ok(true);
                }
                ctx.capture_mouse()?;
                self.mouse.captured = true;
                self.end_entry();
                let count = self.mouse.click_state.count(content_point, ctx.now());
                if self.pointer_is_vi() {
                    let press = self.press_vi(pos, content_point, count);
                    self.mouse.drag = Some(Drag::Vi(press));
                    self.prefer_cell(text_point);
                } else {
                    let anchor = self.press_range(pos, count);
                    self.mouse.drag = Some(Drag::Range(anchor));
                    self.update_preferred_column();
                }
                true
            }
            mouse::Action::Drag if event.button == mouse::Button::Left => {
                match self.mouse.drag {
                    None => return Ok(false),
                    Some(Drag::Range(anchor)) => {
                        self.buffer.set_selection(Selection::new(anchor, pos));
                        self.update_preferred_column();
                    }
                    Some(Drag::Vi(press)) => {
                        self.drag_vi(press, pos, content_point);
                        // A change of the mode ends a drag, but not this one.
                        self.mouse.drag = Some(Drag::Vi(press));
                        self.prefer_cell(text_point);
                    }
                }
                true
            }
            mouse::Action::Up if event.button == mouse::Button::Left => {
                let ended = self.mouse.drag.is_some();
                self.end_selection_drag(ctx)?;
                ended
            }
            _ => false,
        })
    }

    /// Take click `count` of a sequence at `position`, and return the anchor
    /// of a drag from it: one click puts the cursor there, two select the
    /// word, and three the line.
    fn press_range(&mut self, position: TextPosition, count: u8) -> TextPosition {
        let range = match count {
            2 => word_range(&self.buffer, position),
            3 => TextRange::new(
                TextPosition::new(position.line, 0),
                self.buffer.line_end_position(position.line, true),
            ),
            _ => TextRange::new(position, position),
        };
        self.buffer
            .set_selection(Selection::new(range.start, range.end));
        range.start
    }

    /// Render a single display line of text and gutter content.
    fn render_line(
        &mut self,
        ctx: &mut RenderLineContext<'_, '_>,
        y: u32,
        line_idx: usize,
        segment: &WrapSegment,
    ) -> Result<()> {
        let line_y = ctx.origin.y.saturating_add(y);
        let line_rect = Rect::new(ctx.origin.x, line_y, ctx.view_rect.w, 1);
        ctx.r.fill("text", line_rect, ' ')?;

        if ctx.gutter_width > 0 {
            let gutter_line = Line::new(ctx.origin.x, line_y, ctx.gutter_width);
            let number_text = line_number_text(line_idx, ctx.gutter_width);
            // The cursor marks the line the user would edit. An editor that
            // declines focus is a display with no cursor to place, so its
            // gutter marks no current line.
            let style =
                if self.config.interaction.focusable() && line_idx == self.buffer.cursor().line {
                    "line-number/current"
                } else {
                    "line-number"
                };
            ctx.r.text(style, gutter_line, &number_text)?;
        }

        let line: &LineText = match &mut ctx.line {
            Some(line) if line.index == line_idx => line,
            slot => {
                let text = self.buffer.line_text(line_idx);
                slot.insert(LineText {
                    index: line_idx,
                    chars: text.chars().count(),
                    text,
                })
            }
        };
        let selection_range = ctx.selection.range;
        let selection_active = !selection_range.is_empty();
        let selection_on_line = selection_active
            && line_idx >= selection_range.start.line
            && line_idx <= selection_range.end.line;
        let line_break_selected = ctx.selection.breaks.is_some_and(|(first, last)| {
            let end = TextPosition::new(line_idx, line.chars);
            first <= end && end <= last
        }) && segment.end_char >= line.chars;
        let line_start_sel = if selection_on_line && selection_range.start.line == line_idx {
            selection_range.start.column
        } else {
            0
        };
        let line_end_sel = if selection_on_line && selection_range.end.line == line_idx {
            selection_range.end.column
        } else {
            line.chars
        };

        let marked: Vec<(usize, usize)> = self
            .marks()
            .iter()
            .filter(|range| range.start.line <= line_idx && line_idx <= range.end.line)
            .map(|range| {
                let start = if range.start.line == line_idx {
                    range.start.column
                } else {
                    0
                };
                let end = if range.end.line == line_idx {
                    range.end.column
                } else {
                    line.chars
                };
                (start, end)
            })
            .collect();

        let highlight_spans: &[HighlightSpan] = match &self.highlighter {
            Some(highlighter) => self.highlight_cache.spans_for_line(line_idx, || {
                highlighter.highlight_line(line_idx, &line.text)
            }),
            None => &[],
        };

        let mut span_walk = SpanWalk::new(highlight_spans);
        let search_ranges = self.search.matches_for_line(line_idx);
        let current_search = self
            .search
            .current_match()
            .filter(|r| r.start.line == line_idx);
        let current_search_range = current_search.map(|r| (r.start.column, r.end.column));

        let segment_text = line.chars(segment.start_char, segment.end_char);

        let text_style = ctx.styles.text.clone();
        let selection_style = ctx.styles.selection.clone();
        let search_current_style = ctx.styles.search_current.clone();
        let search_match_style = ctx.styles.search_match.clone();
        let mark_style = ctx.styles.mark.clone();

        run_paint::paint_run(
            ctx.r,
            segment_text,
            run_paint::column(segment.start_col),
            ctx.gutter_width,
            segment.start_char,
            self.config.tab_stop,
            ctx.view_rect.tl.x,
            ctx.view_rect.w,
            ctx.origin.x,
            line_y,
            line_rect,
            |render, g_start, g_end| {
                if selection_on_line && g_start < line_end_sel && g_end > line_start_sel {
                    selection_style.clone()
                } else if current_search_range
                    .is_some_and(|(start, end)| g_start < end && g_end > start)
                {
                    search_current_style.clone()
                } else if search_ranges
                    .iter()
                    .any(|range| g_start < range.end.column && g_end > range.start.column)
                {
                    search_match_style.clone()
                } else if marked
                    .iter()
                    .any(|&(start, end)| g_start < end && g_end > start)
                {
                    mark_style.clone()
                } else {
                    span_walk.style(render, &text_style, g_start, g_end)
                }
            },
        )?;
        if line_break_selected {
            // The cell after the text shows that the selection holds the
            // line break.
            let text_end = ctx.gutter_width.saturating_add(run_paint::column(
                segment.end_col.saturating_sub(segment.start_col),
            ));
            if let Some(draw) = text_end.checked_sub(ctx.view_rect.tl.x)
                && draw < ctx.view_rect.w
            {
                let cell = Point {
                    x: ctx.origin.x.saturating_add(draw),
                    y: line_y,
                };
                ctx.r
                    .put_cell(selection_style.resolve_at(line_rect, cell), cell, ' ')?;
            }
        }
        Ok(())
    }

    /// Move the cursor. The typing before the move commits as one undo
    /// step, and a vi insert repeats only the typing after it. In vi visual
    /// mode, the anchor stays, as when a key moves the cursor.
    /// @param dir The direction to move the cursor.
    #[command]
    pub fn move_cursor(&mut self, ctx: &mut dyn Context, dir: FocusDirection) {
        self.end_prefix();
        self.end_entry();
        let visual = self.visual_mode().is_some();
        match dir {
            FocusDirection::Left | FocusDirection::Prev if visual => {
                self.apply_motion(Motion::Left, ctx);
            }
            FocusDirection::Right | FocusDirection::Next if visual => {
                self.apply_motion(Motion::Right, ctx);
            }
            FocusDirection::Up if visual => self.apply_motion(Motion::Up, ctx),
            FocusDirection::Down if visual => self.apply_motion(Motion::Down, ctx),
            FocusDirection::Left | FocusDirection::Prev => {
                let _ = self.buffer.move_left(self.config.multiline);
                self.update_preferred_column();
            }
            FocusDirection::Right | FocusDirection::Next => {
                let _ = self.buffer.move_right(self.config.multiline);
                self.update_preferred_column();
            }
            FocusDirection::Up => self.move_vertical(-1),
            FocusDirection::Down => self.move_vertical(1),
        }
        self.ensure_cursor_visible(ctx);
    }

    /// Insert `text` at the cursor, as a paste does. A vi editor takes the
    /// text only in insert mode, and a read-only editor never takes it.
    /// @param text Text to insert.
    #[command]
    pub fn insert(&mut self, ctx: &mut dyn Context, text: String) {
        match self.config.mode {
            EditMode::Text => {
                self.buffer.begin_transaction();
                self.handle_insert_text(&text);
            }
            EditMode::Vi => {
                if self.vi.mode() != ViMode::Insert || self.prompt.is_some() {
                    return;
                }
                self.insert_key(InsertKey::Text(text));
            }
        }
        self.ensure_cursor_visible(ctx);
    }

    /// Replace `range` with `text` as one undo step, and put the cursor after
    /// the new text. A position of the range past the end of its line or of the
    /// text clamps to that end.
    ///
    /// The edit stands alone in the undo history: an open entry ends first, and
    /// text typed later starts a new step. The call works in both edit modes,
    /// leaves the vi mode unchanged, and records nothing for vi repetition. A
    /// read-only editor ignores it. An open prompt closes, and a waiting vi
    /// prefix ends, because it was typed for the text before the call.
    pub fn replace(&mut self, ctx: &mut dyn Context, range: TextRange, text: &str) {
        let text = self.normalize_insert_text(text);
        if self.config.interaction.read_only() {
            return;
        }
        self.close_prompt();
        self.end_prefix();
        self.end_entry();
        self.replace_range(range, &text);
        self.update_preferred_column();
        self.ensure_cursor_visible(ctx);
    }

    /// Return the cursor position.
    pub fn cursor(&self) -> TextPosition {
        self.buffer.cursor()
    }

    /// Return the position of the character that holds UTF-8 byte `offset`
    /// of the text. An offset past the end clamps to the end, and an offset
    /// in a line's separator clamps to the end of that line.
    /// [`editor::position_of_offset`](crate::editor::position_of_offset)
    /// counts a string the same way.
    pub fn position_of_offset(&self, offset: usize) -> TextPosition {
        self.buffer.position_of_offset(offset)
    }

    /// Return the UTF-8 byte offset of `position` in the text, clamped to
    /// the text.
    /// [`editor::offset_of_position`](crate::editor::offset_of_position)
    /// counts a string the same way.
    pub fn offset_of_position(&self, position: TextPosition) -> usize {
        self.buffer.offset_of_position(position)
    }

    /// Move the cursor to `position`, and scroll it into view. A line past the
    /// last one becomes the last line, with the same column, and a column past
    /// the end of its line becomes that end. The typing before the move commits
    /// as one undo step, and a vi insert repeats only the typing after it. In
    /// vi visual mode, the anchor stays, so the call moves the free end of the
    /// selection.
    pub fn set_cursor(&mut self, ctx: &mut dyn Context, position: TextPosition) {
        self.relocate_cursor(position);
        self.ensure_cursor_visible(ctx);
    }

    /// Move the cursor to `position` for a call of the host, and keep the
    /// anchor of a visual selection.
    fn relocate_cursor(&mut self, position: TextPosition) {
        self.end_prefix();
        self.end_entry();
        self.place_cursor(position);
        self.snap_visual_ends();
        self.update_preferred_column();
    }

    /// Return the vi mode, or `None` for a text editor.
    pub fn vi_mode(&self) -> Option<ViMode> {
        (self.config.mode == EditMode::Vi).then(|| self.vi.mode())
    }

    /// Return whether a vi prefix, such as the `f` of `fx`, waits for its
    /// next key. It waits for the next input only: a key or a click that
    /// something else takes ends it. So does a call of the host that changes
    /// the text or moves the cursor.
    ///
    /// The editor then accepts every key. A widget that wraps an editor and
    /// keeps some keys from it leaves them to the editor while this holds.
    pub fn prefix_waits(&self, ctx: &dyn ViewContext) -> bool {
        self.vi.waiting(ctx).is_some()
    }

    /// Switch a vi editor to `mode`, as its keys would. Leaving insert mode
    /// records the insert for repetition. Leaving visual mode moves a
    /// cursor on the end of a line to its last character, and a switch
    /// between the kinds of visual selection keeps both ends. A text editor
    /// ignores the call.
    pub fn set_vi_mode(&mut self, mode: ViMode) {
        if self.config.mode != EditMode::Vi || self.vi.mode() == mode {
            return;
        }
        if let (ViMode::Visual(_), ViMode::Visual(visual)) = (self.vi.mode(), mode) {
            self.transition(Target::Visual(visual));
            return;
        }
        if self.visual_mode().is_some() {
            self.exit_visual();
        }
        match mode {
            ViMode::Insert => self.enter_insert(Entry::Insert),
            ViMode::Visual(visual) => self.enter_visual(visual),
            ViMode::Normal => self.transition(Target::Normal),
        }
    }

    /// Undo the last edit. Visual mode ends first. An undo that reverts an
    /// edit scrolls the cursor into view and closes an open prompt, and
    /// insert mode stays.
    #[command]
    pub fn undo(&mut self, ctx: &mut dyn Context) {
        if self.visual_mode().is_some() {
            self.exit_visual();
        }
        let undone = self.undo_edit();
        self.update_preferred_column();
        if undone {
            self.ensure_cursor_visible(ctx);
        }
    }

    /// Redo the last undone edit, as [`Self::undo`] undoes.
    #[command]
    pub fn redo(&mut self, ctx: &mut dyn Context) {
        if self.visual_mode().is_some() {
            self.exit_visual();
        }
        let redone = self.redo_edit();
        self.update_preferred_column();
        if redone {
            self.ensure_cursor_visible(ctx);
        }
    }

    /// Search the text and highlight every match.
    ///
    /// The first match at or below the top of the view becomes current, and
    /// the view scrolls to it. A query without uppercase letters ignores ASCII
    /// case. An empty query clears the search.
    /// @param query Text to find.
    #[command]
    pub fn search(&mut self, ctx: &mut dyn Context, query: String) {
        if query.is_empty() {
            self.search = SearchState::new();
            return;
        }
        let top = self.view_top(ctx);
        self.search.set_smart_query(&self.buffer, query, top);
        self.reveal_search_match(ctx);
    }

    /// Lay out the view, and return the start of the text line at its top.
    fn view_top(&mut self, ctx: &dyn ViewContext) -> TextPosition {
        let view_rect = ctx.view().view_rect();
        self.update_layout(view_rect);
        let line = self.layout.line_for_display(view_rect.tl.y as usize);
        TextPosition::new(line, 0)
    }

    /// Make another search match current and scroll to it.
    /// @param delta Matches to move; negative values move backward.
    #[command]
    pub fn search_next(&mut self, ctx: &mut dyn Context, delta: i32) -> Result<()> {
        self.search.update(&self.buffer);
        let search = &mut self.search;
        let next = view_search::step(search.current_index(), search.match_count(), delta);
        search.set_current(next);
        self.reveal_search_match(ctx);
        Ok(())
    }

    /// Remove the search and its highlights.
    #[command]
    pub fn clear_search(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.set_search(ctx, SearchQuery::default(), Keep::Nothing)
    }

    /// Return the number of search matches.
    #[command]
    pub fn search_matches(&self) -> usize {
        // An edit drops the matches of a host at once, though the state goes
        // with the next frame or search.
        if self.search.has_moved(&self.buffer) {
            return 0;
        }
        self.search.match_count()
    }

    /// Return the one-based position of the current search match.
    /// @return The position, or 0 when there is no current match.
    #[command]
    pub fn search_position(&self) -> usize {
        if self.search.has_moved(&self.buffer) {
            return 0;
        }
        self.search.current_index().map_or(0, |index| index + 1)
    }

    /// Return one display row per match for the scrollbar track.
    ///
    /// Matches arrive in ascending order without spanning lines, so one
    /// forward pass maps them all: lines are visited monotonically, and each
    /// lays out at most twice, once while advancing and once for its own
    /// matches. The layout cache answers when it is current for `content`;
    /// otherwise lines lay out directly, which still costs a single scan no
    /// matter how many matches share a line. Same-row matches collapse into
    /// one mark, so marks never outnumber the rows they sit on. A match past
    /// the end of the buffer belongs to a changed buffer and is skipped.
    fn match_rows(&self, content: Size) -> Vec<u32> {
        if self.config.wrap == WrapMode::None {
            let mut rows = Vec::new();
            for range in self.search.matches() {
                if range.start.line >= self.buffer.line_count() {
                    continue;
                }
                let row = u32::try_from(range.start.line).unwrap_or(u32::MAX);
                if rows.last() != Some(&row) {
                    rows.push(row);
                }
            }
            return rows;
        }
        let wrap = self.wrap(content.w);
        let layout = &self.layout;
        let buffer = &self.buffer;
        let cached = layout.metrics_for(buffer, wrap).is_some();
        let mut memo: Option<(usize, LineLayout)> = None;
        let mut layout_of = |index: usize| -> LineLayout {
            if let Some((line, laid_out)) = &memo
                && *line == index
            {
                return laid_out.clone();
            }
            let laid_out = if cached {
                layout.line(index).cloned()
            } else {
                None
            }
            .unwrap_or_else(|| layout_line(&buffer.line_text(index), wrap));
            memo = Some((index, laid_out.clone()));
            laid_out
        };
        let mut rows = Vec::new();
        let mut line_idx = 0usize;
        let mut row = 0u32;
        for range in self.search.matches() {
            let line = range.start.line;
            if line >= buffer.line_count() {
                continue;
            }
            while line_idx < line {
                row = row.saturating_add(layout_of(line_idx).display_lines() as u32);
                line_idx += 1;
            }
            let column = buffer.column_for_position(range.start, wrap.tab_stop);
            let segment = layout_of(line).segment_for_column(column) as u32;
            let mark = row.saturating_add(segment);
            if rows.last() != Some(&mark) {
                rows.push(mark);
            }
        }
        rows
    }

    /// Make the next search match from the cursor current, and return its
    /// start: the first match after the cursor in the direction of the
    /// search, or before it when `reverse` is set, wrapping around the text.
    pub(super) fn search_from_cursor(&mut self, reverse: bool) -> Option<TextPosition> {
        let cursor = self.buffer.cursor();
        self.search
            .next_from(&self.buffer, cursor, reverse)
            .map(|range| range.start)
    }

    /// Put the cursor on the current search match and scroll it into view. In
    /// visual mode, the anchor stays, as when `n` finds the match.
    ///
    /// The match lands near the middle of the view, as
    /// [`view_search::REVEAL`] places it; near the start or end of the text
    /// the view clamps to its edge instead. The reveal queues behind layout,
    /// so it resolves against settled geometry.
    fn reveal_search_match(&mut self, ctx: &mut dyn Context) {
        let Some(range) = self.search.current_match() else {
            return;
        };
        self.relocate_cursor(range.start);
        ctx.reveal_anchor(view_search::REVEAL);
    }
}

impl Editor {
    /// Return the cursor role of the current editing mode.
    fn cursor_role(&self) -> &'static str {
        match self.config.mode {
            EditMode::Text => cursor::TEXT,
            EditMode::Vi => match self.vi.mode() {
                ViMode::Insert => cursor::VI_INSERT,
                ViMode::Normal => cursor::VI_NORMAL,
                ViMode::Visual(_) => cursor::VI_VISUAL,
            },
        }
    }
}

impl Widget for Editor {
    fn semantics(&self, _ctx: &dyn ViewContext) -> Result<WidgetSemantics> {
        // The text stays out: see the documentation of the type.
        Ok(WidgetSemantics {
            role: Some("editor".into()),
            label: self.label.clone(),
            ..WidgetSemantics::default()
        })
    }

    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        self.config.interaction.focusable()
    }

    fn render(&mut self, r: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        r.push_layer("editor");
        self.mouse.lose_capture(ctx.has_mouse_capture());
        let view = ctx.view();
        let view_rect = view.view_rect();
        let origin = view.content_origin();
        let gutter_width = self.gutter_width();
        self.update_layout(view_rect);
        if self.highlight_cache.sync_revision(self.buffer.revision())
            && let Some(highlighter) = &self.highlighter
        {
            highlighter.prepare(&self.buffer.text());
        }

        self.search.update(&self.buffer);

        {
            let selection = SelectionPaint {
                range: self.selection().range(),
                breaks: self.visual_mode().map(|mode| self.visual_break_span(mode)),
            };
            let mut line_ctx =
                RenderLineContext::new(r, view_rect, origin, gutter_width, selection);
            for row in 0..view_rect.h {
                let display_line = view_rect.tl.y.saturating_add(row) as usize;
                if display_line >= self.layout.total_lines() {
                    continue;
                }
                let line_idx = self.layout.line_for_display(display_line);
                let line_start = self.layout.line_offset(line_idx);
                let seg_idx = display_line.saturating_sub(line_start);
                let segment = self
                    .layout
                    .line(line_idx)
                    .and_then(|line| line.segment(seg_idx).cloned());
                if let Some(segment) = segment {
                    self.render_line(&mut line_ctx, row, line_idx, &segment)?;
                }
            }
        }

        self.render_prompt(r, view_rect, origin)?;
        if ctx.is_focused()
            && let Some(point) = self.cursor_view_point
        {
            let location = Point {
                x: origin.x.saturating_add(point.x),
                y: origin.y.saturating_add(point.y),
            };
            r.cursor(location, CursorRequest::new(self.cursor_role()));
        }
        Ok(())
    }

    fn measure(&self, c: MeasureConstraints) -> Measurement {
        let width = c
            .width
            .limit()
            .unwrap_or_else(|| self.natural_width())
            .max(1);

        let mut height = if self.config.auto_grow {
            self.display_metrics(self.wrap(width)).0 as u32
        } else {
            self.config.min_height.max(1)
        };
        if let Some(max) = self.config.max_height {
            height = height.min(max.max(1));
        }
        height = height.max(self.config.min_height.max(1));
        c.clamp(Size::new(width, height))
    }

    fn reveal_anchor(&self, view: Size) -> Option<Rect> {
        let mut cursor = self.cursor_point(view.w);
        // Soft-wrapped text never scrolls sideways.
        if self.config.wrap.wraps() {
            cursor.x = 0;
        }
        Some(Rect::new(cursor.x, cursor.y, 1, 1))
    }

    fn scroll_marks(&self, axis: ScrollAxis, content: Size) -> Vec<ScrollMark> {
        if axis != ScrollAxis::Vertical {
            return Vec::new();
        }
        // Matches never span lines, so each one marks a single display row.
        view_search::marks(self.match_rows(content))
    }

    fn canvas(&self, view: Size, _ctx: &CanvasContext) -> Size {
        let gutter = self.gutter_width();
        let (line_count, max_line_width) = self.display_metrics(self.wrap(view.w));
        let width = match self.config.wrap {
            // One more column holds the caret after the longest line.
            WrapMode::None => (max_line_width as u32)
                .saturating_add(1)
                .saturating_add(gutter)
                .max(view.w.max(1)),
            WrapMode::Soft | WrapMode::Spaces => view.w.max(1),
        };
        Size::new(width.max(1), (line_count as u32).max(1))
    }

    fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        if let Event::Mouse(mouse_event) = event {
            let handled = self.handle_mouse_event(mouse_event, ctx)?;
            if handled {
                self.ensure_cursor_visible(ctx);
                return Ok(EventOutcome::Handle);
            }
        }

        Ok(EventOutcome::from_handled(match self.config.mode {
            EditMode::Text => self.handle_text_entry_event(event, ctx),
            EditMode::Vi => self.handle_vi_event(event, ctx)?,
        }))
    }

    /// A read-only editor declines the keys that edit, so application bindings
    /// see them. A declined key leaves the undo step open and the marks as
    /// they are.
    fn accepts_key(&self, key: key::Key, context: &dyn ViewContext) -> bool {
        match self.config.mode {
            EditMode::Text => self
                .text_command(key, context.view().view_rect().w)
                .is_some(),
            EditMode::Vi => self.vi_command(key, context).is_some(),
        }
    }

    fn on_key(&mut self, key: key::Key, ctx: &mut dyn Context) -> Result<()> {
        match self.config.mode {
            EditMode::Text => {
                let Some(command) = self.text_command(key, ctx.view().view_rect().w) else {
                    return Ok(());
                };
                self.execute_text(command, ctx);
            }
            EditMode::Vi => {
                let Some(command) = self.vi_command(key, ctx) else {
                    return Ok(());
                };
                self.execute_vi_command(command, ctx);
            }
        }
        self.marks.0.clear();
        Ok(())
    }

    fn accepts_intent(&self, intent: Intent, _context: &dyn ViewContext) -> bool {
        intent == CLEAR_INTENT && !self.config.interaction.read_only()
    }

    fn on_intent(&mut self, intent: Intent, context: &mut dyn Context) -> Result<()> {
        if intent == CLEAR_INTENT {
            self.clear(context);
        }
        Ok(())
    }
}

impl Searchable for Editor {
    fn set_search(&mut self, ctx: &mut dyn Context, query: SearchQuery, keep: Keep) -> Result<()> {
        // An edit since the last layout has dropped the matches it moved.
        self.search.update(&self.buffer);
        let place = self.search.place();
        self.search = SearchState::new();
        if query.text.is_empty() {
            return Ok(());
        }
        let query = match CompiledQuery::new(&query) {
            Ok(query) => query,
            Err(error) => {
                self.search = SearchState::failed(error.to_string());
                return Ok(());
            }
        };
        let matches = match_ranges(&query, &self.text());
        match keep {
            Keep::Nothing => {
                let top = self.view_top(ctx);
                self.search.set_matches(&self.buffer, matches, Some(top));
                self.reveal_search_match(ctx);
            }
            Keep::Place => self.search.set_matches(&self.buffer, matches, place),
        }
        Ok(())
    }

    fn search_next(&mut self, ctx: &mut dyn Context, delta: i32) -> Result<()> {
        // The method of the widget, which its command runs too.
        Self::search_next(self, ctx, delta)
    }

    fn search_status(&self) -> SearchStatus {
        SearchStatus {
            count: self.search_matches(),
            position: self.search_position(),
            pending: false,
            error: self.search.error().map(str::to_owned),
        }
    }
}

impl Register for Editor {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        register_clear_intent(setup)
    }
}

impl MouseState {
    /// Construct a new mouse state.
    fn new() -> Self {
        Self {
            drag: None,
            captured: false,
            click_state: ClickTracker::default(),
        }
    }

    /// End a drag, keeping what it selected.
    pub(super) fn end_drag(&mut self) {
        self.drag = None;
    }

    /// End a drag that another node ended when it took the pointer, which
    /// `holds` says that the editor still has.
    fn lose_capture(&mut self, holds: bool) {
        if self.captured && !holds {
            self.captured = false;
            self.end_drag();
        }
    }
}

/// Build prompt text for search and replace overlays.
pub(super) fn prompt_text(prompt: &PromptState) -> String {
    match prompt {
        PromptState::Search { direction, query } => match direction {
            SearchDirection::Forward => format!("/{query}"),
            SearchDirection::Backward => format!("?{query}"),
        },
        PromptState::ReplaceQuery { query } => format!("Replace: {query}"),
        PromptState::ReplaceWith { query, replacement } => {
            format!("Replace {query} with: {replacement}")
        }
        PromptState::ReplaceConfirm { .. } => "Replace? (y/n/a/q)".to_string(),
    }
}

/// Format a line number gutter entry.
fn line_number_text(line: usize, width: u32) -> String {
    format!(
        "{:>width$} ",
        line + 1,
        width = width.saturating_sub(1) as usize
    )
}

/// Return whether a grapheme counts as a part of a word: its first character
/// decides, and the combining marks after it belong to it.
fn is_word_grapheme(grapheme: &str) -> bool {
    grapheme.starts_with(|ch: char| ch.is_alphanumeric() || ch == '_')
}

/// Return the range of the word that holds or touches `pos`, which lies
/// between graphemes, or an empty range where there is none.
fn word_range(buffer: &TextBuffer, pos: TextPosition) -> TextRange {
    let line = buffer.line_text(pos.line);
    let (mut start, mut end) = (0usize, 0usize);
    for grapheme in text::graphemes(&line) {
        let next = end.saturating_add(grapheme.chars().count());
        if !is_word_grapheme(grapheme) {
            if end >= pos.column {
                break;
            }
            start = next;
        }
        end = next;
    }
    TextRange::new(
        TextPosition::new(pos.line, start),
        TextPosition::new(pos.line, end),
    )
}
