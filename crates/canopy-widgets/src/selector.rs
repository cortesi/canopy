//! Selector widget for choosing one value from a visible list.

use std::{rc::Rc, time::Duration};

use canopy::{
    Context, EventOutcome, Register, Setup, ViewContext, Widget,
    commands::{Callback, CommandStatus, ToArgValue},
    derive_commands,
    error::Result,
    geom::{Point, Rect, Size},
    icon::Icon,
    input::{Event, Intent},
    layout::{CanvasContext, MeasureConstraints, Measurement, ScrollOp},
    render::Render,
    runtime::WidgetSemantics,
    style::roles,
    text::{self, Span, SpanLine, Truncate},
};

use crate::{
    label::{self, ItemLabel},
    rows::{Row, Rows, is_primary_click},
};

/// The glyphs a selector draws before an unchosen and the chosen item.
const CHOICE_GLYPHS: (&str, &str) = ("( ) ", "(•) ");

/// Default bindings exposed through `selector.default_bindings()`.
const DEFAULT_BINDINGS: &str = r#"
canopy.keymap({
    path = "**/selector/**/",
    {
        key = { "Enter", "Space" },
        description = "Choose the selected item",
        action = command.selector.choose(),
    },
})
"#;

/// A single-choice widget that shows every item.
///
/// The selection is the cursor that navigation moves; [`Selector::choose`]
/// makes the selected item the choice. A click on a row takes the focus,
/// selects the row, and chooses it. The selector consumes every press of the
/// left button on it, so no mouse binding acts on the click again. A host that
/// acts on a choice sets [`Selector::with_on_choose`].
///
/// Navigation scrolls the selected row into view after layout, and the row
/// stays in view when the view gets shorter. A label too wide for the view is
/// cut. A host that changes its item set calls [`Selector::set_items`], which
/// reinstalls both the items and the choice.
///
/// `selector.default_bindings()` binds Enter and Space to the choice, and
/// `nav.default_bindings()` binds the keys that move the selection.
pub struct Selector<T>
where
    T: ItemLabel,
{
    /// Available items, which a dropdown shares with its popup.
    items: Rc<[T]>,
    /// A row for each item, with the item's key.
    rows: Rows<String>,
    /// The chosen index, if any.
    chosen: Option<usize>,
    /// Optional semantic label.
    label: Option<String>,
    /// Glyphs drawn before an unchosen and the chosen item.
    glyphs: (&'static str, &'static str),
    /// Takes the key of a chosen item.
    on_choose: Option<Callback<String>>,
}

