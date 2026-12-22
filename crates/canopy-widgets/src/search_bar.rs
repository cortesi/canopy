//! A one-row search field, with what the search found beside it.

use canopy::{
    Context, Mount, NodeName, TypedId, ViewContext, Widget,
    commands::Callback,
    error::Result,
    geom::{Line, Size},
    layout::{Layout, LayoutOverride, MeasureConstraints, Measurement},
    render::Render,
    style::WidgetState,
    text,
};

use crate::input::{Input, ValueExposure};

/// Prompt of a search bar that names none.
const PROMPT: &str = " / ";
/// Label of the field of a search bar that names none.
const LABEL: &str = "Search";

/// A one-row bar that takes a search query: a prompt, the query field, and on
/// the right what the search found, such as `3 of 12`.
///
/// The bar runs no search. Its owner runs the query on what it searches, such
/// as the text of an [`Editor`](crate::Editor) or the rows of a list,
/// and says what it found with [`SearchBar::set_status`]. The bar posts the
/// query after each edit to the callback of [`SearchBar::with_on_change`], and
/// at Enter to the one of [`SearchBar::with_on_submit`]. Esc posts to the one
/// of [`SearchBar::with_on_cancel`].
///
/// [`SearchBar::open`] shows the bar with a field that takes the keyboard,
/// and [`SearchBar::close`] hides it. An owner that keeps a query
/// after Enter gives the keyboard back to what it searches and leaves the bar
/// open, so the query and its status stay in sight.
///
/// The bar pushes the `search_bar` layer, and the `focused` layer while the
/// field has the keyboard. Its ground is `background`, the field takes the
/// input styles, and the status paints `status`, or `status/none` when the
/// search found nothing.
pub struct SearchBar {
    /// What the bar builds its field from, and the field and the status once
    /// it mounts.
    parts: Mount<FieldSpec, Parts>,
}

/// What a search bar builds its query field from.
struct FieldSpec {
    /// Text before the query.
    prompt: String,
    /// Label of the field in semantic snapshots.
    label: String,
    /// Takes the query after each edit.
    on_change: Option<Callback<String>>,
    /// Takes the query at Enter.
    on_submit: Option<Callback<String>>,
    /// Takes Esc.
    on_cancel: Option<Callback<()>>,
}

/// The children a search bar builds when it mounts.
struct Parts {
    /// The query field.
    field: TypedId<Input>,
    /// What the search found, after the field.
    status: TypedId<Status>,
}

impl Default for SearchBar {
    fn default() -> Self {
        Self::new()
    }
}

impl SearchBar {
    /// Construct a closed bar with the prompt ` / `.
    pub fn new() -> Self {
        Self {
            parts: Mount::new(FieldSpec {
                prompt: PROMPT.to_owned(),
                label: LABEL.to_owned(),
                on_change: None,
                on_submit: None,
                on_cancel: None,
            }),
        }
    }

