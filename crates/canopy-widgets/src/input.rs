use canopy::{
    Context, EventOutcome, Register, Setup, ViewContext, Widget,
    commands::Callback,
    derive_commands,
    error::Result,
    geom::{Line, Point, Size},
    icon::Icon,
    input::{Event, Intent, IntentName, IntentSpec, key},
    layout::{Layout, MeasureConstraints, Measurement},
    render::{
        Render,
        cursor::{self, CursorRequest},
    },
    runtime::WidgetSemantics,
    style::{WidgetState, roles},
    text::{self, SpanLine},
};

use crate::text_buffer::{TextBuffer, TextPosition, single_line};

/// What one key does in a field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputKey {
    /// Insert a character.
    Text(char),
    /// Move the cursor left.
    Left,
    /// Move the cursor right.
    Right,
    /// Move the cursor to the start.
    Home,
    /// Move the cursor past the end.
    End,
    /// Delete before the cursor.
    Backspace,
    /// Delete under the cursor.
    Delete,
    /// Run the submit call.
    Submit,
    /// Run the cancel call.
    Cancel,
}

/// Tab stop width for single-line inputs.
const TAB_STOP: usize = 4;

/// A single-line text buffer with horizontal scrolling.
#[derive(Debug, Clone)]
struct InputBuffer {
    /// Rope-backed text storage.
    buffer: TextBuffer,
    /// Cached buffer contents for easy slicing.
    value: String,
    /// Column offset of the visible window.
    scroll: usize,
    /// Visible window width in columns.
    view_width: usize,
}

impl InputBuffer {
    /// Construct a new input buffer with initial content.
    fn new(start: impl Into<String>) -> Self {
        let raw = start.into();
        let value = single_line(&raw);
        let buffer = TextBuffer::new(value.clone());
        let mut out = Self {
            buffer,
            value,
            scroll: 0,
            view_width: 0,
        };
        out.ensure_cursor_visible();
        out
    }

    /// Set the visible window width.
    fn set_display_width(&mut self, width: usize) {
        self.view_width = width;
        self.ensure_cursor_visible();
    }

    /// The location of the displayed cursor along the x axis.
    fn cursor_display(&self) -> u32 {
        let cursor_col = self.cursor_column();
        cursor_col.saturating_sub(self.scroll) as u32
    }

    /// Return the raw input value.
    fn value(&self) -> &str {
        &self.value
    }

    /// Return the visible text for rendering.
    fn render_text(&self) -> String {
        if self.view_width == 0 {
            return String::new();
        }
        let expanded = text::expand_tabs(&self.value, TAB_STOP);
        let (shown, _) = text::slice_by_columns(&expanded, self.scroll, self.view_width);
        shown.into_owned()
    }

    /// Insert text at the cursor position, as [`paste_line`] gives it.
    fn insert(&mut self, text: &str) {
        let insert = paste_line(text);
        if insert.is_empty() {
            return;
        }
        self.buffer.insert_text(&insert);
        self.sync_value();
        self.ensure_cursor_visible();
    }

    /// Delete the character under the cursor.
    fn delete(&mut self) {
        if self.buffer.delete_forward(false) {
            self.sync_value();
            self.ensure_cursor_visible();
        }
    }

    /// Move the cursor to the start of the value.
    fn home(&mut self) {
        self.buffer.move_line_start();
        self.ensure_cursor_visible();
    }

    /// Move the cursor past the end of the value.
    fn end(&mut self) {
        self.buffer.move_line_end();
        self.ensure_cursor_visible();
    }

    /// Delete the character before the cursor.
    fn backspace(&mut self) {
        if self.buffer.delete_backward(false) {
            self.sync_value();
            self.ensure_cursor_visible();
        }
    }

    /// Move the cursor left by one character.
    fn left(&mut self) {
        if self.buffer.move_left(false) {
            self.ensure_cursor_visible();
        }
    }

    /// Move the cursor right by one character.
    fn right(&mut self) {
        if self.buffer.move_right(false) {
            self.ensure_cursor_visible();
        }
    }

    /// Return the display width of the full buffer.
    fn display_width(&self) -> u32 {
        self.line_width() as u32
    }

    /// Update the cached value string from the rope.
    fn sync_value(&mut self) {
        self.value = self.buffer.line_text(0);
    }

    /// Compute the cursor column in display coordinates.
    fn cursor_column(&self) -> usize {
        self.buffer
            .column_for_position(self.buffer.cursor(), TAB_STOP)
    }

    /// Compute the display width of the line.
    fn line_width(&self) -> usize {
        let len = self.buffer.line_char_len(0);
        self.buffer
            .column_for_position(TextPosition::new(0, len), TAB_STOP)
    }

    /// Ensure the cursor stays within the visible window.
    fn ensure_cursor_visible(&mut self) {
        if self.view_width == 0 {
            self.scroll = 0;
            return;
        }
        let cursor_col = self.cursor_column();
        if cursor_col < self.scroll {
            self.scroll = cursor_col;
        } else {
            let window_end = self.scroll.saturating_add(self.view_width);
            if cursor_col >= window_end {
                let delta = cursor_col.saturating_sub(window_end).saturating_add(1);
                self.scroll = self.scroll.saturating_add(delta);
            }
        }

        let text_width = self.line_width();
        let max_scroll = text_width.saturating_add(1).saturating_sub(self.view_width);
        self.scroll = self.scroll.min(max_scroll);
    }
}

/// Return `text` as a field of one line takes it from a paste: the line breaks
/// at its end drop out, each other line break is one space, a tab stays, and
/// other control characters drop out.
///
/// A widget that reads the keys of a field of its own gives the text of an
/// [`Event::Paste`] this form, so that it takes a paste as [`Input`] does.
#[must_use]
pub fn paste_line(text: &str) -> String {
    let mut line = single_line(text.trim_end_matches(['\n', '\r']));
    line.retain(|c| !c.is_control() || c == '\t');
    line
}

/// Name of [`CLEAR_INTENT`].
const CLEAR: IntentName = IntentName::new("canopy.clear");

/// Intent that clears the focused field, or resets what the focused widget
/// shows.
///
/// Every widget that accepts it registers it with [`register_clear_intent`],
/// and an application binds a key to it. The route offers the intent to the
/// first accepting widget, which clears or resets its own state.
pub const CLEAR_INTENT: Intent = Intent::Named(CLEAR);