#[derive_commands]
impl<T> Selector<T>
where
    T: ItemLabel + 'static,
{
    /// Create a new selector with the given items and no choice.
    pub fn new(items: Vec<T>) -> Self {
        Self::shared(items.into())
    }

    /// Create a new selector of items that its host holds too, with no choice.
    pub(crate) fn shared(items: Rc<[T]>) -> Self {
        let mut selector = Self {
            items: Rc::new([]),
            rows: Rows::new(),
            chosen: None,
            label: None,
            glyphs: CHOICE_GLYPHS,
            on_choose: None,
        };
        selector.set_shared(items, None);
        selector
    }

    /// Set the semantic label.
    #[must_use]
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Start with `index` chosen and selected; an out-of-range index is
    /// ignored.
    #[must_use]
    pub fn with_chosen(mut self, index: usize) -> Self {
        if self.rows.select_row(index) {
            self.chosen = Some(index);
        }
        self
    }

    /// Replace the choice glyphs, unchosen first.
    #[must_use]
    pub fn with_glyphs(mut self, unchosen: &'static str, chosen: &'static str) -> Self {
        self.glyphs = (unchosen, chosen);
        self
    }

    /// Post the key of an item to `callback` each time a click or
    /// [`Selector::choose`] chooses it, also when it was the choice already.
    ///
    /// The key is that of [`ItemLabel::key`]. A host that needs more than the
    /// key drops it with [`Callback::without_value`], and reads
    /// [`Selector::chosen`].
    #[must_use]
    pub fn with_on_choose(mut self, callback: Callback<String>) -> Self {
        self.set_on_choose(callback);
        self
    }

    /// Replace what [`Selector::with_on_choose`] sets.
    pub fn set_on_choose(&mut self, callback: Callback<String>) {
        self.on_choose = Some(callback);
    }

    /// Replace the items and the chosen index, in place. This posts nothing.
    ///
    /// A choice outside the new items is dropped. The selection moves to the
    /// choice, or to the first item without one.
    pub fn set_items(&mut self, items: Vec<T>, chosen: Option<usize>) {
        self.set_shared(items.into(), chosen);
    }

    /// Replace the items and the choice as [`Selector::set_items`] does, and
    /// scroll from the top only as far as the selection needs.
    pub(crate) fn show(&mut self, c: &mut dyn Context, items: Rc<[T]>, chosen: Option<usize>) {
        self.set_shared(items, chosen);
        c.scroll(ScrollOp::To(Point::ZERO));
        self.rows.reveal(c);
    }

    /// Replace the items and the choice, as [`Selector::set_items`] says.
    fn set_shared(&mut self, items: Rc<[T]>, chosen: Option<usize>) {
        self.rows = Rows::new();
        self.rows.set(items.iter().map(|item| Row::new(item.key())));
        self.chosen = chosen.filter(|&index| self.rows.select_row(index));
        self.items = items;
    }

    /// Return the index of the selected item, or `None` without items.
    #[must_use]
    pub fn selected_index(&self) -> Option<usize> {
        self.rows.selected_row()
    }

    /// Return the chosen index.
    #[must_use]
    pub fn chosen_index(&self) -> Option<usize> {
        self.chosen
    }

    /// Return the chosen item.
    #[must_use]
    pub fn chosen(&self) -> Option<&T> {
        self.chosen.and_then(|index| self.items.get(index))
    }

    /// Make the selected item the choice, and post its key to the host of the
    /// selector.
    #[command(enabled = "choose_status")]
    pub fn choose(&mut self, c: &mut dyn Context) -> Result<()> {
        let Some(key) = self.rows.selected() else {
            return Ok(());
        };
        self.chosen = self.rows.selected_row();
        match &self.on_choose {
            Some(callback) => c.post(&callback.call(key.clone())),
            None => Ok(()),
        }
    }

    /// Report that a selector without items has nothing to choose.
    fn choose_status(&self, _ctx: &dyn ViewContext) -> Result<CommandStatus> {
        Ok(if self.rows.is_empty() {
            CommandStatus::Disabled("no row is selected".into())
        } else {
            CommandStatus::Enabled
        })
    }

    /// Move the selection by a signed offset.
    #[command]
    pub fn select_by(&mut self, c: &mut dyn Context, delta: i32) -> Result<()> {
        self.rows.select_by(c, delta);
        Ok(())
    }

    /// Select the first item.
    #[command]
    pub fn select_first(&mut self, c: &mut dyn Context) -> Result<()> {
        self.rows.select_first(c);
        Ok(())
    }

    /// Select the last item.
    #[command]
    pub fn select_last(&mut self, c: &mut dyn Context) -> Result<()> {
        self.rows.select_last(c);
        Ok(())
    }

    /// Move the selection by whole pages.
    /// @param delta Negative values move up; positive values move down.
    #[command]
    pub fn page(&mut self, c: &mut dyn Context, delta: i32) -> Result<()> {
        self.rows.page(c, delta);
        Ok(())
    }

    /// Return the unclamped size that shows every item whole.
    ///
    /// Every row reserves the wider choice glyph, so choosing an item never
    /// changes the width.
    fn content_size(&self) -> Size {
        let glyph_width = text::width(self.glyphs.0).max(text::width(self.glyphs.1));
        let width = glyph_width.saturating_add(label::widest(&self.items));
        Size::new(width, self.rows.height())
    }
}