    /// Replace the label of the field in semantic snapshots, `Search` by
    /// default.
    #[must_use]
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.parts.pending_mut().label = label.into();
        self
    }

    /// Replace the text before the query.
    #[must_use]
    pub fn with_prompt(mut self, prompt: impl Into<String>) -> Self {
        self.parts.pending_mut().prompt = prompt.into();
        self
    }

    /// Post the query to `callback` after each edit, as
    /// [`Input::with_on_change`] does.
    #[must_use]
    pub fn with_on_change(mut self, callback: Callback<String>) -> Self {
        self.parts.pending_mut().on_change = Some(callback);
        self
    }

    /// Replace what [`SearchBar::with_on_change`] sets, before or after the bar
    /// mounts.
    pub fn set_on_change(
        &mut self,
        ctx: &mut dyn Context,
        callback: Callback<String>,
    ) -> Result<()> {
        self.parts.pending_mut().on_change = Some(callback.clone());
        self.update_field(ctx, |field| field.set_on_change(callback))
    }

    /// Post the query to `callback` when Enter is pressed in the field, as
    /// [`Input::with_on_submit`] does.
    #[must_use]
    pub fn with_on_submit(mut self, callback: Callback<String>) -> Self {
        self.parts.pending_mut().on_submit = Some(callback);
        self
    }

    /// Replace what [`SearchBar::with_on_submit`] sets, before or after the bar
    /// mounts.
    pub fn set_on_submit(
        &mut self,
        ctx: &mut dyn Context,
        callback: Callback<String>,
    ) -> Result<()> {
        self.parts.pending_mut().on_submit = Some(callback.clone());
        self.update_field(ctx, |field| field.set_on_submit(callback))
    }

    /// Post to `callback` when Esc is pressed in the field, as
    /// [`Input::with_on_cancel`] does.
    #[must_use]
    pub fn with_on_cancel(mut self, callback: Callback<()>) -> Self {
        self.parts.pending_mut().on_cancel = Some(callback);
        self
    }

    /// Replace what [`SearchBar::with_on_cancel`] sets, before or after the bar
    /// mounts.
    pub fn set_on_cancel(&mut self, ctx: &mut dyn Context, callback: Callback<()>) -> Result<()> {
        self.parts.pending_mut().on_cancel = Some(callback.clone());
        self.update_field(ctx, |field| field.set_on_cancel(callback))
    }

    /// Change the field, if the bar has mounted it. The next mount builds it
    /// from the pending value.
    fn update_field(&self, ctx: &mut dyn Context, change: impl FnOnce(&mut Input)) -> Result<()> {
        match self.parts.mounted() {
            Ok(parts) => ctx.update(parts.field, change),
            Err(_) => Ok(()),
        }
    }

    /// Return the query field, or an error before the bar mounts.
    pub fn field(&self) -> Result<TypedId<Input>> {
        Ok(self.parts.mounted()?.field)
    }

    /// Return the query.
    pub fn query(&self, ctx: &dyn ViewContext) -> Result<String> {
        ctx.with_widget(self.field()?, |field: &Input| Ok(field.value().to_owned()))
    }

    /// Put `query` in the field without posting a change, as an owner does
    /// when the query comes from elsewhere.
    pub fn set_query(&mut self, ctx: &mut dyn Context, query: &str) -> Result<()> {
        ctx.update(self.field()?, |field: &mut Input| field.set_value(query))
    }

    /// Show the bar with `query` in the field, and give the field the
    /// keyboard. An owner that holds a query from an earlier search passes it,
    /// so the operator can refine it; the status stays until the owner sets
    /// it.
    pub fn open(&mut self, ctx: &mut dyn Context, query: &str) -> Result<()> {
        let field = self.field()?;
        self.show(ctx, query)?;
        ctx.set_focus(field)?;
        Ok(())
    }

    /// Show the bar with `query` in the field, and leave the keyboard where it
    /// is. An owner shows a query that it runs from elsewhere this way, such
    /// as the expression of a search over many documents that also
    /// highlights the one in view.
    pub fn show(&mut self, ctx: &mut dyn Context, query: &str) -> Result<()> {
        self.set_query(ctx, query)?;
        ctx.set_hidden(ctx.node_id(), false)?;
        Ok(())
    }

    /// Hide the bar, and forget its query and its status.
    pub fn close(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.set_query(ctx, "")?;
        self.set_status(ctx, "", true)?;
        ctx.set_hidden(ctx.node_id(), true)?;
        Ok(())
    }

    /// Show what the search found, such as `3 of 12`. `found` says whether it
    /// found anything, which sets the style of the status. Empty text shows
    /// nothing.
    pub fn set_status(
        &mut self,
        ctx: &mut dyn Context,
        text: impl Into<String>,
        found: bool,
    ) -> Result<()> {
        let status = self.parts.mounted()?.status;
        let text = text.into();
        ctx.update(status, |status: &mut Status| {
            status.text = text;
            status.found = found;
        })
    }
}

impl Widget for SearchBar {
    fn layout(&self) -> Layout {
        Layout::row().flex_horizontal(1).fixed_height(1)
    }

    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        render.push_layer("search_bar");
        if self
            .parts
            .mounted()
            .is_ok_and(|parts| ctx.is_on_focus_path(parts.field))
        {
            render.push_layer(WidgetState::Focused.layer());
        }
        render.fill("background", ctx.view().outer_rect_local(), ' ')
    }

    fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
        let node = ctx.node_id();
        self.parts.mount(|spec| {
            let mut field = Input::new("")
                .with_prompt(spec.prompt.clone())
                .with_label(spec.label.clone())
                .with_value_exposure(ValueExposure::Public);
            if let Some(callback) = &spec.on_change {
                field.set_on_change(callback.clone());
            }
            if let Some(callback) = &spec.on_submit {
                field.set_on_submit(callback.clone());
            }
            if let Some(callback) = &spec.on_cancel {
                field.set_on_cancel(callback.clone());
            }
            let field = ctx.add_child(node, field)?;
            // The status measures at its natural width. Reserve the prompt,
            // two query cells, and the caret before the status takes the
            // remainder.
            let field_min_width = text::width(&spec.prompt).saturating_add(3);
            ctx.set_layout_override(field, LayoutOverride::new().min_width(field_min_width))?;
            let status = ctx.add_child(node, Status::default())?;
            ctx.set_hidden(node, true)?;
            Ok(Parts { field, status })
        })
    }

    fn on_unmount(&mut self, _ctx: &mut dyn Context) {
        self.parts.unmount();
    }
}

