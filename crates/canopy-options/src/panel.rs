//! The options panel: a modal dialog built from the schema, which shows each
//! value with a control for its kind.

use std::{rc::Rc, result::Result as StdResult, time::Duration};

use canopy::{
    Context, EventOutcome, Mount, NodeName, Setup, TypedId, ViewContext, Widget,
    commands::{Callback, ScriptEnum},
    error::Result,
    geom::{Point, Rect, Size},
    input::{
        Event, FrameworkBindingGroup, Intent, IntentName, IntentSpec, NavIntent,
        key::{Key, KeyCode},
        mouse,
    },
    layout::{CanvasContext, Direction, Edges, Layout, MeasureConstraints, Measurement, ScrollOp},
    render::Render,
    runtime::NoticePost,
    text,
};
use canopy_widgets::{
    Dialog, Frame, MenuRow,
    menu::{self, RowLayout},
    paste_line,
    rows::{self, Press, Rows},
};

use crate::{
    file::{Scope, display_path},
    model::{Item, Kind, Leaf, Value, assign_keys, join_path, panel_items},
    store::{Backend, Cleared, Source, StoreError, cleared_notice},
    widget::{display_value, source_mark, step_value},
};

/// The narrowest the text of the panel gets, without its padding and
/// borders.
const MIN_WIDTH: u32 = 42;

/// The widest the text of the panel gets, without its padding and borders.
const MAX_WIDTH: u32 = 70;

/// The columns that the padding and the borders of the panel add to its
/// text.
const CHROME_WIDTH: u32 = 4;

/// The bindings of the panel as it moves between rows and acts on them.
const BROWSE_BINDINGS: FrameworkBindingGroup = FrameworkBindingGroup::new("options.panel");

/// The bindings of the panel as it edits a value in its row.
const EDIT_BINDINGS: FrameworkBindingGroup = FrameworkBindingGroup::new("options.edit");

/// The binding groups that the panel's modal admits, one for each mode.
///
/// Each binding runs an intent that the panel accepts only in its mode, so
/// help lists the keys of the mode that the panel is in.
pub const BINDING_GROUPS: [FrameworkBindingGroup; 2] = [BROWSE_BINDINGS, EDIT_BINDINGS];

/// An action of the panel that a key runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanelIntent {
    /// Move the selection.
    Nav(NavIntent),
    /// Act on the selected row.
    Activate,
    /// Open the level of the selected row, step a choice to its next
    /// variant, or act on any other row.
    Forward,
    /// Go back one level, but not past the top.
    Pop,
    /// Go back one level, or close the panel at the top.
    Back,
    /// Close the panel from any level.
    Quit,
    /// Open the save menu.
    Save,
    /// Revert the selected leaf.
    Revert,
    /// Revert every leaf.
    RevertAll,
    /// Clear the selected leaf from the nearest file that sets it.
    Clear,
    /// Step the selected integer up.
    Increase,
    /// Step the selected integer down.
    Decrease,
    /// Delete the selected list item.
    Delete,
    /// Move the selected list item up.
    ShiftUp,
    /// Move the selected list item down.
    ShiftDown,
    /// Select every member of the selected set, or none if it holds all.
    ToggleAll,
    /// Commit the edit.
    Commit,
    /// Cancel the edit.
    CancelEdit,
    /// Delete the last character of the edit.
    Erase,
    /// Delete the text of the edit.
    EraseAll,
}

impl PanelIntent {
    /// The intents of the panel's own, which it registers. The navigation
    /// intents belong to Canopy.
    const OWN: [Self; 19] = [
        Self::Activate,
        Self::Forward,
        Self::Pop,
        Self::Back,
        Self::Quit,
        Self::Save,
        Self::Revert,
        Self::RevertAll,
        Self::Clear,
        Self::Increase,
        Self::Decrease,
        Self::Delete,
        Self::ShiftUp,
        Self::ShiftDown,
        Self::ToggleAll,
        Self::Commit,
        Self::CancelEdit,
        Self::Erase,
        Self::EraseAll,
    ];

    /// Return the intent that the keys of this action bind.
    const fn intent(self) -> Intent {
        let name = match self {
            Self::Nav(nav) => return Intent::Nav(nav),
            Self::Activate => "options.activate",
            Self::Forward => "options.forward",
            Self::Pop => "options.pop",
            Self::Back => "options.back",
            Self::Quit => "options.quit",
            Self::Save => "options.save",
            Self::Revert => "options.revert",
            Self::RevertAll => "options.revert_all",
            Self::Clear => "options.clear",
            Self::Increase => "options.increase",
            Self::Decrease => "options.decrease",
            Self::Delete => "options.delete",
            Self::ShiftUp => "options.shift_up",
            Self::ShiftDown => "options.shift_down",
            Self::ToggleAll => "options.toggle_all",
            Self::Commit => "options.edit.commit",
            Self::CancelEdit => "options.edit.cancel",
            Self::Erase => "options.edit.erase",
            Self::EraseAll => "options.edit.erase_all",
        };
        Intent::Named(IntentName::new(name))
    }

    /// Return the action that `intent` runs, if the panel has one.
    fn of(intent: Intent) -> Option<Self> {
        match intent {
            Intent::Nav(nav) => Some(Self::Nav(nav)),
            Intent::Named(_) => Self::OWN.into_iter().find(|own| own.intent() == intent),
        }
    }
}