impl<T> Register for Selector<T>
where
    T: ItemLabel + 'static,
{
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        setup.register_default_bindings("selector", DEFAULT_BINDINGS)
    }
}

impl<T> Widget for Selector<T>
where
    T: ItemLabel + 'static,
{
    fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        let Event::Mouse(mouse) = event else {
            return Ok(EventOutcome::Ignore);
        };
        if self.rows.press(ctx, mouse).is_some() {
            ctx.set_focus(ctx.node_id())?;
            self.choose(ctx)?;
        }
        Ok(EventOutcome::from_handled(is_primary_click(*mouse)))
    }

    fn accepts_intent(&self, intent: Intent, _ctx: &dyn ViewContext) -> bool {
        intent.nav().is_some_and(|nav| self.rows.accepts(nav))
    }

    fn on_intent(&mut self, intent: Intent, ctx: &mut dyn Context) -> Result<()> {
        if let Some(nav) = intent.nav() {
            self.rows.navigate(ctx, nav);
        }
        Ok(())
    }

    fn semantics(&self, _ctx: &dyn ViewContext) -> Result<WidgetSemantics> {
        Ok(WidgetSemantics {
            role: Some("selector".into()),
            label: self.label.clone(),
            value: self.chosen().map(|item| item.label().to_owned()),
            selected_keys: Vec::from_iter(self.rows.selected().cloned().map(String::to_arg_value)),
            checked_keys: Vec::from_iter(self.chosen().map(|item| item.key().to_arg_value())),
            ..WidgetSemantics::default()
        })
    }

    fn render(&mut self, rndr: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        rndr.push_layer("selector");
        for visible in self.rows.visible(&ctx.view()) {
            let chosen = self.chosen == Some(visible.row);
            let state = if visible.selected {
                Some(roles::selection(ctx.is_focused()))
            } else {
                chosen.then_some("chosen")
            };
            let row_style = match state {
                Some(state) => state,
                None if self.items[visible.row].muted() => "muted",
                None => roles::TEXT,
            };
            let lead_text = if chosen { self.glyphs.1 } else { self.glyphs.0 };
            let lead = if rndr.icons_active() && self.glyphs == CHOICE_GLYPHS {
                let (icon_name, fallback) = if chosen {
                    ("circle-dot", "◉ ")
                } else {
                    ("circle", "○ ")
                };
                SpanLine::from([
                    Span::new(row_style, " "),
                    Span::icon(row_style, Icon::new(icon_name), fallback),
                    Span::new(row_style, " "),
                ])
            } else if rndr.icons_active() && chosen && lead_text == "✓ " {
                SpanLine::from(Span::icon(row_style, Icon::new("check"), "✓ "))
            } else {
                SpanLine::from(Span::new(row_style, lead_text))
            };
            label::paint_with_lead(
                rndr,
                visible.area.line(0),
                state,
                &lead,
                &self.items[visible.row],
                0,
                Truncate::End,
            )?;
        }
        Ok(())
    }

    fn measure(&self, c: MeasureConstraints) -> Measurement {
        c.clamp(self.content_size())
    }

    fn canvas(&self, view: Size, _ctx: &CanvasContext) -> Size {
        // Rows are cut to the view rather than scrolled sideways, so only
        // their count can exceed it.
        Size::new(view.w, self.rows.height())
    }

    fn reveal_anchor(&self, content: Size) -> Option<Rect> {
        self.rows.anchor(content)
    }

    fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
        ctx.observe_layout(ctx.node_id())
    }

    fn poll(&mut self, ctx: &mut dyn Context) -> Result<Option<Duration>> {
        self.rows.keep_in_view(ctx);
        Ok(None)
    }

    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use canopy::{
        CanopyBuilder, TypedId,
        geom::PointI32,
        input::{key, mouse},
        layout::{Direction, Layout, LayoutOverride},
        testing::harness::Harness,
    };

    use super::*;
    use crate::semantics_test_support::{Place, places, published};

    /// Three string items.
    fn items() -> Vec<String> {
        ["Option 1", "Option 2", "Option 3"]
            .map(String::from)
            .to_vec()
    }

    #[test]
    fn a_new_selector_selects_the_first_item_and_chooses_nothing() {
        let selector = Selector::new(items());
        assert_eq!(selector.selected_index(), Some(0));
        assert_eq!(selector.chosen_index(), None);
    }

    #[test]
    fn choose_takes_the_selection_and_replaces_the_choice() -> Result<()> {
        let mut selector = Selector::new(items());
        CanopyBuilder::new().build()?.with_root_context(|ctx| {
            selector.choose(ctx)?;
            assert_eq!(selector.chosen_index(), Some(0));
            selector.select_by(ctx, 2)?;
            assert_eq!(selector.chosen_index(), Some(0), "moving never chooses");
            selector.choose(ctx)?;
            assert_eq!(selector.chosen(), Some(&"Option 3".to_string()));
            selector.select_by(ctx, 99)?;
            assert_eq!(selector.selected_index(), Some(2));
            selector.select_by(ctx, -99)?;
            assert_eq!(selector.selected_index(), Some(0));
            assert_eq!(selector.chosen_index(), Some(2));
            Ok(())
        })
    }

    /// Holds two selectors, and records what the first one posts.
    #[derive(Default)]
    struct Host {
        /// Key of each choice.
        chosen: Vec<String>,
        /// Keys that the second command took.
        replaced: Vec<String>,
        /// How often a mouse binding on a selector ran.
        clicks: usize,
    }

    #[derive_commands]
    impl Host {
        #[command]
        fn choose(&mut self, key: String) {
            self.chosen.push(key);
        }

        #[command]
        fn replaced(&mut self, key: String) {
            self.replaced.push(key);
        }

        #[command]
        fn click(&mut self) {
            self.clicks += 1;
        }
    }

    impl Widget for Host {
        fn layout(&self) -> Layout {
            Layout::fill().direction(Direction::Column)
        }

        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            let first = Selector::new(items()).with_on_choose(Self::callback_choose(ctx));
            let second = Selector::new(vec!["Beside".to_owned()]);
            for selector in [first, second] {
                let selector = ctx.add_child(ctx.node_id(), selector)?;
                let row = LayoutOverride::new().flex_horizontal(1).fixed_height(4);
                ctx.set_layout_override(selector, row)?;
            }
            Ok(())
        }
    }

    /// Return a host, rendered once, and its two selectors.
    fn hosting() -> Result<(Harness, [TypedId<Selector<String>>; 2])> {
        let mut harness = Harness::builder(Host::default())
            .configure(|setup| setup.add_commands::<Host>())
            .register::<Selector<String>>()
            .script(
                "clicks",
                r#"canopy.bind({
                    path = "selector",
                    mouse = { "LeftDown", "RightDown" },
                    description = "Click",
                    action = command.host.click(),
                })"#,
            )
            .size(20, 8)
            .build()?;
        harness.render()?;
        let selectors: Vec<_> = harness.canopy.with_root_view(|ctx| {
            let selectors = ctx.descendants::<Selector<String>>(ctx.root_id());
            selectors.collect()
        });
        let selectors = selectors.try_into().expect("two selectors");
        Ok((harness, selectors))
    }

    #[test]
    fn a_click_chooses_once_and_reaches_no_binding() -> Result<()> {
        let (mut harness, [first, second]) = hosting()?;
        harness
            .canopy
            .with_root_context(|ctx| ctx.set_focus(second).map(drop))?;
        harness.click_text("Option 2")?;
        let focused = harness.canopy.with_root_view(|ctx| ctx.focused_node());
        assert_eq!(focused, Some(first.into()), "a click takes the focus");
        harness.click_text("Option 2")?;
        harness.with_root_widget(|host: &mut Host| {
            assert_eq!(host.chosen, ["Option 2", "Option 2"], "one for each click");
        });

        // The last line of the selector shows no item.
        let mut below = mouse::MouseEvent {
            offset: None,
            action: mouse::Action::Down,
            button: mouse::Button::Left,
            modifiers: key::Empty,
            location: PointI32 { x: 0, y: 3 },
        };
        harness.mouse(below)?;
        harness.with_root_widget(|host: &mut Host| {
            assert_eq!(host.chosen.len(), 2, "no item is there");
            assert_eq!(host.clicks, 0, "the selector consumes each left press");
        });
        below.button = mouse::Button::Right;
        harness.mouse(below)?;
        harness.with_root_widget(|host: &mut Host| {
            assert_eq!(host.clicks, 1, "another button is left to the bindings");
        });
        assert!(harness.canopy.notices().is_empty());
        Ok(())
    }

    #[test]
    fn a_selector_posts_for_its_command_and_not_for_its_host() -> Result<()> {
        let (mut harness, [first, _]) = hosting()?;
        harness.with_root_widget_context(|_: &mut Host, ctx| {
            ctx.with_widget_mut(first, |selector: &mut Selector<String>, ctx| {
                selector.set_items(items(), Some(1));
                selector.select_by(ctx, 1)
            })
        })?;
        harness.with_root_widget(|host: &mut Host| {
            assert!(host.chosen.is_empty(), "the host changed the selector");
        });
        let choose = |harness: &mut Harness| {
            harness.canopy.with_context(first, |ctx| {
                ctx.with_widget_mut(first, |selector: &mut Selector<String>, ctx| {
                    selector.choose(ctx)
                })
            })
        };
        choose(&mut harness)?;
        choose(&mut harness)?;
        harness.with_root_widget_context(|host: &mut Host, ctx| {
            assert_eq!(host.chosen, ["Option 3", "Option 3"]);
            let replaced = Host::callback_replaced(ctx);
            ctx.update(first, |selector: &mut Selector<String>| {
                selector.set_on_choose(replaced);
            })
        })?;
        choose(&mut harness)?;
        harness.with_widget(first, |selector: &mut Selector<String>| {
            selector.set_items(Vec::new(), None);
        });
        choose(&mut harness)?;
        harness.with_root_widget(|host: &mut Host| {
            assert_eq!(host.chosen.len(), 2, "a new callback replaces the old one");
            assert_eq!(host.replaced, ["Option 3"], "no items, no event");
        });
        Ok(())
    }

    #[test]
    fn a_selector_that_gets_shorter_shows_its_selection() -> Result<()> {
        let items = (0..9).map(|item| format!("item {item}")).collect();
        let mut harness = Harness::builder(Selector::<String>::new(items))
            .size(12, 6)
            .build()?;
        harness.render()?;
        harness.with_root_widget_context(|selector: &mut Selector<String>, ctx| {
            selector.select_by(ctx, 5)
        })?;
        harness.render()?;
        harness.canopy.set_screen_size(Size::new(12, 3))?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("item 5"));
        Ok(())
    }

    #[test]
    fn new_items_stay_where_the_user_scrolled() -> Result<()> {
        let items = || (0..9).map(|item| format!("item {item}")).collect();
        let mut harness = Harness::builder(Selector::<String>::new(items()))
            .size(12, 6)
            .build()?;
        harness.render()?;
        harness.with_root_widget_context(|selector: &mut Selector<String>, ctx| {
            selector.set_items(items(), None);
            ctx.scroll(ScrollOp::Bottom);
            Ok(())
        })?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("item 8"));
        harness.canopy.set_screen_size(Size::new(12, 3))?;
        harness.render()?;
        assert!(!harness.tbuf().contains_text("item 0"));
        Ok(())
    }

    #[test]
    fn content_width_measures_the_choice_glyphs() {
        let items = || vec!["ab".to_string(), "abcd".to_string()];
        assert_eq!(Selector::new(items()).content_size(), Size::new(8, 2));
        assert_eq!(
            Selector::new(items()).with_glyphs("", "✓ ").content_size(),
            Size::new(6, 2),
            "the wider glyph sets the width"
        );
        assert_eq!(
            Selector::new(items())
                .with_glyphs("【 】", "【x】")
                .content_size(),
            Size::new(9, 2),
            "wide glyphs count their display columns"
        );
        assert_eq!(
            Selector::new(vec!["日本".to_string()]).content_size(),
            Size::new(8, 1),
            "labels count display columns"
        );
    }

    #[test]
    fn show_replaces_items_and_the_choice() {
        let mut selector = Selector::new(vec!["a".to_string(), "b".to_string()]);
        selector.set_items(
            vec!["x".to_string(), "y".to_string(), "z".to_string()],
            Some(2),
        );
        assert_eq!(selector.chosen_index(), Some(2));
        assert_eq!(
            selector.selected_index(),
            Some(2),
            "the selection starts on the choice"
        );
        selector.set_items(vec!["x".to_string()], Some(9));
        assert_eq!(
            selector.chosen_index(),
            None,
            "an out-of-range choice drops"
        );
        assert_eq!(selector.selected_index(), Some(0));
    }

    #[test]
    fn glyphs_and_semantics_report_the_choice() -> Result<()> {
        let mut selector = Selector::new(vec!["Size".to_string(), "Modified".to_string()])
            .with_label("Sort")
            .with_glyphs("· ", "✓ ");
        assert_eq!(selector.glyphs, ("· ", "✓ "));
        selector.set_items(vec!["Size".to_string(), "Modified".to_string()], Some(1));
        let semantics = CanopyBuilder::new()
            .build()?
            .with_root_view(|ctx| selector.semantics(ctx))?;
        assert_eq!(semantics.role.as_deref(), Some("selector"));
        assert_eq!(semantics.label.as_deref(), Some("Sort"));
        assert_eq!(semantics.value.as_deref(), Some("Modified"));
        Ok(())
    }

    #[test]
    fn a_frame_names_the_selection_and_the_choice_by_their_keys() -> Result<()> {
        let items = places(&[(1, "north"), (2, "south")]);
        let selector = Selector::new(items).with_label("Side");
        let mut harness = Harness::builder(selector).size(20, 4).build()?;
        let empty = WidgetSemantics {
            role: Some("selector".into()),
            label: Some("Side".into()),
            ..WidgetSemantics::default()
        };
        assert_eq!(
            published(&mut harness, "selector")?,
            WidgetSemantics {
                selected_keys: vec!["1".to_arg_value()],
                ..empty.clone()
            },
            "nothing is chosen"
        );
        harness.with_root_widget_context(|selector: &mut Selector<Place>, ctx| {
            selector.choose(ctx)?;
            selector.select_by(ctx, 1)
        })?;
        assert_eq!(
            published(&mut harness, "selector")?,
            WidgetSemantics {
                value: Some("north".into()),
                selected_keys: vec!["2".to_arg_value()],
                checked_keys: vec!["1".to_arg_value()],
                ..empty.clone()
            }
        );
        harness.with_root_widget(|selector: &mut Selector<Place>| {
            selector.set_items(Vec::new(), None);
        });
        assert_eq!(published(&mut harness, "selector")?, empty);
        Ok(())
    }

    #[test]
    fn an_empty_selector_selects_and_chooses_nothing() -> Result<()> {
        let mut selector = Selector::<String>::new(Vec::new());
        CanopyBuilder::new().build()?.with_root_context(|ctx| {
            selector.choose(ctx)?;
            selector.select_by(ctx, 1)?;
            selector.select_first(ctx)?;
            selector.select_last(ctx)?;
            selector.page(ctx, 1)?;
            assert_eq!(
                selector.choose_status(ctx)?,
                CommandStatus::Disabled("no row is selected".into())
            );
            Ok(())
        })?;

        assert_eq!(selector.selected_index(), None);
        assert_eq!(selector.chosen_index(), None);
        Ok(())
    }
}
