#![deny(unsafe_code)]
//! Todo application used as Canopy's end-to-end example and smoke-test target.

use std::collections::HashMap;

use anyhow::Result as AnyResult;
use canopy::{
    Canopy, CanopyBuilder, Context, Mount, NodeId, Register, Setup, TypedId, ViewContext, Widget,
    commands::CommandStatus,
    derive_commands,
    error::{Error, Result},
    geom::{Rect, Size},
    input::{ModalSession, Opened},
    layout::{Direction, Layout, LayoutOverride, MeasureConstraints, Measurement},
    render::Render,
    script::Fixture,
    style::{StyleRules, themes::Palette},
    text,
    tree::ChildSlot,
};
use canopy_mcp::{AppFactory, AppMetadata, ConfigHome, Error as McpError, ResetPolicy, UserConfig};
use canopy_options::{Follower, Options, OptionsHandle};
use canopy_widgets::{
    Frame, Input, KeyHint, List, Prompt, PromptRequest, Root, Selectable, StatusBar, Text,
};

// Typed keys for keyed children
canopy::slot!(MainSlot: MainContent);

pub mod options;
pub mod store;

use options::{TodoOptions, TodoOrder};

/// Stable sample data used by automation fixtures.
const FIXTURE_WITH_ITEMS: &[&str] = &[
    "Buy milk",
    "Ship fixture-driven smoke tests",
    "Review MCP bindings",
];

/// Columns reserved for the selection indicator and its spacer.
const TODO_GUTTER_WIDTH: u32 = 2;

/// Widget for a todo entry.
pub struct TodoEntry {
    /// Stored todo.
    pub(crate) todo: store::Todo,
    /// Selection state.
    selected: bool,
    /// Whether a long todo wraps onto more rows, or shows one row cut at the
    /// width.
    wrap: bool,
}

impl Selectable for TodoEntry {
    fn set_selected(&mut self, selected: bool) {
        self.selected = selected;
    }
}

impl TodoEntry {
    /// Create a new todo entry widget, which wraps a long todo if `wrap` is
    /// set.
    pub(crate) fn new(t: store::Todo, wrap: bool) -> Self {
        Self {
            todo: t,
            selected: false,
            wrap,
        }
    }

    /// Return the todo's text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.todo.item
    }

    /// Return the rows of the todo's text at `width` columns.
    fn lines(&self, width: usize) -> Vec<String> {
        if self.wrap {
            textwrap::wrap(&self.todo.item, width)
                .into_iter()
                .map(|line| line.into_owned())
                .collect()
        } else {
            vec![text::truncate_end(&self.todo.item, width).into_owned()]
        }
    }
}

impl Widget for TodoEntry {
    fn layout(&self) -> Layout {
        // Flex horizontally but use Measure for height so scrolling works
        Layout::column().flex_horizontal(1)
    }

    fn measure(&self, c: MeasureConstraints) -> Measurement {
        let available_width = c.width.limit().map_or(80, |n| n.max(1));
        let text_width = available_width.saturating_sub(TODO_GUTTER_WIDTH);
        let height = if text_width == 0 {
            1
        } else {
            self.lines(text_width as usize).len().max(1) as u32
        };
        c.clamp(Size::new(available_width, height))
    }

    fn render(&mut self, rndr: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let view = ctx.view();
        let area = view.view_rect_local();

        if area.w == 0 || area.h == 0 {
            return Ok(());
        }

        // Column 0: Selection indicator (when selected)
        if self.selected && area.w >= 1 {
            let indicator_rect = Rect::new(area.tl.x, area.tl.y, 1, area.h);
            rndr.fill("list/selected", indicator_rect, '\u{2588}')?;
        }

        // Column 1: Spacer
        if area.w >= 2 {
            let spacer = Rect::new(area.tl.x + 1, area.tl.y, 1, area.h);
            rndr.fill("", spacer, ' ')?;
        }

        // Text content starts at column 2
        let text_width = area.w.saturating_sub(TODO_GUTTER_WIDTH);
        if text_width > 0 {
            let start = area.tl.x + TODO_GUTTER_WIDTH;
            let text_area = Rect::new(start, area.tl.y, text_width, area.h);
            let lines = self.lines(text_width as usize);
            for (row, line) in text_area.rows().zip(&lines) {
                rndr.text("text", row, line)?;
            }
        }

        Ok(())
    }

    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }
}