/// The keys of the panel: the group of the mode, the key, the intent, and
/// what help says of it.
const KEYS: [(FrameworkBindingGroup, &str, PanelIntent, &str); 30] = [
    (
        BROWSE_BINDINGS,
        "Up",
        PanelIntent::Nav(NavIntent::Up),
        "Previous row",
    ),
    (
        BROWSE_BINDINGS,
        "k",
        PanelIntent::Nav(NavIntent::Up),
        "Previous row",
    ),
    (
        BROWSE_BINDINGS,
        "Down",
        PanelIntent::Nav(NavIntent::Down),
        "Next row",
    ),
    (
        BROWSE_BINDINGS,
        "j",
        PanelIntent::Nav(NavIntent::Down),
        "Next row",
    ),
    (
        BROWSE_BINDINGS,
        "PageUp",
        PanelIntent::Nav(NavIntent::PageUp),
        "Page up",
    ),
    (
        BROWSE_BINDINGS,
        "PageDown",
        PanelIntent::Nav(NavIntent::PageDown),
        "Page down",
    ),
    (
        BROWSE_BINDINGS,
        "Home",
        PanelIntent::Nav(NavIntent::First),
        "First row",
    ),
    (
        BROWSE_BINDINGS,
        "End",
        PanelIntent::Nav(NavIntent::Last),
        "Last row",
    ),
    (
        BROWSE_BINDINGS,
        "Enter",
        PanelIntent::Activate,
        "Change or open the selected row",
    ),
    (
        BROWSE_BINDINGS,
        "Space",
        PanelIntent::Activate,
        "Change or open the selected row",
    ),
    (
        BROWSE_BINDINGS,
        "l",
        PanelIntent::Forward,
        "Open the selected row, or step its option",
    ),
    (
        BROWSE_BINDINGS,
        "Right",
        PanelIntent::Forward,
        "Open the selected row, or step its option",
    ),
    (
        BROWSE_BINDINGS,
        "Esc",
        PanelIntent::Back,
        "Back, or close the panel",
    ),
    (BROWSE_BINDINGS, "q", PanelIntent::Quit, "Close the panel"),
    (BROWSE_BINDINGS, "h", PanelIntent::Pop, "Back"),
    (BROWSE_BINDINGS, "Left", PanelIntent::Pop, "Back"),
    (
        BROWSE_BINDINGS,
        "S",
        PanelIntent::Save,
        "Choose the file to save to",
    ),
    (
        BROWSE_BINDINGS,
        "x",
        PanelIntent::Revert,
        "Revert the unsaved value",
    ),
    (
        BROWSE_BINDINGS,
        "R",
        PanelIntent::RevertAll,
        "Revert every unsaved value",
    ),
    (
        BROWSE_BINDINGS,
        "X",
        PanelIntent::Clear,
        "Clear the option from its file",
    ),
    (
        BROWSE_BINDINGS,
        "+",
        PanelIntent::Increase,
        "Increase the number",
    ),
    (
        BROWSE_BINDINGS,
        "-",
        PanelIntent::Decrease,
        "Decrease the number",
    ),
    (BROWSE_BINDINGS, "d", PanelIntent::Delete, "Delete the item"),
    (
        BROWSE_BINDINGS,
        "K",
        PanelIntent::ShiftUp,
        "Move the item up",
    ),
    (
        BROWSE_BINDINGS,
        "J",
        PanelIntent::ShiftDown,
        "Move the item down",
    ),
    (
        BROWSE_BINDINGS,
        "A",
        PanelIntent::ToggleAll,
        "Select all, or none if all are selected",
    ),
    (
        EDIT_BINDINGS,
        "Enter",
        PanelIntent::Commit,
        "Commit the edit",
    ),
    (
        EDIT_BINDINGS,
        "Esc",
        PanelIntent::CancelEdit,
        "Cancel the edit",
    ),
    (
        EDIT_BINDINGS,
        "Backspace",
        PanelIntent::Erase,
        "Delete the last character",
    ),
    (
        EDIT_BINDINGS,
        "Ctrl+u",
        PanelIntent::EraseAll,
        "Delete the text",
    ),
];

/// Register the panel's intents and bind its keys.
pub fn register(setup: &mut Setup) -> Result<()> {
    for own in PanelIntent::OWN {
        let Intent::Named(name) = own.intent() else {
            continue;
        };
        let description = KEYS
            .iter()
            .find(|(_, _, bound, _)| *bound == own)
            .map_or("", |(_, _, _, description)| description);
        setup.register_intent(IntentSpec::new(
            name,
            format!("{description}, in the options panel"),
        )?)?;
    }
    for group in BINDING_GROUPS {
        KEYS.into_iter()
            .filter(|(member, ..)| *member == group)
            .fold(
                setup.keys(group, "**/options_panel/**/"),
                |table, (_, key, own, description)| table.key(key, description, own.intent()),
            )
            .bind()?;
    }
    Ok(())
}

/// The modal root of the options panel, in the overlay layer.
pub struct OptionsPanel {
    /// The store, and the body that the mount builds.
    mount: Mount<Rc<dyn Backend>, TypedId<PanelBody>>,
}

impl OptionsPanel {
    /// Build a panel for the options of `backend`.
    pub(crate) fn new(backend: Rc<dyn Backend>) -> Self {
        Self {
            mount: Mount::new(backend),
        }
    }

    /// Show the group at `group`, in quick mode if `quick` is set, and return
    /// the body, which takes the keys. The panel posts `on_close` when the user
    /// closes it, and the host then closes its modal.
    pub(crate) fn reset(
        &self,
        context: &mut dyn Context,
        on_close: Callback<()>,
        group: &str,
        quick: bool,
    ) -> Result<TypedId<PanelBody>> {
        let body = *self.mount.mounted()?;
        context.with_widget_mut(body, |body: &mut PanelBody, context| {
            body.reset(on_close, group, quick);
            body.show_level(context)
        })?;
        Ok(body)
    }
}

impl Widget for OptionsPanel {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn render(&mut self, render: &mut Render, _context: &dyn ViewContext) -> Result<()> {
        // The panel's rows are a menu's, so they take the menu's styles.
        render.push_layer("menu");
        Ok(())
    }

    fn on_mount(&mut self, context: &mut dyn Context) -> Result<()> {
        self.mount.mount(|backend| {
            let me = context.node_id();
            let (dialog, body) = Dialog::new()
                .with_title("Options")
                .with_max_width(MAX_WIDTH + CHROME_WIDTH)
                .add(context, me, PanelBody::new(Rc::clone(backend)))?;
            let frame = Dialog::frame(context, dialog)?;
            context.update(body, |body: &mut PanelBody| body.frame = Some(frame))?;
            Ok(body)
        })
    }

    fn on_unmount(&mut self, _context: &mut dyn Context) {
        self.mount.unmount();
    }
}

/// What one level of the panel shows.
#[derive(Clone, Debug, PartialEq, Eq)]
enum LevelKind {
    /// The items of a group.
    Group(String),
    /// The variants of a choice leaf.
    Variants(String),
    /// The members of a set leaf.
    Set(String),
    /// The variants of an order leaf, in its order.
    Order(String),
    /// The items of a list leaf.
    List(String),
    /// The files that a save can write.
    Save,
}

