//! A choice of one item on one line, with the items in a popup.

use std::rc::Rc;

use canopy::{
    Context, EventOutcome, Mount, Register, Setup, TypedId, ViewContext, Widget,
    commands::{Callback, CommandStatus, ToArgValue},
    derive_commands,
    error::{Error, Result},
    geom::{Line, Size},
    icon::Icon,
    input::{Event, FrameworkBindingGroup, ModalOptions, ModalSession, Opened, mouse},
    layout::{Layout, LayoutOverride, MeasureConstraints, Measurement},
    render::Render,
    runtime::WidgetSemantics,
    style::roles,
    text::{self, Span, Truncate},
};

use crate::{
    Frame, Selector,
    label::{self, ItemLabel},
    rows::is_primary_click,
};

/// The mark after the chosen label, which says that a list opens.
const INDICATOR: &str = " ▼";
/// Columns of [`INDICATOR`].
const INDICATOR_WIDTH: u32 = 2;
/// The glyphs that the popup draws before an unchosen and the chosen item.
const GLYPHS: (&str, &str) = ("  ", "✓ ");
/// The keys of the popup.
const BINDINGS: FrameworkBindingGroup = FrameworkBindingGroup::new("dropdown");

/// Default bindings exposed through `dropdown.default_bindings()`.
///
/// They open the closed dropdown, and the popup binds its own keys. Escape has
/// no binding here, so it reaches the host while the popup is closed.
const DEFAULT_BINDINGS: &str = r#"
canopy.keymap({
    path = "**/dropdown/**/",
    {
        key = { "Enter", "Space" },
        description = "Show the items",
        action = command.dropdown.open(),
    },
})
"#;

/// A choice of one item, which shows on one line.
///
/// The line shows the chosen item, and [`Dropdown::open`] or a click shows all
/// the items in a popup below it, or above it where only that side has the
/// room. In the popup, the arrows, `j` and `k`, and the page keys move the
/// selection, Enter, Space, or a click on an item chooses it, and Esc or a
/// press outside the popup closes it and keeps the choice. While the popup is
/// closed, the dropdown takes no key of its own: `dropdown.default_bindings()`
/// binds Enter and Space to `open`. A host that acts on a choice sets
/// [`Dropdown::with_on_choose`].
///
/// The dropdown is as wide as its widest label needs, so a choice moves nothing
/// beside it. A label too wide for the line is cut.
///
/// The popup is a modal in the overlay layer, as [`Context::add_modal`]
/// describes, so the root of the application must stack its children, as
/// [`Root`](crate::Root) does. The type registers before it mounts:
/// `Dropdown::<T>::register` adds the commands of the dropdown, and the
/// commands and keys of its popup.
pub struct Dropdown<T>
where
    T: ItemLabel,
{
    /// The items, which the selector in the popup shares.
    items: Rc<[T]>,
    /// The index of the chosen item, or `None` without items.
    chosen: Option<usize>,
    /// Optional semantic label.
    label: Option<String>,
    /// Takes the key of a chosen item.
    on_choose: Option<Callback<String>>,
    /// The popup, once mounted.
    parts: Mount<(), Parts<T>>,
    /// The modal of the open popup.
    session: ModalSession,
}

/// The nodes that a dropdown builds when it mounts.
struct Parts<T>
where
    T: ItemLabel,
{
    /// The popup, in the overlay layer.
    popup: TypedId<DropdownPopup>,
    /// The items inside the popup.
    selector: TypedId<Selector<T>>,
}

