//! The command palette: the commands that can run now, which a query searches.
//!
//! `Root` owns the palette and opens it as a modal, as it does the help modal.
//! It reads the commands before the modal opens, because the modal admits few
//! of them, and the list then stays the same until the palette closes.

use std::{cmp::Reverse, collections::HashMap, time::Duration};

use canopy::{
    Context, EventOutcome, NodeId, TypedId, ViewContext, Widget,
    commands::{
        Callback, CommandArgs, CommandCall, CommandId, CommandReturnSpec, CommandSpec,
        CommandStatus, CommandTarget,
    },
    derive_commands,
    error::{Error, Result},
    geom::{Point, Rect, Size},
    input::{Event, Intent},
    layout::{
        CanvasContext, Direction, Edges, Layout, LayoutOverride, MeasureConstraints, Measurement,
        ScrollOp, Sizing,
    },
    render::Render,
    runtime::WidgetSemantics,
};

use crate::{
    Container, Dialog, Input, MenuRow,
    fuzzy::{Case, Haystack, Pattern, Scorer},
    help::{HelpTree, KEY_SEPARATOR, entries},
    menu::{RowLayout, render_row},
    rows::{Press, Row, Rows, is_vertical},
};

/// Title on the frame, which also names the list in a frame snapshot.
const TITLE: &str = "Commands";
/// Widest the frame gets, borders included.
const MAX_WIDTH: u32 = 72;
/// Most rows that show at once.
const MAX_ROWS: u32 = 16;
/// What the list shows when no command matches the query.
const NO_MATCH: &str = "no commands match";

/// One command of the palette.
#[derive(Clone, Debug)]
pub struct PaletteCommand {
    /// What the row shows: the key chains, the words, and the group.
    row: MenuRow,
    /// What a query searches: the words and the group.
    haystack: String,
    /// The call, on exactly the node that takes it now.
    call: CommandCall,
}

impl PaletteCommand {
    /// Return the command that `call` runs on `target`, under `words`. `keys`
    /// is the key chains of the row, or empty.
    fn new(
        spec: &CommandSpec,
        call: CommandCall,
        target: NodeId,
        keys: String,
        words: String,
    ) -> Self {
        Self {
            haystack: format!("{words} {}", spec.group),
            row: MenuRow::keyed(keys, words)
                .with_value(spec.group)
                .with_muted(true),
            call: call.with_target(CommandTarget::Exact(target)),
        }
    }
}

/// Return the commands that can run from the focus, or from the root without
/// one, except `palette`, the command that opens the palette.
///
/// First are the commands that a key runs, also through a menu, in the order
/// and the words of help. The bindings that run one command on one node with
/// the same words are one row, as in help: it shows each of their keys, and
/// runs the call of the first one. The same call with other words has no row
/// of its own. A binding that help lists goes before one that it hides, and
/// shows without the keys of a hidden one. Then come the other commands with a
/// label that need no argument and return nothing, by group and label. A
/// command that no key runs and that has no label is for scripts, so that a
/// widget offers nothing that its author did not name for a person.
///
/// Neither part has a hidden command, or one that needs the event that ran it,
/// because the event in the palette is another one.
pub fn commands(context: &dyn Context, palette: CommandId) -> Result<Vec<PaletteCommand>> {
    let offered = |spec: &CommandSpec| {
        let needs_event = spec.params.iter().any(|param| {
            !param.optional && param.requirement.is_some_and(|needs| needs().is_some())
        });
        spec.id != palette && !spec.hidden && !needs_event
    };
    let tree = HelpTree::capture(context, context.focused_node())?;
    let entries = entries(&tree);
    let mut calls = Calls::default();
    let mut bound: Vec<Bound> = Vec::new();
    for listed in [true, false] {
        for (order, entry) in entries.iter().enumerate() {
            let Some(command) = &entry.command else {
                continue;
            };
            if entry.listed != listed || !offered(command.spec) {
                continue;
            }
            let words = entry.haystack();
            let shared = bound.iter_mut().find(|row| {
                row.spec.id == command.spec.id && row.target == command.target && row.words == words
            });
            match shared {
                Some(row) if row.listed == listed => row.keys.push(entry.chain_label()),
                Some(_) => {}
                None if calls.add(&command.call, command.target) => bound.push(Bound {
                    order,
                    listed,
                    keys: vec![entry.chain_label()],
                    words,
                    spec: command.spec,
                    call: command.call.clone(),
                    target: command.target,
                }),
                None => {}
            }
        }
    }
    bound.sort_by_key(|row| row.order);

    let mut unbound = Vec::new();
    for command in context.command_availability(CommandTarget::From(tree.focus()))? {
        let spec = command.spec;
        let call = CommandCall {
            id: spec.id,
            args: CommandArgs::default(),
            target: None,
        };
        if let (Some(label), Some(resolution), Some(CommandStatus::Enabled)) =
            (spec.label, command.resolution, &command.status)
            && offered(spec)
            && spec.ret == CommandReturnSpec::Unit
            && spec.params.iter().all(|param| param.optional)
            && context.modal_admits(resolution.target())
            && calls.add(&call, resolution.target())
        {
            unbound.push((spec, label, call, resolution.target()));
        }
    }
    unbound.sort_by_key(|(spec, label, ..)| (spec.group, *label, spec.id.0));

    let bound = bound.into_iter().map(|row| {
        let keys = row.keys.join(KEY_SEPARATOR);
        PaletteCommand::new(row.spec, row.call, row.target, keys, row.words)
    });
    let unbound = unbound.into_iter().map(|(spec, label, call, target)| {
        PaletteCommand::new(spec, call, target, String::new(), label.into())
    });
    Ok(bound.chain(unbound).collect())
}

