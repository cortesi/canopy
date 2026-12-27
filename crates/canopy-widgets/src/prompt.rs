//! A modal dialog that asks for one line of text.

use canopy::{
    Context, Mount, NodeId, Register, Setup, TypedId, ViewContext, Widget,
    commands::Callback,
    derive_commands,
    error::{Error, Result},
    geom::Point,
    input::{ModalOptions, ModalSession, ModalToken},
    layout::{Direction, Edges, Layout, LayoutOverride, ScrollOp, Sizing},
    render::Render,
    text::WrapOptions,
};

use crate::{CLEAR_INTENT, Container, Dialog, Input, Text, ValueExposure, frame::Frame};

/// Widest the dialog gets, in columns, with its borders.
const MAX_WIDTH: u32 = 66;
/// Columns of blank between the frame and each side of what it holds.
const SIDE_PADDING: u32 = 1;
/// Rows between the message and the field.
const MESSAGE_GAP_ROWS: u32 = 1;
/// Style of the message.
const MESSAGE_STYLE: &str = "message";

/// What a [`Prompt`] asks for, and who takes the text.
#[derive(Clone, Debug)]
pub struct PromptRequest {
    /// Title on the dialog's frame.
    title: String,
    /// Name of the field in semantics.
    label: String,
    /// Prose above the field.
    message: Option<String>,
    /// Fixed text in front of the field.
    prompt: String,
    /// The first value of the field.
    value: String,
    /// Takes the text at Enter.
    on_submit: Callback<String>,
    /// Node dimmed while the prompt is open.
    dim_target: Option<NodeId>,
}

impl PromptRequest {
    /// Ask for a line of text under `title`, in an empty field.
    ///
    /// `label` names the field in semantics. Enter posts the text to
    /// `on_submit`, as typed and also when it is empty, and leaves the prompt
    /// open. The host closes it, or refuses the text with
    /// [`Prompt::set_error`].
    pub fn new(
        title: impl Into<String>,
        label: impl Into<String>,
        on_submit: Callback<String>,
    ) -> Self {
        Self {
            title: title.into(),
            label: label.into(),
            message: None,
            prompt: String::new(),
            value: String::new(),
            on_submit,
            dim_target: None,
        }
    }

    /// Show `text` above the field. It wraps to the width of the dialog.
    #[must_use]
    pub fn with_message(mut self, text: impl Into<String>) -> Self {
        self.message = Some(text.into());
        self
    }

    /// Show the fixed `text` in front of the field, such as `" name: "`.
    #[must_use]
    pub fn with_prompt(mut self, text: impl Into<String>) -> Self {
        self.prompt = text.into();
        self
    }

    /// Start with `text` in the field, and the caret at its end.
    #[must_use]
    pub fn with_value(mut self, text: impl Into<String>) -> Self {
        self.value = text.into();
        self
    }

    /// Dim `node` while the prompt is open.
    #[must_use]
    pub fn with_dim_target(mut self, node: impl Into<NodeId>) -> Self {
        self.dim_target = Some(node.into());
        self
    }
}

/// A modal dialog that asks for one line of text.
///
/// A host adds it with `ctx.add_modal(Prompt::new())`, and opens it with
/// [`Prompt::open`]. Enter gives the text to the host, which closes the prompt,
/// or refuses the text with [`Prompt::set_error`]. Esc closes the prompt
/// without a value. The clear key of the application empties the field.
///
/// The dialog keeps its width while the text changes, and takes a second row
/// for the error. A prompt is not for a secret, because its field publishes the
/// value in semantics.
pub struct Prompt {
    /// The parts of the dialog, once mounted.
    parts: Mount<(), Parts>,
    /// The modal of the latest open.
    modal: ModalSession,
}

/// The children a prompt builds when it mounts.
struct Parts {
    /// The frame, which shows the title.
    frame: TypedId<Frame>,
    /// The message, hidden when the request has none.
    message: TypedId<Text>,
    /// The field.
    field: TypedId<Input>,
}

impl Default for Prompt {
    fn default() -> Self {
        Self::new()
    }
}

#[derive_commands]
impl Prompt {
    /// Build an empty prompt.
    #[must_use]
    pub fn new() -> Self {
        Self {
            parts: Mount::new(()),
            modal: ModalSession::new(),
        }
    }