#[derive_commands]
impl<T> Dropdown<T>
where
    T: ItemLabel + 'static,
{
    /// Create a dropdown of `items` with the first one chosen, or with no
    /// choice when there are none.
    #[must_use]
    pub fn new(items: Vec<T>) -> Self {
        let items: Rc<[T]> = items.into();
        Self {
            chosen: initial_choice(&items, None),
            items,
            label: None,
            on_choose: None,
            parts: Mount::new(()),
            session: ModalSession::new(),
        }
    }

    /// Set the semantic label. The items in the popup have it too.
    #[must_use]
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Start with the item at `index` chosen. An index past the end is ignored.
    #[must_use]
    pub fn with_chosen(mut self, index: usize) -> Self {
        if index < self.items.len() {
            self.chosen = Some(index);
        }
        self
    }

    /// Post the key of an item to `callback` each time the popup or
    /// [`Dropdown::choose`] chooses it, also when it was the choice already.
    ///
    /// The key is that of [`ItemLabel::key`]. The popup is closed when the
    /// callback runs. A host that needs more than the key drops it with
    /// [`Callback::without_value`], and reads [`Dropdown::chosen`].
    #[must_use]
    pub fn with_on_choose(mut self, callback: Callback<String>) -> Self {
        self.set_on_choose(callback);
        self
    }

    /// Replace what [`Dropdown::with_on_choose`] sets.
    pub fn set_on_choose(&mut self, callback: Callback<String>) {
        self.on_choose = Some(callback);
    }

    /// Replace the items, and close the popup. This posts nothing.
    ///
    /// The item at `chosen` is the choice, or the first item if `chosen` is
    /// `None` or past the end.
    pub fn set_items(
        &mut self,
        ctx: &mut dyn Context,
        items: Vec<T>,
        chosen: Option<usize>,
    ) -> Result<()> {
        self.session.close(ctx)?;
        self.items = items.into();
        self.chosen = initial_choice(&self.items, chosen);
        // The dispatch can still fail, and then the popup stays open. It shows
        // the new items in that case too.
        if self.parts.is_mounted() {
            self.fill(ctx)?;
        }
        Ok(())
    }

    /// Return the chosen item, or `None` without items.
    #[must_use]
    pub fn chosen(&self) -> Option<&T> {
        self.items.get(self.chosen?)
    }

    /// Return the index of the chosen item, or `None` without items.
    #[must_use]
    pub fn chosen_index(&self) -> Option<usize> {
        self.chosen
    }

    /// Open the popup with the chosen item selected. This does nothing without
    /// items, where the command is disabled, and while the popup is open or
    /// closing. It is an error while another modal closes, or keeps the input
    /// from the dropdown.
    #[command(enabled = "open_status")]
    pub fn open(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if self.items.is_empty() || !self.session.can_open(ctx) {
            return Ok(());
        }
        self.fill(ctx)?;
        let &Parts { popup, selector } = self.parts.mounted()?;
        let options = ModalOptions::new(ctx.node_id(), popup, selector).with_groups([BINDINGS]);
        match self.session.open(ctx, options, ())? {
            Opened::Now | Opened::Already => Ok(()),
            Opened::Closing => Err(Error::ModalClosing),
        }
    }

    /// Report whether the dropdown has items to show.
    fn open_status(&self, _ctx: &dyn ViewContext) -> Result<CommandStatus> {
        Ok(if self.items.is_empty() {
            CommandStatus::Disabled("the dropdown has no items".into())
        } else {
            CommandStatus::Enabled
        })
    }

    /// Choose the item at `index`, close the popup if it is open, and post the
    /// key of the item to the host of the dropdown.
    /// @param index Position of the item, from 0. An index past the end is an
    /// error, and changes nothing.
    #[command]
    pub fn choose(&mut self, ctx: &mut dyn Context, index: usize) -> Result<()> {
        let Some(item) = self.items.get(index) else {
            return Err(Error::Invalid(format!(
                "no item {index}: the dropdown has {}",
                self.items.len()
            )));
        };
        self.session.close(ctx)?;
        if let Some(callback) = &self.on_choose {
            ctx.post(&callback.call(item.key()))?;
        }
        self.chosen = Some(index);
        Ok(())
    }

    /// Close the popup and keep the choice. This does nothing while the popup
    /// is closed.
    #[command]
    pub fn cancel(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.session.close(ctx)?;
        Ok(())
    }

    /// Choose the item that is selected in the open popup. The popup posts
    /// this.
    #[command(hidden)]
    fn take(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if !self.session.is_open(ctx) {
            return Ok(());
        }
        let selector = self.parts.mounted()?.selector;
        let selected = ctx.with_widget(selector, |selector: &Selector<T>| {
            Ok(selector.selected_index())
        })?;
        match selected {
            Some(index) => self.choose(ctx, index),
            None => Ok(()),
        }
    }

    /// Show the items in the popup, with the choice selected and in view.
    fn fill(&self, ctx: &mut dyn Context) -> Result<()> {
        let (items, chosen) = (Rc::clone(&self.items), self.chosen);
        let selector = self.parts.mounted()?.selector;
        ctx.with_widget_mut(selector, |selector: &mut Selector<T>, ctx| {
            selector.show(ctx, items, chosen);
            Ok(())
        })
    }
}

/// Return `chosen` if `items` has it, or else the first index, or `None`
/// without items.
fn initial_choice<T>(items: &[T], chosen: Option<usize>) -> Option<usize> {
    let has = |index: &usize| *index < items.len();
    chosen.filter(has).or_else(|| Some(0).filter(has))
}

impl<T> Register for Dropdown<T>
where
    T: ItemLabel + 'static,
{
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        setup.register_default_bindings("dropdown", DEFAULT_BINDINGS)?;
        DropdownPopup::register(setup)
    }
}