/// Return the indexes of the commands that match `query`, best first, or of all
/// in order when it is empty.
///
/// A query searches the words and the group together. Of two commands that
/// match equally well, the one whose words match alone is first, so `opt` finds
/// "Options" before a command of the group "Options". Then the shorter text is
/// first, and then the order of `commands`.
fn rank(query: &str, commands: &[PaletteCommand]) -> Vec<usize> {
    let pattern = Pattern::new(query, Case::Ignore);
    if pattern.is_empty() {
        return (0..commands.len()).collect();
    }
    let mut scorer = Scorer::new(Haystack::Text);
    let mut found = Vec::new();
    for (index, command) in commands.iter().enumerate() {
        if let Some(score) = scorer.score(&pattern, &command.haystack) {
            let words = scorer.score(&pattern, &command.row.label);
            let length = command.haystack.chars().count();
            found.push((Reverse((score, words)), length, index));
        }
    }
    found.sort_unstable();
    found.into_iter().map(|(.., index)| index).collect()
}

/// A row of the palette for the bindings that share it.
struct Bound {
    /// Place of the first binding in the order of help.
    order: usize,
    /// Whether help lists the bindings.
    listed: bool,
    /// The key chain of each binding, in the order of help.
    keys: Vec<String>,
    /// The words of help.
    words: String,
    /// The command that the bindings run.
    spec: &'static CommandSpec,
    /// The call of the first binding.
    call: CommandCall,
    /// The node that takes the call.
    target: NodeId,
}

/// The calls that have a row, by command and target.
#[derive(Default)]
struct Calls(HashMap<(CommandId, NodeId), Vec<CommandArgs>>);

impl Calls {
    /// Add `call` on `target`, and return whether it was not here yet.
    fn add(&mut self, call: &CommandCall, target: NodeId) -> bool {
        // A call can name no arguments in two ways.
        let args = match &call.args {
            CommandArgs::Named(args) if args.is_empty() => CommandArgs::default(),
            args => args.clone(),
        };
        let known = self.0.entry((call.id, target)).or_default();
        let new = !known.contains(&args);
        if new {
            known.push(args);
        }
        new
    }
}

/// Transparent overlay that owns the palette: a field over the list of
/// commands.
///
/// The overlay draws nothing of its own, so the dimmed application stays
/// visible around the frame. The field keeps the keyboard, and the overlay
/// takes the navigation intents for the list.
pub struct Palette {
    /// The field and the list, once installed.
    parts: Option<Parts>,
}

/// The children of the palette.
#[derive(Clone, Copy)]
struct Parts {
    /// Takes the query.
    field: TypedId<Input>,
    /// The commands that match it.
    list: TypedId<PaletteList>,
}

#[derive_commands]
impl Palette {
    /// Build the palette and return its root.
    ///
    /// `on_run` takes Enter, and a click on the selected row. `on_close` takes
    /// Esc.
    pub(crate) fn install(
        context: &mut dyn Context,
        on_run: Callback<()>,
        on_close: Callback<()>,
    ) -> Result<TypedId<Self>> {
        let palette = context.create_detached(Self { parts: None })?;
        context.with_widget_mut(palette, |palette: &mut Self, context| {
            palette.build(context, on_run, on_close)
        })?;
        Ok(palette)
    }

    /// Build the frame under the overlay, which `context` serves.
    fn build(
        &mut self,
        context: &mut dyn Context,
        on_run: Callback<()>,
        on_close: Callback<()>,
    ) -> Result<()> {
        let overlay = context.node_id();
        let body = Container::new(
            Layout::fill()
                .direction(Direction::Column)
                .padding(Edges::symmetric(0, 1)),
        )
        .with_fill()
        .named("palette_body");
        let (dialog, body) = Dialog::new()
            .with_title(TITLE)
            .add(context, overlay, body)?;
        // The frame takes the width that the view gives, up to its widest, so
        // it stands still under the typing. The list fixes the height.
        let frame = Dialog::frame(context, dialog)?;
        context.set_layout_override(
            frame,
            LayoutOverride::new()
                .flex_horizontal(1)
                .height(Sizing::Measure)
                .max_width(MAX_WIDTH),
        )?;
        let field = context.add_child(
            body,
            Input::new("")
                .with_prompt("> ")
                .with_label("Search commands")
                .with_on_change(Self::callback_search(context))
                .with_on_submit(on_run.clone().without_value())
                .with_on_cancel(on_close),
        )?;
        let list = context.add_child(body, PaletteList::new(on_run))?;
        self.parts = Some(Parts { field, list });
        Ok(())
    }