/// Container for main content (list frame + status bar).
struct MainContent;

impl Widget for MainContent {}

/// Root node for the todo demo.
pub(crate) struct Todo {
    /// Database owned by this application.
    store: store::Store,
    /// The prompt for a new item, once mounted.
    prompt: Mount<(), TypedId<Prompt>>,
    /// The modal of the prompt.
    adder: ModalSession,
    /// The todo's link to its options.
    options: Follower<TodoOptions>,
}

#[derive_commands]
impl Todo {
    /// Load a todo widget from its database, with the options of `options`.
    pub(crate) fn new(store: store::Store, options: OptionsHandle<TodoOptions>) -> Self {
        Self {
            store,
            prompt: Mount::new(()),
            adder: ModalSession::new(),
            options: Follower::new(options),
        }
    }

    /// Apply the options that changed since the todo applied them last.
    fn apply_options(&mut self, c: &mut dyn Context) -> Result<()> {
        let Some((previous, next)) = self.options.take_change() else {
            return Ok(());
        };
        if previous.list.order != next.list.order {
            // The list keeps each entry, and the selection, by its id.
            self.reconcile_items(c, self.store.todos().map_err(Error::app)?)?;
        }
        if previous.list.wrap != next.list.wrap {
            let wrap = next.list.wrap;
            self.with_list(c, |list, ctx| {
                for entry in (0..list.len()).filter_map(|index| list.item(index)) {
                    ctx.update(entry, |entry: &mut TodoEntry| entry.wrap = wrap)?;
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    /// Build the Todo widget subtree once.
    fn ensure_tree(&self, c: &mut dyn Context) -> Result<()> {
        if c.child_slot_of(c.node_id(), MainSlot::KEY).is_some() {
            return Ok(());
        }

        let scope = c.node_id();
        c.edit_structure(|c| {
            let main = c.add_slot::<MainSlot>(scope, MainContent)?;
            c.set_layout_override(main, LayoutOverride::fill())?;
            let frame = c.add_child(main, Frame::new())?;
            let list = c.add_child(frame, List::<TodoEntry, i64>::new())?;
            c.set_identity(list, scope, "todo.list")?;
            c.add_child(
                main,
                StatusBar::new()
                    .with_left(Text::new("todo"))
                    .with_right(KeyHint::for_command(Root::call_toggle_help(), "help")),
            )?;
            Ok(())
        })?;
        let items = self.store.todos().map_err(Error::app)?;
        self.reconcile_items(c, items)
    }

    /// Reconcile database rows by their persistent identifiers, in the order
    /// that the options set. The rows come in the order they were added.
    fn reconcile_items(&self, c: &mut dyn Context, mut items: Vec<store::Todo>) -> Result<()> {
        let list = &self.options.applied().list;
        if list.order == TodoOrder::NewestFirst {
            items.reverse();
        }
        let wrap = list.wrap;
        let keys: Vec<i64> = items.iter().map(|item| item.id).collect();
        let items: HashMap<i64, store::Todo> =
            items.into_iter().map(|item| (item.id, item)).collect();
        self.with_list(c, |list, ctx| {
            list.reconcile(
                ctx,
                keys,
                |key| Ok(TodoEntry::new(items[key].clone(), wrap)),
                |key, id, ctx| {
                    ctx.update(id, |entry: &mut TodoEntry| entry.todo = items[key].clone())
                },
            )?;
            Ok(())
        })
    }

    /// Resolve the node for the unique todo list.
    fn list_id(&self, c: &dyn ViewContext) -> Result<NodeId> {
        c.find_identity(c.node_id(), "todo.list")?
            .ok_or_else(|| Error::Internal("todo list is not initialized".into()))
    }

    /// Run a mutation against the unique todo list.
    fn with_list<F, R>(&self, c: &mut dyn Context, f: F) -> Result<R>
    where
        F: FnOnce(&mut List<TodoEntry, i64>, &mut dyn Context) -> Result<R>,
    {
        let id = self.list_id(c)?;
        c.with_widget_mut(id, f)
    }

    /// Replace list state and set the requested modal state for a fixture.
    fn apply_items_fixture(
        &mut self,
        c: &mut dyn Context,
        items: Vec<store::Todo>,
        modal_open: bool,
    ) -> Result<()> {
        self.ensure_tree(c)?;
        self.reconcile_items(c, items)?;
        self.with_list(c, |list, ctx| list.select_first(ctx))?;
        if modal_open {
            if self.open_adder(c)? == Opened::Already {
                let field = c.with_widget(*self.prompt.mounted()?, Prompt::field)?;
                c.update(field, |field: &mut Input| field.set_value(""))?;
            }
            return Ok(());
        }
        self.adder.close(c)?;
        self.focus_list(c)
    }

    /// Give the focus to the selected item of the list. A prompt that closes in
    /// this dispatch holds the focus until the dispatch ends, and the item then
    /// takes it.
    fn focus_list(&self, c: &mut dyn Context) -> Result<()> {
        let list = self.list_id(c)?;
        c.focus_when_admitted(list)
    }

    #[command(label = "Add item")]
    /// Ask for a new item.
    pub fn enter_item(&mut self, c: &mut dyn Context) -> Result<()> {
        self.ensure_tree(c)?;
        self.open_adder(c).map(drop)
    }

    /// Open the prompt for a new item. A prompt that is open already keeps its
    /// text.
    fn open_adder(&mut self, c: &mut dyn Context) -> Result<Opened> {
        let prompt = *self.prompt.mounted()?;
        let owner = c.node_id();
        let main = c.get_slot::<MainSlot>(owner)?;
        let request = PromptRequest::new("Add item", "New todo item", Self::callback_add_item(c))
            .with_dim_target(main);
        match self
            .adder
            .open_with(c, (), |c| Prompt::open(c, prompt, owner, request))?
        {
            Opened::Closing => Err(Error::ModalClosing),
            opened => Ok(opened),
        }
    }

    /// Delete eligibility follows the current list selection.
    fn can_delete(&self, ctx: &dyn ViewContext) -> Result<CommandStatus> {
        let Ok(list) = self.list_id(ctx) else {
            return Ok(CommandStatus::Disabled("No item selected".into()));
        };
        ctx.with_widget(list, |list: &List<TodoEntry, i64>| {
            Ok(if list.selected_item().is_some() {
                CommandStatus::Enabled
            } else {
                CommandStatus::Disabled("No item selected".into())
            })
        })
    }

    #[command(label = "Delete item", enabled = "can_delete")]
    /// Delete the selected todo entry.
    pub fn delete_item(&self, c: &mut dyn Context) -> Result<()> {
        self.with_list(c, |list, ctx| {
            let Some(id) = list.selected_key().copied() else {
                return Ok(());
            };
            self.store.delete_todo(id).map_err(Error::app)?;
            let _ = list.delete_selected(ctx)?;
            Ok(())
        })
    }

    #[command(hidden)]
    /// Take the text of the prompt: close the prompt, store the text as a new
    /// todo, unless it is empty, and select and focus the todo. Without an open
    /// prompt, this does nothing.
    /// @param value The text of the todo.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "command arguments are owned values"
    )]
    pub fn add_item(&self, c: &mut dyn Context, value: String) -> Result<()> {
        // A prompt that is closed, or closing, has given its text already.
        if self.adder.close(c)?.is_none() || value.is_empty() {
            return Ok(());
        }
        let item = self.store.add_todo(&value).map_err(Error::app)?;
        self.reconcile_items(c, self.store.todos().map_err(Error::app)?)?;
        self.with_list(c, |list, ctx| list.select_key(ctx, &item.id))?;
        self.focus_list(c)
    }

    #[command]
    /// Select the first todo entry.
    pub fn select_first(&self, c: &mut dyn Context) -> Result<()> {
        self.with_list(c, |list, ctx| list.select_first(ctx))
    }

    #[command]
    /// Move the todo selection by a signed number of entries.
    pub fn select_by(&self, c: &mut dyn Context, delta: i32) -> Result<()> {
        self.with_list(c, |list, ctx| list.select_by(ctx, delta))
    }

    #[command]
    /// Move the todo selection by a signed number of pages.
    pub fn page(&self, c: &mut dyn Context, delta: i32) -> Result<()> {
        self.with_list(c, |list, ctx| list.page(ctx, delta))
    }
}

impl Widget for Todo {
    fn layout(&self) -> Layout {
        Layout::fill().direction(Direction::Stack)
    }

    fn on_mount(&mut self, c: &mut dyn Context) -> Result<()> {
        // The tree shows the options that loaded, so a file sets the first
        // frame, and the follower then hears the changes after it.
        self.ensure_tree(c)?;
        self.prompt.mount(|()| c.add_modal(Prompt::new()))?;
        self.options.follow(c, Self::apply_options)
    }

    fn on_unmount(&mut self, _c: &mut dyn Context) {
        self.prompt.unmount();
    }
}

impl Register for Todo {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        <List<TodoEntry, i64>>::register(setup)?;
        Prompt::register(setup)
    }
}

/// Name of the application, which its configuration home is named after.
pub const APP: &str = "todo";

/// Default configuration, which binds the default keys. The user's `init.luau`
/// runs it as `canopy.default_config()`, and it runs alone without that file.
pub const DEFAULT_CONFIG: &str = include_str!("default_config.luau");

/// Install the todo application's style rules.
pub(crate) fn style(palette: &Palette, rules: StyleRules<'_>) {
    rules.fg("list/selected", palette.accent).apply();
}

/// Build the todo command and fixture API without assembling a widget tree.
pub fn api_app() -> Result<Canopy> {
    app_builder(None).build()
}

/// Run a mutation against the unique Todo widget.
fn with_todo<R>(
    cnpy: &mut Canopy,
    f: impl FnOnce(&mut Todo, &mut dyn Context) -> Result<R>,
) -> Result<R> {
    cnpy.with_root_context(|ctx| ctx.with_unique_descendant::<Todo, _>(f))
}

/// Build a fixture that replaces the stored items with `items`, and opens the
/// prompt for a new item if `modal_open` is set.
fn items_fixture(
    name: &str,
    description: &str,
    items: &'static [&'static str],
    modal_open: bool,
) -> Fixture {
    Fixture::new(name, description, move |cnpy| {
        with_todo(cnpy, |todo, ctx| {
            let items = todo
                .store
                .replace_todos(items.iter().copied())
                .map_err(Error::app)?;
            todo.apply_items_fixture(ctx, items, modal_open)
        })
    })
}

/// Register the Todo automation fixtures.
fn register_fixtures(setup: &mut Setup) -> Result<()> {
    setup.register_fixture(items_fixture(
        "empty",
        "App with no todo items and no modal open",
        &[],
        false,
    ))?;
    setup.register_fixture(items_fixture(
        "with_items",
        "App with a pre-populated todo list",
        FIXTURE_WITH_ITEMS,
        false,
    ))?;
    setup.register_fixture(items_fixture(
        "modal_open",
        "App with the prompt for a new item open and ready for typing",
        FIXTURE_WITH_ITEMS,
        true,
    ))
}

/// Queue API registration and configuration without constructing a database.
fn app_builder(home: Option<&ConfigHome>) -> CanopyBuilder {
    CanopyBuilder::new()
        .configure(|setup| {
            Root::register(setup)?;
            Options::<TodoOptions>::register(setup)?;
            Todo::register(setup)?;
            setup.widget_styles(style);
            register_fixtures(setup)
        })
        .user_config(home, DEFAULT_CONFIG)
}

/// Create a todo application with an explicit database. A `home` holding
/// `init.luau` is mounted as the user's configuration, and otherwise
/// [`DEFAULT_CONFIG`] runs alone. The `options.toml` of the home holds the
/// options. Without a `home`, the options keep no file.
pub fn create_app(store: store::Store, home: Option<&ConfigHome>) -> AnyResult<Canopy> {
    let options = options::load(home.map(ConfigHome::path));
    Ok(app_builder(home)
        .assemble(move |cnpy| {
            let todo = Todo::new(store, options.handle());
            Root::new().install(cnpy, Options::new(&options, todo))?;
            Ok(())
        })
        .build()?)
}

/// Return the factory that builds the application for each run, over the
/// database at `path` and with the user configuration of `home`.
///
/// An in-memory database, `":memory:"`, is new in each run, so the factory
/// declares [`ResetPolicy::Isolated`]. A file outlives a run, so it declares
/// [`ResetPolicy::External`].
pub fn factory(path: String, home: Option<ConfigHome>) -> AppFactory {
    let reset = if path == ":memory:" {
        ResetPolicy::Isolated
    } else {
        ResetPolicy::External
    };
    AppFactory::new(
        AppMetadata {
            app: APP.into(),
            reset,
        },
        move || {
            let store = store::Store::open(&path).map_err(McpError::app)?;
            create_app(store, home.as_ref()).map_err(McpError::app)
        },
    )
}

#[cfg(test)]
mod tests {
    use canopy::{
        geom::Point,
        layout::Constraint,
        style::{ResolvedStyle, effects},
        testing::harness::Harness,
    };