    /// Open `prompt` on `request`, as a modal of `owner`, and return its token.
    ///
    /// The request replaces the text and the error of the last open. The modal
    /// admits [`CLEAR_INTENT`] and no framework group, because the field itself
    /// takes Enter and Esc.
    ///
    /// The open fails while the prompt is open or not mounted, and with
    /// [`Error::ModalClosing`] while its close waits for the dispatch to end.
    /// An open that fails leaves the prompt as it was.
    pub fn open(
        ctx: &mut dyn Context,
        prompt: TypedId<Self>,
        owner: impl Into<NodeId>,
        request: PromptRequest,
    ) -> Result<ModalToken> {
        let field = ctx.with_widget(prompt, |prompt: &Self| {
            if prompt.modal.is_open(ctx) {
                return Err(Error::Invalid("the prompt is already open".into()));
            }
            prompt.field()
        })?;
        let mut options = ModalOptions::new(owner, prompt, field).with_intents([CLEAR_INTENT]);
        if let Some(target) = request.dim_target {
            options = options.with_dim_target(target);
        }
        // The modal opens first, so an open that is refused changes no text.
        ctx.edit_structure(|ctx| {
            let token = ctx.open_modal(options)?;
            ctx.with_widget_mut(prompt, |prompt: &mut Self, ctx| {
                prompt.show(ctx, request)?;
                prompt.modal = ModalSession::opened(token, ());
                Ok(())
            })?;
            Ok(token)
        })
    }

    /// Show `message` under the field, and mark the text invalid, as
    /// [`Input::set_error`] does. The next edit clears it, and so does `None`.
    pub fn set_error(
        ctx: &mut dyn Context,
        prompt: TypedId<Self>,
        message: Option<String>,
    ) -> Result<()> {
        let field = ctx.with_widget(prompt, Self::field)?;
        ctx.update(field, |field: &mut Input| field.set_error(message))
    }

    /// Return the field, or an error before the prompt mounts.
    pub fn field(&self) -> Result<TypedId<Input>> {
        Ok(self.parts.mounted()?.field)
    }

    /// Close the prompt without a value. A prompt that is not open does
    /// nothing.
    #[command]
    pub fn cancel(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.modal.close(ctx).map(drop)
    }

    /// Show what `request` asks for, with its first value in the field.
    fn show(&self, ctx: &mut dyn Context, request: PromptRequest) -> Result<()> {
        let &Parts {
            frame,
            message,
            field,
        } = self.parts.mounted()?;
        ctx.update(frame, |frame: &mut Frame| frame.set_title(request.title))?;
        ctx.set_hidden(message, request.message.is_none())?;
        ctx.update(message, |text: &mut Text| {
            text.set_text(request.message.unwrap_or_default());
        })?;
        // The last message may stand scrolled, in a view too short for it.
        ctx.scroll_node(message, ScrollOp::To(Point::ZERO))?;
        ctx.with_widget_mut(field, |field: &mut Input, ctx| {
            field.set_label(request.label);
            field.set_prompt(request.prompt);
            field.set_on_submit(request.on_submit);
            // The value also clears the error of the last open. A value that
            // stays the same keeps the caret, so the caret moves here.
            field.set_value(request.value);
            field.end(ctx);
            Ok(())
        })
    }
}

impl Register for Prompt {
    fn register(setup: &mut Setup) -> Result<()> {
        Input::register(setup)?;
        setup.add_commands::<Self>()
    }
}

impl Widget for Prompt {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn render(&mut self, render: &mut Render, _ctx: &dyn ViewContext) -> Result<()> {
        render.push_layer("prompt");
        Ok(())
    }

    fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
        let me = ctx.node_id();
        let on_cancel = Self::callback_cancel(ctx);
        self.parts.mount(|()| {
            let body = Container::new(
                Layout::fill()
                    .direction(Direction::Column)
                    .padding(Edges::symmetric(0, SIDE_PADDING)),
            )
            .with_fill()
            .named("prompt_body");
            let (dialog, body) = Dialog::new().add(ctx, me, body)?;
            let frame = Dialog::frame(ctx, dialog)?;
            // The frame takes the width that the view gives, up to its widest,
            // and not the width of the text, so it stands still under the
            // typing. Its height follows the message and the error.
            ctx.set_layout_override(
                frame,
                LayoutOverride::new()
                    .flex_horizontal(1)
                    .height(Sizing::Measure)
                    .max_width(MAX_WIDTH),
            )?;
            let message = ctx.add_child(
                body,
                Text::new("")
                    .with_style(MESSAGE_STYLE)
                    .with_wrap_options(WrapOptions::PROSE),
            )?;
            // The field keeps its rows, and the message takes what is left, so
            // a message too long for the view does not push the field out. The
            // blank rows belong to the message, so they give way with it.
            ctx.set_layout_override(
                message,
                LayoutOverride::fill().padding(Edges {
                    bottom: MESSAGE_GAP_ROWS,
                    ..Edges::all(0)
                }),
            )?;
            let field = ctx.add_child(
                body,
                Input::new("")
                    .with_value_exposure(ValueExposure::Public)
                    .with_on_cancel(on_cancel),
            )?;
            Ok(Parts {
                frame,
                message,
                field,
            })
        })
    }

    fn on_unmount(&mut self, _ctx: &mut dyn Context) {
        self.parts.unmount();
    }
}