/// Register [`CLEAR_INTENT`]. Each widget type that accepts the intent calls
/// this from its `Register` impl; registering it again is harmless.
pub fn register_clear_intent(setup: &mut Setup) -> Result<()> {
    setup.register_intent(IntentSpec::new(
        CLEAR,
        "Clear the focused field, or reset what the focused widget shows",
    )?)
}

/// Returns `text` with a dot in place of each column, so the caret keeps its
/// column.
fn masked(text: &str) -> String {
    "•".repeat(text::width(text) as usize)
}

/// Return the style path of `part` while the field is invalid.
///
/// The field takes only the color from it. The ground comes from the role that
/// the part has otherwise, so the field keeps its ground in any context.
fn invalid_role(part: &str) -> String {
    format!("{}/{part}", WidgetState::Invalid.layer())
}

/// Single-line text input widget.
///
/// The whole row changes style while the field takes keys, even when empty. A
/// visible prompt can name the field independently of its editable value. An
/// owner that cannot use the value, such as an expression that does not
/// compile, marks the field with [`Input::set_invalid`], or shows why with
/// [`Input::set_error`]. The text then takes the color of
/// `input/invalid/text`, and the error, in a second row, that of
/// `input/invalid/message`. Both keep the ground of the field.
///
/// The field edits itself: text and paste insert, and Left, Right, Home, End,
/// Backspace, and Delete move and delete. It consumes [`CLEAR_INTENT`]. Other
/// keys reach its owner and the application's bindings. An owner learns of
/// the field through callbacks: [`Input::with_on_change`] takes the new value
/// after every edit, [`Input::with_on_submit`] takes the value at Enter, and
/// [`Input::with_on_cancel`] takes Esc. The field posts each call with
/// `Context::post`, so the call runs once the field's handler has returned,
/// and the owner may read, change, or remove the field.
pub struct Input {
    /// Text buffer for the input.
    buffer: InputBuffer,
    /// Visible, noneditable prefix, separate from the value and semantic label.
    prompt: String,
    /// Optional inline image icon drawn ahead of the prompt when Kitty icons
    /// are active.
    prompt_icon: Option<Icon<'static>>,
    /// Optional semantic label independent of the text value.
    label: Option<String>,
    /// Policy for exposing the value in semantic snapshots.
    value_exposure: ValueExposure,
    /// Whether the field shows as taking keys, overriding its focus.
    active: Option<bool>,
    /// Whether the owner marked the value unusable.
    invalid: bool,
    /// What is wrong with the value, shown under the field.
    error: Option<String>,
    /// Takes the value after every edit.
    on_change: Option<Callback<String>>,
    /// Takes the value at Enter.
    on_submit: Option<Callback<String>>,
    /// Takes Esc.
    on_cancel: Option<Callback<()>>,
}

/// Policy for publishing an input value in semantic snapshots.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ValueExposure {
    /// Omit the value from semantics.
    #[default]
    Omit,
    /// Publish the raw single-line value.
    Public,
    /// Mark the value as sensitive: always omit it from semantics, and draw
    /// a dot in place of each character on screen.
    Sensitive,
}

#[derive_commands]
impl Input {
    /// Construct a new input with initial text.
    pub fn new(txt: impl Into<String>) -> Self {
        Self {
            buffer: InputBuffer::new(txt),
            prompt: String::new(),
            prompt_icon: None,
            label: None,
            value_exposure: ValueExposure::Omit,
            active: None,
            invalid: false,
            error: None,
            on_change: None,
            on_submit: None,
            on_cancel: None,
        }
    }

    /// Post the value to `callback` after every edit that changes it: a key, a
    /// paste, a command, or the clear intent.
    ///
    /// [`Input::set_value`] is not an edit. Each call carries the value of its
    /// own edit, so several edits in one dispatch arrive in order, each with
    /// its value. An owner that reads the field instead sees its latest value.
    #[must_use]
    pub fn with_on_change(mut self, callback: Callback<String>) -> Self {
        self.set_on_change(callback);
        self
    }

    /// Replace what [`Input::with_on_change`] sets.
    pub fn set_on_change(&mut self, callback: Callback<String>) {
        self.on_change = Some(callback);
    }

    /// Post the value to `callback` when Enter is pressed in the field.
    ///
    /// The value is the text as it stands, with its spaces. A field without
    /// this callback leaves Enter to other bindings.
    ///
    /// An owner of a [sensitive](ValueExposure::Sensitive) field that needs no
    /// value takes the event with [`Callback::without_value`]. The text then
    /// stays in the field, and out of what shows a call.
    #[must_use]
    pub fn with_on_submit(mut self, callback: Callback<String>) -> Self {
        self.set_on_submit(callback);
        self
    }

    /// Replace what [`Input::with_on_submit`] sets.
    pub fn set_on_submit(&mut self, callback: Callback<String>) {
        self.on_submit = Some(callback);
    }

    /// Post to `callback` when Esc is pressed in the field. A field without
    /// this callback leaves Esc to other bindings.
    #[must_use]
    pub fn with_on_cancel(mut self, callback: Callback<()>) -> Self {
        self.set_on_cancel(callback);
        self
    }

    /// Replace what [`Input::with_on_cancel`] sets.
    pub fn set_on_cancel(&mut self, callback: Callback<()>) {
        self.on_cancel = Some(callback);
    }

    /// Replace the visible prompt, keeping the value and caret.
    pub fn set_prompt(&mut self, prompt: impl Into<String>) {
        self.prompt = single_line(&prompt.into());
    }

    /// Replace or clear the optional prompt icon shown when Kitty icons are
    /// active.
    pub fn set_prompt_icon(&mut self, icon: Option<Icon<'static>>) {
        self.prompt_icon = icon;
    }

    /// Replace the semantic label.
    pub fn set_label(&mut self, label: impl Into<String>) {
        self.label = Some(label.into());
    }

    /// Show the field as taking keys, or not, whatever its focus.
    ///
    /// A composite that keeps focus elsewhere and writes into the field, such
    /// as a picker whose list takes the keys, uses this to light it up.
    /// `None` follows focus again.
    pub fn set_active(&mut self, active: Option<bool>) {
        self.active = active;
    }