    use super::*;

    #[test]
    fn todo_entry_measures_text_after_the_gutter() {
        for (text, width, height) in [
            ("aaaa bbb", 8, 2),
            ("aaaa bbb", 10, 1),
            ("aaaa bbb", 0, 1),
            ("aaaa bbb", 1, 1),
            ("aaaa bbb", 2, 1),
            ("", 8, 1),
        ] {
            let todo = store::Todo {
                id: 1,
                item: text.to_owned(),
            };
            let constraints =
                MeasureConstraints::new(Constraint::Exact(width), Constraint::Unbounded);
            assert_eq!(
                TodoEntry::new(todo.clone(), true).measure(constraints),
                Measurement::Fixed(Size::new(width, height))
            );
            assert_eq!(
                TodoEntry::new(todo, false).measure(constraints),
                Measurement::Fixed(Size::new(width, 1)),
                "an entry that does not wrap takes one row"
            );
        }
    }

    #[test]
    fn regression_two_answers_in_one_dispatch_add_one_todo() -> AnyResult<()> {
        let store = store::Store::open(":memory:")?;
        let canopy = create_app(store.clone(), None)?;
        let mut harness = Harness::from_canopy(canopy, Size::new(40, 12))?;
        harness.render()?;
        harness.key('a')?;
        harness.canopy.with_root_context(|ctx| {
            for text in ["one", "two"] {
                ctx.dispatch(&Todo::call_add_item(text.to_owned()))?;
            }
            Ok(())
        })?;
        let todos = store.todos()?;
        assert_eq!(todos.len(), 1);
        assert_eq!(todos[0].item, "one");
        Ok(())
    }