#[cfg(test)]
mod tests {
    use canopy::{
        CanopyBuilder,
        geom::{RectI32, Size},
        input::{Opened, key::Key},
        layout::FrameMode,
        style::themes,
        testing::harness::Harness,
    };

    use super::*;
    use crate::{Root, remount_test_support::attach_and_roll_back};

    /// Holds a prompt, and takes its text.
    #[derive(Default)]
    struct PromptHost {
        /// The prompt, once mounted.
        prompt: Option<TypedId<Prompt>>,
        /// The modal of the prompt.
        session: ModalSession,
        /// Each text that Enter gave, in order.
        submitted: Vec<String>,
    }

    #[derive_commands]
    impl PromptHost {
        /// Take `value`. The text `taken` is refused, and any other closes the
        /// prompt.
        #[command]
        fn rename(&mut self, ctx: &mut dyn Context, value: String) -> Result<()> {
            let refused = value == "taken";
            self.submitted.push(value);
            if refused {
                let message = Some("the name exists".to_owned());
                return Prompt::set_error(ctx, self.prompt()?, message);
            }
            self.session.close(ctx).map(drop)
        }

        /// Open the prompt on `request`, and record its modal.
        fn open(&mut self, ctx: &mut dyn Context, request: PromptRequest) -> Result<Opened> {
            let (prompt, owner) = (self.prompt()?, ctx.node_id());
            self.session
                .open_with(ctx, (), |ctx| Prompt::open(ctx, prompt, owner, request))
        }

        /// Return the prompt, or an error before it mounts.
        fn prompt(&self) -> Result<TypedId<Prompt>> {
            self.prompt.ok_or_else(|| Error::NotFound("prompt".into()))
        }
    }