    /// Return the installed parts, or an error before install.
    fn parts(&self) -> Result<Parts> {
        self.parts
            .ok_or_else(|| Error::Internal("the palette is not installed".into()))
    }

    /// Return the field, which has the keyboard while the palette is open.
    pub(crate) fn field(&self) -> Result<TypedId<Input>> {
        Ok(self.parts()?.field)
    }

    /// Show `commands` with an empty query.
    pub(crate) fn show(
        &self,
        context: &mut dyn Context,
        commands: Vec<PaletteCommand>,
    ) -> Result<()> {
        let Parts { field, list } = self.parts()?;
        context.update(field, |field: &mut Input| field.set_value(""))?;
        context.with_widget_mut(list, |list: &mut PaletteList, context| {
            list.show(context, commands);
            Ok(())
        })
    }

    /// Return the call of the selected command, or `None` when no command
    /// matches the query.
    pub(crate) fn selected(&self, context: &dyn ViewContext) -> Result<Option<CommandCall>> {
        context.with_widget(self.parts()?.list, |list: &PaletteList| {
            Ok(list.selected().map(|command| command.call.clone()))
        })
    }

    /// Rank the commands against `query`, as the field posts after each edit.
    #[command(hidden)]
    #[allow(
        clippy::needless_pass_by_value,
        reason = "command arguments are owned values"
    )]
    pub fn search(&self, context: &mut dyn Context, query: String) -> Result<()> {
        let list = self.parts()?.list;
        context.with_widget_mut(list, |list: &mut PaletteList, context| {
            list.search(context, &query);
            Ok(())
        })
    }
}

impl Widget for Palette {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn render(&mut self, render: &mut Render, _context: &dyn ViewContext) -> Result<()> {
        render.push_layer("palette");
        Ok(())
    }

    fn accepts_intent(&self, intent: Intent, _context: &dyn ViewContext) -> bool {
        intent.nav().is_some_and(is_vertical)
    }

    fn on_intent(&mut self, intent: Intent, context: &mut dyn Context) -> Result<()> {
        let Some(nav) = intent.nav() else {
            return Ok(());
        };
        let list = self.parts()?.list;
        context.with_widget_mut(list, |list: &mut PaletteList, context| {
            list.rows.navigate(context, nav);
            Ok(())
        })
    }
}

/// The commands that match the query, best first.
///
/// The list takes no focus. A click on a row selects it, and a click on the
/// selected row runs it.
pub struct PaletteList {
    /// Every command, in the order of an empty query.
    commands: Vec<PaletteCommand>,
    /// The commands that match the query, as indexes, best first.
    shown: Vec<usize>,
    /// The rows of `shown`, keyed by the index of the command.
    rows: Rows<usize>,
    /// The columns that the rows share.
    layout: RowLayout,
    /// Rows that show, fixed for as long as the palette is open.
    height: u32,
    /// Takes a click on the selected row.
    on_run: Callback<()>,
}

impl PaletteList {
    /// Construct an empty list.
    fn new(on_run: Callback<()>) -> Self {
        Self {
            commands: Vec::new(),
            shown: Vec::new(),
            rows: Rows::new(),
            layout: RowLayout::fit([]),
            height: 1,
            on_run,
        }
    }

    /// Replace the commands, and show them all.
    fn show(&mut self, context: &mut dyn Context, commands: Vec<PaletteCommand>) {
        self.layout = RowLayout::fit(commands.iter().map(|command| &command.row));
        self.height = u32::try_from(commands.len())
            .unwrap_or(MAX_ROWS)
            .clamp(1, MAX_ROWS);
        self.commands = commands;
        self.search(context, "");
    }

    /// Show the commands that match `query`, and select the best one.
    fn search(&mut self, context: &mut dyn Context, query: &str) {
        self.shown = rank(query, &self.commands);
        self.rows.set(self.shown.iter().copied().map(Row::new));
        // The best match is the first row.
        self.rows.select_row(0);
        context.scroll(ScrollOp::To(Point::ZERO));
    }

    /// Return the selected command.
    fn selected(&self) -> Option<&PaletteCommand> {
        self.commands.get(*self.rows.selected()?)
    }
}

impl Widget for PaletteList {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn measure(&self, constraints: MeasureConstraints) -> Measurement {
        // The frame gives the width.
        constraints.clamp(Size::new(1, self.height))
    }

    fn canvas(&self, view: Size, _context: &CanvasContext) -> Size {
        Size::new(view.w, self.rows.height())
    }

    fn reveal_anchor(&self, content: Size) -> Option<Rect> {
        self.rows.anchor(content)
    }