    #[test]
    fn narrow_todo_entry_renders_every_wrapped_line() -> AnyResult<()> {
        let entry = TodoEntry::new(
            store::Todo {
                id: 1,
                item: "aaaa bbb".to_owned(),
            },
            true,
        );
        let Measurement::Fixed(size) = entry.measure(MeasureConstraints::new(
            Constraint::Exact(8),
            Constraint::Unbounded,
        )) else {
            panic!("todo entry has a fixed measurement");
        };
        let mut canopy = CanopyBuilder::new().build()?;
        canopy.replace_root(entry)?;
        let mut harness = Harness::from_canopy(canopy, size)?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("aaaa"));
        assert!(harness.tbuf().contains_text("bbb"));
        Ok(())
    }

    fn status_style(harness: &Harness) -> ResolvedStyle {
        let buffer = harness.buf();
        buffer
            .get(Point {
                x: 0,
                y: buffer.size().h - 1,
            })
            .expect("status cell")
            .style
    }

    #[test]
    fn semantic_controls_survive_decorative_wrappers_and_reorder() -> AnyResult<()> {
        let store = store::Store::open(":memory:")?;
        let first = store.add_todo("first")?;
        let second = store.add_todo("second")?;
        let mut canopy = create_app(store, None)?;
        with_todo(&mut canopy, |todo, ctx| {
            let scope = ctx.node_id();
            let list = ctx.find_identity(scope, "todo.list")?.expect("keyed list");
            let frame = ctx.parent_of(list).expect("list frame");
            ctx.edit_structure(|ctx| {
                let wrapper = ctx.create_detached(Frame::new())?;
                ctx.detach(list)?;
                ctx.attach(wrapper, list)?;
                ctx.attach(frame, wrapper)
            })?;
            assert_eq!(ctx.find_identity(scope, "todo.list")?, Some(list));
            let first_node = todo.with_list(ctx, |list, ctx| {
                list.select_key(ctx, &first.id)?;
                Ok(list.selected_item().expect("first entry"))
            })?;
            todo.reconcile_items(ctx, vec![second.clone(), first.clone()])?;
            todo.with_list(ctx, |list, _| {
                assert_eq!(list.selected_key(), Some(&first.id));
                assert_eq!(list.selected_index(), Some(1));
                assert_eq!(list.selected_item(), Some(first_node));
                Ok(())
            })?;
            assert_eq!(todo.open_adder(ctx)?, Opened::Now);
            let field = ctx.with_widget(*todo.prompt.mounted()?, Prompt::field)?;
            assert_eq!(ctx.focused_node(), Some(field.into()));
            todo.adder.close(ctx).map(drop)
        })?;
        Ok(())
    }