impl<T> Widget for Dropdown<T>
where
    T: ItemLabel + 'static,
{
    fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
        let take = Self::callback_take(ctx);
        let cancel = Self::callback_cancel(ctx);
        let mut items = Selector::shared(Rc::clone(&self.items))
            .with_glyphs(GLYPHS.0, GLYPHS.1)
            .with_on_choose(take.clone().without_value());
        if let Some(label) = &self.label {
            items = items.with_label(label);
        }
        self.parts.mount(|()| {
            let popup = ctx.add_modal(DropdownPopup { take, cancel })?;
            ctx.set_layout_anchor(popup, Some(ctx.node_id()))?;
            let frame = ctx.add_child(popup, Frame::new())?;
            let selector = ctx.add_child(frame, items)?;
            ctx.set_layout_override(selector, LayoutOverride::fill())?;
            Ok(Parts { popup, selector })
        })
    }

    fn on_unmount(&mut self, _ctx: &mut dyn Context) {
        self.parts.unmount();
    }

    fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        match event {
            Event::Mouse(mouse) if is_primary_click(*mouse) => {
                ctx.set_focus(ctx.node_id())?;
                self.open(ctx)?;
                Ok(EventOutcome::Handle)
            }
            _ => Ok(EventOutcome::Ignore),
        }
    }

    fn semantics(&self, _ctx: &dyn ViewContext) -> Result<WidgetSemantics> {
        Ok(WidgetSemantics {
            role: Some("dropdown".into()),
            label: self.label.clone(),
            value: self.chosen().map(|item| item.label().to_owned()),
            checked_keys: Vec::from_iter(self.chosen().map(|item| item.key().to_arg_value())),
            ..WidgetSemantics::default()
        })
    }

    fn render(&mut self, rndr: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        rndr.push_layer("dropdown");
        let line = ctx.view().view_rect_local().line(0);
        let Some(item) = self.chosen() else {
            rndr.spans(
                line,
                [Span::icon("muted", Icon::new("chevron-down"), INDICATOR)],
            )?;
            return Ok(());
        };
        label::paint(rndr, line, None, "", item, INDICATOR_WIDTH, Truncate::End)?;
        let room = line.w.saturating_sub(INDICATOR_WIDTH);
        let shown = text::width(item.label()).min(room);
        let after = Line::new(line.tl.x + shown, line.tl.y, line.w - shown);
        rndr.spans(
            after,
            [Span::icon(
                roles::TEXT,
                Icon::new("chevron-down"),
                INDICATOR,
            )],
        )?;
        Ok(())
    }

    fn measure(&self, c: MeasureConstraints) -> Measurement {
        let width = label::widest(&self.items).saturating_add(INDICATOR_WIDTH);
        c.clamp(Size::new(width, 1))
    }

    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }
}

/// The popup of a dropdown: a frame around the items, which the layout places
/// against the dropdown.
///
/// The popup covers the screen, so it takes each mouse event outside its frame.
/// It has no item type, so its commands and keys register once for the
/// dropdowns of all types. The selector in it needs no registration, because no
/// key of the popup runs a command of the selector.
struct DropdownPopup {
    /// Makes the selected item the choice.
    take: Callback<()>,
    /// Closes the popup and keeps the choice.
    cancel: Callback<()>,
}

#[derive_commands]
impl DropdownPopup {
    /// Choose the selected item.
    #[command(hidden)]
    fn accept(&self, ctx: &mut dyn Context) -> Result<()> {
        ctx.post(&self.take.call(()))
    }

    /// Close the popup and keep the choice.
    #[command(hidden)]
    fn dismiss(&self, ctx: &mut dyn Context) -> Result<()> {
        ctx.post(&self.cancel.call(()))
    }
}

impl Register for DropdownPopup {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        setup
            .keys(BINDINGS, "**/dropdown_popup/**/")
            .nav("item")
            .key("Enter", "Choose the selected item", Self::call_accept())
            .key("Space", "Choose the selected item", Self::call_accept())
            .key("Esc", "Close and keep the choice", Self::call_dismiss())
            .bind()
    }
}

impl Widget for DropdownPopup {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn render(&mut self, rndr: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        rndr.push_layer("dropdown_popup");
        rndr.fill(roles::BACKGROUND, ctx.view().view_rect_local(), ' ')
    }

    fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        let Event::Mouse(mouse) = event else {
            return Ok(EventOutcome::Ignore);
        };
        let outside = ctx.view().viewport_point(mouse.location).is_none();
        if outside && mouse.action == mouse::Action::Down {
            self.dismiss(ctx)?;
        }
        Ok(EventOutcome::Handle)
    }
}

#[cfg(test)]
mod tests {
    use canopy::{
        NodeId,
        commands::{CommandStatus, CommandTarget},
        geom::{Point, PointI32},
        input::{key, key::KeyCode},
        layout::{Direction, Edges, FrameMode},
        style::Color,
        testing::harness::Harness,
    };

    use super::*;
    use crate::{
        Container, Text,
        remount_test_support::attach_and_roll_back,
        semantics_test_support::{Place, places, published},
    };

    /// The items of the tests.
    const ITEMS: [&str; 3] = ["one", "two", "three"];

    /// The root of an application with a dropdown under blank rows, and a text
    /// that takes the focus under the dropdown.
    #[derive(Default)]
    struct Host {
        /// Blank rows above the dropdown.
        above: u32,
        /// The items of the dropdown.
        items: Vec<String>,
        /// Whether `choose` fails.
        refuse: bool,
        /// The key of each choice, and whether the popup was open then.
        posted: Vec<(String, bool)>,
        /// How often a mouse binding of the application ran.
        clicks: usize,
        /// How often the Escape binding of the application ran.
        escapes: usize,
    }

    #[derive_commands]
    impl Host {
        #[command]
        fn chosen(&mut self, ctx: &dyn ViewContext, key: String) -> Result<()> {
            let dropdown = ctx
                .unique_descendant::<Dropdown<String>>(ctx.node_id())?
                .expect("the dropdown");
            self.posted.push((key, !ctx.modal_admits(dropdown)));
            Ok(())
        }

