use canopy::{
    CanopyBuilder, Context, NodeId, Register, Setup, ViewContext, Widget, derive_commands,
    error::{Error, Result},
    geom::Size,
    layout::{CanvasContext, MeasureConstraints, Measurement},
    render::Render,
    style::{StyleRules, themes::Palette},
    tree::FocusScope,
};
use canopy_widgets::{CanvasWidth, Columns, Container, List, Selectable, Text};

use crate::flex_row;

/// Sample text content for list items.
const TEXT: &str = "What a struggle must have gone on during long centuries between the several kinds of trees, each annually scattering its seeds by the thousand; what war between insect and insect — between insects, snails, and other animals with birds and beasts of prey — all striving to increase, all feeding on each other, or on the trees, their seeds and seedlings, or on the other plants which first clothed the ground and thus checked the growth of the trees.";

/// Alternating color names for list items.
const COLORS: &[&str] = &["red", "blue"];

/// Wrap widths of the entries, in turn. They give the entries different
/// heights, and even the tallest fits in a 24-row view: a taller focused entry
/// would take the navigation keys to scroll itself, before they move the
/// selection.
const WRAP_WIDTHS: &[u32] = &[72, 34, 110, 48, 140, 30, 60];

/// Default bindings for the list gym demo.
const DEFAULT_BINDINGS: &str = r#"
root.default_bindings()
nav.default_bindings()
columns.default_bindings()

canopy.keymap({
    path = "list_gym",
    {
        key = "p",
        description = "Log demo message",
        action = function()
            canopy.log("list gym")
        end,
    },
    { key = "a", description = "Add item", action = command.list_gym.add_item() },
    { key = "A", description = "Append item", action = command.list_gym.append_item() },
    { key = "C", description = "Clear list", action = command.list_gym.clear() },
    { key = "d", description = "Delete item", action = command.list.delete_selected() },
    { key = "s", description = "Add column", action = command.list_gym.add_column() },
    { key = "x", description = "Delete column", action = command.list_gym.delete_column() },
})
"#;

/// Focusable list entry that renders text content.
pub struct ListEntry {
    /// Text content for the entry.
    text: Text,
}

impl ListEntry {
    /// Construct a new list entry from a text widget.
    pub fn new(text: Text) -> Self {
        Self { text }
    }
}

impl Selectable for ListEntry {
    fn set_selected(&mut self, selected: bool) {
        self.text.set_selected(selected);
    }
}

impl Widget for ListEntry {
    fn render(&mut self, r: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        self.text.render(r, ctx)
    }

    fn measure(&self, c: MeasureConstraints) -> Measurement {
        self.text.measure(c)
    }

    fn canvas(&self, view: Size, ctx: &CanvasContext<'_>) -> Size {
        self.text.canvas(view, ctx)
    }

    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }
}

/// Build a text item for the list.
fn list_item(index: usize) -> ListEntry {
    let wrap_width = WRAP_WIDTHS[index % WRAP_WIDTHS.len()];
    let color = COLORS[index % COLORS.len()];

    let text = Text::new(TEXT)
        .with_wrap_width(wrap_width)
        .with_canvas_width(CanvasWidth::Intrinsic)
        .with_style(format!("{color}/text"));

    ListEntry::new(text)
}

/// Return the columns node, once mounted.
fn columns_id(ctx: &dyn ViewContext) -> Result<NodeId> {
    ctx.descendants::<Columns>(ctx.root_id())
        .next()
        .map(Into::into)
        .ok_or_else(|| Error::Invalid("columns not initialized".into()))
}

/// Return the column that holds focus, if any.
fn focused_column(ctx: &dyn ViewContext, columns: NodeId) -> Option<(usize, NodeId)> {
    ctx.children_of(columns)
        .into_iter()
        .enumerate()
        .find(|(_, pane)| ctx.is_on_focus_path(*pane))
}

/// Root node for the list gym demo.
pub struct ListGym;

impl Default for ListGym {
    fn default() -> Self {
        Self::new()
    }
}

#[derive_commands]
impl ListGym {
    /// Construct a new list gym demo.
    pub fn new() -> Self {
        Self
    }

