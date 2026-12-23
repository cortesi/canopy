//! A one-row search field, with what the search found beside it.

use canopy::{
    Context, Mount, NodeName, Register, Setup, TypedId, ViewContext, Widget,
    commands::Callback,
    derive_commands,
    error::Result,
    geom::Line,
    layout::{Layout, LayoutOverride},
    render::Render,
    style::WidgetState,
    text,
};

use crate::{
    input::{Input, ValueExposure},
    regex_search::{CompiledQuery, SearchError, SearchQuery},
    view_search::{Keep, SearchStatus, SearchTarget},
};

/// Prompt of a search bar that names none.
const PROMPT: &str = " / ";
/// Label of the field of a search bar that names none.
const LABEL: &str = "Search";
/// Columns of the query that stay in sight beside a long status.
const QUERY_COLUMNS: u32 = 2;
/// The status of a query that is no valid expression, where the reason has no
/// room.
const INVALID: &str = "invalid regex";
/// Share of the bar that the status takes beside the one share of the field,
/// so that it gets all the columns up to its text, and the field the rest.
const STATUS_SHARE: u32 = 65_535;

/// A one-row bar that takes a search query: a prompt, the query field, and on
/// the right what the search found, such as `3 of 12`.
///
/// A bar with a [target](SearchBar::set_target) searches that view, such as an
/// [`Editor`](crate::Editor). It runs the query as a
/// [regular expression](SearchQuery::regex) after each edit, and shows what the
/// target found, or why the query cannot run. Where that reason has no room,
/// a query that is no valid expression reads `invalid regex`.
/// A bar without a target runs no search. Its owner runs the query on
/// what it searches, such as the rows of a list, and says what it found with
/// [`SearchBar::set_status`].
///
/// The bar posts the query after each edit to the callback of
/// [`SearchBar::with_on_change`], and at Enter to the one of
/// [`SearchBar::with_on_submit`]. Esc posts to the one of
/// [`SearchBar::with_on_cancel`].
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
///
/// The bar hears its field through a command of its own, so an application that
/// mounts one registers it. [`Root`](crate::Root) does, for the search of the
/// help.
pub struct SearchBar {
    /// What the bar builds its field from, and the field and the status once
    /// it mounts.
    parts: Mount<FieldSpec, Parts>,
    /// Takes the query after each edit.
    on_change: Option<Callback<String>>,
    /// The view that the bar searches.
    target: Option<SearchTarget>,
}