/// One level of the panel, with its selection.
#[derive(Clone, Debug)]
struct Level {
    /// What the level shows.
    kind: LevelKind,
    /// The rows, keyed by what each does. [`PanelBody::sync`] takes them from
    /// the store, which can change them at any time.
    rows: Rows<Action>,
    /// Whether a value changed on this level, for a level that takes more
    /// than one step, so that leaving it in quick mode closes the panel.
    changed: bool,
}

impl Level {
    /// A level that shows `kind`, with nothing changed. It has no rows until
    /// the panel takes them, and then the first is selected.
    const fn new(kind: LevelKind) -> Self {
        Self {
            kind,
            rows: Rows::new(),
            changed: false,
        }
    }
}

/// When a change closes the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Close {
    /// A change leaves the panel open.
    Never,
    /// Quick mode: a change closes the panel. A set, an order, or a list
    /// closes it as the user leaves its level.
    OnChange,
}

/// What an inline edit changes.
#[derive(Clone, Debug, PartialEq, Eq)]
enum EditTarget {
    /// The value of the leaf.
    Value,
    /// One item of a list, or a new item at the end.
    ListItem(Option<ItemTarget>),
}

/// The list item that an edit changes, as it was when the edit began.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ItemTarget {
    /// The item's place in the list.
    index: usize,
    /// The item's text.
    original: String,
}

impl ItemTarget {
    /// Return the place of the edited item in `items`: its place if it still
    /// holds the item, or else the only other place that does. A write
    /// during the edit can move the item, remove it, or leave copies of it,
    /// so no place, or more than one other, means the item is lost.
    fn find(&self, items: &[String]) -> Option<usize> {
        if items.get(self.index) == Some(&self.original) {
            return Some(self.index);
        }
        let mut others = items
            .iter()
            .enumerate()
            .filter(|(_, item)| **item == self.original)
            .map(|(index, _)| index);
        match (others.next(), others.next()) {
            (Some(index), None) => Some(index),
            _ => None,
        }
    }
}

/// An inline edit of a text, an integer, or a list item.
#[derive(Clone, Debug)]
struct Edit {
    /// The leaf path.
    path: String,
    /// The text so far.
    buffer: String,
    /// What the edit changes.
    target: EditTarget,
}

/// What the panel does with keys.
#[derive(Clone, Debug)]
enum Mode {
    /// Move between rows and act on them.
    Browse,
    /// Edit a value in its row.
    Edit(Edit),
}

/// What a row does when it is activated, which is also its key: the selection
/// stays on the row that does the same as before. An item of an order or a list
/// is known by its place, because a list can hold equal items.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Action {
    /// Act on a leaf.
    Leaf(String),
    /// Open a group.
    Group(String),
    /// Choose a variant of a choice.
    Variant(String),
    /// Toggle a member of a set.
    Member(String),
    /// A variant of an order, at its place.
    OrderItem(usize),
    /// Edit an item of a list.
    ListItem(usize),
    /// Add an item to a list.
    ListAdd,
    /// Save the unsaved values to the file of a scope.
    Save(Scope),
}

/// One row of the panel.
#[derive(Clone, Debug)]
struct Row {
    /// The accelerator.
    key: Option<char>,
    /// The label.
    label: String,
    /// The value, drawn as its control.
    value: String,
    /// Whether the value reads quietly, as for a default of an optional
    /// leaf.
    muted: bool,
    /// The source mark.
    mark: &'static str,
    /// What the row does.
    action: Action,
}

/// Return the columns of the panel's `rows`. Every row keeps the mark
/// gutter, so a mark that comes or goes never moves the values.
fn row_layout(rows: &[MenuRow]) -> RowLayout {
    RowLayout {
        marks: true,
        ..RowLayout::fit(rows)
    }
}

impl Row {
    /// Return what the row shows, as a menu row.
    fn menu_row(&self) -> MenuRow {
        MenuRow::new(self.key, self.label.clone())
            .with_value(self.value.clone())
            .with_muted(self.muted)
            .with_mark(self.mark)
    }
}

/// The body of the options panel, which draws the rows and reads the keys.
pub struct PanelBody {
    /// The store.
    backend: Rc<dyn Backend>,
    /// Closes the panel, once a host opened it.
    on_close: Option<Callback<()>>,
    /// The frame, to retitle.
    frame: Option<TypedId<Frame>>,
    /// When a change closes the panel.
    close: Close,
    /// The levels, from the opened group to the current one.
    levels: Vec<Level>,
    /// What the panel does with keys.
    mode: Mode,
}

impl PanelBody {
    /// Build a body for the options of `backend`.
    fn new(backend: Rc<dyn Backend>) -> Self {
        Self {
            backend,
            on_close: None,
            frame: None,
            close: Close::Never,
            levels: vec![Level::new(LevelKind::Group(String::new()))],
            mode: Mode::Browse,
        }
    }

    /// Start again at the group at `group`. The caller shows the level.
    fn reset(&mut self, on_close: Callback<()>, group: &str, quick: bool) {
        self.on_close = Some(on_close);
        self.close = if quick { Close::OnChange } else { Close::Never };
        self.levels = vec![Level::new(LevelKind::Group(group.to_string()))];
        self.mode = Mode::Browse;
    }

    /// Return the current level.
    fn level(&self) -> &Level {
        self.levels.last().expect("the panel always has a level")
    }

    /// Return the current level, for a change.
    fn level_mut(&mut self) -> &mut Level {
        self.levels
            .last_mut()
            .expect("the panel always has a level")
    }

    /// Return the title of the current level.
    fn title(&self) -> String {
        let schema = self.backend.schema();
        let mut parts = vec!["Options".to_string()];
        for level in &self.levels {
            let path = match &level.kind {
                LevelKind::Group(path)
                | LevelKind::Variants(path)
                | LevelKind::Set(path)
                | LevelKind::Order(path)
                | LevelKind::List(path) => path,
                LevelKind::Save => {
                    parts.push("save".to_string());
                    continue;
                }
            };
            if path.is_empty() {
                continue;
            }
            let label = schema
                .leaf(path)
                .map(|leaf| leaf.label)
                .or_else(|| schema.group(path).map(|group| group.label))
                .unwrap_or_default();
            if parts.last().map(String::as_str) != Some(label) {
                parts.push(label.to_string());
            }
        }
        let mut title = parts.join(" › ");
        if self.close == Close::OnChange {
            title.push_str(" (quick)");
        }
        title
    }