    fn semantics(&self, _context: &dyn ViewContext) -> Result<WidgetSemantics> {
        Ok(WidgetSemantics {
            role: Some("menu".into()),
            label: Some(TITLE.into()),
            value: self.selected().map(|command| command.row.label.clone()),
            ..WidgetSemantics::default()
        })
    }

    fn on_mount(&mut self, context: &mut dyn Context) -> Result<()> {
        context.observe_layout(context.node_id())
    }

    fn poll(&mut self, context: &mut dyn Context) -> Result<Option<Duration>> {
        self.rows.keep_in_view(context);
        Ok(None)
    }

    fn on_event(&mut self, event: &Event, context: &mut dyn Context) -> Result<EventOutcome> {
        let Event::Mouse(mouse) = event else {
            return Ok(EventOutcome::Ignore);
        };
        let Some(press) = self.rows.press(context, mouse) else {
            return Ok(EventOutcome::Ignore);
        };
        if press == Press::Again {
            context.post(&self.on_run.call(()))?;
        }
        Ok(EventOutcome::Handle)
    }

    fn render(&mut self, render: &mut Render, context: &dyn ViewContext) -> Result<()> {
        // The rows are those of a menu, in its styles.
        render.push_layer("menu");
        let view = context.view();
        let area = view.view_rect_local();
        render.fill("background", area, ' ')?;
        if self.rows.is_empty() && !area.is_empty() {
            return render.text("row/muted", area.line(0), NO_MATCH);
        }
        for visible in self.rows.visible(&view) {
            let command = &self.commands[self.shown[visible.row]];
            render_row(
                render,
                visible.area,
                &command.row,
                self.layout,
                visible.selected,
                None,
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use canopy::{
        CanopyBuilder, Register, Setup,
        geom::PointI32,
        input::{
            key::{Empty, Key, KeyCode},
            mouse::{Action, Button, MouseEvent},
        },
        layout::FrameMode,
        testing::harness::Harness,
    };

    use super::*;
    use crate::Root;

    /// An application that logs the commands that run.
    #[derive(Default)]
    struct Shop {
        /// Each command that ran, in order.
        ran: Vec<String>,
        /// Whether `sell` can run.
        closed: bool,
        /// Whether the application takes F1.
        takes_f1: bool,
    }

    #[derive_commands]
    impl Shop {
        /// Say whether the shop is open.
        fn is_open(&self, _ctx: &dyn ViewContext) -> Result<CommandStatus> {
            Ok(if self.closed {
                CommandStatus::Disabled("the shop is closed".into())
            } else {
                CommandStatus::Enabled
            })
        }

        /// Never runs.
        fn never(&self, _ctx: &dyn ViewContext) -> Result<CommandStatus> {
            Ok(CommandStatus::Disabled("never".into()))
        }

        /// Sell one.
        #[command(group = "Trade", enabled = "is_open")]
        fn sell(&mut self) {
            self.ran.push("sell".into());
        }

        /// Sort the shelf.
        #[command(group = "Shelf")]
        fn sort(&mut self, by: String) {
            self.ran.push(by);
        }

        /// Count the stock, and drop the count.
        #[command(label = "Take stock", group = "Shelf")]
        fn count(&mut self, twice: Option<bool>) {
            self.ran.push(format!("count {twice:?}"));
        }

        /// Throw the stock away. It has no label, so nobody offers it.
        #[command(group = "Shelf")]
        fn discard(&mut self) {
            self.ran.push("discard".into());
        }

        /// Fail.
        #[command(label = "Refund", group = "Trade")]
        fn refund(&self) -> Result<()> {
            Err(Error::app("no money"))
        }

        /// Open the palette from within the widget.
        #[command(label = "Advise", group = "Trade")]
        fn advise(&self, ctx: &mut dyn Context) -> Result<()> {
            ctx.dispatch(&Root::call_toggle_palette())?;
            Ok(())
        }

        /// Never runs.
        #[command(label = "Burn", enabled = "never")]
        fn burn(&self) {}

        /// Only Rust calls this.
        #[command(hidden)]
        fn sold(&self) {}

        /// Return the stock.
        #[command(label = "Stock")]
        fn stock(&self) -> usize {
            0
        }

        /// Needs the event that ran it.
        #[command(label = "Pointed")]
        fn pointed(&self, _event: Event) {}
    }

    impl Widget for Shop {
        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            true
        }

        fn accepts_key(&self, key: Key, _ctx: &dyn ViewContext) -> bool {
            self.takes_f1 && key == Key::from(KeyCode::F(1))
        }

        fn on_key(&mut self, _key: Key, _ctx: &mut dyn Context) -> Result<()> {
            self.ran.push("F1".into());
            Ok(())
        }
    }

    impl Register for Shop {
        fn register(setup: &mut Setup) -> Result<()> {
            Root::register(setup)?;
            setup.add_commands::<Self>()?;
            setup.add_commands::<Clerk>()
        }
    }

    /// A child of the shop that a test removes.
    struct Clerk;

    #[derive_commands]
    impl Clerk {
        /// Greet the customer.
        #[command(label = "Greet", group = "Trade")]
        fn greet(&self) {}
    }

    impl Widget for Clerk {}

    /// Bindings of the shop: a plain key, two keys with other arguments, a key
    /// in a menu, and commands that the palette leaves out.
    const BINDINGS: &str = r#"
        root.default_bindings()
        canopy.bind({ key = "s", description = "Sell one", action = command.shop.sell() })
        canopy.bind({ key = "z", description = "Sell quietly", show_in_help = false, action = command.shop.sell() })
        canopy.bind({ key = "g", description = "Shelf", action = canopy.menu("shelf") })
        canopy.bind({ key = "b", description = "Burn it", action = command.shop.burn() })
        canopy.bind({ key = "p", description = "Point", action = command.shop.pointed() })
        canopy.bind({ key = "x", description = "A function", action = function() end })
        canopy.keymap({
            mode = "shelf",
            { key = "n", description = "Sort by name", action = command.shop.sort("name") },
            { key = "a", description = "Sort by age", action = command.shop.sort("age") },
        })
    "#;

    /// Build a shop under a root, without a key, rendered once.
    fn shop_without_keys() -> Result<Harness> {
        let mut canopy = CanopyBuilder::new().configure(Shop::register).build()?;
        Root::new().install(&mut canopy, Shop::default())?;
        let mut harness = Harness::from_canopy(canopy, Size::new(80, 24))?;
        harness.render()?;
        Ok(harness)
    }

    /// Build a shop under a root, with `BINDINGS`, rendered once.
    fn shop() -> Result<Harness> {
        let mut harness = shop_without_keys()?;
        harness.script(BINDINGS)?;
        harness.render()?;
        Ok(harness)
    }

    /// Build a shop with 30 more keys, "Sort number 10" and up.
    fn long_shop() -> Result<Harness> {
        let mut harness = shop()?;
        harness.script(
            r#"for index = 10, 39 do
                canopy.bind({
                    key = "alt-" .. string.char(87 + index),
                    description = `Sort number {index}`,
                    action = command.shop.sort(tostring(index)),
                })
            end"#,
        )?;
        Ok(harness)
    }

    /// Return the node of the shop.
    fn node(harness: &Harness) -> Result<NodeId> {
        Ok(harness.find_nodes("**/shop")?[0])
    }

    /// Run `f` on the shop, and render.
    fn on_shop<R>(harness: &mut Harness, f: impl FnOnce(&mut Shop) -> R) -> Result<R> {
        let shop = node(harness)?;
        let result = harness.with_widget(shop, f);
        harness.render()?;
        Ok(result)
    }

    /// Return the commands that ran.
    fn ran(harness: &mut Harness) -> Result<Vec<String>> {
        on_shop(harness, |shop| shop.ran.clone())
    }

    /// Group of the commands that depend on the features of the build.
    const TOOLS: &str = "Developer tools";

    /// Return the key, the words, and the group of each command that the
    /// palette would offer now, first the others and then the developer tools.
    fn offered_with_tools(harness: &mut Harness) -> Result<[Vec<[String; 3]>; 2]> {
        harness.canopy.with_root_context(|context| {
            let commands = commands(context, Root::spec_toggle_palette().id)?;
            let (tools, others) = commands
                .into_iter()
                .map(|command| [command.row.key, command.row.label, command.row.value])
                .partition(|[.., group]| group == TOOLS);
            Ok([others, tools])
        })
    }

    /// Return the key, the words, and the group of each command that the
    /// palette would offer now, without the developer tools.
    fn offered(harness: &mut Harness) -> Result<Vec<[String; 3]>> {
        let [others, _] = offered_with_tools(harness)?;
        Ok(others)
    }

    /// Press F1.
    fn f1(harness: &mut Harness) -> Result<()> {
        harness.key(KeyCode::F(1))
    }

    /// Return whether the palette is open, as the screen shows it.
    fn is_open(harness: &Harness) -> bool {
        harness.tbuf().contains_text(TITLE)
    }

    /// Return the words of the selected command.
    fn selected(harness: &mut Harness) -> Result<Option<String>> {
        let list = harness.find_nodes("**/palette_list")?[0];
        Ok(harness.with_widget(list, |list: &mut PaletteList| {
            list.selected().map(|command| command.row.label.clone())
        }))
    }

    /// Return the message of each notice.
    fn notices(harness: &Harness) -> Vec<String> {
        let notices = harness.canopy.notices().iter();
        notices.map(|notice| notice.message.clone()).collect()
    }

    /// Return the rows as `offered` gives them.
    fn rows(rows: &[[&str; 3]]) -> Vec<[String; 3]> {
        rows.iter().map(|row| row.map(String::from)).collect()
    }

    #[test]
    fn it_offers_the_commands_of_keys_and_then_the_others() -> Result<()> {
        let mut harness = shop()?;
        assert_eq!(
            offered(&mut harness)?,
            rows(&[
                ["g a", "Shelf › Sort by age", "Shelf"],
                ["g n", "Shelf › Sort by name", "Shelf"],
                ["q", "Quit", "Application"],
                ["s", "Sell one", "Trade"],
                ["ctrl+g", "Show key bindings", "Help"],
                ["", "Show notices", "Help"],
                ["", "Take stock", "Shelf"],
                ["", "Advise", "Trade"],
                ["", "Refund", "Trade"],
            ])
        );
        on_shop(&mut harness, |shop| shop.closed = true)?;
        let words: Vec<String> = offered(&mut harness)?
            .into_iter()
            .map(|row| row[1].clone())
            .collect();
        assert!(!words.iter().any(|words| words == "Sell one"), "{words:?}");
        Ok(())
    }

    #[test]
    fn a_command_without_a_key_shows_only_with_a_label() -> Result<()> {
        let mut harness = shop_without_keys()?;
        let [others, tools] = offered_with_tools(&mut harness)?;
        assert_eq!(
            others,
            rows(&[
                ["", "Show key bindings", "Help"],
                ["", "Show notices", "Help"],
                ["", "Take stock", "Shelf"],
                ["", "Advise", "Trade"],
                ["", "Refund", "Trade"],
            ])
        );
        // `focus_app` has no label: it does nothing outside the inspector.
        let toggle = rows(&[["", "Toggle inspector", TOOLS]]);
        assert_eq!(
            tools,
            if cfg!(feature = "devtools") {
                toggle
            } else {
                rows(&[])
            }
        );

        harness.script(
            r#"canopy.bind({ key = "w", description = "Throw it away", action = command.shop.discard() })"#,
        )?;
        let discard = ["w", "Throw it away", "Shelf"].map(String::from);
        assert!(offered(&mut harness)?.contains(&discard));
        Ok(())
    }

    #[test]
    fn enter_runs_the_best_match_with_the_focus_back() -> Result<()> {
        let mut harness = shop()?;
        f1(&mut harness)?;
        assert!(is_open(&harness), "{}", harness.screen());
        harness.type_text("by age")?;
        assert_eq!(
            selected(&mut harness)?.as_deref(),
            Some("Shelf › Sort by age")
        );
        harness.key(KeyCode::Enter)?;
        assert!(!is_open(&harness), "{}", harness.screen());
        assert_eq!(ran(&mut harness)?, ["age"]);
        let shop = node(&harness)?;
        assert_eq!(
            harness
                .canopy
                .with_root_view(|context| context.focused_node()),
            Some(shop)
        );

        // The group counts too, and a new open starts without a query.
        f1(&mut harness)?;
        assert!(harness.tbuf().contains_text("Take stock"));
        harness.type_text("trade refund")?;
        assert_eq!(selected(&mut harness)?.as_deref(), Some("Refund"));
        harness.key(KeyCode::Esc)?;
        assert!(!is_open(&harness));
        assert_eq!(ran(&mut harness)?, ["age"]);
        Ok(())
    }

    #[test]
    fn words_that_match_beat_a_group_that_does() -> Result<()> {
        let mut harness = shop()?;
        harness.script(
            r#"canopy.bind({ key = "h", description = "Trade in", action = command.shop.sort("x") })"#,
        )?;
        harness.canopy.with_root_context(|context| {
            let commands = commands(context, Root::spec_toggle_palette().id)?;
            let words = |query: &str| -> Vec<String> {
                rank(query, &commands)
                    .into_iter()
                    .map(|index| commands[index].row.label.clone())
                    .collect()
            };
            // "Advise Trade" is shorter than "Trade in Shelf", and holds the
            // query as well.
            assert_eq!(words("trade"), ["Trade in", "Advise", "Refund", "Sell one"]);
            assert_eq!(words("").len(), commands.len());
            Ok(())
        })
    }

    #[test]
    fn a_command_can_open_a_modal_of_its_own() -> Result<()> {
        let mut harness = shop()?;
        f1(&mut harness)?;
        harness.type_text("notices")?;
        harness.key(KeyCode::Enter)?;
        assert!(!is_open(&harness));
        assert!(
            harness.tbuf().contains_text("no notices"),
            "{}",
            harness.screen()
        );
        Ok(())
    }

    #[test]
    fn the_arrows_and_the_page_keys_move_and_letters_are_text() -> Result<()> {
        let mut harness = shop()?;
        f1(&mut harness)?;
        harness.key(KeyCode::Down)?;
        harness.key(KeyCode::Down)?;
        assert_eq!(selected(&mut harness)?.as_deref(), Some("Quit"));
        harness.key(KeyCode::Up)?;
        assert_eq!(
            selected(&mut harness)?.as_deref(),
            Some("Shelf › Sort by name")
        );
        harness.key(KeyCode::PageDown)?;
        assert_ne!(
            selected(&mut harness)?.as_deref(),
            Some("Shelf › Sort by name")
        );
        harness.key(KeyCode::PageUp)?;
        assert_eq!(
            selected(&mut harness)?.as_deref(),
            Some("Shelf › Sort by age")
        );
        harness.type_text("jq")?;
        assert!(harness.tbuf().contains_text("> jq"));
        Ok(())
    }

    #[test]
    fn enter_without_a_match_does_nothing_and_the_frame_keeps_its_height() -> Result<()> {
        let mut harness = shop()?;
        harness.canopy.set_frame_mode(FrameMode::Glyphs);
        f1(&mut harness)?;
        let corner = harness.locate("╰").expect("the frame shows");
        harness.type_text("zzz")?;
        assert!(harness.tbuf().contains_text(NO_MATCH));
        assert_eq!(harness.locate("╰"), Some(corner));
        harness.key(KeyCode::Enter)?;
        assert!(is_open(&harness));
        assert_eq!(notices(&harness), Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn a_click_selects_a_row_and_a_second_runs_it() -> Result<()> {
        let mut harness = shop()?;
        f1(&mut harness)?;
        harness.click_text("Take stock")?;
        assert_eq!(selected(&mut harness)?.as_deref(), Some("Take stock"));
        assert_eq!(ran(&mut harness)?, Vec::<String>::new());
        harness.click_text("Take stock")?;
        assert!(!is_open(&harness));
        assert_eq!(ran(&mut harness)?, ["count None"]);

        // The field keeps the keyboard after a click on a row.
        f1(&mut harness)?;
        harness.click_text("Take stock")?;
        harness.type_text("sell")?;
        assert!(
            harness.tbuf().contains_text("> sell"),
            "{}",
            harness.screen()
        );
        Ok(())
    }

    #[test]
    fn f1_belongs_to_a_widget_that_takes_it_and_closes_the_palette() -> Result<()> {
        let mut harness = shop()?;
        f1(&mut harness)?;
        assert!(is_open(&harness));
        f1(&mut harness)?;
        assert!(!is_open(&harness));

        on_shop(&mut harness, |shop| shop.takes_f1 = true)?;
        f1(&mut harness)?;
        assert!(!is_open(&harness));
        assert_eq!(ran(&mut harness)?, ["F1"]);
        Ok(())
    }

    #[test]
    fn a_target_that_is_gone_keeps_the_palette_open() -> Result<()> {
        let mut harness = shop()?;
        let shop = node(&harness)?;
        let clerk = harness
            .canopy
            .with_root_context(|context| context.add_child(shop, Clerk))?;
        harness.render()?;
        f1(&mut harness)?;
        harness.type_text("greet")?;
        assert_eq!(selected(&mut harness)?.as_deref(), Some("Greet"));
        harness
            .canopy
            .with_root_context(|context| context.remove_subtree(clerk))?;
        harness.key(KeyCode::Enter)?;
        assert!(is_open(&harness), "{}", harness.screen());
        assert_eq!(notices(&harness).len(), 1, "{:?}", notices(&harness));
        harness.key(KeyCode::Esc)?;
        assert!(!is_open(&harness));
        Ok(())
    }

    #[test]
    fn a_command_that_cannot_run_or_fails_closes_the_palette_with_a_notice() -> Result<()> {
        for (query, reason) in [("sell one", "the shop is closed"), ("refund", "no money")] {
            let mut harness = shop()?;
            f1(&mut harness)?;
            harness.type_text(query)?;
            on_shop(&mut harness, |shop| shop.closed = true)?;
            harness.key(KeyCode::Enter)?;
            assert!(!is_open(&harness), "{query}");
            let notices = notices(&harness);
            assert!(
                notices.len() == 1 && notices[0].contains(reason),
                "{query}: {notices:?}"
            );
            assert_eq!(ran(&mut harness)?, Vec::<String>::new());
        }
        Ok(())
    }

    #[test]
    fn over_a_modal_it_offers_what_the_modal_admits_and_closes_with_it() -> Result<()> {
        let mut harness = shop()?;
        harness.script("root.toggle_notices()")?;
        harness.render()?;
        assert_eq!(
            offered(&mut harness)?,
            rows(&[["ctrl+g", "Show key bindings", "Help"]])
        );
        f1(&mut harness)?;
        assert!(is_open(&harness));
        harness.key(KeyCode::Esc)?;
        assert!(!is_open(&harness));
        assert!(
            harness.tbuf().contains_text("no notices"),
            "the modal below stays"
        );

        f1(&mut harness)?;
        harness.script("root.toggle_notices()")?;
        harness.render()?;
        assert!(!is_open(&harness), "{}", harness.screen());
        assert!(!harness.tbuf().contains_text("no notices"));
        Ok(())
    }

    #[test]
    fn it_does_not_open_while_it_closes_or_inside_a_widget_with_a_status() -> Result<()> {
        let mut harness = shop()?;
        f1(&mut harness)?;
        let refused = harness.with_root_widget_context(|root: &mut Root, context| {
            root.toggle_palette(context)?;
            Ok(root.toggle_palette(context))
        })?;
        assert!(matches!(refused, Err(Error::ModalClosing)), "{refused:?}");
        harness.render()?;
        assert!(!is_open(&harness));

        assert!(harness.script("shop.advise()").is_err());
        harness.render()?;
        assert!(!is_open(&harness));
        Ok(())
    }

    #[test]
    fn a_smaller_view_keeps_the_selection_in_view() -> Result<()> {
        let mut harness = long_shop()?;
        f1(&mut harness)?;
        harness.type_text("number")?;
        for _ in 0..15 {
            harness.key(KeyCode::Down)?;
        }
        let words = selected(&mut harness)?.expect("a command is selected");
        assert!(harness.tbuf().contains_text(&words));
        harness.canopy.set_screen_size(Size::new(60, 10))?;
        harness.render()?;
        assert!(
            harness.tbuf().contains_text(&words),
            "{words}: {}",
            harness.screen()
        );
        assert!(harness.tbuf().contains_text("> number"));
        Ok(())
    }

    #[test]
    fn a_key_that_help_hides_shows_only_without_a_key_that_help_lists() -> Result<()> {
        let mut harness = shop()?;
        harness.script(
            r#"
            canopy.bind({ key = "a", description = "Sell in secret", show_in_help = false, action = command.shop.sell() })
            canopy.bind({ key = "y", description = "Sort by year", show_in_help = false, action = command.shop.sort("year") })
            canopy.bind({ key = "h", description = "Hidden", show_in_help = false, action = canopy.menu("hidden") })
            canopy.keymap({ mode = "hidden", { key = "c", description = "Sort by cost", action = command.shop.sort("cost") } })
            "#,
        )?;
        let rows = offered(&mut harness)?;
        let keys = |words: &str| -> Vec<&str> {
            rows.iter()
                .filter(|row| row[1].contains(words))
                .map(|row| row[0].as_str())
                .collect()
        };
        assert_eq!(keys("Sell"), ["s"], "{rows:?}");
        assert_eq!(keys("Sort by year"), ["y"], "{rows:?}");
        assert_eq!(keys("Hidden › Sort by cost"), ["h c"], "{rows:?}");
        Ok(())
    }

    #[test]
    fn keys_that_run_one_command_with_the_same_words_share_a_row() -> Result<()> {
        // Two keys can name the same action with other arguments, as Left and
        // Up both go to the previous answer of a question.
        let mut harness = shop()?;
        harness.script(
            r#"
            canopy.bind({ key = "left", description = "Reorder", action = command.shop.sort("left") })
            canopy.bind({ key = "up", description = "Reorder", action = command.shop.sort("up") })
            canopy.bind({ key = "v", description = "Reorder", show_in_help = false, action = command.shop.sort("v") })
            canopy.bind({ key = "t", description = "Sell one", action = command.shop.sell() })
            canopy.bind({ key = "u", description = "Sell it", action = command.shop.sell() })
            canopy.bind({ key = "d", description = "Reorder", action = command.shop.discard() })
            "#,
        )?;
        let rows = offered(&mut harness)?;
        let keys = |words: &str, group: &str| -> Vec<&str> {
            rows.iter()
                .filter(|row| row[1].contains(words) && row[2] == group)
                .map(|row| row[0].as_str())
                .collect()
        };
        assert_eq!(keys("Sell", "Trade"), ["s, t"], "{rows:?}");
        // Another command keeps its own row, whatever its words.
        assert_eq!(keys("Reorder", "Shelf"), ["d", "← , ↑ "], "{rows:?}");

        f1(&mut harness)?;
        harness.type_text("reorder")?;
        harness.key(KeyCode::Down)?;
        harness.key(KeyCode::Enter)?;
        assert_eq!(ran(&mut harness)?, ["left"], "the row runs its first key");
        Ok(())
    }

    #[test]
    fn a_view_of_a_new_size_stays_where_the_user_scrolled() -> Result<()> {
        let mut harness = long_shop()?;
        f1(&mut harness)?;
        harness.type_text("number")?;
        let words = selected(&mut harness)?.expect("a command is selected");
        assert!(harness.tbuf().contains_text(&words));
        let over = harness.locate("Sort number").expect("a row shows");
        for _ in 0..5 {
            harness.mouse(MouseEvent {
                offset: None,
                action: Action::ScrollDown,
                button: Button::None,
                modifiers: Empty,
                location: PointI32::try_from(over.tl)?,
            })?;
        }
        assert!(
            !harness.tbuf().contains_text(&words),
            "{}",
            harness.screen()
        );
        harness.canopy.set_screen_size(Size::new(60, 12))?;
        harness.render()?;
        assert!(
            !harness.tbuf().contains_text(&words),
            "{}",
            harness.screen()
        );
        Ok(())
    }
}