        #[command]
        fn click(&mut self) {
            self.clicks += 1;
        }

        #[command]
        fn escape(&mut self) {
            self.escapes += 1;
        }

        /// Replace the items, and then fail if the host refuses.
        #[command]
        fn replace(&self, ctx: &mut dyn Context) -> Result<()> {
            ctx.with_unique_descendant::<Dropdown<String>, _>(|dropdown, ctx| {
                dropdown.set_items(ctx, strings(&["four", "five"]), Some(1))
            })?;
            if self.refuse {
                return Err(Error::Invalid("the host refuses".into()));
            }
            Ok(())
        }
    }

    impl Widget for Host {
        fn layout(&self) -> Layout {
            Layout::fill().direction(Direction::Stack)
        }

        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            let column = ctx.add_child(ctx.node_id(), Container::column())?;
            ctx.set_layout_override(
                column,
                LayoutOverride::fill().padding(Edges::new(self.above, 0, 0, 0)),
            )?;
            let chosen = Self::callback_chosen(ctx);
            let dropdown = Dropdown::new(self.items.clone())
                .with_label("Count")
                .with_chosen(1)
                .with_on_choose(chosen);
            ctx.add_child(column, dropdown)?;
            ctx.add_child(column, Text::new("aside").with_focusable(true))?;
            Ok(())
        }
    }

    /// Return `items` as strings.
    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|&item| item.to_owned()).collect()
    }

    /// Return an application with a dropdown of `items` under `above` blank
    /// rows, 16 columns wide and 8 rows high. The dropdown has the focus.
    fn hosting(above: u32, items: &[&str]) -> Result<Harness> {
        let host = Host {
            above,
            items: strings(items),
            ..Host::default()
        };
        let mut harness = Harness::builder(host)
            .configure(|setup| setup.add_commands::<Host>())
            .register::<Dropdown<String>>()
            .script(
                "keys",
                r#"
                canopy.keymap({
                    path = "host",
                    { mouse = { "LeftDown", "RightDown" }, description = "Click", action = command.host.click() },
                    { key = "Esc", description = "Leave", action = command.host.escape() },
                })
                dropdown.default_bindings()
                "#,
            )
            .size(16, 8)
            .frame_mode(FrameMode::Glyphs)
            .build()?;
        on_dropdown(&mut harness, |_, ctx| {
            ctx.set_focus(ctx.node_id()).map(drop)
        })?;
        harness.render()?;
        Ok(harness)
    }

    /// Run `edit` on the dropdown.
    fn on_dropdown<R>(
        harness: &mut Harness,
        edit: impl FnOnce(&mut Dropdown<String>, &mut dyn Context) -> Result<R>,
    ) -> Result<R> {
        let done = harness.with_unique(edit)?;
        harness.render()?;
        Ok(done)
    }

    /// Return the text under the dropdown.
    fn text_node(ctx: &dyn ViewContext) -> Result<NodeId> {
        let text = ctx.unique_descendant::<Text>(ctx.root_id())?;
        Ok(text.expect("the text").into())
    }

    /// Return the index of the choice.
    fn chosen(harness: &mut Harness) -> Option<usize> {
        on_dropdown(harness, |dropdown, _| Ok(dropdown.chosen_index())).expect("the dropdown")
    }

    /// Return whether the popup shows.
    fn is_open(harness: &Harness) -> bool {
        harness.canopy.with_root_view(|ctx| {
            ctx.find_nodes("**/dropdown_popup")
                .expect("valid path")
                .into_iter()
                .any(|popup| ctx.is_on_focus_path(popup))
        })
    }

    /// Return whether the dropdown has the focus.
    fn has_focus(harness: &mut Harness) -> bool {
        on_dropdown(harness, |_, ctx| Ok(ctx.is_focused())).expect("the dropdown")
    }

    /// Return the keys that the dropdown posted.
    fn posted(harness: &mut Harness) -> Vec<String> {
        harness.with_root_widget(|host: &mut Host| {
            assert!(
                host.posted.iter().all(|(_, open)| !open),
                "the popup closes before the host takes the choice"
            );
            host.posted.iter().map(|(key, _)| key.clone()).collect()
        })
    }

    /// Return how often the bindings of the application ran, for a click and
    /// for Escape.
    fn passed(harness: &mut Harness) -> (usize, usize) {
        harness.with_root_widget(|host: &mut Host| (host.clicks, host.escapes))
    }

    /// Return the rows of the screen, without blanks at their ends.
    fn rows(harness: &Harness) -> Vec<String> {
        let screen = harness.screen();
        screen
            .lines()
            .map(|row| row.trim_end().to_owned())
            .collect()
    }

    /// Send a mouse event at a cell of the screen.
    fn mouse(
        harness: &mut Harness,
        action: mouse::Action,
        button: mouse::Button,
        x: i32,
        y: i32,
    ) -> Result<()> {
        harness.mouse(mouse::MouseEvent {
            offset: None,
            action,
            button,
            modifiers: key::Empty,
            location: PointI32 { x, y },
        })
    }

    #[test]
    fn the_popup_opens_on_the_choice_below_or_above() -> Result<()> {
        let mut harness = hosting(1, &ITEMS)?;
        assert_eq!(rows(&harness), ["", "two ▼", "aside", "", "", "", "", ""]);
        harness.key(KeyCode::Enter)?;
        assert_eq!(
            rows(&harness),
            [
                "",
                "two ▼",
                "╭───────╮",
                "│  one  │",
                "│✓ two  │",
                "│  three│",
                "╰───────╯",
                "",
            ]
        );
        let style = |text| harness.tbuf().style_of(text).expect("the text shows");
        assert_ne!(
            style("two  ").bg,
            style("one  ").bg,
            "the choice is selected"
        );

        let mut harness = hosting(6, &ITEMS)?;
        harness.key(KeyCode::Enter)?;
        assert_eq!(
            rows(&harness),
            [
                "",
                "╭───────╮",
                "│  one  │",
                "│✓ two  │",
                "│  three│",
                "╰───────╯",
                "two ▼",
                "aside",
            ]
        );
        Ok(())
    }

    #[test]
    fn the_items_in_the_popup_have_the_label_of_the_dropdown() -> Result<()> {
        let mut harness = hosting(1, &ITEMS)?;
        harness.key(KeyCode::Enter)?;
        for role in ["dropdown", "selector"] {
            let label = published(&mut harness, role)?.label;
            assert_eq!(label.as_deref(), Some("Count"), "{role}");
        }
        Ok(())
    }

    #[test]
    fn a_dropdown_without_items_says_that_it_cannot_open() -> Result<()> {
        for (items, status) in [
            (&ITEMS[..], CommandStatus::Enabled),
            (
                &[],
                CommandStatus::Disabled("the dropdown has no items".into()),
            ),
        ] {
            let mut harness = hosting(1, items)?;
            let open = Dropdown::<String>::call_open();
            let found = on_dropdown(&mut harness, |_, ctx| Ok(ctx.node_id()))?;
            let call = open.with_target(CommandTarget::Exact(found));
            let read = harness
                .canopy
                .with_root_view(|ctx| ctx.command_status(&call))?;
            assert_eq!(read, status);
            harness.key(KeyCode::Enter)?;
            assert_eq!(is_open(&harness), !items.is_empty());
            assert_eq!(harness.canopy.notices(), []);
        }
        Ok(())
    }

    #[test]
    fn a_click_and_a_key_each_post_the_key_once() -> Result<()> {
        let mut harness = hosting(1, &ITEMS)?;
        on_dropdown(&mut harness, |_, ctx| {
            let aside = text_node(ctx)?;
            ctx.set_focus(aside).map(drop)
        })?;
        mouse(
            &mut harness,
            mouse::Action::Down,
            mouse::Button::Right,
            1,
            1,
        )?;
        assert!(!is_open(&harness), "another button does nothing here");
        assert_eq!(passed(&mut harness), (1, 0));

        harness.click_text("two ▼")?;
        assert!(is_open(&harness), "the release of the press closes nothing");
        assert!(posted(&mut harness).is_empty());
        harness.click_text("three")?;
        assert!(!is_open(&harness));
        assert_eq!(posted(&mut harness), ["three"]);
        assert_eq!(chosen(&mut harness), Some(2));
        assert_eq!(rows(&harness)[1], "three ▼");
        assert!(has_focus(&mut harness), "the press took the focus");
        assert_eq!(passed(&mut harness), (1, 0), "no left press goes further");

        harness.key(KeyCode::Enter)?;
        harness.keys(['k', 'k'])?;
        assert_eq!(chosen(&mut harness), Some(2), "a move chooses nothing");
        harness.key(KeyCode::Enter)?;
        assert_eq!(posted(&mut harness), ["three", "one"]);
        assert_eq!(chosen(&mut harness), Some(0));

        harness.key(' ')?;
        assert!(is_open(&harness));
        harness.key(' ')?;
        assert!(!is_open(&harness));
        assert_eq!(
            posted(&mut harness),
            ["three", "one", "one"],
            "the current choice posts too"
        );
        assert_eq!(harness.canopy.notices(), []);
        Ok(())
    }

    #[test]
    fn escape_and_a_press_outside_keep_the_choice() -> Result<()> {
        let mut harness = hosting(1, &ITEMS)?;
        // The popup opens from a command, while another node has the focus.
        let aside = on_dropdown(&mut harness, |dropdown, ctx| {
            let aside = text_node(ctx)?;
            ctx.set_focus(aside)?;
            dropdown.open(ctx)?;
            dropdown.open(ctx)?;
            Ok(aside)
        })?;
        let focused = |harness: &Harness| harness.canopy.with_root_view(|ctx| ctx.focused_node());
        harness.key('j')?;
        harness.key(KeyCode::Esc)?;
        assert!(!is_open(&harness));
        assert_eq!(focused(&harness), Some(aside), "the focus returns");

        for (button, x, y) in [
            (mouse::Button::Left, 14, 3),
            (mouse::Button::Right, 1, 1),
            (mouse::Button::Left, 1, 7),
        ] {
            on_dropdown(&mut harness, |dropdown, ctx| dropdown.open(ctx))?;
            mouse(
                &mut harness,
                mouse::Action::Moved,
                mouse::Button::None,
                x,
                y,
            )?;
            mouse(
                &mut harness,
                mouse::Action::ScrollDown,
                mouse::Button::None,
                x,
                y,
            )?;
            mouse(&mut harness, mouse::Action::Down, button, 0, 2)?;
            assert!(is_open(&harness), "only a press outside the frame closes");
            mouse(&mut harness, mouse::Action::Down, button, x, y)?;
            assert!(!is_open(&harness), "a press at {x}, {y}");
            assert_eq!(focused(&harness), Some(aside));
        }
        assert_eq!(chosen(&mut harness), Some(1));
        assert!(posted(&mut harness).is_empty());
        assert_eq!(passed(&mut harness), (0, 0), "the popup kept every input");

        harness.key(KeyCode::Esc)?;
        assert_eq!(passed(&mut harness), (0, 1), "a closed dropdown keeps none");
        Ok(())
    }

    #[test]
    fn choose_takes_an_index_of_the_items_open_or_closed() -> Result<()> {
        let mut harness = hosting(1, &ITEMS)?;
        on_dropdown(&mut harness, |dropdown, ctx| dropdown.choose(ctx, 2))?;
        assert_eq!(rows(&harness)[1], "three ▼");
        let past = on_dropdown(&mut harness, |dropdown, ctx| {
            dropdown.open(ctx)?;
            let past = dropdown.choose(ctx, 3);
            assert!(dropdown.session.is_open(ctx), "an error closes nothing");
            dropdown.choose(ctx, 0)?;
            Ok(past)
        })?;
        assert!(matches!(past, Err(Error::Invalid(_))), "{past:?}");
        assert!(!is_open(&harness));
        assert_eq!(chosen(&mut harness), Some(0));
        assert_eq!(posted(&mut harness), ["three", "one"]);

        harness.script(include_str!("../tests/luau/dropdown_select_second.luau"))?;
        assert_eq!(chosen(&mut harness), Some(1));
        assert_eq!(posted(&mut harness), ["three", "one", "two"]);
        Ok(())
    }

    #[test]
    fn the_popup_opens_over_a_modal_and_returns_to_it() -> Result<()> {
        let mut harness = hosting(1, &ITEMS)?;
        let token = harness.canopy.with_root_context(|ctx| {
            let root = ctx.root_id();
            let modal = ctx.unique_descendant::<Container>(root)?;
            let focus = ctx.unique_descendant::<Dropdown<String>>(root)?;
            ctx.open_modal(ModalOptions::new(
                root,
                modal.expect("the column"),
                focus.expect("the dropdown"),
            ))
        })?;
        harness.render()?;
        for leave in [KeyCode::Esc, KeyCode::Enter] {
            harness.click_text("two ▼")?;
            assert!(is_open(&harness));
            harness.key(leave)?;
            assert!(!is_open(&harness));
            assert!(has_focus(&mut harness));
            assert!(
                harness
                    .canopy
                    .with_root_view(|ctx| ctx.modal_is_open(token))
            );
        }
        assert_eq!(posted(&mut harness), ["two"]);
        assert_eq!(harness.canopy.notices(), []);
        Ok(())
    }

    #[test]
    fn a_dropdown_without_items_draws_and_does_not_open() -> Result<()> {
        let mut harness = hosting(1, &[])?;
        assert_eq!(rows(&harness)[1], " ▼");
        harness.click_text("▼")?;
        harness.key(KeyCode::Enter)?;
        assert!(!is_open(&harness));
        assert!(has_focus(&mut harness));
        assert_eq!(chosen(&mut harness), None);
        let refused = on_dropdown(&mut harness, |dropdown, ctx| {
            assert!(dropdown.chosen().is_none());
            Ok(dropdown.choose(ctx, 0))
        })?;
        assert!(matches!(refused, Err(Error::Invalid(_))), "{refused:?}");

        // It takes items later.
        on_dropdown(&mut harness, |dropdown, ctx| {
            dropdown.set_items(ctx, strings(&["four"]), None)
        })?;
        assert_eq!(rows(&harness)[1], "four ▼");
        harness.key(KeyCode::Enter)?;
        assert!(is_open(&harness));
        Ok(())
    }

    #[test]
    fn a_dropdown_that_goes_ends_its_modal() -> Result<()> {
        let mut harness = hosting(1, &ITEMS)?;
        harness.key(KeyCode::Enter)?;
        assert_eq!(harness.find_nodes("**/dropdown_popup")?.len(), 1);
        harness.canopy.with_root_context(|ctx| {
            let dropdown = ctx.unique_descendant::<Dropdown<String>>(ctx.node_id())?;
            ctx.remove_subtree(dropdown.expect("the dropdown"))
        })?;
        harness.render()?;
        assert!(!is_open(&harness));
        assert_eq!(harness.find_nodes("**/dropdown_popup")?, []);
        harness.key(KeyCode::Esc)?;
        assert_eq!(passed(&mut harness), (0, 1), "the application has the keys");
        Ok(())
    }

    #[test]
    fn new_items_close_the_popup() -> Result<()> {
        let mut harness = hosting(1, &ITEMS)?;
        harness.key(KeyCode::Enter)?;
        harness.with_root_widget_context(|host: &mut Host, ctx| host.replace(ctx))?;
        harness.render()?;
        assert!(!is_open(&harness));
        assert_eq!(rows(&harness)[1], "five ▼");
        for (items, index, choice) in [
            (&ITEMS[..], None, Some(0)),
            (&ITEMS, Some(2), Some(2)),
            (&ITEMS, Some(3), Some(0)),
            (&[], Some(0), None),
        ] {
            on_dropdown(&mut harness, |dropdown, ctx| {
                dropdown.set_items(ctx, strings(items), index)
            })?;
            assert_eq!(chosen(&mut harness), choice);
        }
        assert!(posted(&mut harness).is_empty());
        Ok(())
    }

    #[test]
    fn a_popup_that_a_failure_keeps_open_shows_the_new_items() -> Result<()> {
        let mut harness = hosting(1, &ITEMS)?;
        harness.with_root_widget(|host: &mut Host| host.refuse = true);
        harness.key(KeyCode::Enter)?;
        let host = harness.root;
        let failed = harness
            .canopy
            .with_context(host, |ctx| Ok(ctx.dispatch(&Host::call_replace())?));
        assert!(failed.is_err());
        harness.render()?;
        assert!(is_open(&harness), "the failure discards the close");
        assert_eq!(rows(&harness)[3..5], ["│  four│", "│✓ five│"]);
        harness.key('k')?;
        harness.key(KeyCode::Enter)?;
        assert_eq!(posted(&mut harness), ["four"]);
        Ok(())
    }

    #[test]
    fn a_popup_that_gets_shorter_shows_its_selection() -> Result<()> {
        let items = ["a0", "a1", "a2", "a3", "a4", "a5", "a6", "a7", "a8", "a9"];
        let mut harness = hosting(0, &items)?;
        harness.key(KeyCode::Enter)?;
        harness.key('G')?;
        assert!(harness.screen().contains("a9"));
        harness.canopy.set_screen_size(Size::new(16, 6))?;
        harness.render()?;
        assert!(harness.screen().contains("a9"), "{}", harness.screen());
        Ok(())
    }

    #[test]
    fn a_long_list_opens_with_its_choice_in_view() -> Result<()> {
        let items = ["a0", "a1", "a2", "a3", "a4", "a5", "a6", "a7", "a8", "a9"];
        let mut harness = hosting(2, &items)?;
        on_dropdown(&mut harness, |dropdown, ctx| {
            dropdown.choose(ctx, 7)?;
            Ok(())
        })?;
        let shown = |harness: &Harness| -> Vec<String> {
            rows(harness)[4..7]
                .iter()
                .map(|row| row.chars().skip(1).take(4).collect())
                .collect()
        };
        harness.key(KeyCode::Enter)?;
        assert_eq!(shown(&harness), ["  a5", "  a6", "✓ a7"]);
        harness.key('G')?;
        assert_eq!(shown(&harness), ["✓ a7", "  a8", "  a9"]);
        harness.key('g')?;
        assert_eq!(shown(&harness), ["  a0", "  a1", "  a2"]);
        mouse(
            &mut harness,
            mouse::Action::ScrollDown,
            mouse::Button::None,
            3,
            5,
        )?;
        let scrolled = shown(&harness);
        assert_ne!(scrolled, ["  a0", "  a1", "  a2"], "the wheel scrolls");
        harness.click_text(&scrolled[2])?;
        assert_eq!(posted(&mut harness), ["a7", scrolled[2].trim()]);

        // The popup opens on the choice again, from any scroll.
        on_dropdown(&mut harness, |dropdown, ctx| dropdown.choose(ctx, 0))?;
        harness.key(KeyCode::Enter)?;
        assert_eq!(shown(&harness), ["✓ a0", "  a1", "  a2"]);
        Ok(())
    }

    #[test]
    fn the_line_cuts_a_label_and_keeps_its_mark() -> Result<()> {
        /// An item that cannot be used now.
        struct Muted(&'static str);
        impl ItemLabel for Muted {
            fn label(&self) -> &str {
                self.0
            }

            fn muted(&self) -> bool {
                true
            }
        }
        let items = || vec![Muted("a long label"), Muted("日本")];
        let mut harness = Harness::builder(Container::stack())
            .register::<Dropdown<Muted>>()
            .configure(|setup| {
                setup.widget_styles(|_, rules| {
                    rules
                        .fg("dropdown/text", Color::White)
                        .fg("dropdown/muted", Color::Blue)
                        .apply();
                });
                Ok(())
            })
            .size(20, 2)
            .build()?;
        let dropdown = harness.canopy.with_root_context(|ctx| {
            ctx.add_child(ctx.node_id(), Dropdown::new(items()).with_chosen(9))
        })?;
        let width = |harness: &Harness| {
            harness
                .canopy
                .with_root_view(|ctx| ctx.view_of(dropdown).expect("laid out").outer.w)
        };
        harness.render()?;
        assert_eq!(rows(&harness)[0], "a long label ▼");
        assert_eq!(width(&harness), 14);
        let color = |text| harness.tbuf().style_of(text).expect("the text shows").fg;
        assert_eq!([color("a long"), color("▼")], [Color::Blue, Color::White]);

        harness.with_unique(|dropdown: &mut Dropdown<Muted>, ctx| dropdown.choose(ctx, 1))?;
        harness.render()?;
        assert_eq!(rows(&harness)[0].split_whitespace().last(), Some("▼"));
        assert_eq!(width(&harness), 14, "a choice keeps the width");
        assert_eq!(
            harness.locate("▼").expect("the mark").tl,
            Point { x: 5, y: 0 }
        );

        harness.with_unique(|dropdown: &mut Dropdown<Muted>, ctx| {
            dropdown.choose(ctx, 0)?;
            ctx.set_layout_override(ctx.node_id(), LayoutOverride::new().fixed_width(8))
        })?;
        harness.render()?;
        assert_eq!(rows(&harness)[0], "a lo … ▼");
        Ok(())
    }

    #[test]
    fn a_frame_names_the_choice_by_its_key() -> Result<()> {
        let mut harness = Harness::builder(Container::stack())
            .register::<Dropdown<Place>>()
            .size(20, 8)
            .build()?;
        harness.canopy.with_root_context(|ctx| {
            let items = places(&[(1, "north"), (2, "south")]);
            let dropdown = Dropdown::new(items).with_label("Side").with_chosen(1);
            ctx.add_child(ctx.node_id(), dropdown)
        })?;
        let empty = WidgetSemantics {
            role: Some("dropdown".into()),
            label: Some("Side".into()),
            ..WidgetSemantics::default()
        };
        assert_eq!(
            published(&mut harness, "dropdown")?,
            WidgetSemantics {
                value: Some("south".into()),
                checked_keys: vec!["2".to_arg_value()],
                ..empty.clone()
            }
        );
        harness.with_unique(|dropdown: &mut Dropdown<Place>, ctx| {
            dropdown.set_items(ctx, Vec::new(), None)
        })?;
        assert_eq!(published(&mut harness, "dropdown")?, empty);
        Ok(())
    }

    #[test]
    fn a_rolled_back_dropdown_mounts_again_with_one_popup() -> Result<()> {
        let mut harness = Harness::builder(Container::stack())
            .register::<Dropdown<String>>()
            .size(16, 8)
            .build()?;
        let popups = |harness: &Harness| {
            harness
                .find_nodes("**/dropdown_popup")
                .map(|found| found.len())
        };
        let dropdown: NodeId = harness.canopy.with_root_context(|ctx| {
            let dropdown = ctx.create_detached(Dropdown::new(strings(&ITEMS)))?;
            attach_and_roll_back(ctx, dropdown.into());
            Ok(dropdown.into())
        })?;
        assert_eq!(popups(&harness)?, 0);
        harness
            .canopy
            .with_root_context(|ctx| ctx.attach(ctx.node_id(), dropdown))?;
        assert_eq!(popups(&harness)?, 1);
        on_dropdown(&mut harness, |dropdown, ctx| dropdown.open(ctx))?;
        assert!(is_open(&harness));
        Ok(())
    }

    #[test]
    fn dropdowns_and_selectors_of_other_types_take_enter_in_one_application() -> Result<()> {
        let mut harness = Harness::builder(Container::stack())
            .register::<Selector<String>>()
            .register::<Dropdown<String>>()
            .register::<Dropdown<&'static str>>()
            .script(
                "keys",
                "selector.default_bindings()\ndropdown.default_bindings()",
            )
            .size(16, 8)
            .build()?;
        let (selector, dropdown) = harness.canopy.with_root_context(|ctx| {
            let column = ctx.add_child(ctx.node_id(), Container::column())?;
            let selector = ctx.add_child(column, Selector::new(strings(&ITEMS)))?;
            let dropdown = ctx.add_child(column, Dropdown::new(ITEMS.to_vec()))?;
            Ok((selector, dropdown))
        })?;
        harness.render()?;
        for node in [NodeId::from(selector), dropdown.into()] {
            harness
                .canopy
                .with_root_context(|ctx| ctx.set_focus(node).map(drop))?;
            harness.key(KeyCode::Enter)?;
        }
        assert!(is_open(&harness));
        harness.key('j')?;
        harness.key(KeyCode::Enter)?;
        assert!(!is_open(&harness));
        harness.with_widget(selector, |selector: &mut Selector<String>| {
            assert_eq!(selector.chosen_index(), Some(0));
        });
        harness.with_widget(dropdown, |dropdown: &mut Dropdown<&'static str>| {
            assert_eq!(dropdown.chosen(), Some(&"two"));
        });
        assert_eq!(harness.canopy.notices(), []);
        Ok(())
    }
}