    /// Show the current level after another: its title, and its rows from the
    /// top, scrolled only as far as its selection needs.
    fn show_level(&mut self, context: &mut dyn Context) -> Result<()> {
        context.scroll(ScrollOp::To(Point::ZERO));
        self.settle(context);
        let title = self.title();
        if let Some(frame) = self.frame {
            context.update(frame, |frame: &mut Frame| frame.set_title(title))?;
        }
        Ok(())
    }

    /// Take the rows of the current level as they are now, keep the selection
    /// on its row or move it to a neighbor, and return the rows.
    fn sync(&mut self) -> Vec<Row> {
        let rows = self.rows();
        self.level_mut()
            .rows
            .set(rows.iter().map(|row| rows::Row::new(row.action.clone())));
        rows
    }

    /// Take the rows as they are now, and show the selected one, after an
    /// action of the user.
    fn settle(&mut self, context: &mut dyn Context) {
        self.sync();
        self.level().rows.reveal(context);
    }

    /// Return the rows of the current level.
    fn rows(&self) -> Vec<Row> {
        let schema = self.backend.schema();
        match &self.level().kind {
            LevelKind::Group(path) => {
                let Some(group) = schema.group(path) else {
                    return Vec::new();
                };
                panel_items(group, path)
                    .into_iter()
                    .map(|(holder, item)| self.item_row(&holder, item))
                    .collect()
            }
            LevelKind::Variants(path) => {
                let Some(leaf) = schema.leaf(path) else {
                    return Vec::new();
                };
                let current = self.backend.get(path);
                variant_rows(leaf, |name| {
                    let chosen = current.as_ref() == Some(&Value::Choice(name.to_string()));
                    (
                        if chosen { "(•)" } else { "( )" },
                        Action::Variant(name.to_string()),
                    )
                })
            }
            LevelKind::Set(path) => {
                let Some(leaf) = schema.leaf(path) else {
                    return Vec::new();
                };
                let members = self.set_members(path);
                variant_rows(leaf, |name| {
                    let checked = members.iter().any(|member| member == name);
                    (
                        if checked { "[x]" } else { "[ ]" },
                        Action::Member(name.to_string()),
                    )
                })
            }
            LevelKind::Order(path) => self.order_rows(path),
            LevelKind::List(path) => {
                let mut rows: Vec<Row> = self
                    .list_items(path)
                    .into_iter()
                    .enumerate()
                    .map(|(index, item)| Row {
                        key: None,
                        label: item,
                        value: String::new(),
                        muted: false,
                        mark: " ",
                        action: Action::ListItem(index),
                    })
                    .collect();
                rows.push(Row {
                    key: Some('a'),
                    label: "add an item".into(),
                    value: String::new(),
                    muted: true,
                    mark: " ",
                    action: Action::ListAdd,
                });
                rows
            }
            LevelKind::Save => {
                // The rows take keys as options do, so none is a key that
                // the panel reserves.
                let mut keys = [None, None];
                let [global, local] = &mut keys;
                assign_keys(&mut [("global", global), ("local", local)]);
                Scope::ALL
                    .iter()
                    .zip(keys)
                    .map(|(&scope, key)| {
                        let target = self.backend.save_target(scope);
                        Row {
                            key,
                            label: scope.label().to_string(),
                            muted: target.is_none(),
                            value: target.map_or_else(
                                || format!("no {} file", scope.name()),
                                |file| display_path(&file),
                            ),
                            mark: " ",
                            action: Action::Save(scope),
                        }
                    })
                    .collect()
            }
        }
    }

    /// Return one row for each variant of the order leaf at `path`, in its
    /// order, numbered by place.
    fn order_rows(&self, path: &str) -> Vec<Row> {
        let Some(leaf) = self.leaf(path) else {
            return Vec::new();
        };
        self.list_items(path)
            .into_iter()
            .enumerate()
            .map(|(index, name)| Row {
                key: None,
                label: display_value(&leaf, &Value::Choice(name)),
                value: format!("{}", index + 1),
                muted: true,
                mark: " ",
                action: Action::OrderItem(index),
            })
            .collect()
    }

    /// Return the row for one item of the group at `group`.
    fn item_row(&self, group: &str, item: &Item) -> Row {
        let path = join_path(group, item.name());
        match item {
            Item::Group(child) => Row {
                key: child.key,
                label: child.label.to_string(),
                value: "...".into(),
                muted: true,
                // A group with a live value below it shows the live mark, so
                // a change shows at every level above it.
                mark: if self.backend.has_live_at(&path) {
                    source_mark(&Source::Live)
                } else {
                    " "
                },
                action: Action::Group(path),
            },
            Item::Leaf(leaf) => {
                let value = self.backend.get(&path).unwrap_or(Value::Unset);
                let (shown, muted) = control(leaf, &value);
                let source = self.backend.source(&path);
                Row {
                    key: leaf.key,
                    label: leaf.label.to_string(),
                    value: shown,
                    muted,
                    mark: source_mark(&source),
                    action: Action::Leaf(path),
                }
            }
        }
    }

    /// Return the members of the set leaf at `path`.
    fn set_members(&self, path: &str) -> Vec<String> {
        match self.backend.get(path) {
            Some(Value::Set(members)) => members,
            _ => Vec::new(),
        }
    }

    /// Return the items of the list leaf at `path`.
    fn list_items(&self, path: &str) -> Vec<String> {
        match self.backend.get(path) {
            Some(Value::List(items)) => items,
            _ => Vec::new(),
        }
    }

    /// Return the leaf at `path`.
    fn leaf(&self, path: &str) -> Option<Leaf> {
        self.backend.schema().leaf(path).cloned()
    }

    /// Return the path of the leaf that the current level edits, if it is a
    /// submenu of one leaf.
    fn level_leaf(&self) -> Option<String> {
        match &self.level().kind {
            LevelKind::Variants(path)
            | LevelKind::Set(path)
            | LevelKind::Order(path)
            | LevelKind::List(path) => Some(path.clone()),
            LevelKind::Group(_) | LevelKind::Save => None,
        }
    }

    /// Return the path of the leaf of the selected row, or of the current
    /// submenu.
    fn selected_leaf(&self) -> Option<String> {
        if let Some(path) = self.level_leaf() {
            return Some(path);
        }
        match self.selected_action() {
            Some(Action::Leaf(path)) => Some(path),
            _ => None,
        }
    }