/// What a search found, at the right of a search bar.
#[derive(Default)]
pub struct Status {
    /// The text.
    text: String,
    /// Whether the search found anything.
    found: bool,
}

impl Widget for Status {
    fn layout(&self) -> Layout {
        Layout::column()
    }

    fn measure(&self, c: MeasureConstraints) -> Measurement {
        let width = if self.text.is_empty() {
            0
        } else {
            text::width(&self.text).saturating_add(2)
        };
        c.clamp(Size::new(width, 1))
    }

    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let area = ctx.view().outer_rect_local();
        if area.w == 0 || self.text.is_empty() {
            return Ok(());
        }
        let style = if self.found { "status" } else { "status/none" };
        render.text(style, Line::new(0, 0, area.w), &format!(" {} ", self.text))
    }

    fn name(&self) -> NodeName {
        NodeName::new("search_status")
    }
}

#[cfg(test)]
mod tests {
    use canopy::{
        Register, Setup, derive_commands, error::Error, input::key::KeyCode, layout::Direction,
        testing::harness::Harness,
    };

    use super::*;
    use crate::remount_test_support::attach_after_rollback;

    /// A host that records what its search bar posts.
    #[derive(Default)]
    struct Host {
        /// The bar, after the host mounts.
        bar: Option<TypedId<SearchBar>>,
        /// Queries, submits, and cancels, in order.
        events: Vec<String>,
    }

    #[derive_commands]
    impl Host {
        /// Records one query.
        /// @param query The query.
        #[command]
        fn changed(&mut self, mut query: String) {
            query.insert_str(0, "change ");
            self.events.push(query);
        }

        /// Records Enter.
        /// @param query The query.
        #[command]
        fn submitted(&mut self, mut query: String) {
            query.insert_str(0, "submit ");
            self.events.push(query);
        }

        /// Records a query that a later callback takes.
        /// @param query The query.
        #[command]
        fn changed_again(&mut self, mut query: String) {
            query.insert_str(0, "again ");
            self.events.push(query);
        }

        /// Records Esc.
        #[command]
        fn cancelled(&mut self) {
            self.events.push("cancel".to_owned());
        }
    }