/// What a search bar builds its query field from.
struct FieldSpec {
    /// Text before the query.
    prompt: String,
    /// Label of the field in semantic snapshots.
    label: String,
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

#[derive_commands]
impl SearchBar {
    /// Construct a closed bar with the prompt ` / `.
    pub fn new() -> Self {
        Self {
            parts: Mount::new(FieldSpec {
                prompt: PROMPT.to_owned(),
                label: LABEL.to_owned(),
                on_submit: None,
                on_cancel: None,
            }),
            on_change: None,
            target: None,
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
    /// [`Input::with_on_change`] does, once the target has searched for it.
    #[must_use]
    pub fn with_on_change(mut self, callback: Callback<String>) -> Self {
        self.set_on_change(callback);
        self
    }

    /// Replace what [`SearchBar::with_on_change`] sets.
    pub fn set_on_change(&mut self, callback: Callback<String>) {
        self.on_change = Some(callback);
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

    /// Search `target` from now on, or nothing, before or after the bar mounts.
    ///
    /// This runs no query, and the matches in the target before stay. Another
    /// target clears the status, which then belongs to the bar, or to the owner
    /// without a target. A target whose node is gone counts as none.
    pub fn set_target(
        &mut self,
        ctx: &mut dyn Context,
        target: Option<SearchTarget>,
    ) -> Result<()> {
        if self.target == target {
            return Ok(());
        }
        self.target = target;
        if self.parts.is_mounted() {
            self.show_search(ctx, SearchStatus::default(), "")?;
        }
        Ok(())
    }

    /// Put `query` in the field, run it on the target as
    /// [`SearchQuery::regex`], and show what it found. This posts nothing, and
    /// leaves the bar open or closed.
    pub fn search(&mut self, ctx: &mut dyn Context, query: &str, keep: Keep) -> Result<()> {
        // The caret stays where it is in a query that is there already.
        if self.query(ctx)? != query {
            self.set_query(ctx, query)?;
        }
        if let Some(target) = self.live_target(ctx)? {
            target.set_search(ctx, SearchQuery::regex(query), keep)?;
        }
        self.refresh(ctx)
    }

    /// Make the match of the target `delta` steps away current, and show its
    /// position. Without a target or a query, this does nothing.
    pub fn search_next(&mut self, ctx: &mut dyn Context, delta: i32) -> Result<()> {
        if self.query(ctx)?.is_empty() {
            return Ok(());
        }
        if let Some(target) = self.live_target(ctx)? {
            target.search_next(ctx, delta)?;
        }
        self.refresh(ctx)
    }

    /// Show what the target has found by now. This searches nothing and moves
    /// nothing, and does nothing without a target.
    ///
    /// An owner calls it when it opens the bar again, changes the content of
    /// the target without a search, or is woken by a target that publishes its
    /// matches later.
    pub fn refresh(&mut self, ctx: &mut dyn Context) -> Result<()> {
        let Some(target) = self.live_target(ctx)? else {
            return Ok(());
        };
        let query = self.query(ctx)?;
        let status = target.search_status(ctx)?;
        self.show_search(ctx, status, &query)
    }

    /// Search for an edited query, and tell the owner.
    /// @param query The query after the edit.
    #[command(hidden)]
    pub fn edited(&mut self, ctx: &mut dyn Context, query: String) -> Result<()> {
        // The bar may have closed since the edit, or its owner may have put
        // another query in the field, which this one must not replace.
        if self.query(ctx)? == query {
            self.search(ctx, &query, Keep::Nothing)?;
        }
        if let Some(callback) = &self.on_change {
            ctx.post(&callback.call(query))?;
        }
        Ok(())
    }

    /// Return the target. One whose node is gone goes, with its status.
    fn live_target(&mut self, ctx: &mut dyn Context) -> Result<Option<SearchTarget>> {
        if self.target.is_some_and(|target| !target.is_live(ctx)) {
            self.set_target(ctx, None)?;
        }
        Ok(self.target)
    }

    /// Show `status`, which a target gives of `query`, or nothing for an empty
    /// query, and mark a query that cannot run.
    fn show_search(&self, ctx: &mut dyn Context, status: SearchStatus, query: &str) -> Result<()> {
        let searching = !query.is_empty();
        let error = status.error.filter(|_| searching);
        let invalid = error.is_some();
        let report = match error {
            Some(reason) => Report {
                // The target gives the reason alone, and can fail for one of
                // its own.
                short: matches!(
                    CompiledQuery::new(&SearchQuery::regex(query)),
                    Err(SearchError::Syntax(_))
                )
                .then_some(INVALID),
                ..Report::new(reason, false)
            },
            None => match (status.count, status.position) {
                _ if !searching || status.pending => Report::new("", true),
                (0, _) => Report::new("no matches", false),
                (1, 0) => Report::new("1 match", true),
                (count, 0) => Report::new(format!("{count} matches"), true),
                (count, position) => Report::new(format!("{position} of {count}"), true),
            },
        };
        ctx.update(self.field()?, |field: &mut Input| {
            field.set_invalid(invalid);
        })?;
        self.report(ctx, report)
    }

    /// Show `report` at the right of the bar.
    fn report(&self, ctx: &mut dyn Context, report: Report) -> Result<()> {
        let status = self.parts.mounted()?.status;
        let width = padded_width(&report.text);
        ctx.set_layout_override(status, LayoutOverride::new().max_width(width))?;
        ctx.update(status, |status: &mut Status| status.0 = report)
    }

    /// Put `query` in the field without posting a change or searching, as an
    /// owner does when the query comes from elsewhere.
    pub fn set_query(&mut self, ctx: &mut dyn Context, query: &str) -> Result<()> {
        ctx.update(self.field()?, |field: &mut Input| field.set_value(query))
    }

    /// Show the bar with `query` in the field, and give the field the
    /// keyboard. An owner that holds a query from an earlier search passes it,
    /// so the operator can refine it. This searches nothing, and the status
    /// stays until the next search, [`SearchBar::refresh`], or
    /// [`SearchBar::set_status`].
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

    /// Hide the bar, and forget its query and its status. The search of its
    /// target ends.
    pub fn close(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.search(ctx, "", Keep::Nothing)?;
        self.set_status(ctx, "", true)?;
        ctx.set_hidden(ctx.node_id(), true)?;
        Ok(())
    }

    /// Show what the search found, such as `3 of 12`. `found` says whether it
    /// found anything, which sets the style of the status. Empty text shows
    /// nothing. The next search of a target replaces it.
    pub fn set_status(
        &mut self,
        ctx: &mut dyn Context,
        text: impl Into<String>,
        found: bool,
    ) -> Result<()> {
        self.report(ctx, Report::new(text, found))
    }
}

impl Register for SearchBar {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()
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
                .with_value_exposure(ValueExposure::Public)
                .with_on_change(Self::callback_edited(ctx));
            if let Some(callback) = &spec.on_submit {
                field.set_on_submit(callback.clone());
            }
            if let Some(callback) = &spec.on_cancel {
                field.set_on_cancel(callback.clone());
            }
            let field = ctx.add_child(node, field)?;
            // Reserve the prompt, the first cells of the query, and the caret
            // before the status takes the remainder.
            let reserved = text::width(&spec.prompt).saturating_add(QUERY_COLUMNS + 1);
            ctx.set_layout_override(field, LayoutOverride::new().min_width(reserved))?;
            let status = ctx.add_child(node, Status(Report::new("", true)))?;
            ctx.set_layout_override(status, LayoutOverride::new().max_width(0))?;
            ctx.set_hidden(node, true)?;
            Ok(Parts { field, status })
        })
    }