    /// Return the character of a `key` that the panel takes itself: an
    /// accelerator as it browses, or a character of an edit.
    fn typed(&self, key: Key) -> Option<char> {
        let key = key.normalize();
        let KeyCode::Char(c) = key.key else {
            return None;
        };
        if key.mods.ctrl || key.mods.alt {
            return None;
        }
        match &self.mode {
            Mode::Browse => self.accelerator(c).map(|_| c),
            Mode::Edit(_) => Some(c),
        }
    }

    /// Return whether an edit is open and `key` is one that moves through a
    /// view. The edit keeps such a key, which would otherwise scroll the row
    /// of the edit out of view.
    const fn holds(&self, key: Key) -> bool {
        matches!(self.mode, Mode::Edit(_))
            && matches!(
                key.key,
                KeyCode::Up
                    | KeyCode::Down
                    | KeyCode::PageUp
                    | KeyCode::PageDown
                    | KeyCode::Home
                    | KeyCode::End
            )
    }

    /// Return the action of the row whose accelerator is `c`.
    fn accelerator(&self, c: char) -> Option<Action> {
        self.rows()
            .into_iter()
            .find(|row| row.key == Some(c))
            .map(|row| row.action)
    }

    /// Return the action of the selected row.
    fn selected_action(&self) -> Option<Action> {
        self.level().rows.selected().cloned()
    }

    /// Return the path of the set leaf of the selected row, or of the
    /// current checklist.
    fn selected_set(&self) -> Option<String> {
        self.selected_leaf().filter(|path| {
            self.leaf(path)
                .is_some_and(|leaf| matches!(leaf.kind, Kind::Set(_)))
        })
    }

    /// Select every member of the selected set, or none if it holds every
    /// member already.
    fn toggle_all(&mut self, context: &mut dyn Context) -> Result<()> {
        let Some(path) = self.selected_set() else {
            return Ok(());
        };
        let Some(leaf) = self.leaf(&path) else {
            return Ok(());
        };
        let all: Vec<String> = leaf
            .kind
            .variants()
            .iter()
            .map(|variant| variant.name.to_string())
            .collect();
        let members = self.set_members(&path);
        let next = if all.iter().all(|name| members.contains(name)) {
            Vec::new()
        } else {
            all
        };
        if self.write(context, &path, Value::Set(next))? {
            self.changed(context)?;
        }
        Ok(())
    }

    /// Return whether the selected row is an integer leaf.
    fn selected_int(&self) -> bool {
        match self.selected_action() {
            Some(Action::Leaf(path)) => self
                .leaf(&path)
                .is_some_and(|leaf| matches!(leaf.kind, Kind::Int { .. })),
            _ => false,
        }
    }

    /// Return whether `intent` acts in the panel's current state.
    fn accepts(&self, intent: PanelIntent) -> bool {
        match &self.mode {
            Mode::Edit(_) => matches!(
                intent,
                PanelIntent::Commit
                    | PanelIntent::CancelEdit
                    | PanelIntent::Erase
                    | PanelIntent::EraseAll
            ),
            Mode::Browse => match intent {
                PanelIntent::Back | PanelIntent::Quit => true,
                PanelIntent::Nav(nav) => self.level().rows.accepts(nav),
                PanelIntent::Activate | PanelIntent::Forward => !self.level().rows.is_empty(),
                PanelIntent::Save => self.level().kind != LevelKind::Save,
                PanelIntent::Pop => self.levels.len() > 1,
                PanelIntent::Revert => self
                    .selected_leaf()
                    .is_some_and(|path| self.backend.has_live_at(&path)),
                PanelIntent::RevertAll => self.backend.has_live_at(""),
                PanelIntent::Clear => self
                    .selected_leaf()
                    .is_some_and(|path| matches!(self.backend.source(&path), Source::File { .. })),
                PanelIntent::Increase | PanelIntent::Decrease => self.selected_int(),
                PanelIntent::Delete => matches!(self.selected_action(), Some(Action::ListItem(_))),
                PanelIntent::ShiftUp | PanelIntent::ShiftDown => matches!(
                    self.selected_action(),
                    Some(Action::ListItem(_) | Action::OrderItem(_))
                ),
                PanelIntent::ToggleAll => self.selected_set().is_some(),
                _ => false,
            },
        }
    }

    /// Ask the host to close the panel, which it does as this dispatch ends.
    fn close(&mut self, context: &mut dyn Context) -> Result<()> {
        self.mode = Mode::Browse;
        match &self.on_close {
            Some(on_close) => context.post(&on_close.call(())),
            None => Ok(()),
        }
    }

    /// Go back one level, or close the panel at the top.
    fn back(&mut self, context: &mut dyn Context) -> Result<()> {
        if self.levels.len() > 1 {
            let left = self.levels.pop().expect("more than one level");
            // Quick mode closes once a level of many steps is done.
            if self.close == Close::OnChange && left.changed {
                return self.close(context);
            }
            self.show_level(context)
        } else {
            self.close(context)
        }
    }

    /// Open a level, with its first row selected.
    fn push(&mut self, context: &mut dyn Context, kind: LevelKind) -> Result<()> {
        self.levels.push(Level::new(kind));
        self.show_level(context)
    }

    /// Note a completed change: in quick mode, close the panel. A set, an
    /// order, or a list takes more than one step, so its level stays open
    /// until the user leaves it.
    fn changed(&mut self, context: &mut dyn Context) -> Result<()> {
        if self.close == Close::Never {
            return Ok(());
        }
        let level = self.level_mut();
        if matches!(
            level.kind,
            LevelKind::Set(_) | LevelKind::Order(_) | LevelKind::List(_)
        ) {
            level.changed = true;
            return Ok(());
        }
        self.close(context)
    }

    /// Write a live value, and report its error as a toast.
    fn write(&self, context: &mut dyn Context, path: &str, value: Value) -> Result<bool> {
        match self.backend.set(context, path, value)? {
            Ok(_) => Ok(true),
            Err(error) => {
                context.notify(NoticePost::error(error.to_string()))?;
                Ok(false)
            }
        }
    }