    #[test]
    fn the_footer_names_the_app_and_the_help_key() -> AnyResult<()> {
        let store = store::Store::open(":memory:")?;
        let mut harness = Harness::from_canopy(create_app(store, None)?, Size::new(80, 24))?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("todo"));
        assert!(harness.tbuf().contains_text("ctrl+g: help"));
        Ok(())
    }

    #[test]
    fn repeated_modal_opening_keeps_one_dimming_effect() -> AnyResult<()> {
        let store = store::Store::open(":memory:")?;
        let mut harness = Harness::from_canopy(create_app(store, None)?, Size::new(80, 24))?;
        with_todo(&mut harness.canopy, |_, ctx| {
            let main = ctx.get_slot::<MainSlot>(ctx.node_id())?;
            ctx.set_effect(main, "test.shade", Some(effects::brightness(0.8)))
        })?;
        harness.render()?;
        let normal = status_style(&harness);
        harness.script("todo.enter_item()")?;
        let dimmed = status_style(&harness);
        assert_ne!(normal, dimmed);
        harness.script("todo.enter_item()")?;
        assert_eq!(status_style(&harness), dimmed);
        for _ in 0..2 {
            harness.canopy.apply_fixture("modal_open")?;
            harness.render()?;
            assert_eq!(status_style(&harness), dimmed);
        }
        harness.script("prompt.cancel()")?;
        assert_eq!(status_style(&harness), normal);
        Ok(())
    }
}