    fn on_unmount(&mut self, _ctx: &mut dyn Context) {
        self.parts.unmount();
    }
}

/// What a search found, at the right of a search bar.
pub struct Status(Report);

/// The text of a status.
struct Report {
    /// The text.
    text: String,
    /// Whether the search found anything.
    found: bool,
    /// The text to show where the full one has no room.
    short: Option<&'static str>,
}

impl Report {
    /// Construct a report with no short form.
    fn new(text: impl Into<String>, found: bool) -> Self {
        Self {
            text: text.into(),
            found,
            short: None,
        }
    }
}

/// Return the columns that `text` takes in the status, with a blank on each
/// side, or none for no text.
fn padded_width(text: &str) -> u32 {
    match text::width(text) {
        0 => 0,
        width => width.saturating_add(2),
    }
}

impl Widget for Status {
    fn layout(&self) -> Layout {
        Layout::column()
            .flex_horizontal(STATUS_SHARE)
            .fixed_height(1)
    }

    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let area = ctx.view().outer_rect_local();
        let Self(report) = self;
        if area.w == 0 || report.text.is_empty() {
            return Ok(());
        }
        let shown = match report.short {
            Some(short) if area.w < padded_width(&report.text) => short,
            _ => &report.text,
        };
        let shown = text::truncate_end(shown, area.w.saturating_sub(2) as usize);
        let style = if report.found {
            "status"
        } else {
            "status/none"
        };
        // A short text keeps to the right.
        let width = padded_width(&shown).min(area.w);
        let line = Line::new(area.w - width, 0, width);
        render.text(style, line, &format!(" {shown} "))
    }

    fn name(&self) -> NodeName {
        NodeName::new("search_status")
    }
}

#[cfg(test)]
mod tests {
    use canopy::{
        error::Error, geom::Size, input::key::KeyCode, layout::Direction, testing::harness::Harness,
    };

    use super::*;
    use crate::{
        Editor,
        editor::{EditorConfig, Interaction},
        regex_search::QUERY_LIMIT,
        remount_test_support::attach_after_rollback,
        view_search::Searchable,
    };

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
            SearchBar::register(setup)?;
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
                bar.set_on_change(changed);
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
                bar.set_on_change(changed);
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
                ctx.update(bar, |bar: &mut SearchBar| bar.set_on_change(changed))?;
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

    /// A host whose bar searches an editor.
    #[derive(Default)]
    struct Searcher {
        /// The bar and the editor, after the host mounts.
        parts: Option<(TypedId<SearchBar>, TypedId<Editor>)>,
        /// Each query, with the matches that the editor showed as it came.
        events: Vec<(String, usize)>,
    }