    /// Act on the selected row.
    fn activate(&mut self, context: &mut dyn Context) -> Result<()> {
        let Some(action) = self.selected_action() else {
            return Ok(());
        };
        match action {
            Action::Group(path) => self.push(context, LevelKind::Group(path)),
            Action::Leaf(path) => self.activate_leaf(context, &path),
            Action::Variant(name) => {
                let Some(path) = self.level_leaf() else {
                    return Ok(());
                };
                if self.write(context, &path, Value::Choice(name))? {
                    self.levels.pop();
                    self.show_level(context)?;
                    self.changed(context)?;
                }
                Ok(())
            }
            Action::Member(name) => {
                let Some(path) = self.level_leaf() else {
                    return Ok(());
                };
                let mut members = self.set_members(&path);
                if let Some(index) = members.iter().position(|member| *member == name) {
                    members.remove(index);
                } else {
                    members.push(name);
                }
                let order: Vec<&str> = self.leaf(&path).map_or_else(Vec::new, |leaf| {
                    leaf.kind
                        .variants()
                        .iter()
                        .map(|variant| variant.name)
                        .collect()
                });
                members.sort_by_key(|member| order.iter().position(|name| name == member));
                if self.write(context, &path, Value::Set(members))? {
                    self.changed(context)?;
                }
                Ok(())
            }
            // An order's variants move with the shift keys, and do nothing
            // on their own.
            Action::OrderItem(_) => Ok(()),
            Action::ListItem(index) => {
                let Some(path) = self.level_leaf() else {
                    return Ok(());
                };
                let buffer = self
                    .list_items(&path)
                    .get(index)
                    .cloned()
                    .unwrap_or_default();
                self.mode = Mode::Edit(Edit {
                    path,
                    buffer: buffer.clone(),
                    target: EditTarget::ListItem(Some(ItemTarget {
                        index,
                        original: buffer,
                    })),
                });
                Ok(())
            }
            Action::ListAdd => {
                let Some(path) = self.level_leaf() else {
                    return Ok(());
                };
                self.mode = Mode::Edit(Edit {
                    path,
                    buffer: String::new(),
                    target: EditTarget::ListItem(None),
                });
                Ok(())
            }
            Action::Save(scope) => self.save(context, scope),
        }
    }

    /// Act on the leaf at `path`.
    fn activate_leaf(&mut self, context: &mut dyn Context, path: &str) -> Result<()> {
        let Some(leaf) = self.leaf(path) else {
            return Ok(());
        };
        let value = self.backend.get(path).unwrap_or(Value::Unset);
        match &leaf.kind {
            Kind::Bool => {
                // An unset optional bool reads as off.
                let current = value == Value::Bool(true);
                if self.write(context, path, Value::Bool(!current))? {
                    self.changed(context)?;
                }
                Ok(())
            }
            Kind::Choice(_) => {
                self.push(context, LevelKind::Variants(path.to_string()))?;
                if let Value::Choice(name) = value {
                    self.level_mut().rows.select(&Action::Variant(name));
                }
                Ok(())
            }
            Kind::Set(_) => self.push(context, LevelKind::Set(path.to_string())),
            Kind::Order(_) => self.push(context, LevelKind::Order(path.to_string())),
            Kind::List => self.push(context, LevelKind::List(path.to_string())),
            Kind::Int { .. } | Kind::Text => {
                let buffer = match value {
                    Value::Unset => String::new(),
                    other => other.to_string(),
                };
                self.mode = Mode::Edit(Edit {
                    path: path.to_string(),
                    buffer,
                    target: EditTarget::Value,
                });
                Ok(())
            }
        }
    }

    /// Commit the inline edit.
    fn commit(&mut self, context: &mut dyn Context, edit: Edit) -> Result<()> {
        let Some(leaf) = self.leaf(&edit.path) else {
            return Ok(());
        };
        let text = edit.buffer.trim().to_string();
        // The place of an item that the edit adds.
        let mut added = None;
        let value = match edit.target {
            EditTarget::Value => match &leaf.kind {
                _ if text.is_empty() && leaf.optional => Value::Unset,
                Kind::Int { .. } => {
                    let Ok(number) = text.parse::<i64>() else {
                        context.notify(NoticePost::error(format!("{text:?} is not an integer")))?;
                        self.mode = Mode::Edit(edit);
                        return Ok(());
                    };
                    Value::Int(number)
                }
                _ => Value::Text(edit.buffer.clone()),
            },
            EditTarget::ListItem(ref target) => {
                let mut items = self.list_items(&edit.path);
                let found = target.as_ref().map(|target| target.find(&items));
                match found {
                    Some(None) => {
                        context.notify(NoticePost::error(
                            "The item changed while it was being edited",
                        ))?;
                        self.mode = Mode::Edit(edit);
                        return Ok(());
                    }
                    Some(Some(index)) if text.is_empty() => {
                        items.remove(index);
                    }
                    Some(Some(index)) => items[index].clone_from(&text),
                    None if text.is_empty() => {
                        self.mode = Mode::Browse;
                        return Ok(());
                    }
                    None => {
                        added = Some(items.len());
                        items.push(text);
                    }
                }
                list_value(&leaf, items)
            }
        };
        self.mode = Mode::Browse;
        if self.write(context, &edit.path, value)? {
            // A new item takes the selection, so the shift keys can move it.
            if let Some(place) = added {
                self.sync();
                self.level_mut().rows.select(&Action::ListItem(place));
            }
            self.changed(context)?;
        } else {
            self.mode = Mode::Edit(edit);
        }
        Ok(())
    }

    /// Delete the selected list item.
    fn delete_item(&mut self, context: &mut dyn Context) -> Result<()> {
        let Some(path) = self.level_leaf() else {
            return Ok(());
        };
        let Some(leaf) = self.leaf(&path) else {
            return Ok(());
        };
        let Some(Action::ListItem(index)) = self.selected_action() else {
            return Ok(());
        };
        let mut items = self.list_items(&path);
        if index >= items.len() {
            return Ok(());
        }
        items.remove(index);
        if self.write(context, &path, list_value(&leaf, items))? {
            self.changed(context)?;
        }
        Ok(())
    }

    /// Move the selected item of a list or an order by `delta` places, and the
    /// selection with it.
    fn shift_item(&mut self, context: &mut dyn Context, delta: isize) -> Result<()> {
        let Some(path) = self.level_leaf() else {
            return Ok(());
        };
        let Some(leaf) = self.leaf(&path) else {
            return Ok(());
        };
        let (index, at): (usize, fn(usize) -> Action) = match self.selected_action() {
            Some(Action::ListItem(index)) => (index, Action::ListItem),
            Some(Action::OrderItem(index)) => (index, Action::OrderItem),
            _ => return Ok(()),
        };
        let mut items = self.list_items(&path);
        let Some(target) = index.checked_add_signed(delta) else {
            return Ok(());
        };
        if index >= items.len() || target >= items.len() {
            return Ok(());
        }
        items.swap(index, target);
        if self.write(context, &path, list_value(&leaf, items))? {
            self.level_mut().rows.select(&at(target));
            self.changed(context)?;
        }
        Ok(())
    }