    /// Mark the value as one the owner cannot use, or clear the mark.
    ///
    /// The field still edits as before. Only its style changes, so the user
    /// sees that the text needs fixing while typing. The mark stays until the
    /// owner clears it. [`Input::set_error`] also says what is wrong.
    pub fn set_invalid(&mut self, invalid: bool) {
        self.invalid = invalid;
    }

    /// Show `message` in a row under the field, and mark the value invalid.
    ///
    /// An edit or [`Input::set_value`] clears the error, and so does `None`.
    /// It is independent of [`Input::set_invalid`], for an owner that shows its
    /// message elsewhere. The field measures two rows while it has an error, so
    /// a caller sets one with `Context::update`, which measures again. A field
    /// whose owner fixes its height at one row shows only the invalid style. A
    /// message wider than the field is cut.
    pub fn set_error(&mut self, message: Option<String>) {
        self.error = message.map(|message| single_line(&message));
    }

    /// Return whether the value is marked unusable, or has an error.
    pub fn is_invalid(&self) -> bool {
        self.invalid || self.error.is_some()
    }

    /// Return whether the field shows as taking keys.
    fn is_active(&self, ctx: &dyn ViewContext) -> bool {
        self.active.unwrap_or_else(|| ctx.is_focused())
    }

    /// Post the current value to the owner that takes changes.
    fn changed(&self, ctx: &mut dyn Context) -> Result<()> {
        if let Some(callback) = &self.on_change {
            ctx.post(&callback.call(self.value().to_owned()))?;
        }
        Ok(())
    }

    /// Set the semantic label without changing the displayed value.
    #[must_use]
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Add a visible prompt before the editable value, for example `" Glob: "`.
    /// Its width participates in measurement, scrolling, and cursor placement.
    /// The input automatically emphasizes the whole row while it holds focus.
    #[must_use]
    pub fn with_prompt(mut self, prompt: impl Into<String>) -> Self {
        self.prompt = single_line(&prompt.into());
        self
    }

    /// Add an inline image icon ahead of the prompt when Kitty icons are
    /// active.
    #[must_use]
    pub fn with_prompt_icon(mut self, icon: Icon<'static>) -> Self {
        self.prompt_icon = Some(icon);
        self
    }

    /// Display columns reserved before the editable value.
    fn prompt_width(&self) -> u32 {
        text::width(&self.prompt)
    }

    /// Configure whether semantic snapshots expose this input's value.
    #[must_use]
    pub fn with_value_exposure(mut self, exposure: ValueExposure) -> Self {
        self.value_exposure = exposure;
        self
    }

    /// Return the raw input value without padding.
    pub fn value(&self) -> &str {
        self.buffer.value()
    }

    /// Replace the input value.
    ///
    /// The cursor goes to the end of the new value, where typing continues,
    /// and stays when the value is the same. An error clears either way. This
    /// is not an edit, so the owner gets no change.
    pub fn set_value(&mut self, value: impl Into<String>) {
        self.error = None;
        let value = value.into();
        if value == self.value() {
            return;
        }
        self.buffer = InputBuffer::new(value);
        self.buffer.end();
    }

    /// Move the cursor left.
    #[command]
    pub fn left(&mut self, _c: &mut dyn Context) {
        self.buffer.left();
    }

    /// Move the cursor right.
    #[command]
    pub fn right(&mut self, _c: &mut dyn Context) {
        self.buffer.right();
    }

    /// Move the cursor to the start of the value.
    #[command]
    pub fn home(&mut self, _c: &mut dyn Context) {
        self.buffer.home();
    }

    /// Move the cursor past the end of the value.
    #[command]
    pub fn end(&mut self, _c: &mut dyn Context) {
        self.buffer.end();
    }

    /// Delete the character before the cursor.
    #[command]
    pub fn backspace(&mut self, c: &mut dyn Context) -> Result<()> {
        self.edit(c, InputBuffer::backspace)
    }

    /// Delete the character under the cursor.
    #[command]
    pub fn delete(&mut self, c: &mut dyn Context) -> Result<()> {
        self.edit(c, InputBuffer::delete)
    }

    /// Insert `text` at the cursor, as a paste does.
    #[command]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "command arguments are owned values"
    )]
    pub fn insert(&mut self, c: &mut dyn Context, text: String) -> Result<()> {
        self.edit(c, |buffer| buffer.insert(&text))
    }

    /// Apply one edit. When it changed the value, clear the error, and tell the
    /// owner.
    fn edit(&mut self, c: &mut dyn Context, edit: impl FnOnce(&mut InputBuffer)) -> Result<()> {
        let before = self.buffer.value().to_owned();
        edit(&mut self.buffer);
        if self.buffer.value() != before {
            self.error = None;
            self.changed(c)?;
        }
        Ok(())
    }

    /// Classify one key without running its effect.
    fn classify_key(&self, key: key::Key) -> Option<InputKey> {
        if let Some(character) = key.text_char() {
            return Some(InputKey::Text(character));
        }
        if key.mods.ctrl || key.mods.alt {
            return None;
        }
        Some(match key.key {
            key::KeyCode::Left => InputKey::Left,
            key::KeyCode::Right => InputKey::Right,
            key::KeyCode::Home => InputKey::Home,
            key::KeyCode::End => InputKey::End,
            key::KeyCode::Backspace => InputKey::Backspace,
            key::KeyCode::Delete => InputKey::Delete,
            key::KeyCode::Enter if self.on_submit.is_some() => InputKey::Submit,
            key::KeyCode::Esc if self.on_cancel.is_some() => InputKey::Cancel,
            _ => return None,
        })
    }
}

impl Register for Input {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        register_clear_intent(setup)
    }
}