    impl Widget for PromptHost {
        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            true
        }

        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            self.prompt = Some(ctx.add_modal(Prompt::new())?);
            Ok(())
        }
    }

    /// Return the request of the tests, which gives the text to the host of
    /// `ctx`.
    fn request(ctx: &dyn ViewContext) -> PromptRequest {
        PromptRequest::new("Rename", "New name", PromptHost::callback_rename(ctx))
    }

    /// Build a host whose prompt is closed, in a view of this size.
    fn hosting(width: u32, height: u32) -> Result<Harness> {
        let mut harness = Harness::builder(PromptHost::default())
            .configure(|setup| setup.add_commands::<PromptHost>())
            .register::<Prompt>()
            .size(width, height)
            .frame_mode(FrameMode::Glyphs)
            .build()?;
        harness.render()?;
        Ok(harness)
    }

    /// Open the prompt on the request that `build` completes.
    fn open(
        harness: &mut Harness,
        build: impl FnOnce(PromptRequest) -> PromptRequest,
    ) -> Result<()> {
        let opened = harness.with_root_widget_context(|host: &mut PromptHost, ctx| {
            let request = build(request(ctx));
            host.open(ctx, request)
        })?;
        assert_eq!(opened, Opened::Now);
        harness.render()
    }

    /// Press each of `specs`, and render.
    fn press(harness: &mut Harness, specs: &[&str]) -> Result<()> {
        for spec in specs {
            harness.key(Key::parse_spec(spec)?)?;
        }
        harness.render()
    }

    /// Return whether the prompt is open.
    fn is_open(harness: &mut Harness) -> Result<bool> {
        harness.with_root_widget_context(|host: &mut PromptHost, ctx| Ok(host.session.is_open(ctx)))
    }

    /// Return each text that Enter gave the host.
    fn submitted(harness: &mut Harness) -> Vec<String> {
        harness.with_root_widget(|host: &mut PromptHost| host.submitted.clone())
    }

    /// Return the node that has the focus.
    fn focused(harness: &Harness) -> Option<NodeId> {
        harness.canopy.with_root_view(|ctx| ctx.focused_node())
    }

    /// Return the area of the prompt's frame on the screen.
    fn frame(harness: &Harness) -> Result<RectI32> {
        let frame = harness.find_nodes("**/prompt/**/frame")?[0];
        let view = harness
            .canopy
            .with_root_view(|ctx| ctx.view_of(frame).expect("the frame has a view"));
        Ok(view.outer)
    }

    /// Return the text on each row of the screen, without the blanks around it.
    fn rows(harness: &Harness) -> Vec<String> {
        let screen = harness.screen();
        screen.lines().map(|row| row.trim().to_owned()).collect()
    }

    #[test]
    fn enter_gives_the_text_to_the_host_which_closes_the_prompt() -> Result<()> {
        let mut harness = hosting(80, 12)?;
        open(&mut harness, |request| {
            request.with_prompt(" name: ").with_value("draft")
        })?;
        assert!(harness.tbuf().contains_text("╭─ Rename ─"));
        assert!(harness.tbuf().contains_text(" name: draft"));
        let field = focused(&harness).expect("the field has the keyboard");
        let semantics = harness
            .canopy
            .with_root_view(|ctx| ctx.with_widget(field, |field: &Input| field.semantics(ctx)))?;
        assert_eq!(semantics.label.as_deref(), Some("New name"));
        assert_eq!(semantics.value.as_deref(), Some("draft"));

        // The caret stands at the end of the first value.
        press(&mut harness, &["s", "Space", "Enter"])?;
        assert_eq!(submitted(&mut harness), ["drafts "], "the text as typed");
        assert!(!is_open(&mut harness)?, "the host closed it");
        assert_eq!(focused(&harness), Some(harness.root));
        assert!(!harness.tbuf().contains_text("Rename"));

        open(&mut harness, |request| request)?;
        press(&mut harness, &["Enter"])?;
        assert_eq!(submitted(&mut harness), ["drafts ", ""], "an empty text");
        Ok(())
    }

    #[test]
    fn a_refused_text_shows_its_error_until_the_next_edit() -> Result<()> {
        let mut harness = hosting(80, 12)?;
        open(&mut harness, |request| request.with_value("take"))?;
        let plain = frame(&harness)?;
        press(&mut harness, &["n", "Enter"])?;
        assert_eq!(submitted(&mut harness), ["taken"]);
        assert!(is_open(&mut harness)?, "the prompt stays open");
        assert_eq!(frame(&harness)?.h, plain.h + 1, "the error takes a row");
        assert_eq!(frame(&harness)?.w, plain.w);
        let error = harness.tbuf().style_of("the name exists");
        assert_eq!(
            error.expect("the error shows").fg,
            themes::default_dark().red
        );

        press(&mut harness, &["2"])?;
        assert!(!harness.tbuf().contains_text("the name exists"));
        assert_eq!(frame(&harness)?, plain);
        press(&mut harness, &["Enter"])?;
        assert_eq!(submitted(&mut harness), ["taken", "taken2"]);
        assert!(!is_open(&mut harness)?);
        Ok(())
    }

    #[test]
    fn an_open_drops_the_text_and_the_error_of_the_last_one() -> Result<()> {
        let mut harness = hosting(80, 12)?;
        open(&mut harness, |request| {
            request
                .with_message("The old message.")
                .with_prompt("old: ")
                .with_value("taken")
        })?;
        assert!(harness.tbuf().contains_text("The old message."));
        press(&mut harness, &["Enter", "Home"])?;
        assert!(harness.tbuf().contains_text("the name exists"));
        press(&mut harness, &["Escape"])?;
        assert!(!is_open(&mut harness)?);

        // The same first value also gets a fresh caret and no error.
        open(&mut harness, |request| request.with_value("taken"))?;
        for old in ["the name exists", "The old message.", "old: "] {
            assert!(!harness.tbuf().contains_text(old), "{old}");
        }
        assert_eq!(frame(&harness)?.h, 3, "only the field shows");
        press(&mut harness, &["3", "Enter"])?;
        assert_eq!(submitted(&mut harness), ["taken", "taken3"]);
        open(&mut harness, |request| request)?;
        assert!(!harness.tbuf().contains_text("taken"));
        Ok(())
    }

    #[test]
    fn escape_closes_the_prompt_and_gives_nothing() -> Result<()> {
        let mut harness = hosting(80, 12)?;
        open(&mut harness, |request| request.with_value("draft"))?;
        press(&mut harness, &["Escape"])?;
        assert!(!is_open(&mut harness)?);
        assert_eq!(focused(&harness), Some(harness.root));
        assert_eq!(submitted(&mut harness), [""; 0]);

        open(&mut harness, |request| request)?;
        harness.script("prompt.cancel()")?;
        assert!(!is_open(&mut harness)?);
        Ok(())
    }

    #[test]
    fn the_prompt_admits_the_clear_intent_and_no_other_key_of_the_application() -> Result<()> {
        let mut harness = hosting(80, 12)?;
        harness.script(
            r#"
            canopy.bind({ key = "ctrl-x", description = "Clear", action = "canopy.clear" })
            canopy.bind({ key = "F2", description = "Quit", action = command.prompt.cancel() })
            "#,
        )?;
        open(&mut harness, |request| request.with_value("draft"))?;
        press(&mut harness, &["F2", "ctrl-x"])?;
        assert!(is_open(&mut harness)?);
        press(&mut harness, &["x", "Enter"])?;
        assert_eq!(submitted(&mut harness), ["x"]);
        Ok(())
    }

    #[test]
    fn the_dialog_keeps_its_width_and_wraps_its_message() -> Result<()> {
        let message = "The app is an address, such as @lib/NAME, or the path of an app.";
        for (view, width) in [(100, 66), (40, 38)] {
            let mut harness = hosting(view, 14)?;
            open(&mut harness, |request| request)?;
            let empty = frame(&harness)?;
            assert_eq!(empty.w, width, "in a view of {view} columns");
            let left = i32::try_from((view - width) / 2).expect("a small view");
            assert_eq!(empty.tl.x, left, "the dialog is centred");
            harness.type_text(&"long text ".repeat(20))?;
            harness.render()?;
            assert_eq!(frame(&harness)?, empty, "the text scrolls in its field");
            press(&mut harness, &["Escape"])?;

            open(&mut harness, |request| {
                request.with_message(message).with_value("here")
            })?;
            let shown = rows(&harness).join(" ").replace(['│', ' '], "");
            assert!(shown.contains(&message.replace(' ', "")), "{shown}");
            let last = harness.locate("app.").expect("the message ends").tl.y;
            let field = harness.locate("here").expect("the field shows").tl.y;
            assert_eq!(field, last + 2, "one blank row under the message");
            let ground = |text| harness.tbuf().style_of(text).expect("the text shows").bg;
            assert_eq!(ground("The app"), ground("╭"), "on the ground of a dialog");
        }
        Ok(())
    }

    #[test]
    fn a_message_too_long_for_the_view_scrolls_above_the_field() -> Result<()> {
        let mut harness = hosting(30, 9)?;
        let message = |name: &str| -> String {
            let lines: Vec<_> = (0..20).map(|line| format!("{name} {line}")).collect();
            lines.join("\n")
        };
        let field = |harness: &Harness| harness.locate("here").map(|rect| rect.tl.y);
        open(&mut harness, |request| {
            request.with_message(message("old")).with_value("here")
        })?;
        assert!(harness.tbuf().contains_text("old 0"));
        assert_eq!(field(&harness), Some(6), "above the frame and the margin");
        let above = rows(&harness)[5].replace(['│', '█', ' '], "");
        assert_eq!(above, "", "the message keeps its blank row");

        let text = harness.find_nodes("**/prompt/**/text")?[0];
        harness
            .canopy
            .with_root_context(|ctx| ctx.scroll_node(text, ScrollOp::To(Point { x: 0, y: 5 })))?;
        harness.render()?;
        assert!(!harness.tbuf().contains_text("old 0"));
        assert_eq!(field(&harness), Some(6));
        press(&mut harness, &["Escape"])?;
        open(&mut harness, |request| request.with_message(message("new")))?;
        assert!(harness.tbuf().contains_text("new 0"), "from the first line");
        Ok(())
    }

    #[test]
    fn a_short_view_shows_the_field_and_its_error_before_the_message() -> Result<()> {
        // The margin and the frame take four rows, so the field has one row
        // here, and then one more for its error.
        let mut harness = hosting(30, 5)?;
        open(&mut harness, |request| {
            request.with_message("The message.").with_value("taken")
        })?;
        assert!(harness.tbuf().contains_text("taken"));

        harness.canopy.set_screen_size(Size::new(30, 6))?;
        press(&mut harness, &["Enter"])?;
        assert!(harness.tbuf().contains_text("taken"));
        assert!(harness.tbuf().contains_text("the name exists"));
        Ok(())
    }

    #[test]
    fn an_open_prompt_dims_the_node_that_its_request_names() -> Result<()> {
        let mut harness = hosting(80, 12)?;
        let ground = harness.with_root_widget_context(|_: &mut PromptHost, ctx| {
            ctx.add_child(ctx.node_id(), Text::new("ground"))
        })?;
        harness.render()?;
        let plain = harness.tbuf().style_of("ground");
        open(&mut harness, |request| request.with_dim_target(ground))?;
        assert_ne!(harness.tbuf().style_of("ground"), plain);
        press(&mut harness, &["Escape"])?;
        assert_eq!(harness.tbuf().style_of("ground"), plain);
        Ok(())
    }

    #[test]
    fn an_open_that_fails_leaves_the_prompt_as_it_was() -> Result<()> {
        let mut harness = hosting(80, 12)?;
        open(&mut harness, |request| request.with_value("draft"))?;
        let other = |ctx: &mut dyn Context, prompt, owner| {
            let request = request(ctx).with_message("other").with_value("other");
            Prompt::open(ctx, prompt, owner, request)
        };
        harness.with_root_widget_context(|host: &mut PromptHost, ctx| {
            let (prompt, owner) = (host.prompt()?, ctx.node_id());
            let refused = other(ctx, prompt, owner).expect_err("the prompt is open");
            assert_eq!(refused.to_string(), "invalid: the prompt is already open");
            host.session.close(ctx)?;
            let refused = other(ctx, prompt, owner).expect_err("the prompt still closes");
            assert!(matches!(refused, Error::ModalClosing));
            Ok(())
        })?;
        harness.with_root_widget_context(|host: &mut PromptHost, ctx| {
            let prompt = host.prompt()?;
            let detached = ctx.create_detached(Prompt::new())?;
            assert!(other(ctx, prompt, detached.into()).is_err());
            assert!(host.session.can_open(ctx));
            let field = ctx.with_widget(prompt, Prompt::field)?;
            let value = ctx.with_widget(field, |field: &Input| Ok(field.value().to_owned()))?;
            assert_eq!(value, "draft", "no refused open changed the text");
            Ok(())
        })?;
        assert_eq!(focused(&harness), Some(harness.root));
        Ok(())
    }

    #[test]
    fn a_rolled_back_prompt_reads_unmounted_and_mounts_again() -> Result<()> {
        let mut harness = hosting(80, 12)?;
        harness.with_root_widget_context(|_: &mut PromptHost, ctx| {
            let owner = ctx.node_id();
            let prompt = ctx.create_detached(Prompt::new())?;
            attach_and_roll_back(ctx, prompt.into());
            let again = request(ctx).with_value("again");
            assert!(Prompt::open(ctx, prompt, owner, again.clone()).is_err());
            assert!(Prompt::set_error(ctx, prompt, None).is_err());
            ctx.attach(owner, prompt)?;
            Prompt::open(ctx, prompt, owner, again).map(drop)
        })?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("again"));
        Ok(())
    }

    #[test]
    fn help_opens_over_a_prompt_and_gives_the_keyboard_back() -> Result<()> {
        let mut canopy = CanopyBuilder::new()
            .configure(|setup| {
                Root::register(setup)?;
                Prompt::register(setup)?;
                setup.add_commands::<PromptHost>()
            })
            .build()?;
        Root::new().install(&mut canopy, PromptHost::default())?;
        let mut harness = Harness::from_canopy(canopy, Size::new(80, 24))?;
        harness.script(
            r#"canopy.bind({
                key = "Ctrl+g",
                tier = "global",
                phase = "before_widget",
                description = "Show key bindings",
                show_in_help = false,
                action = command.root.toggle_help(),
            })"#,
        )?;
        harness.canopy.with_root_context(|ctx| {
            ctx.with_unique_descendant::<PromptHost, _>(|host, ctx| {
                let request = request(ctx).with_value("draft");
                host.open(ctx, request).map(drop)
            })
        })?;
        harness.render()?;
        let field = focused(&harness);
        press(&mut harness, &["ctrl-g"])?;
        assert!(harness.tbuf().contains_text("Keyboard shortcuts"));
        assert!(
            harness
                .tbuf()
                .contains_text("No key bindings in this context"),
            "the field reads its keys itself, and the panel fits what it says"
        );
        assert_ne!(focused(&harness), field);
        press(&mut harness, &["ctrl-g"])?;
        assert_eq!(focused(&harness), field);
        assert!(harness.tbuf().contains_text("draft"));
        Ok(())
    }
}