    #[derive_commands]
    impl Searcher {
        /// Records one query.
        /// @param query The query.
        #[command]
        fn changed(&mut self, ctx: &dyn ViewContext, query: String) -> Result<()> {
            let (_, editor) = self.parts.expect("mounted");
            let found = ctx.with_widget(editor, |editor: &Editor| Ok(editor.search_matches()))?;
            self.events.push((query, found));
            Ok(())
        }
    }

    impl Widget for Searcher {
        fn layout(&self) -> Layout {
            Layout::fill().direction(Direction::Column)
        }

        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            let config = EditorConfig::new().with_interaction(Interaction::Display);
            let text = "one\ntwo one\nthree\none";
            let editor = ctx.add_child(ctx.node_id(), Editor::new(text, config))?;
            let bar = SearchBar::new().with_on_change(Self::callback_changed(ctx));
            let bar = ctx.add_child(ctx.node_id(), bar)?;
            ctx.with_widget_mut(bar, |bar: &mut SearchBar, ctx| {
                bar.set_target(ctx, Some(SearchTarget::new(editor)))
            })?;
            self.parts = Some((bar, editor));
            Ok(())
        }
    }

    impl Register for Searcher {
        fn register(setup: &mut Setup) -> Result<()> {
            SearchBar::register(setup)?;
            Editor::register(setup)?;
            setup.add_commands::<Self>()
        }
    }

    /// Runs `f` on the bar of a [`Searcher`], and renders.
    fn on_bar<R>(
        harness: &mut Harness,
        f: impl FnOnce(&mut SearchBar, &mut dyn Context) -> Result<R>,
    ) -> Result<R> {
        let result = harness.with_root_widget_context(|host: &mut Searcher, ctx| {
            let (bar, _) = host.parts.expect("mounted");
            ctx.with_widget_mut(bar, f)
        })?;
        harness.render()?;
        Ok(result)
    }

    /// Runs `f` on the editor of a [`Searcher`], and renders.
    fn on_editor<R>(
        harness: &mut Harness,
        f: impl FnOnce(&mut Editor, &mut dyn Context) -> Result<R>,
    ) -> Result<R> {
        let result = harness.with_root_widget_context(|host: &mut Searcher, ctx| {
            let (_, editor) = host.parts.expect("mounted");
            ctx.with_widget_mut(editor, f)
        })?;
        harness.render()?;
        Ok(result)
    }

    /// Returns the status that a bar shows, whether the search found anything,
    /// and whether the field is marked invalid.
    fn shown(harness: &mut Harness) -> Result<(String, bool, bool)> {
        on_bar(harness, |bar, ctx| {
            let parts = bar.parts.mounted()?;
            let invalid = ctx.with_widget(parts.field, |field: &Input| Ok(field.is_invalid()))?;
            ctx.with_widget(parts.status, |status: &Status| {
                Ok((status.0.text.clone(), status.0.found, invalid))
            })
        })
    }

    /// Builds a [`Searcher`] with its bar open.
    fn searching() -> Result<Harness> {
        let mut harness = Harness::builder(Searcher::default())
            .register::<Searcher>()
            .size(40, 6)
            .build()?;
        harness.render()?;
        on_bar(&mut harness, |bar, ctx| bar.open(ctx, ""))?;
        Ok(harness)
    }

    #[test]
    fn typing_searches_the_target_and_then_tells_the_owner() -> Result<()> {
        let mut harness = searching()?;
        harness.type_text("oN")?;
        harness.key(KeyCode::Backspace)?;
        harness.type_text("n")?;
        harness.render()?;
        let events = harness.with_root_widget(|host: &mut Searcher| host.events.clone());
        let expected = [("o", 4), ("oN", 0), ("o", 4), ("on", 3)];
        assert_eq!(
            events,
            expected.map(|(query, found)| (query.to_owned(), found)),
            "the owner hears of a query that the target shows"
        );
        assert_eq!(shown(&mut harness)?, ("1 of 3".into(), true, false));
        assert!(harness.tbuf().contains_text("1 of 3"));
        Ok(())
    }

    #[test]
    fn the_status_says_what_the_target_found() -> Result<()> {
        let mut harness = searching()?;
        for (query, keep, text, found, invalid) in [
            ("one", Keep::Nothing, "1 of 3", true, false),
            ("(", Keep::Nothing, "unclosed group", false, true),
            ("one", Keep::Place, "3 matches", true, false),
            ("three", Keep::Place, "1 match", true, false),
            ("three", Keep::Nothing, "1 of 1", true, false),
            ("four", Keep::Nothing, "no matches", false, false),
            ("(", Keep::Nothing, "unclosed group", false, true),
            ("", Keep::Nothing, "", true, false),
        ] {
            on_bar(&mut harness, |bar, ctx| bar.search(ctx, query, keep))?;
            let expected = (text.to_owned(), found, invalid);
            assert_eq!(shown(&mut harness)?, expected, "{query:?} with {keep:?}");
        }
        let events = harness.with_root_widget(|host: &mut Searcher| host.events.clone());
        assert_eq!(events, [], "a search that the owner runs posts nothing");
        Ok(())
    }

    /// Runs `query` in a bar `width` columns wide, and returns its row.
    fn row_of(width: u32, query: &str) -> Result<String> {
        let mut harness = searching()?;
        harness.canopy.set_screen_size(Size::new(width, 6))?;
        on_bar(&mut harness, |bar, ctx| {
            bar.search(ctx, query, Keep::Nothing)
        })?;
        let rows = harness.tbuf().lines();
        let row = rows.iter().find(|row| row.starts_with(" / "));
        Ok(row.expect("the bar shows").trim_end().to_owned())
    }

    #[test]
    fn the_status_says_why_a_query_cannot_run() -> Result<()> {
        // Regression: each query that could not run read `invalid regex`,
        // also a valid one that is too long.
        assert_eq!(row_of(40, "(")?, format!(" / ({:>35}", "unclosed group"));
        let long = "a".repeat(QUERY_LIMIT + 1);
        let reason = "the query is longer than 4096 bytes";
        assert!(row_of(60, &long)?.ends_with(reason));
        Ok(())
    }

    #[test]
    fn a_reason_with_no_room_gives_way_to_the_query() -> Result<()> {
        // The prompt, two columns of the query, the caret, and the reason with
        // a blank on each side take 22 columns.
        assert_eq!(row_of(22, "(")?, " / (   unclosed group");
        assert_eq!(row_of(22, "abc(")?, " / c(  unclosed group");
        assert_eq!(row_of(21, "(")?, " / (   invalid regex");
        assert_eq!(row_of(20, "(")?, " / (   invalid re …");
        // No expression is at fault here, so the reason shows as far as it
        // fits.
        let long = "a".repeat(QUERY_LIMIT + 1);
        let row = row_of(40, &long)?;
        assert!(row.contains(" the query is longer than"), "{row:?}");
        assert!(row.ends_with('…'), "{row:?}");
        Ok(())
    }

    #[test]
    fn the_bar_steps_and_follows_the_target() -> Result<()> {
        let mut harness = searching()?;
        on_bar(&mut harness, |bar, ctx| bar.search_next(ctx, 1))?;
        assert_eq!(shown(&mut harness)?.0, "", "no query, no step");
        on_bar(&mut harness, |bar, ctx| {
            bar.search(ctx, "one", Keep::Nothing)?;
            bar.search_next(ctx, -1)
        })?;
        assert_eq!(shown(&mut harness)?.0, "3 of 3");

        // The bar reads the target again only when it is asked to.
        on_editor(&mut harness, |editor, ctx| editor.search_next(ctx, 2))?;
        assert_eq!(shown(&mut harness)?.0, "3 of 3");
        on_bar(&mut harness, SearchBar::refresh)?;
        assert_eq!(shown(&mut harness)?.0, "2 of 3");

        // An error outlives the text that it was found in.
        on_bar(&mut harness, |bar, ctx| bar.search(ctx, "(", Keep::Nothing))?;
        on_editor(&mut harness, |editor, _| {
            editor.set_text("one");
            Ok(())
        })?;
        on_bar(&mut harness, SearchBar::refresh)?;
        assert_eq!(shown(&mut harness)?.0, "unclosed group");
        Ok(())
    }

    #[test]
    fn a_search_of_the_same_query_leaves_the_caret() -> Result<()> {
        let mut harness = searching()?;
        harness.type_text("oe")?;
        harness.key(KeyCode::Left)?;
        harness.type_text("n")?;
        on_bar(&mut harness, |bar, ctx| {
            let query = bar.query(ctx)?;
            bar.search(ctx, &query, Keep::Place)
        })?;
        harness.type_text(".")?;
        let query = on_bar(&mut harness, |bar, ctx| bar.query(ctx))?;
        assert_eq!(query, "on.e");
        Ok(())
    }

    #[test]
    fn closing_the_bar_ends_the_search_of_its_target() -> Result<()> {
        for query in ["one", "("] {
            let mut harness = searching()?;
            harness.type_text(query)?;
            on_bar(&mut harness, SearchBar::close)?;
            assert_eq!(shown(&mut harness)?, (String::new(), true, false));
            let status = on_editor(&mut harness, |editor, _| Ok(editor.search_status()))?;
            assert_eq!(status, SearchStatus::default(), "{query}");
        }
        Ok(())
    }

    #[test]
    fn an_edit_that_the_owner_has_replaced_searches_nothing() -> Result<()> {
        let mut harness = searching()?;
        let status = harness.with_root_widget_context(|host: &mut Searcher, ctx| {
            let (bar, editor) = host.parts.expect("mounted");
            ctx.with_widget_mut(bar, |bar: &mut SearchBar, ctx| {
                bar.search(ctx, "one", Keep::Nothing)?;
                bar.close(ctx)?;
                // The post of an edit that came before the bar closed.
                bar.edited(ctx, "one".to_owned())
            })?;
            ctx.with_widget(editor, |editor: &Editor| Ok(editor.search_status()))
        })?;
        assert_eq!(status, SearchStatus::default());
        Ok(())
    }

    #[test]
    fn another_target_clears_the_status_and_a_lost_one_counts_as_none() -> Result<()> {
        let mut harness = searching()?;
        on_bar(&mut harness, |bar, ctx| bar.search(ctx, "(", Keep::Nothing))?;
        assert!(shown(&mut harness)?.2);
        let target = on_bar(&mut harness, |bar, ctx| {
            let target = bar.target;
            bar.set_target(ctx, None)?;
            Ok(target)
        })?;
        assert_eq!(shown(&mut harness)?, (String::new(), true, false));

        // Without a target the status is the owner's.
        on_bar(&mut harness, |bar, ctx| {
            bar.set_status(ctx, "of the owner", true)?;
            bar.search(ctx, "one", Keep::Nothing)?;
            bar.search_next(ctx, 1)?;
            bar.refresh(ctx)
        })?;
        assert_eq!(shown(&mut harness)?.0, "of the owner");

        on_bar(&mut harness, |bar, ctx| {
            bar.set_target(ctx, target)?;
            bar.refresh(ctx)
        })?;
        assert_eq!(shown(&mut harness)?.0, "unclosed group");
        harness.with_root_widget_context(|host: &mut Searcher, ctx| {
            let (_, editor) = host.parts.expect("mounted");
            ctx.remove_subtree(editor)
        })?;
        on_bar(&mut harness, SearchBar::refresh)?;
        assert_eq!(shown(&mut harness)?, (String::new(), true, false));
        on_bar(&mut harness, |bar, ctx| {
            bar.search(ctx, "one", Keep::Nothing)?;
            bar.search_next(ctx, 1)?;
            bar.close(ctx)
        })
    }

    #[test]
    fn a_bar_that_mounts_again_searches_its_target() -> Result<()> {
        let mut harness = searching()?;
        harness.with_root_widget_context(|host: &mut Searcher, ctx| {
            let (_, editor) = host.parts.expect("mounted");
            let bar = ctx.create_detached(SearchBar::new())?;
            ctx.with_widget_mut(bar, |bar: &mut SearchBar, ctx| {
                bar.set_target(ctx, Some(SearchTarget::new(editor)))
            })?;
            attach_after_rollback(ctx, bar.into())?;
            ctx.with_widget_mut(bar, |bar: &mut SearchBar, ctx| bar.open(ctx, ""))?;
            host.parts = Some((bar, editor));
            Ok(())
        })?;
        harness.type_text("one")?;
        assert_eq!(shown(&mut harness)?.0, "1 of 3");
        Ok(())
    }
}