    /// Run `intent`.
    fn run(&mut self, context: &mut dyn Context, intent: PanelIntent) -> Result<()> {
        match intent {
            PanelIntent::Nav(nav) => {
                self.level_mut().rows.navigate(context, nav);
            }
            PanelIntent::Activate => self.activate(context)?,
            PanelIntent::Forward => self.forward(context)?,
            PanelIntent::Pop | PanelIntent::Back => self.back(context)?,
            PanelIntent::Quit => self.close(context)?,
            PanelIntent::Save => self.push(context, LevelKind::Save)?,
            PanelIntent::Revert => {
                if let Some(path) = self.selected_leaf() {
                    self.backend.revert(context, Some(&path))?;
                }
            }
            PanelIntent::RevertAll => {
                self.backend.revert(context, None)?;
                context.notify(NoticePost::info("Reverted unsaved options"))?;
            }
            PanelIntent::Clear => {
                if let Some(path) = self.selected_leaf() {
                    // A deferred clear posts its own notice when it runs.
                    let result = self.backend.clear(context, &path)?;
                    if let Some(result) = result.map(Cleared::done).transpose() {
                        report(context, result, |file| {
                            cleared_notice(&path, file.as_deref())
                        })?;
                    }
                }
            }
            PanelIntent::Increase => self.step(context, 1)?,
            PanelIntent::Decrease => self.step(context, -1)?,
            PanelIntent::Delete => self.delete_item(context)?,
            PanelIntent::ShiftUp => self.shift_item(context, -1)?,
            PanelIntent::ShiftDown => self.shift_item(context, 1)?,
            PanelIntent::ToggleAll => self.toggle_all(context)?,
            PanelIntent::Commit => {
                if let Mode::Edit(edit) = self.mode.clone() {
                    self.commit(context, edit)?;
                }
            }
            PanelIntent::CancelEdit => {
                self.mode = Mode::Browse;
            }
            PanelIntent::Erase => {
                if let Mode::Edit(edit) = &mut self.mode {
                    edit.buffer.pop();
                }
            }
            PanelIntent::EraseAll => {
                if let Mode::Edit(edit) = &mut self.mode {
                    edit.buffer.clear();
                }
            }
        }
        Ok(())
    }

    /// Take a character that [`Self::typed`] returns: add it to the edit, or
    /// activate the row of its accelerator.
    fn type_char(&mut self, context: &mut dyn Context, c: char) -> Result<()> {
        if let Mode::Edit(edit) = &mut self.mode {
            edit.buffer.push(c);
            return Ok(());
        }
        if let Some(action) = self.accelerator(c) {
            self.level_mut().rows.select(&action);
            self.activate(context)?;
        }
        Ok(())
    }

    /// Take a press of the left button, and return whether it did anything. A
    /// press on a row selects it, or acts on it if it was selected already. A
    /// press during an edit ends the edit as Enter does, and does no more,
    /// because the end of an edit can move the rows under the pointer.
    fn press(&mut self, context: &mut dyn Context, event: &mouse::MouseEvent) -> Result<bool> {
        if matches!(self.mode, Mode::Edit(_)) {
            self.run(context, PanelIntent::Commit)?;
            return Ok(true);
        }
        let press = self.level_mut().rows.press(context, event);
        if press == Some(Press::Again) {
            self.activate(context)?;
        }
        Ok(press.is_some())
    }

    /// Step the selected integer by `delta`.
    fn step(&mut self, context: &mut dyn Context, delta: i64) -> Result<()> {
        if let Some(path) = self.selected_leaf()
            && let Some(leaf) = self.leaf(&path)
            && let Some(value) = self.backend.get(&path)
            && let Some(next) = step_value(&leaf, &value, delta)
            && self.write(context, &path, next)?
        {
            self.changed(context)?;
        }
        Ok(())
    }

    /// Step the choice of the selected row to its next variant, or act on
    /// any other row.
    fn forward(&mut self, context: &mut dyn Context) -> Result<()> {
        if let Some(Action::Leaf(path)) = self.selected_action()
            && let Some(leaf) = self.leaf(&path)
            && matches!(leaf.kind, Kind::Choice(_))
        {
            let current = self.backend.get(&path).unwrap_or(Value::Unset);
            if let Some(next) = step_value(&leaf, &current, 1)
                && self.write(context, &path, next)?
            {
                self.changed(context)?;
            }
            return Ok(());
        }
        self.activate(context)
    }

    /// Save the unsaved values to the file of `scope`, and leave the save
    /// level.
    fn save(&mut self, context: &mut dyn Context, scope: Scope) -> Result<()> {
        self.levels.pop();
        self.show_level(context)?;
        let result = self.backend.save(context, scope)?;
        let saved = result.is_ok();
        // A deferred save posts its own notice when it runs.
        if let Some(result) = result.map(|saved| saved.notice()).transpose() {
            report(context, result, |notice| notice)?;
        }
        if saved {
            self.changed(context)?;
        }
        Ok(())
    }

    /// Return the width the text of the panel wants.
    fn natural_width(&self) -> u32 {
        let rows: Vec<MenuRow> = self.rows().iter().map(Row::menu_row).collect();
        let layout = row_layout(&rows);
        let row_width = rows
            .iter()
            .map(|row| row.width(layout))
            .max()
            .unwrap_or_default();
        let title = text::width(&self.title()).saturating_add(4);
        row_width.max(title).clamp(MIN_WIDTH, MAX_WIDTH)
    }

    /// Return the height the panel wants: a line for each row.
    fn natural_height(&self) -> u32 {
        u32::try_from(self.rows().len().max(1)).unwrap_or(u32::MAX)
    }
}

/// Report the result of a store action as a toast.
fn report<T>(
    context: &mut dyn Context,
    result: StdResult<T, StoreError>,
    done: impl FnOnce(T) -> String,
) -> Result<()> {
    context.notify(match result {
        Ok(value) => NoticePost::info(done(value)),
        Err(error) => NoticePost::error(error.to_string()),
    })
}