    impl Widget for Host {
        fn layout(&self) -> Layout {
            Layout::fill().direction(Direction::Column)
        }

        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            let bar = ctx.add_child(
                ctx.node_id(),
                SearchBar::new()
                    .with_on_change(Self::callback_changed(ctx))
                    .with_on_submit(Self::callback_submitted(ctx))
                    .with_on_cancel(Self::callback_cancelled(ctx))
                    .named("find_bar"),
            )?;
            self.bar = Some(bar);
            Ok(())
        }
    }

    impl Register for Host {
        fn register(setup: &mut Setup) -> Result<()> {
            setup.add_commands::<Self>()
        }
    }

    /// Builds a host with its bar open.
    fn opened() -> Result<Harness> {
        let mut harness = Harness::builder(Host::default())
            .register::<Host>()
            .size(30, 3)
            .build()?;
        harness.render()?;
        assert!(!harness.tbuf().contains_text(" / "), "a closed bar hides");
        harness.with_root_widget_context(|host: &mut Host, ctx| {
            let bar = host.bar.expect("mounted");
            ctx.with_widget_mut(bar, |bar: &mut SearchBar, ctx| bar.open(ctx, ""))
        })?;
        harness.render()?;
        Ok(harness)
    }

    #[test]
    fn the_bar_posts_each_edit_enter_and_escape_to_its_owner() -> Result<()> {
        let mut harness = opened()?;
        assert!(
            harness.tbuf().contains_text(" / "),
            "an open bar shows its prompt"
        );
        assert_eq!(
            harness.find_nodes("**/find_bar")?.len(),
            1,
            "the bar takes its name"
        );
        harness.type_text("ab")?;
        harness.key(KeyCode::Enter)?;
        harness.key(KeyCode::Esc)?;
        let events = harness.with_root_widget(|host: &mut Host| host.events.clone());
        assert_eq!(events, ["change a", "change ab", "submit ab", "cancel"]);
        let query = harness.with_root_widget_context(|host: &mut Host, ctx| {
            let bar = host.bar.expect("mounted");
            ctx.with_widget(bar, |bar: &SearchBar| bar.query(ctx))
        })?;
        assert_eq!(query, "ab");
        Ok(())
    }

    #[test]
    fn reopening_with_a_held_query_lets_the_operator_refine_it() -> Result<()> {
        let mut harness = opened()?;
        harness.with_root_widget_context(|host: &mut Host, ctx| {
            let bar = host.bar.expect("mounted");
            ctx.with_widget_mut(bar, |bar: &mut SearchBar, ctx| bar.open(ctx, "ab"))
        })?;
        harness.type_text("c")?;
        let events = harness.with_root_widget(|host: &mut Host| host.events.clone());
        assert_eq!(events, ["change abc"], "typing continues the held query");

        // A query set from elsewhere posts no change.
        harness.with_root_widget_context(|host: &mut Host, ctx| {
            let bar = host.bar.expect("mounted");
            ctx.with_widget_mut(bar, |bar: &mut SearchBar, ctx| bar.set_query(ctx, "xyz"))
        })?;
        harness.render()?;
        assert!(harness.tbuf().contains_text(" / xyz"));
        let events = harness.with_root_widget(|host: &mut Host| host.events.clone());
        assert_eq!(events, ["change abc"]);
        Ok(())
    }

    #[test]
    fn the_status_shows_at_the_right_and_says_when_nothing_matched() -> Result<()> {
        let mut harness = opened()?;
        let status = |harness: &mut Harness, text: &str, found: bool| -> Result<()> {
            harness.with_root_widget_context(|host: &mut Host, ctx| {
                let bar = host.bar.expect("mounted");
                ctx.with_widget_mut(bar, |bar: &mut SearchBar, ctx| {
                    bar.set_status(ctx, text, found)
                })
            })?;
            harness.render()
        };
        status(&mut harness, "2 of 5", true)?;
        let row = harness.tbuf().lines()[0].clone();
        assert!(row.trim_end().ends_with("2 of 5"), "{row:?}");
        let color_of = |harness: &Harness, text: &str| {
            let style = harness.tbuf().style_of(text);
            style.expect("the status renders").fg
        };
        let found = color_of(&harness, "2 of 5");
        status(&mut harness, "no 9", false)?;
        assert_ne!(
            color_of(&harness, "no 9"),
            found,
            "no match takes its own style"
        );
        harness.canopy.set_screen_size(Size::new(24, 3))?;
        status(&mut harness, "invalid regex", false)?;
        let row = harness.tbuf().lines()[0].clone();
        assert!(row.trim_end().ends_with("invalid regex"), "{row:?}");

        // Closing hides the bar and forgets the query.
        harness.with_root_widget_context(|host: &mut Host, ctx| {
            let bar = host.bar.expect("mounted");
            ctx.with_widget_mut(bar, |bar: &mut SearchBar, ctx| bar.close(ctx))
        })?;
        harness.render()?;
        assert!(!harness.tbuf().contains_text(" / "));
        Ok(())
    }

    #[test]
    fn a_bar_takes_a_callback_before_and_after_it_mounts() -> Result<()> {
        let mut harness = Harness::builder(Host::default())
            .register::<Host>()
            .size(30, 3)
            .build()?;
        harness.render()?;
        let bar = harness.with_root_widget_context(|_: &mut Host, ctx| {
            let bar = ctx.create_detached(SearchBar::new().named("later_bar"))?;
            let changed = Host::callback_changed(ctx);
            let submitted = Host::callback_submitted(ctx);
            ctx.with_widget_mut(bar, |bar: &mut SearchBar, ctx| {
                bar.set_on_change(ctx, changed)?;
                bar.set_on_submit(ctx, submitted)
            })?;
            attach_after_rollback(ctx, bar.into())?;
            ctx.with_widget_mut(bar, |bar: &mut SearchBar, ctx| bar.open(ctx, ""))?;
            Ok(bar)
        })?;
        harness.type_text("x")?;
        harness.key(KeyCode::Enter)?;

        harness.with_root_widget_context(|_: &mut Host, ctx| {
            let changed = Host::callback_changed_again(ctx);
            let cancelled = Host::callback_cancelled(ctx);
            ctx.with_widget_mut(bar, |bar: &mut SearchBar, ctx| {
                bar.set_on_change(ctx, changed)?;
                bar.set_on_cancel(ctx, cancelled)
            })
        })?;
        harness.type_text("y")?;
        harness.key(KeyCode::Esc)?;
        let events = harness.with_root_widget(|host: &mut Host| host.events.clone());
        assert_eq!(events, ["change x", "submit x", "again xy", "cancel"]);
        Ok(())
    }

    #[test]
    fn a_callback_set_in_a_mount_that_rolls_back_is_there_at_the_next_one() -> Result<()> {
        let mut harness = Harness::builder(Host::default())
            .register::<Host>()
            .size(30, 3)
            .build()?;
        harness.render()?;
        harness.with_root_widget_context(|_: &mut Host, ctx| {
            let parent = ctx.node_id();
            let bar = ctx.create_detached(SearchBar::new().named("retried_bar"))?;
            let changed = Host::callback_changed(ctx);
            let failed: Result<()> = ctx.edit_structure(|ctx| {
                ctx.attach(parent, bar)?;
                ctx.with_widget_mut(bar, |bar: &mut SearchBar, ctx| {
                    bar.set_on_change(ctx, changed)
                })?;
                Err(Error::Invalid("the edit fails".into()))
            });
            assert!(failed.is_err());
            ctx.attach(parent, bar)?;
            ctx.with_widget_mut(bar, |bar: &mut SearchBar, ctx| bar.open(ctx, ""))
        })?;
        harness.type_text("x")?;
        let events = harness.with_root_widget(|host: &mut Host| host.events.clone());
        assert_eq!(events, ["change x"]);
        Ok(())
    }

    #[test]
    fn regression_a_bar_that_mounts_again_after_a_rollback_keeps_its_calls() -> Result<()> {
        let mut harness = Harness::builder(Host::default())
            .register::<Host>()
            .size(30, 3)
            .build()?;
        harness.render()?;
        harness.with_root_widget_context(|host: &mut Host, ctx| {
            let bar = ctx.create_detached(
                SearchBar::new()
                    .with_on_change(Host::callback_changed(ctx))
                    .with_on_submit(Host::callback_submitted(ctx))
                    .named("retried_bar"),
            )?;
            attach_after_rollback(ctx, bar.into())?;
            ctx.with_widget_mut(bar, |bar: &mut SearchBar, ctx| bar.open(ctx, ""))?;
            host.bar = Some(bar);
            Ok(())
        })?;
        harness.render()?;
        harness.type_text("x")?;
        harness.key(KeyCode::Enter)?;
        let events = harness.with_root_widget(|host: &mut Host| host.events.clone());
        assert_eq!(events, ["change x", "submit x"], "the second mount posts");
        Ok(())
    }

    #[test]
    fn showing_a_query_leaves_the_keyboard_where_it_is() -> Result<()> {
        let mut harness = Harness::builder(Host::default())
            .register::<Host>()
            .size(30, 3)
            .build()?;
        harness.render()?;
        let shown = harness.with_root_widget_context(|host: &mut Host, ctx| {
            let bar = host.bar.expect("mounted");
            let field = ctx.with_widget_mut(bar, |bar: &mut SearchBar, ctx| {
                bar.show(ctx, "a.c")?;
                bar.field()
            })?;
            Ok(ctx.is_on_focus_path(field))
        })?;
        assert!(!shown, "the field does not take the keyboard");
        harness.render()?;
        assert!(harness.tbuf().contains_text(" / a.c"), "the bar shows");
        Ok(())
    }

    #[test]
    fn a_long_status_leaves_room_for_the_query_in_a_narrow_view() -> Result<()> {
        let mut harness = opened()?;
        harness.with_root_widget_context(|host: &mut Host, ctx| {
            let bar = host.bar.expect("mounted");
            ctx.with_widget_mut(bar, |bar: &mut SearchBar, ctx| {
                bar.set_query(ctx, "abc")?;
                bar.set_status(ctx, "invalid regex", false)
            })
        })?;
        harness.canopy.set_screen_size(Size::new(12, 3))?;
        harness.render()?;
        let row = &harness.tbuf().lines()[0];
        assert!(
            row.contains("/ bc"),
            "the query suffix stays visible: {row:?}"
        );
        assert!(row.contains("in"), "the status stays visible: {row:?}");
        let query = harness.with_root_widget_context(|host: &mut Host, ctx| {
            let bar = host.bar.expect("mounted");
            ctx.with_widget(bar, |bar: &SearchBar| bar.query(ctx))
        })?;
        assert_eq!(query, "abc", "horizontal scrolling keeps the whole query");
        Ok(())
    }
}