    /// Create a detached list column and return its node id.
    fn create_column(c: &mut dyn Context) -> Result<NodeId> {
        let list_id = c.create_detached(List::<ListEntry>::new().with_selection_indicator(
            "list/selected",
            "█ ",
            true,
        ))?;
        c.with_widget_mut(list_id, |list: &mut List<ListEntry>, ctx| {
            for i in 0..10 {
                list.append(ctx, list_item(i))?;
            }
            Ok(())
        })?;
        Ok(list_id.into())
    }

    /// Execute a closure with mutable access to the list widget.
    fn with_list<F, R>(&self, c: &mut dyn Context, f: F) -> Result<R>
    where
        F: FnOnce(&mut List<ListEntry>, &mut dyn Context) -> Result<R>,
    {
        let lists: Vec<_> = c.descendants::<List<ListEntry>>(c.node_id()).collect();
        let list_id = lists
            .iter()
            .copied()
            .find(|id| c.is_on_focus_path(*id))
            .or_else(|| lists.first().copied())
            .ok_or_else(|| Error::Invalid("list not initialized".into()))?;
        c.with_widget_mut(list_id, f)
    }

    #[command]
    /// Add an item after the current focus.
    pub(crate) fn add_item(&self, c: &mut dyn Context) -> Result<()> {
        self.with_list(c, |list, ctx| {
            let index = list.selected_index().unwrap_or(0) + 1;
            list.insert(ctx, index, list_item(index))?;
            Ok(())
        })
    }

    #[command]
    /// Add an item at the end of the list.
    pub(crate) fn append_item(&self, c: &mut dyn Context) -> Result<()> {
        self.with_list(c, |list, ctx| {
            let index = list.len();
            list.append(ctx, list_item(index))?;
            Ok(())
        })
    }

    #[command]
    /// Clear all items from the list.
    pub(crate) fn clear(&self, c: &mut dyn Context) -> Result<()> {
        self.with_list(c, |list, ctx| {
            list.clear(ctx)?;
            Ok(())
        })
    }

    #[command]
    /// Add a column after the focused one and focus its list.
    pub(crate) fn add_column(&self, c: &mut dyn Context) -> Result<()> {
        let columns = columns_id(c)?;
        let list = Self::create_column(c)?;
        let mut panes = c.children_of(columns);
        let index = focused_column(c, columns).map_or(panes.len(), |(index, _)| index + 1);
        panes.insert(index, list);
        c.set_children(columns, panes)?;
        c.focus_first(FocusScope::Node(list))?;
        Ok(())
    }

    #[command]
    /// Delete the focused column. Focus recovers to a neighbor.
    pub(crate) fn delete_column(&self, c: &mut dyn Context) -> Result<()> {
        let columns = columns_id(c)?;
        if let Some((_, pane)) = focused_column(c, columns) {
            c.remove_subtree(pane)?;
        }
        Ok(())
    }
}

impl Widget for ListGym {
    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }

    fn on_mount(&mut self, c: &mut dyn Context) -> Result<()> {
        let root = c.node_id();
        let layout = c.add_child(root, Container::column())?;
        let columns = c.add_child(layout, Columns::new())?;
        c.set_layout_override(columns, flex_row(1))?;
        let list = Self::create_column(c)?;
        c.set_children(columns, vec![list])?;
        // The navigation keys act on the route of the focus, so it starts here.
        c.focus_first(FocusScope::Node(list))?;
        Ok(())
    }
}

impl Register for ListGym {
    fn register(setup: &mut Setup) -> Result<()> {
        <List<ListEntry>>::register(setup)?;
        Columns::register(setup)?;
        setup.add_commands::<Self>()?;
        Ok(())
    }
}

/// Install native styles during the configuration phase.
fn setup_style(palette: &Palette, rules: StyleRules<'_>) {
    rules
        .fg("red/text", palette.red)
        .fg("blue/text", palette.blue)
        .fg("list/selected", palette.accent)
        .apply();
}

/// Queue this demo's bindings and native configuration in their builder phases.
#[must_use]
pub fn binding_setup(builder: CanopyBuilder) -> CanopyBuilder {
    builder
        .configure(|setup| {
            setup.widget_styles(setup_style);
            Ok(())
        })
        .script("list", DEFAULT_BINDINGS)
}