/// Return a list value for `leaf`, which is unset when an optional list has
/// no items.
fn list_value(leaf: &Leaf, items: Vec<String>) -> Value {
    if items.is_empty() && leaf.optional {
        Value::Unset
    } else {
        Value::List(items)
    }
}

/// Return one row for each variant of `leaf`, with the mark and the action
/// that `row` gives for the variant's name.
fn variant_rows(leaf: &Leaf, row: impl Fn(&str) -> (&'static str, Action)) -> Vec<Row> {
    leaf.kind
        .variants()
        .iter()
        .map(|variant| {
            let (value, action) = row(variant.name);
            Row {
                key: variant.key,
                label: variant.label.to_string(),
                value: value.into(),
                muted: false,
                mark: " ",
                action,
            }
        })
        .collect()
}

/// Return the control text of a leaf value, and whether it reads quietly.
fn control(leaf: &Leaf, value: &Value) -> (String, bool) {
    match (&leaf.kind, value) {
        // A set shows its members only in its checklist, so the row stays
        // short whatever the set holds.
        (Kind::Set(_), _) => ("...".into(), true),
        (Kind::Order(_), _) => (display_value(leaf, value), false),
        (_, Value::Unset) => ("default".into(), true),
        (Kind::Bool, Value::Bool(true)) => ("[x]".into(), false),
        (Kind::Bool, _) => ("[ ]".into(), false),
        (Kind::Int { .. }, Value::Int(number)) => (format!("‹ {number} ›"), false),
        (Kind::Choice(_), _) => (format!("{} ▾", display_value(leaf, value)), false),
        (Kind::Text, Value::Text(text)) if text.is_empty() => ("(empty)".into(), true),
        (Kind::List, Value::List(items)) => {
            let count = items.len();
            let noun = if count == 1 { "item" } else { "items" };
            (format!("{count} {noun} ..."), false)
        }
        _ => (value.to_string(), false),
    }
}

impl Widget for PanelBody {
    fn layout(&self) -> Layout {
        Layout::fill()
            .direction(Direction::Column)
            .padding(Edges::new(0, 1, 0, 1))
    }

    fn measure(&self, constraints: MeasureConstraints) -> Measurement {
        constraints.clamp(Size::new(self.natural_width(), self.natural_height()))
    }

    fn canvas(&self, view: Size, _context: &CanvasContext) -> Size {
        // The height is that of the rows as they are now, because the store can
        // change them between two actions of the user.
        Size::new(view.w, self.natural_height())
    }

    fn reveal_anchor(&self, content: Size) -> Option<Rect> {
        self.level().rows.anchor(content)
    }

    fn accept_focus(&self, _context: &dyn ViewContext) -> bool {
        true
    }

    fn on_mount(&mut self, context: &mut dyn Context) -> Result<()> {
        context.observe_layout(context.node_id())
    }

    fn poll(&mut self, context: &mut dyn Context) -> Result<Option<Duration>> {
        self.sync();
        self.level().rows.keep_in_view(context);
        Ok(None)
    }

    fn accepts_key(&self, key: Key, _context: &dyn ViewContext) -> bool {
        self.typed(key).is_some() || self.holds(key)
    }

    fn on_key(&mut self, key: Key, context: &mut dyn Context) -> Result<()> {
        self.sync();
        if let Some(c) = self.typed(key) {
            self.type_char(context, c)?;
            self.settle(context);
        }
        Ok(())
    }

    fn accepts_intent(&self, intent: Intent, context: &dyn ViewContext) -> bool {
        // An accelerator of the level and a character of an edit stay the
        // panel's own, whatever the bindings run with their keys.
        let typed = context
            .offered_key()
            .is_some_and(|key| self.typed(key).is_some());
        !typed && PanelIntent::of(intent).is_some_and(|intent| self.accepts(intent))
    }

    fn on_intent(&mut self, intent: Intent, context: &mut dyn Context) -> Result<()> {
        self.sync();
        let Some(intent) = PanelIntent::of(intent).filter(|intent| self.accepts(*intent)) else {
            return Ok(());
        };
        self.run(context, intent)?;
        self.settle(context);
        Ok(())
    }

    fn on_event(&mut self, event: &Event, context: &mut dyn Context) -> Result<EventOutcome> {
        let press = match event {
            Event::Paste(text) => {
                self.sync();
                let Mode::Edit(edit) = &mut self.mode else {
                    return Ok(EventOutcome::Ignore);
                };
                edit.buffer.push_str(&paste_line(text));
                self.settle(context);
                return Ok(EventOutcome::Handle);
            }
            Event::Mouse(event)
                if event.action == mouse::Action::Down && event.button == mouse::Button::Left =>
            {
                event
            }
            _ => return Ok(EventOutcome::Ignore),
        };
        self.sync();
        let pressed = self.press(context, press)?;
        if pressed {
            self.settle(context);
        }
        Ok(EventOutcome::from_handled(pressed))
    }

    fn render(&mut self, render: &mut Render, context: &dyn ViewContext) -> Result<()> {
        let view = context.view();
        render.fill("background", view.outer_rect_local(), ' ')?;
        let rows: Vec<MenuRow> = self.sync().iter().map(Row::menu_row).collect();
        if rows.is_empty() {
            let line = view.view_rect_local().line(0);
            return render.text("row/muted", line, "(no options)");
        }
        let layout = row_layout(&rows);
        for visible in self.level().rows.visible(&view) {
            let edit = match &self.mode {
                Mode::Edit(edit) if visible.selected => Some(edit.buffer.as_str()),
                _ => None,
            };
            menu::render_row(
                render,
                visible.area,
                &rows[visible.row],
                layout,
                visible.selected,
                edit,
            )?;
        }
        Ok(())
    }

    fn name(&self) -> NodeName {
        NodeName::new("options_body")
    }
}

#[cfg(test)]
mod tests {
    use super::{BROWSE_BINDINGS, KEYS};
    use crate::model::{PANEL_KEYS, RESERVED_KEYS};

    #[test]
    fn the_reserved_and_panel_keys_are_bound_in_browse_mode() {
        for key in RESERVED_KEYS.iter().chain(&PANEL_KEYS) {
            assert!(
                KEYS.iter().any(
                    |(group, bound, ..)| *group == BROWSE_BINDINGS && *bound == key.to_string()
                ),
                "{key:?} is not a browse key"
            );
        }
    }
}