impl Widget for Input {
    fn semantics(&self, _ctx: &dyn ViewContext) -> Result<WidgetSemantics> {
        Ok(WidgetSemantics {
            role: Some("input".into()),
            label: self.label.clone(),
            value: (self.value_exposure == ValueExposure::Public).then(|| self.value().to_owned()),
            ..WidgetSemantics::default()
        })
    }

    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }

    fn render(&mut self, r: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        r.push_layer("input");
        let active = self.is_active(ctx);
        if active {
            r.push_layer(WidgetState::Focused.layer());
        }
        let view = ctx.view();
        let view_rect = view.view_rect();
        let content_origin = view.content_origin();
        r.fill(roles::BACKGROUND, view.view_rect_local(), ' ')?;
        if view_rect.h == 0 {
            return Ok(());
        }
        if let Some(error) = &self.error
            && view_rect.h > 1
        {
            r.spans_over(
                Line::new(
                    content_origin.x,
                    content_origin.y.saturating_add(1),
                    view_rect.w,
                ),
                roles::BACKGROUND,
                [text::Span::new(
                    invalid_role("message"),
                    text::truncate_end(error, view_rect.w as usize),
                )],
            )?;
        }
        let prompt_width = if let Some(icon) = &self.prompt_icon
            && r.icons_active()
        {
            let mut line = SpanLine::new();
            let trimmed = self.prompt.trim_start();
            if self.prompt.starts_with(' ') {
                line.push(roles::PROMPT, " ");
            }
            // The span pads its fallback to the columns of the icon.
            line.push_icon(roles::PROMPT, icon.clone(), "");
            line.push(roles::PROMPT, trimmed);
            let width = line.width().min(view_rect.w);
            if width > 0 {
                r.spans(Line::new(content_origin.x, content_origin.y, width), &line)?;
            }
            width
        } else {
            let prompt_width = self.prompt_width().min(view_rect.w);
            if prompt_width > 0 {
                r.text(
                    roles::PROMPT,
                    Line::new(content_origin.x, content_origin.y, prompt_width),
                    &self.prompt,
                )?;
            }
            prompt_width
        };
        let width = view_rect.w.saturating_sub(prompt_width);
        self.buffer.set_display_width(width as usize);
        if width == 0 {
            return Ok(());
        }
        let text_x = content_origin.x.saturating_add(prompt_width);
        let line = Line::new(text_x, content_origin.y, width);
        let content = self.buffer.render_text();
        let content = if self.value_exposure == ValueExposure::Sensitive {
            masked(&content)
        } else {
            content
        };
        r.text(roles::TEXT, line, &content)?;
        if self.is_invalid() {
            let content = text::Span::new(invalid_role(roles::TEXT), content);
            r.spans_over(line, roles::TEXT, [content])?;
        }
        let caret = Point {
            x: text_x + self.buffer.cursor_display(),
            y: content_origin.y,
        };
        if self.buffer.cursor_display() < width {
            if ctx.is_focused() {
                r.cursor(caret, CursorRequest::new(cursor::TEXT));
            } else if active {
                // An active field without focus still shows where typing
                // lands.
                r.cursor(caret, CursorRequest::new(cursor::INACTIVE));
            }
        }
        Ok(())
    }

    fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        let Event::Paste(text) = event else {
            return Ok(EventOutcome::Ignore);
        };
        self.edit(ctx, |buffer| buffer.insert(text))?;
        Ok(EventOutcome::Handle)
    }

    fn accepts_key(&self, key: key::Key, _context: &dyn ViewContext) -> bool {
        self.classify_key(key).is_some()
    }

    fn on_key(&mut self, key: key::Key, ctx: &mut dyn Context) -> Result<()> {
        let Some(action) = self.classify_key(key) else {
            return Ok(());
        };
        match action {
            InputKey::Text(character) => {
                self.edit(ctx, |buffer| {
                    buffer.insert(character.encode_utf8(&mut [0; 4]));
                })?;
            }
            InputKey::Left => self.buffer.left(),
            InputKey::Right => self.buffer.right(),
            InputKey::Home => self.buffer.home(),
            InputKey::End => self.buffer.end(),
            InputKey::Backspace => self.edit(ctx, InputBuffer::backspace)?,
            InputKey::Delete => self.edit(ctx, InputBuffer::delete)?,
            InputKey::Submit => {
                if let Some(callback) = &self.on_submit {
                    ctx.post(&callback.call(self.value().to_owned()))?;
                }
            }
            InputKey::Cancel => {
                if let Some(callback) = &self.on_cancel {
                    ctx.post(&callback.call(()))?;
                }
            }
        }
        Ok(())
    }

    fn accepts_intent(&self, intent: Intent, _context: &dyn ViewContext) -> bool {
        intent == CLEAR_INTENT
    }

    fn on_intent(&mut self, intent: Intent, context: &mut dyn Context) -> Result<()> {
        if intent == CLEAR_INTENT && !self.value().is_empty() {
            self.set_value("");
            self.changed(context)?;
        }
        Ok(())
    }

    fn layout(&self) -> Layout {
        // A text field keeps a stable width while its value changes, so it
        // fills the width it is given. Its height is measured: one row, and
        // another for an error.
        Layout::column().flex_horizontal(1)
    }

    fn measure(&self, c: MeasureConstraints) -> Measurement {
        // The cell after the text holds the caret at the end of the value.
        let width = self
            .prompt_width()
            .saturating_add(self.buffer.display_width())
            .saturating_add(1);
        c.clamp(match &self.error {
            Some(error) => Size::new(width.max(text::width(error)), 2),
            None => Size::new(width, 1),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use canopy::{
        CanopyBuilder, Context, NodeId, Setup, TypedId, Widget,
        error::Result,
        geom::Point,
        icon::{Icon, IconProvider, IconRaster, IconRequest},
        input::{Event, Intent, IntentName, key},
        layout::LayoutOverride,
        render::{GraphicId, GraphicsCapabilities, PLACEHOLDER_CHAR},
        runtime::TurnInput,
        style::{Color, ResolvedStyle, themes},
        testing::harness::Harness,
        text,
    };

    use super::{CLEAR_INTENT, Input, InputBuffer, ValueExposure};
    use crate::{Container, Dialog, Text};

    /// An icon set that draws every icon as one opaque square.
    struct Squares;

    impl IconProvider for Squares {
        fn resolve(&mut self, _: IconRequest<'_>) -> Option<IconRaster> {
            Some(IconRaster {
                id: GraphicId::new(1).expect("an id above zero"),
                revision: 1,
                width: 1,
                height: 1,
                rgba: Arc::new(vec![255; 4]),
            })
        }
    }

    #[test]
    fn a_prompt_gives_its_icon_the_columns_that_the_icon_takes() -> Result<()> {
        for cols in [2_u8, 1] {
            let icon = Icon::new("search").with_cols(cols);
            let input = Input::new("name")
                .with_prompt(" Go: ")
                .with_prompt_icon(icon);
            let mut harness = Harness::builder(input).size(20, 1).build()?;
            harness.canopy.set_icon_provider(Some(Box::new(Squares)));
            harness.canopy.set_graphics(GraphicsCapabilities {
                kitty_placeholders: true,
                cell_pixels: Some((8, 16)),
            });
            harness.render()?;
            let cells: String = (0..20)
                .map(|x| harness.buf().get(Point { x, y: 0 }).expect("cell").ch)
                .map(|ch| if ch == PLACEHOLDER_CHAR { '#' } else { ch })
                .collect();
            let icon = "#".repeat(usize::from(cols));
            assert_eq!(cells.trim_end(), format!(" {icon}Go: name"));
        }
        Ok(())
    }

    #[test]
    fn semantic_values_require_explicit_public_exposure() {
        for exposure in [
            ValueExposure::Omit,
            ValueExposure::Public,
            ValueExposure::Sensitive,
        ] {
            let mut input = Input::new("secret")
                .with_label("Account")
                .with_value_exposure(exposure);
            input.set_value("updated");
            let semantics = CanopyBuilder::new()
                .build()
                .expect("an empty application builds")
                .with_root_view(|ctx| input.semantics(ctx))
                .expect("input semantics");
            assert_eq!(semantics.role.as_deref(), Some("input"));
            assert_eq!(semantics.label.as_deref(), Some("Account"));
            assert_eq!(
                semantics.value.as_deref(),
                (exposure == ValueExposure::Public).then_some("updated")
            );
        }
        assert_eq!(
            CanopyBuilder::new()
                .build()
                .expect("an empty application builds")
                .with_root_view(|ctx| Input::new("private").semantics(ctx))
                .expect("default semantics")
                .value,
            None
        );
    }

    #[test]
    fn a_sensitive_value_shows_as_dots() -> Result<()> {
        let mut harness =
            Harness::builder(Input::new("").with_value_exposure(ValueExposure::Sensitive))
                .size(20, 1)
                .build()?;
        harness.render()?;
        harness.type_text("sk-123")?;
        harness.render()?;
        let screen = harness.screen();
        assert!(screen.starts_with("••••••"), "{screen:?}");
        assert!(!screen.contains("sk-123"), "{screen:?}");
        assert_eq!(super::masked("a界"), "•••");
        Ok(())
    }

    #[test]
    fn a_masked_emoji_sequence_takes_the_columns_of_the_sequence() {
        // Regression: three people and two joiners showed as six dots, and
        // the caret stood after the second.
        let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
        assert_eq!(
            text::width(&super::masked(family)),
            text::width(family),
            "the caret keeps its column"
        );
    }

    #[test]
    fn an_invalid_value_reads_red_on_the_field_ground() -> Result<()> {
        let mut harness = Harness::builder(Input::new("(").with_prompt("> "))
            .size(10, 1)
            .build()?;
        let text_style = |harness: &mut Harness| -> Result<ResolvedStyle> {
            harness.render()?;
            Ok(harness.buf().get(Point { x: 2, y: 0 }).expect("cell").style)
        };
        let valid = text_style(&mut harness)?;
        harness.with_root_widget(|input: &mut Input| input.set_invalid(true));
        let invalid = text_style(&mut harness)?;
        assert_eq!(invalid.fg, themes::default_dark().red);
        assert_ne!(invalid.fg, valid.fg);
        assert_eq!(invalid.bg, valid.bg, "the field keeps its ground");
        harness.with_root_widget(|input: &mut Input| input.set_invalid(false));
        assert_eq!(text_style(&mut harness)?, valid);
        Ok(())
    }

    #[test]
    fn an_invalid_value_keeps_the_ground_of_its_field_inside_a_dialog() -> Result<()> {
        let mut harness = Harness::builder(Container::stack()).size(20, 5).build()?;
        let field = harness.canopy.with_root_context(|ctx| {
            let root = ctx.node_id();
            let field = Input::new("name").with_prompt("> ");
            let (_, field) = Dialog::new().add(ctx, root, field)?;
            ctx.set_focus(field)?;
            Ok(field)
        })?;
        let grounds = |harness: &mut Harness| -> Result<[Color; 2]> {
            harness.render()?;
            let ground = |text| harness.tbuf().style_of(text).expect("the text shows").bg;
            Ok([ground("> "), ground("name")])
        };
        let valid = grounds(&mut harness)?;
        update(&mut harness, field, |field| field.set_invalid(true))?;
        assert_eq!(grounds(&mut harness)?, valid);
        Ok(())
    }

    /// Show a field of the value `name` above a line of text, with the focus
    /// in the field.
    fn field_above_text(width: u32) -> Result<(Harness, TypedId<Input>)> {
        let mut harness = Harness::builder(Container::column())
            .register::<Input>()
            .size(width, 3)
            .build()?;
        let field = harness.canopy.with_root_context(|ctx| {
            let root = ctx.node_id();
            let field = ctx.add_child(root, Input::new("name").with_prompt("> "))?;
            ctx.add_child(root, Text::new("below"))?;
            ctx.set_focus(field)?;
            Ok(field)
        })?;
        Ok((harness, field))
    }

    /// Change the field of `harness`, as its owner does.
    fn update(
        harness: &mut Harness,
        field: TypedId<Input>,
        change: impl FnOnce(&mut Input),
    ) -> Result<()> {
        harness
            .canopy
            .with_root_context(|ctx| ctx.update(field, change))
    }

    /// Render, and return the rows of the screen without the blanks at their
    /// ends.
    fn rows(harness: &mut Harness) -> Result<Vec<String>> {
        harness.render()?;
        let screen = harness.screen();
        Ok(screen.lines().map(|row| row.trim_end().into()).collect())
    }

    #[test]
    fn an_error_shows_in_a_row_under_the_field() -> Result<()> {
        let (mut harness, field) = field_above_text(20)?;
        assert_eq!(rows(&mut harness)?, ["> name", "below", ""]);
        let lit = harness.tbuf().style_of("name").expect("the value shows").bg;

        let message = Some("it exists\nalready".into());
        update(&mut harness, field, |field| field.set_error(message))?;
        assert_eq!(
            rows(&mut harness)?,
            ["> name", "it exists already", "below"]
        );
        for text in ["name", "it exists"] {
            let style = harness.tbuf().style_of(text).expect("the text shows");
            assert_eq!(style.fg, themes::default_dark().red, "{text}");
            assert_eq!(style.bg, lit, "{text} keeps the ground of the field");
        }

        update(&mut harness, field, |field| field.set_error(None))?;
        assert_eq!(rows(&mut harness)?, ["> name", "below", ""]);
        // The mark alone has no row.
        update(&mut harness, field, |field| field.set_invalid(true))?;
        assert_eq!(rows(&mut harness)?, ["> name", "below", ""]);
        Ok(())
    }

    #[test]
    fn an_error_is_cut_at_the_width_and_needs_a_second_row() -> Result<()> {
        let (mut harness, field) = field_above_text(12)?;
        update(&mut harness, field, |field| {
            field.set_error(Some("the name is taken".into()));
        })?;
        assert_eq!(rows(&mut harness)?, ["> name", "the name i …", "below"]);

        harness.canopy.with_root_context(|ctx| {
            ctx.set_layout_override(field, LayoutOverride::new().fixed_height(1))
        })?;
        assert_eq!(rows(&mut harness)?, ["> name", "below", ""]);
        let value = harness.tbuf().style_of("name").expect("the value shows");
        assert_eq!(value.fg, themes::default_dark().red);
        Ok(())
    }

    #[test]
    fn a_change_of_the_value_clears_the_error() -> Result<()> {
        type Change = fn(&mut Harness, TypedId<Input>) -> Result<()>;
        let clears: [Change; 5] = [
            |harness, _| harness.key('x'),
            |harness, _| harness.key(key::KeyCode::Backspace),
            |harness, field| {
                harness
                    .canopy
                    .with_context(field, |ctx| ctx.with_widget_mut(field, clear))
            },
            |harness, field| update(harness, field, |field| field.set_value("other")),
            |harness, field| update(harness, field, |field| field.set_value("name")),
        ];
        let keeps: [Change; 2] = [
            |harness, _| harness.key(key::KeyCode::Left),
            // There is nothing under the cursor to delete.
            |harness, _| {
                harness.key(key::KeyCode::End)?;
                harness.key(key::KeyCode::Delete)
            },
        ];
        let cases = clears
            .into_iter()
            .map(|change| (change, false))
            .chain(keeps.into_iter().map(|change| (change, true)));
        for (at, (change, kept)) in cases.enumerate() {
            for marked in [false, true] {
                let (mut harness, field) = field_above_text(20)?;
                harness.render()?;
                harness.key(key::KeyCode::End)?;
                update(&mut harness, field, |field| {
                    field.set_error(Some("taken".into()));
                    field.set_invalid(marked);
                })?;
                change(&mut harness, field)?;
                assert_eq!(rows(&mut harness)?[1] == "taken", kept, "case {at}");
                let mut invalid = false;
                update(&mut harness, field, |field| invalid = field.is_invalid())?;
                assert_eq!(invalid, kept || marked, "case {at}: the mark stays");
            }
        }
        Ok(())
    }

    /// Offer the clear intent to a field.
    fn clear(field: &mut Input, ctx: &mut dyn Context) -> Result<()> {
        field.on_intent(CLEAR_INTENT, ctx)
    }

    #[test]
    fn input_caret_stays_inside_nonempty_viewports() {
        for width in [1, 3] {
            for text in ["", "a", "abc", "abcdef", "界a", "e\u{301}ab"] {
                let mut buf = InputBuffer::new(text);
                buf.set_display_width(width);
                assert!(
                    buf.cursor_display() < width as u32,
                    "{text:?}, width {width}"
                );
                for _ in 0..text.chars().count() {
                    buf.left();
                    assert!(buf.cursor_display() < width as u32);
                }
                assert_eq!(buf.scroll, 0);
                for _ in 0..text.chars().count() {
                    buf.right();
                    assert!(buf.cursor_display() < width as u32);
                }
                for _ in 0..text.chars().count() {
                    buf.backspace();
                    assert!(buf.cursor_display() < width as u32);
                }
                assert_eq!(buf.value(), "");
            }
        }
    }

    #[test]
    fn the_text_after_a_cut_wide_character_keeps_its_column() {
        // Regression: the text moved left by the visible half of the
        // character, so the caret stood a column after the text.
        let mut buf = InputBuffer::new("界ab");
        buf.set_display_width(4);
        assert_eq!((buf.scroll, buf.cursor_display()), (1, 3));
        assert_eq!(buf.render_text(), " ab");
    }

    #[test]
    fn input_buffer_handles_multibyte_chars() {
        let mut buf = InputBuffer::new("a");
        buf.set_display_width(10);
        let accent = '\u{00e9}';
        buf.insert(&accent.to_string());
        let expected = format!("a{accent}");
        assert_eq!(buf.value(), expected);
        assert_eq!(buf.cursor_display(), text::width(&expected));
        buf.left();
        assert_eq!(buf.cursor_display(), text::width("a"));
        buf.backspace();
        assert_eq!(buf.value(), accent.to_string());
    }

    #[test]
    fn a_pasted_line_break_is_one_space() {
        // Regression: a CRLF pasted two spaces.
        for text in ["a\nb", "a\rb", "a\r\nb"] {
            let mut buf = InputBuffer::new("");
            buf.insert(text);
            assert_eq!(buf.value(), "a b", "{text:?}");
        }
    }

    #[test]
    fn a_pasted_line_leaves_its_line_break_out() {
        // A copy of a whole line ends in the break of the line.
        for text in ["a\n", "a\r", "a\r\n", "a\n\n"] {
            let mut buf = InputBuffer::new("");
            buf.insert(text);
            assert_eq!(buf.value(), "a", "{text:?}");
        }
        let mut buf = InputBuffer::new("");
        buf.insert("a \n");
        assert_eq!(buf.value(), "a ", "a space of the line stays");
    }

    #[test]
    fn a_field_accepts_its_own_keys() -> Result<()> {
        let mut harness = owned(Owner::default(), |setup| setup.add_commands::<Owner>())?;
        harness.with_root_widget_context(|_: &mut Owner, ctx| {
            let mut plain = Input::new("");
            let mut calling = Input::new("")
                .with_on_submit(Owner::callback_submit(ctx))
                .with_on_cancel(Owner::callback_cancel(ctx));
            for (spec, accepts, accepts_with_calls) in [
                ("a", true, true),
                ("Z", true, true),
                ("2", true, true),
                ("space", true, true),
                ("shift-a", true, true),
                ("ctrl-a", false, false),
                ("ctrl-alt-x", false, false),
                ("alt-x", false, false),
                ("left", true, true),
                ("right", true, true),
                ("home", true, true),
                ("end", true, true),
                ("backspace", true, true),
                ("delete", true, true),
                ("ctrl-left", false, false),
                ("enter", false, true),
                ("esc", false, true),
                ("tab", false, false),
                ("f1", false, false),
            ] {
                let key = key::Key::parse_spec(spec).expect("valid key spec");
                assert_eq!(plain.accepts_key(key, ctx), accepts, "{spec}");
                assert_eq!(calling.accepts_key(key, ctx), accepts_with_calls, "{spec}");
            }
            // A chord that the field declines types nothing.
            for field in [&mut plain, &mut calling] {
                field.on_key(key::Ctrl + 'a', ctx)?;
                assert_eq!(field.value(), "");
                field.on_key('a'.into(), ctx)?;
                assert_eq!(field.value(), "a");
            }
            Ok(())
        })
    }

    #[test]
    fn the_clear_intent_resets_the_value() -> Result<()> {
        let other = Intent::Named(IntentName::new("canopy.text.other"));
        let mut input = Input::new("typed text");
        CanopyBuilder::new().build()?.with_root_context(|ctx| {
            assert!(input.accepts_intent(CLEAR_INTENT, ctx));
            assert!(!input.accepts_intent(other, ctx));
            input.on_intent(CLEAR_INTENT, ctx)?;
            assert_eq!(input.value(), "");

            // Any other intent changes nothing.
            input.set_value("kept");
            input.on_intent(other, ctx)?;
            assert_eq!(input.value(), "kept");
            Ok(())
        })
    }

    #[test]
    fn input_buffer_handles_grapheme_clusters() {
        let astronaut = "\u{1f469}\u{200d}\u{1f680}";
        let mut buf = InputBuffer::new(format!("a{astronaut}b"));
        buf.set_display_width(10);
        let expected = format!("a{astronaut}b");
        assert_eq!(buf.cursor_display(), text::width(&expected));
        buf.left();
        let expected = format!("a{astronaut}");
        assert_eq!(buf.cursor_display(), text::width(&expected));
        buf.backspace();
        assert_eq!(buf.value(), "ab");
    }

    /// Records what its field tells it.
    #[derive(Default)]
    struct Owner {
        /// Values of the changes, in order.
        values: Vec<String>,
        /// The name of each other event with its value, in order.
        calls: Vec<String>,
    }

    #[canopy::derive_commands]
    impl Owner {
        /// Record a changed value.
        #[command]
        fn changed(&mut self, _c: &mut dyn canopy::Context, value: String) {
            self.values.push(value);
        }

        /// Record a submit.
        #[command]
        fn submit(&mut self, _c: &mut dyn canopy::Context, value: String) {
            self.calls.extend(["submit".to_owned(), value]);
        }

        /// Record a cancel.
        #[command]
        fn cancel(&mut self, _c: &mut dyn canopy::Context) {
            self.calls.push("cancel".to_owned());
        }

        /// Record an event by the name that the owner gave it.
        #[command]
        fn note(&mut self, event: String, value: String) {
            self.calls.extend([event, value]);
        }

        /// Record a cancel that another command takes.
        #[command]
        fn leave(&mut self) {
            self.calls.push("leave".to_owned());
        }
    }

    impl Widget for Owner {
        fn on_mount(&mut self, c: &mut dyn canopy::Context) -> Result<()> {
            let field = c.add_child(
                c.node_id(),
                Input::new("")
                    .with_on_change(Self::callback_changed(c))
                    .with_on_submit(Self::callback_submit(c))
                    .with_on_cancel(Self::callback_cancel(c)),
            )?;
            c.set_focus(field)?;
            Ok(())
        }
    }

    #[test]
    fn a_field_edits_itself_and_notifies_its_owner() -> Result<()> {
        use canopy::testing::harness::Harness;
        let mut harness = Harness::builder(Owner::default())
            .configure(|setup| setup.add_commands::<Owner>())
            .register::<Input>()
            .size(20, 1)
            .build()?;
        harness.render()?;
        harness.type_text("abc")?;
        harness.key(key::KeyCode::Home)?;
        harness.key(key::KeyCode::Delete)?;
        harness.key(key::KeyCode::End)?;
        harness.key(key::KeyCode::Backspace)?;
        harness
            .canopy
            .turn(TurnInput::Events(vec![Event::Paste("x\ny".into())]))?;
        harness.key(key::KeyCode::Enter)?;
        harness.key(key::KeyCode::Esc)?;
        let (values, calls) = harness
            .with_root_widget(|owner: &mut Owner| (owner.values.clone(), owner.calls.clone()));
        assert_eq!(values, ["a", "ab", "abc", "bc", "b", "bx y"]);
        assert_eq!(calls, ["submit", "bx y", "cancel"]);
        Ok(())
    }

    #[test]
    fn only_an_edit_that_changes_the_value_reaches_the_owner() -> Result<()> {
        let mut harness = owned(Owner::default(), |setup| setup.add_commands::<Owner>())?;
        let field = the_field(&harness);
        harness.canopy.with_context(field, |ctx| {
            ctx.update(field, |input: &mut Input| input.set_value("set"))?;
            ctx.dispatch_exact(field, &Input::call_insert(" cut".to_owned()))?;
            ctx.dispatch_exact(field, &Input::call_delete())?;
            ctx.with_widget_mut(field, |input: &mut Input, ctx| {
                input.on_intent(CLEAR_INTENT, ctx)?;
                input.on_intent(CLEAR_INTENT, ctx)
            })?;
            ctx.dispatch_exact(field, &Input::call_backspace())?;
            Ok(())
        })?;
        let values = harness.with_root_widget(|owner: &mut Owner| owner.values.clone());
        assert_eq!(values, ["set cut", ""]);
        Ok(())
    }

    #[test]
    fn a_set_callback_replaces_the_one_before_it() -> Result<()> {
        let mut harness = owned(Owner::default(), |setup| setup.add_commands::<Owner>())?;
        let field = the_field(&harness);
        harness.with_root_widget_context(|_: &mut Owner, ctx| {
            let change = Owner::callback_note(ctx, "change".to_owned());
            let submit = Owner::callback_note(ctx, "sent".to_owned());
            let cancel = Owner::callback_leave(ctx);
            ctx.update(field, |input: &mut Input| {
                input.set_on_change(change);
                input.set_on_submit(submit);
                input.set_on_cancel(cancel);
            })
        })?;
        harness.type_text(" ")?;
        harness.key(key::KeyCode::Enter)?;
        harness.key(key::KeyCode::Esc)?;
        let (values, calls) = harness
            .with_root_widget(|owner: &mut Owner| (owner.values.clone(), owner.calls.clone()));
        assert!(values.is_empty(), "{values:?}");
        assert_eq!(
            calls,
            ["change", " ", "sent", " ", "leave"],
            "the text is whole"
        );
        Ok(())
    }

    /// Build a harness whose root is `owner`, holding its field.
    fn owned<W: Widget + 'static>(
        owner: W,
        configure: impl FnOnce(&mut Setup) -> Result<()> + 'static,
    ) -> Result<Harness> {
        let mut harness = Harness::builder(owner)
            .configure(configure)
            .register::<Input>()
            .size(20, 1)
            .build()?;
        harness.render()?;
        Ok(harness)
    }

    /// Return the field under the harness root.
    fn the_field(harness: &Harness) -> NodeId {
        harness
            .canopy
            .with_root_view(|ctx| ctx.unique_descendant::<Input>(ctx.node_id()))
            .expect("field lookup")
            .expect("field mounted")
            .into()
    }

    #[test]
    fn a_script_types_into_a_field_and_submits_it() -> Result<()> {
        let mut harness = owned(Owner::default(), |setup| setup.add_commands::<Owner>())?;
        harness.script(r#"canopy.send_text("a b\n")"#)?;
        harness.with_root_widget(|owner: &mut Owner| {
            assert_eq!(owner.values, ["a", "a ", "a b"], "each key is an edit");
            assert_eq!(owner.calls, ["submit", "a b"], "a line break submits");
        });
        harness.script(r#"canopy.send_paste("c\nd")"#)?;
        harness.with_root_widget(|owner: &mut Owner| {
            assert_eq!(owner.values[3..], ["a bc d"], "a paste is one edit");
            assert_eq!(owner.calls.len(), 2, "a pasted line break submits nothing");
        });
        Ok(())
    }

    #[test]
    fn edits_in_one_dispatch_arrive_in_order_with_their_own_values() -> Result<()> {
        let mut harness = owned(Owner::default(), |setup| setup.add_commands::<Owner>())?;
        let field = the_field(&harness);
        let root = harness.canopy.root_id();
        harness.canopy.with_context(field, |ctx| {
            ctx.with_widget_mut(field, |input: &mut Input, ctx| {
                for key in [
                    key::Key::from('a'),
                    key::Key::from('b'),
                    key::KeyCode::Enter.into(),
                ] {
                    input.on_key(key, ctx)?;
                }
                Ok(())
            })?;
            // The owner hears nothing until the dispatch completes, and the
            // field already holds its latest value.
            let heard = ctx.with_widget(root, |owner: &Owner| Ok(owner.values.len()))?;
            assert_eq!(heard, 0);
            let value = ctx.with_widget(field, |input: &Input| Ok(input.value().to_owned()))?;
            assert_eq!(value, "ab");
            Ok(())
        })?;
        let (values, calls) = harness
            .with_root_widget(|owner: &mut Owner| (owner.values.clone(), owner.calls.clone()));
        assert_eq!(
            values,
            ["a", "ab"],
            "each change carries its own edit's value"
        );
        assert_eq!(calls, ["submit", "ab"]);
        Ok(())
    }

    /// Removes its field when the field submits.
    #[derive(Default)]
    struct Closer {
        /// The field, until a submit removes it.
        field: Option<canopy::NodeId>,
    }

    #[canopy::derive_commands]
    impl Closer {
        /// Remove the field that submitted.
        #[command]
        fn submit(&mut self, c: &mut dyn canopy::Context) -> Result<()> {
            if let Some(field) = self.field.take() {
                c.remove_subtree(field)?;
            }
            Ok(())
        }
    }

    impl Widget for Closer {
        fn on_mount(&mut self, c: &mut dyn canopy::Context) -> Result<()> {
            let submit = Self::callback_submit(c).without_value();
            let field = c.add_child(c.node_id(), Input::new("").with_on_submit(submit))?;
            c.set_focus(field)?;
            self.field = Some(field.into());
            Ok(())
        }
    }

    #[test]
    fn an_owner_can_remove_the_field_that_submitted() -> Result<()> {
        let mut harness = owned(Closer::default(), |setup| setup.add_commands::<Closer>())?;
        let field = the_field(&harness);
        harness.key(key::KeyCode::Enter)?;
        let gone = harness
            .canopy
            .with_root_view(|ctx| ctx.type_id_of(field).is_none());
        assert!(gone, "the owner removed the field from its submit");
        assert!(harness.canopy.notices().is_empty());
        Ok(())
    }

    /// Holds two fields that only their names tell apart.
    struct Form;

    impl Widget for Form {
        fn on_mount(&mut self, c: &mut dyn canopy::Context) -> Result<()> {
            for name in ["find_field", "replace_field"] {
                c.add_child(c.node_id(), Input::new("abc").named(name))?;
            }
            Ok(())
        }
    }

    #[test]
    fn a_renamed_field_takes_the_commands_of_an_input() -> Result<()> {
        let mut harness = owned(Form, |_| Ok(()))?;
        harness.script(
            r#"
            local find = assert(canopy.find_node("**/find_field"))
            local replace = assert(canopy.find_node("**/replace_field"))
            canopy.run(command.input.left(), replace)
            canopy.run(command.input.insert("1"), replace)
            canopy.run(command.input.left(), find)
            canopy.bind({
                key = "ctrl-b",
                description = "Move left",
                path = "**/find_field",
                action = command.input.left(),
            })
            canopy.set_focus(find)
            "#,
        )?;
        harness.key(key::Ctrl + 'b')?;
        harness.type_text("2")?;
        let values = harness.canopy.with_root_view(|ctx| {
            ctx.descendants::<Input>(ctx.node_id())
                .map(|field| ctx.with_widget(field, |input: &Input| Ok(input.value().to_owned())))
                .collect::<Result<Vec<_>>>()
        })?;
        assert_eq!(values, ["a2bc", "ab1c"]);
        Ok(())
    }
}
