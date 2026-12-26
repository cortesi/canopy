use std::{borrow::Cow, time::Duration};

use canopy::{
    Context, EventOutcome, Mount, NodeId, Register, Setup, TypedId, ViewContext, Widget,
    commands::{Callback, CommandCall, CommandStatus, ToArgValue},
    derive_commands,
    error::{Error, Result},
    geom::{Line, Point, Rect, Size},
    icon::Icon,
    input::{
        Event, FrameworkBindingGroup, Intent, ModalOptions, ModalSession, ModalToken,
        key::{Key, KeyCode},
    },
    layout::{CanvasContext, Direction, Edges, Layout, MeasureConstraints, Measurement, ScrollOp},
    render::Render,
    runtime::WidgetSemantics,
    style::{PartialStyle, StyleRules, roles, themes::Palette},
    text::{self, Span, SpanLine},
};

use crate::{
    Dialog,
    frame::Frame,
    rows::{Press, Row, Rows},
};

/// Columns of the mark gutter after a row, for a list that shows marks. `●`
/// has ambiguous width, so the gutter keeps a blank cell after the mark for a
/// font that draws it wide.
const MARK_GUTTER: u32 = 2;
/// Narrowest a selectable menu's rows get, so a short menu still reads as a
/// dialog.
const MIN_WIDTH: u32 = 24;

/// One row of a menu: what it shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuRow {
    /// The key that activates the row, such as `c`, or the keys that share
    /// it, such as `j, down`. Empty for none.
    pub key: String,
    /// The label.
    pub label: String,
    /// The value at the right, such as a setting's current state.
    pub value: String,
    /// Whether the value reads quietly, as for a default.
    pub muted: bool,
    /// A mark in the gutter after the row, such as where a value comes from.
    /// It shows only in a list that shows marks.
    pub mark: Cow<'static, str>,
}

impl MenuRow {
    /// Return a row with the accelerator `key` and `label`, and no value.
    #[must_use]
    pub fn new(key: Option<char>, label: impl Into<String>) -> Self {
        Self::keyed(key.map_or_else(String::new, String::from), label)
    }

    /// Return a row that names its keys as `keys`, such as `ctrl+r` or
    /// `j, down`, with `label`, and no value.
    #[must_use]
    pub fn keyed(keys: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            key: keys.into(),
            label: label.into(),
            ..Self::default()
        }
    }

    /// Return the row with `value` at the right.
    #[must_use]
    pub fn with_value(mut self, value: impl Into<String>) -> Self {
        self.value = value.into();
        self
    }

    /// Return the row with its value muted, or not.
    #[must_use]
    pub const fn with_muted(mut self, muted: bool) -> Self {
        self.muted = muted;
        self
    }

    /// Return the row with `mark` in its gutter.
    #[must_use]
    pub fn with_mark(mut self, mark: impl Into<Cow<'static, str>>) -> Self {
        self.mark = mark.into();
        self
    }

    /// Return the width that shows the whole row in `layout`.
    #[must_use]
    pub fn width(&self, layout: RowLayout) -> u32 {
        let value = text::width(&self.value);
        // A blank cell on each side of the value keeps it off the label and
        // off the end of the selection.
        let gap = if value > 0 { 2 } else { 1 };
        layout
            .key_columns
            .saturating_add(text::width(&self.label))
            .saturating_add(value)
            .saturating_add(gap)
            .saturating_add(if layout.marks { MARK_GUTTER } else { 0 })
    }
}

/// The columns that every row of one menu shares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowLayout {
    /// Columns before the label: the widest key and a blank.
    pub key_columns: u32,
    /// Whether the rows keep a mark gutter at the right.
    pub marks: bool,
}

impl RowLayout {
    /// Return the layout that fits `rows`: a key column as wide as the widest
    /// key, and a mark gutter if any row has a mark.
    pub fn fit<'a>(rows: impl IntoIterator<Item = &'a MenuRow>) -> Self {
        let mut layout = Self {
            key_columns: 2,
            marks: false,
        };
        for row in rows {
            layout.key_columns = layout.key_columns.max(text::width(&row.key) + 1);
            layout.marks |= !row.mark.is_empty();
        }
        layout
    }
}

/// Draw `row` in `area`, one line in `layout`, under the `menu` style layer.
///
/// `selected` draws the row selected. `edit`, if given, replaces the value
/// with the text being typed and a cursor. The mark gutter stays outside the
/// selection, so a mark keeps its colour on a selected row.
pub fn render_row(
    render: &mut Render,
    area: Rect,
    row: &MenuRow,
    layout: RowLayout,
    selected: bool,
    edit: Option<&str>,
) -> Result<()> {
    let x = area.tl.x;
    let y = area.tl.y;
    let key_columns = layout.key_columns.min(area.w);
    render.text("row/key", Line::new(x, y, key_columns), &row.key)?;
    let body_x = x.saturating_add(key_columns);
    let gutter = if layout.marks { MARK_GUTTER } else { 0 };
    let body_w = area.w.saturating_sub(key_columns + gutter);
    let base = if selected {
        roles::selection(true)
    } else {
        "row"
    };
    if selected {
        render.fill(base, Rect::new(body_x, y, body_w, 1), ' ')?;
    }
    let value = match edit {
        Some(buffer) => format!("{buffer}█"),
        None => row.value.clone(),
    };
    // The label shows whole, and a value too long for the rest, such as a
    // path or an edit, keeps its end.
    let room = body_w.saturating_sub(text::width(&row.label) + 2);
    let value = text::truncate_start(&value, room as usize).into_owned();
    let value_w = text::width(&value).min(room);
    // A row without a value keeps one blank cell at the end of the selection,
    // as MenuRow::width counts.
    let gap = if value_w > 0 { 2 } else { 1 };
    let label_w = body_w.saturating_sub(value_w + gap);
    render.text(base, Line::new(body_x, y, label_w), &row.label)?;
    let value_x = body_x + body_w.saturating_sub(value_w + 1);
    let value_style = match (selected, edit.is_some(), row.muted) {
        (_, true, _) => "edit",
        (true, _, _) => base,
        (false, _, true) => "row/muted",
        (false, _, false) => "row/value",
    };
    let value_line = Line::new(value_x, y, value_w);
    if edit.is_none()
        && render.icons_active()
        && let Some(spans) = menu_value_icon_spans(value_style, &value)
        && spans.width() <= value_w
    {
        render.spans(value_line, &spans)?;
    } else {
        render.text(value_style, value_line, &value)?;
    }
    if layout.marks {
        render.text(
            "row/mark",
            Line::new(
                body_x + body_w,
                y,
                1.min(area.w.saturating_sub(key_columns)),
            ),
            &row.mark,
        )?;
    }
    Ok(())
}

/// Convert standard menu control values (`[x]`, `[ ]`, `(•)`, `( )`, and
/// `choice ▾`) into icon-backed spans preserving exact column widths.
fn menu_value_icon_spans<'a>(style: &'a str, value: &'a str) -> Option<SpanLine<'a>> {
    let pair = match value {
        "[x]" => Some(("square-check", "☑ ")),
        "[ ]" => Some(("square", "☐ ")),
        "(•)" => Some(("circle-dot", "◉ ")),
        "( )" => Some(("circle", "○ ")),
        _ => None,
    };
    if let Some((icon_name, fallback)) = pair {
        return Some(SpanLine::from([
            Span::new(style, " "),
            Span::icon(style, Icon::new(icon_name), fallback),
        ]));
    }
    if let Some(prefix) = value.strip_suffix(" ▾") {
        let mut line = SpanLine::new();
        line.push(style, format!("{prefix} "));
        line.push_icon(style, Icon::new("chevron-down").with_cols(1), "▾");
        return Some(line);
    }
    None
}

/// Install the styles of the `menu` layer, from the palette.
pub fn style_rules(palette: &Palette, rules: StyleRules<'_>) {
    let panel = |fg| PartialStyle::new().fg(fg).bg(palette.panel_bg);
    rules
        .style("menu/background", panel(palette.fg))
        .style("menu/row", panel(palette.fg))
        .style("menu/row/key", panel(palette.accent))
        .style("menu/row/value", panel(palette.cyan))
        .style("menu/row/muted", panel(palette.muted_fg))
        .style("menu/row/mark", panel(palette.yellow))
        .style(
            "menu/selection",
            PartialStyle::new().fg(palette.bg).bg(palette.accent),
        )
        .style(
            "menu/edit",
            PartialStyle::new().fg(palette.fg).bg(palette.element_bg),
        )
        .apply();
}

/// One row of a [`Menu`], and what activating it posts.
#[derive(Clone, Debug)]
pub struct MenuItem {
    /// What the row shows.
    pub row: MenuRow,
    /// The call that activating the row posts, if it does anything.
    pub call: Option<CommandCall>,
}

impl MenuItem {
    /// Return an item that shows `row` and posts `call` when activated.
    #[must_use]
    pub const fn new(row: MenuRow, call: CommandCall) -> Self {
        Self {
            row,
            call: Some(call),
        }
    }

    /// Return an item that shows `row` and does nothing, such as a note
    /// that a menu has nothing to offer.
    #[must_use]
    pub const fn note(row: MenuRow) -> Self {
        Self { row, call: None }
    }
}

/// What a menu opens with. See [`Menu::open`].
#[derive(Clone, Debug)]
pub struct MenuRequest {
    /// Title on the menu's frame.
    title: String,
    /// The rows, from the top.
    items: Vec<MenuItem>,
    /// Index of the row that is selected first.
    selected: usize,
    /// Node dimmed while the menu is open.
    dim_target: Option<NodeId>,
}

impl MenuRequest {
    /// Offer `items` under `title`, with the first row selected.
    pub fn new(title: impl Into<String>, items: Vec<MenuItem>) -> Self {
        Self {
            title: title.into(),
            items,
            selected: 0,
            dim_target: None,
        }
    }

    /// Select the row at `index` first. An index past the end selects the last
    /// row.
    #[must_use]
    pub fn with_selected(mut self, index: usize) -> Self {
        self.selected = index;
        self
    }

    /// Dim `node` while the menu is open.
    #[must_use]
    pub fn with_dim_target(mut self, node: impl Into<NodeId>) -> Self {
        self.dim_target = Some(node.into());
        self
    }
}

/// A modal menu: a titled frame that holds rows, each with a call.
///
/// A host opens it with [`Menu::open`]. The menu closes itself, for Esc and
/// `q`, and before it posts the call of the row that the user activates. That
/// call then runs with the focus back where it was before the menu opened.
///
/// The arrows, `j` and `k`, the page keys, Home and `g`, and End and `G` move
/// the selection, and Enter and Space activate it. The key of a row activates
/// that row, also when it is one of these keys or a key that the user moved
/// onto it.
pub struct Menu {
    /// The frame and the list, once mounted.
    parts: Mount<(), Parts>,
    /// The modal of the latest open.
    modal: ModalSession,
}

/// The children a menu builds when it mounts.
struct Parts {
    /// The frame.
    frame: TypedId<Frame>,
    /// The list.
    list: TypedId<MenuList>,
}

impl Default for Menu {
    fn default() -> Self {
        Self::new()
    }
}

#[derive_commands]
impl Menu {
    /// The framework group that the menu's modal admits.
    const BINDINGS: FrameworkBindingGroup = FrameworkBindingGroup::new("menu");

    /// Build an empty menu.
    #[must_use]
    pub fn new() -> Self {
        Self {
            parts: Mount::new(()),
            modal: ModalSession::new(),
        }
    }

    /// Open `menu` on `request`, as a modal of `owner`, and return its token.
    ///
    /// The open fails while the menu is open or not mounted, and with
    /// [`Error::ModalClosing`] while its close waits for the dispatch to end.
    /// An open that fails leaves the menu as it was.
    pub fn open(
        ctx: &mut dyn Context,
        menu: TypedId<Self>,
        owner: impl Into<NodeId>,
        request: MenuRequest,
    ) -> Result<ModalToken> {
        let MenuRequest {
            title,
            items,
            selected,
            dim_target,
        } = request;
        let list = ctx.with_widget(menu, |menu: &Self| menu.closed_list(ctx))?;
        let mut options = ModalOptions::new(owner, menu, list).with_groups([Self::BINDINGS]);
        if let Some(target) = dim_target {
            options = options.with_dim_target(target);
        }
        // The modal opens first, so an open that is refused changes no row.
        ctx.edit_structure(|ctx| {
            let token = ctx.open_modal(options)?;
            ctx.with_widget_mut(menu, |menu: &mut Self, ctx| {
                menu.show(ctx, title, items, selected)?;
                menu.modal = ModalSession::opened(token, ());
                Ok(())
            })?;
            Ok(token)
        })
    }

    /// Activate the row at `index`: close the menu, then post the row's call.
    /// A row without a call does nothing, and neither does a menu that is not
    /// open. The command is disabled for both.
    ///
    /// The status is not that of the row's call. The menu closes for a call
    /// that is disabled, and a notice then gives the reason, because no row
    /// shows that its call is disabled.
    /// @param index Position of the row, from the top.
    #[command(enabled = "activate_status")]
    pub fn activate(&mut self, ctx: &mut dyn Context, index: usize) -> Result<()> {
        let list = self.parts.mounted()?.list;
        let call = ctx.with_widget(list, |list: &MenuList| Ok(list.call(index).cloned()))?;
        // The close is queued before the call, so the call runs without the
        // menu. A call that is refused here fails the dispatch, which discards
        // the close.
        if let Some(call) = call
            && self.modal.close(ctx)?.is_some()
        {
            ctx.post(&call)?;
        }
        Ok(())
    }

    /// Report whether the menu is open, with a row at `index` that has a call.
    fn activate_status(&self, ctx: &dyn ViewContext, index: usize) -> Result<CommandStatus> {
        if !self.modal.is_open(ctx) {
            return Ok(CommandStatus::Disabled("the menu is not open".into()));
        }
        let list = self.parts.mounted()?.list;
        ctx.with_widget(list, |list: &MenuList| Ok(list.row_status(index)))
    }

    /// Close the menu without activating a row.
    #[command]
    pub fn cancel(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.modal.close(ctx).map(drop)
    }

    /// Return the list, which takes the keyboard while the menu is open, or an
    /// error while the menu is open or not mounted.
    fn closed_list(&self, ctx: &dyn ViewContext) -> Result<TypedId<MenuList>> {
        if self.modal.is_open(ctx) {
            return Err(Error::Invalid("the menu is already open".into()));
        }
        Ok(self.parts.mounted()?.list)
    }

    /// Show `items` under `title`, with the row at `selected` selected.
    fn show(
        &self,
        ctx: &mut dyn Context,
        title: String,
        items: Vec<MenuItem>,
        selected: usize,
    ) -> Result<()> {
        let &Parts { frame, list } = self.parts.mounted()?;
        ctx.update(frame, |frame: &mut Frame| frame.set_title(title.as_str()))?;
        ctx.with_widget_mut(list, |list: &mut MenuList, ctx| {
            list.set_items(title, items, selected);
            // New rows open at the top, scrolled only as far as the
            // selection needs.
            ctx.scroll(ScrollOp::To(Point::ZERO));
            list.rows.reveal(ctx);
            Ok(())
        })
    }
}

impl Register for Menu {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        setup.add_commands::<MenuList>()?;
        setup.widget_styles(style_rules);
        // The commands run after the list, and the list declines an intent on
        // the accelerator of a row, so an accelerator always reaches the list.
        setup
            .keys(Self::BINDINGS, "**/menu/**/")
            .nav("row")
            .key(
                "Enter",
                "Activate the selected row",
                MenuList::call_activate(),
            )
            .key(
                "Space",
                "Activate the selected row",
                MenuList::call_activate(),
            )
            .key("Esc", "Close the menu", Self::call_cancel())
            .key("q", "Close the menu", Self::call_cancel())
            .bind()
    }
}

impl Widget for Menu {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn render(&mut self, render: &mut Render, _context: &dyn ViewContext) -> Result<()> {
        render.push_layer("menu");
        Ok(())
    }

    fn on_mount(&mut self, context: &mut dyn Context) -> Result<()> {
        let me = context.node_id();
        let mut list = MenuList::new();
        list.set_on_activate(Self::callback_activate(context));
        self.parts.mount(|()| {
            let (dialog, list) = Dialog::new().add(context, me, list)?;
            let frame = Dialog::frame(context, dialog)?;
            Ok(Parts { frame, list })
        })
    }

    fn on_unmount(&mut self, _context: &mut dyn Context) {
        self.parts.unmount();
    }
}

/// The rows of a menu.
///
/// A selectable list takes the keyboard: it moves its selection, and
/// activates rows. A click on a row selects it, and a click on the selected row
/// activates it. A list without selection takes no focus and no keys, and shows
/// its rows in the same columns and styles. One click activates a row there,
/// because nothing shows which row the first click would select.
pub struct MenuList {
    /// The title of the menu, which names the list in a frame snapshot. Empty
    /// until the list shows rows.
    title: String,
    /// What each row shows and does.
    items: Vec<MenuItem>,
    /// The rows, keyed by their index in `items`. A note is a row that the
    /// cursor can stand on, so that a long menu of notes scrolls by its
    /// cursor.
    rows: Rows<usize>,
    /// Takes the index of an activated row.
    on_activate: Option<Callback<usize>>,
    /// The columns the rows share.
    layout: RowLayout,
    /// Whether the list has a selection and takes keys.
    selectable: bool,
}

#[derive_commands]
impl MenuList {
    /// Construct an empty, selectable list.
    #[must_use]
    pub fn new() -> Self {
        Self {
            title: String::new(),
            items: Vec::new(),
            rows: Rows::new(),
            on_activate: None,
            layout: RowLayout::fit([]),
            selectable: true,
        }
    }

    /// Return the list with a selection, or without one.
    #[must_use]
    pub const fn with_selection(mut self, selectable: bool) -> Self {
        self.selectable = selectable;
        self
    }

    /// Show `items` as the menu `title`, with the row at `selected` selected.
    /// An index past the end selects the last row.
    ///
    /// The frame around the list shows the title. The list publishes it.
    pub fn set_items(&mut self, title: String, items: Vec<MenuItem>, selected: usize) {
        self.title = title;
        self.layout = RowLayout::fit(items.iter().map(|item| &item.row));
        self.rows = Rows::new();
        self.rows.set((0..items.len()).map(Row::new));
        self.rows
            .select_row(selected.min(items.len().saturating_sub(1)));
        self.items = items;
    }

    /// Show `rows` as the menu `title`. The rows do nothing, as in a list
    /// without selection.
    pub fn set_rows(&mut self, title: String, rows: Vec<MenuRow>) {
        self.set_items(title, rows.into_iter().map(MenuItem::note).collect(), 0);
    }

    /// Post the index of a row to `callback` each time the user activates a
    /// row that has a call.
    pub fn set_on_activate(&mut self, callback: Callback<usize>) {
        self.on_activate = Some(callback);
    }

    /// Return the call of the row at `index`, if the row does anything.
    fn call(&self, index: usize) -> Option<&CommandCall> {
        self.items.get(index)?.call.as_ref()
    }

    /// Return the index of the selected row, if the list has a selection.
    #[must_use]
    pub fn selected(&self) -> Option<usize> {
        self.rows.selected_row().filter(|_| self.selectable)
    }

    /// Activate the selected row: the menu closes, then posts the row's call.
    /// The command is disabled while no row with a call is selected, and
    /// without what [`MenuList::set_on_activate`] sets.
    #[command(enabled = "activate_status")]
    pub fn activate(&mut self, context: &mut dyn Context) -> Result<()> {
        match self.selected() {
            Some(index) => self.activate_row(context, index),
            None => Ok(()),
        }
    }

    /// Report whether the list has a selected row that does anything.
    fn activate_status(&self, _context: &dyn ViewContext) -> Result<CommandStatus> {
        let disabled = |reason: &str| Ok(CommandStatus::Disabled(reason.into()));
        if self.on_activate.is_none() {
            return disabled("the list has no activation");
        }
        match self.selected() {
            Some(index) => Ok(self.row_status(index)),
            None => disabled("no row is selected"),
        }
    }

    /// Report whether the row at `index` has a call.
    fn row_status(&self, index: usize) -> CommandStatus {
        match self.items.get(index) {
            Some(MenuItem { call: Some(_), .. }) => CommandStatus::Enabled,
            Some(_) => CommandStatus::Disabled("the row has no call".into()),
            None => CommandStatus::Disabled(format!("no row {index}")),
        }
    }

    /// Select the row at `index`, and ask the menu to activate it. A row with
    /// no call does nothing.
    fn activate_row(&mut self, context: &mut dyn Context, index: usize) -> Result<()> {
        if self.call(index).is_none() {
            return Ok(());
        }
        self.rows.select_row(index);
        match &self.on_activate {
            Some(callback) => context.post(&callback.call(index)),
            None => Ok(()),
        }
    }

    /// Return the row whose accelerator `key` is, for a plain character, in
    /// a selectable list.
    fn accelerated(&self, key: Key) -> Option<usize> {
        let key = key.normalize();
        if !self.selectable || key.mods.ctrl || key.mods.alt {
            return None;
        }
        let KeyCode::Char(c) = key.key else {
            return None;
        };
        let mut buffer = [0; 4];
        let c: &str = c.encode_utf8(&mut buffer);
        self.items.iter().position(|item| item.row.key == c)
    }

    /// Return the width that shows every row.
    fn natural_width(&self) -> u32 {
        self.items
            .iter()
            .map(|item| item.row.width(self.layout))
            .max()
            .unwrap_or(0)
            .max(if self.selectable { MIN_WIDTH } else { 0 })
    }
}

impl Default for MenuList {
    fn default() -> Self {
        Self::new()
    }
}

impl Widget for MenuList {
    fn semantics(&self, _context: &dyn ViewContext) -> Result<WidgetSemantics> {
        let selected = self.selected();
        Ok(WidgetSemantics {
            role: Some("menu".into()),
            label: Some(self.title.clone()).filter(|title| !title.is_empty()),
            value: selected.map(|row| self.items[row].row.label.clone()),
            selected_keys: Vec::from_iter(selected.map(usize::to_arg_value)),
            ..WidgetSemantics::default()
        })
    }

    fn layout(&self) -> Layout {
        Layout::fill()
            .direction(Direction::Column)
            .padding(Edges::new(0, 1, 0, 1))
    }

    fn measure(&self, constraints: MeasureConstraints) -> Measurement {
        constraints.clamp(Size::new(self.natural_width(), self.rows.height().max(1)))
    }

    fn canvas(&self, view: Size, _context: &CanvasContext) -> Size {
        // Rows are trimmed to the view rather than scrolled sideways, so only
        // the row count can exceed it.
        Size::new(view.w, self.rows.height())
    }

    fn reveal_anchor(&self, content: Size) -> Option<Rect> {
        self.rows.anchor(content)
    }

    fn on_mount(&mut self, context: &mut dyn Context) -> Result<()> {
        context.observe_layout(context.node_id())
    }

    fn poll(&mut self, context: &mut dyn Context) -> Result<Option<Duration>> {
        // A list without selection stays where the user scrolled it.
        if self.selectable {
            self.rows.keep_in_view(context);
        }
        Ok(None)
    }

    fn accept_focus(&self, _context: &dyn ViewContext) -> bool {
        self.selectable
    }

    fn accepts_key(&self, key: Key, _context: &dyn ViewContext) -> bool {
        self.accelerated(key).is_some()
    }

    fn on_key(&mut self, key: Key, context: &mut dyn Context) -> Result<()> {
        match self.accelerated(key) {
            Some(index) => self.activate_row(context, index),
            None => Ok(()),
        }
    }

    fn on_event(&mut self, event: &Event, context: &mut dyn Context) -> Result<EventOutcome> {
        let Event::Mouse(mouse) = event else {
            return Ok(EventOutcome::Ignore);
        };
        let Some(press) = self.rows.press(context, mouse) else {
            return Ok(EventOutcome::Ignore);
        };
        if let Some(row) = self.rows.selected_row()
            && (press == Press::Again || !self.selectable)
        {
            self.activate_row(context, row)?;
        }
        Ok(EventOutcome::Handle)
    }

    fn accepts_intent(&self, intent: Intent, context: &dyn ViewContext) -> bool {
        // The accelerator of a row stays the list's own, whatever the bindings
        // run with that key.
        let accelerator = context
            .offered_key()
            .is_some_and(|key| self.accelerated(key).is_some());
        !accelerator && self.selectable && intent.nav().is_some_and(|nav| self.rows.accepts(nav))
    }

    fn on_intent(&mut self, intent: Intent, context: &mut dyn Context) -> Result<()> {
        if let Some(nav) = intent.nav() {
            self.rows.navigate(context, nav);
        }
        Ok(())
    }

    fn render(&mut self, render: &mut Render, context: &dyn ViewContext) -> Result<()> {
        // The list paints the menu's parts wherever it is mounted.
        render.push_layer("menu");
        let view = context.view();
        render.fill("background", view.outer_rect_local(), ' ')?;
        for visible in self.rows.visible(&view) {
            render_row(
                render,
                visible.area,
                &self.items[visible.row].row,
                self.layout,
                visible.selected && self.selectable,
                None,
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use canopy::{
        Context, NodeId, TypedId, ViewContext, Widget,
        commands::{CommandCall, CommandStatus, CommandTarget, ToArgValue},
        error::{Error, Result},
        geom::Size,
        input::{ModalSession, Opened, key::Key},
        layout::ScrollOp,
        runtime::WidgetSemantics,
        testing::harness::Harness,
    };

    use super::{Menu, MenuItem, MenuList, MenuRequest, MenuRow, RowLayout};
    use crate::{
        Text, remount_test_support::attach_and_roll_back, semantics_test_support::published,
    };

    /// Holds a menu, and records what its rows post.
    #[derive(Default)]
    struct MenuHost {
        /// The menu, once mounted.
        menu: Option<TypedId<Menu>>,
        /// The menu's modal.
        session: ModalSession,
        /// The name of each row that ran its call, in order.
        chosen: Vec<String>,
    }

    #[canopy::derive_commands]
    impl MenuHost {
        /// Record a chosen row, which finds the menu closed and the focus back
        /// on the host.
        #[command]
        fn chose(&mut self, ctx: &dyn ViewContext, name: String) {
            assert!(self.session.can_open(ctx), "the menu closed first");
            assert!(ctx.is_focused(), "the focus is back on the host");
            self.chosen.push(name);
        }

        /// Open the menu on one row, in place of the menu that ran this.
        #[command]
        fn next(&mut self, ctx: &mut dyn Context) -> Result<()> {
            let items = vec![MenuItem::note(MenuRow::new(None, "the next menu"))];
            let opened = self.open(ctx, MenuRequest::new("Next", items))?;
            assert_eq!(opened, Opened::Now);
            Ok(())
        }

        /// Open the menu on `request`, and record its modal.
        fn open(&mut self, ctx: &mut dyn Context, request: MenuRequest) -> Result<Opened> {
            let (menu, owner) = (self.menu()?, ctx.node_id());
            self.session
                .open_with(ctx, (), |ctx| Menu::open(ctx, menu, owner, request))
        }

        /// Return the menu, or an error before it mounts.
        fn menu(&self) -> Result<TypedId<Menu>> {
            self.menu.ok_or_else(|| Error::NotFound("menu".into()))
        }
    }

    impl Widget for MenuHost {
        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            true
        }

        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            self.menu = Some(ctx.add_modal(Menu::new())?);
            Ok(())
        }
    }

    /// Return a row for each of `keys`, named by its key, and a note.
    fn items(host: NodeId, keys: &[char]) -> Vec<MenuItem> {
        let owner = CommandTarget::Exact(host);
        let mut items: Vec<MenuItem> = keys
            .iter()
            .map(|&key| {
                MenuItem::new(
                    MenuRow::new(Some(key), key),
                    MenuHost::call_chose(key.into()).with_target(owner),
                )
            })
            .collect();
        items.push(MenuItem::note(MenuRow::new(None, "a note")));
        items
    }

    /// Build a host whose menu shows rows `a` and `b`, and a note, with `b`
    /// selected. Return the harness and the list.
    fn hosting() -> Result<(Harness, NodeId)> {
        hosting_keys(&['a', 'b'])
    }

    /// Build a host whose menu shows a row for each of `keys`, named by its
    /// key, and a note, with the second row selected. Return the harness and
    /// the list.
    fn hosting_keys(keys: &[char]) -> Result<(Harness, NodeId)> {
        let mut harness = Harness::builder(MenuHost::default())
            .configure(|setup| setup.add_commands::<MenuHost>())
            .register::<Menu>()
            .size(40, 12)
            .build()?;
        harness.render()?;
        open(&mut harness, keys)?;
        let list = focused(&harness).expect("the menu's list has the focus");
        Ok((harness, list))
    }

    /// Open the host's menu on a row for each of `keys` and a note, with the
    /// second row selected.
    fn open(harness: &mut Harness, keys: &[char]) -> Result<()> {
        let opened = harness.with_root_widget_context(|host: &mut MenuHost, ctx| {
            let items = items(ctx.node_id(), keys);
            host.open(ctx, MenuRequest::new("Pick", items).with_selected(1))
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

    /// Return the node that has the focus.
    fn focused(harness: &Harness) -> Option<NodeId> {
        harness.canopy.with_root_view(|ctx| ctx.focused_node())
    }

    /// Return whether the menu is open.
    fn is_open(harness: &mut Harness) -> Result<bool> {
        harness.with_root_widget_context(|host: &mut MenuHost, ctx| Ok(host.session.is_open(ctx)))
    }

    /// Return the first row the list shows, and how many rows it shows.
    fn shown_rows(harness: &Harness, list: NodeId) -> (u32, u32) {
        let view = harness
            .canopy
            .with_root_view(|ctx| ctx.view_of(list))
            .expect("the list has a view");
        (view.scroll.y, view.view_rect().h)
    }

    /// Return the names of the rows that ran their calls.
    fn chosen(harness: &mut Harness) -> Vec<String> {
        harness.with_root_widget(|host: &mut MenuHost| host.chosen.clone())
    }

    /// Return the index of the selected row.
    fn selected(harness: &mut Harness, list: NodeId) -> Option<usize> {
        harness.with_widget(list, |list: &mut MenuList| list.selected())
    }

    #[test]
    fn an_activated_row_closes_the_menu_and_then_runs_its_call() -> Result<()> {
        // The command of the host asserts the order.
        for spec in ["Enter", "Space", "b"] {
            let (mut harness, _) = hosting()?;
            assert!(harness.tbuf().contains_text("Pick"), "the title shows");
            press(&mut harness, &[spec])?;
            assert_eq!(chosen(&mut harness), ["b"], "after {spec}");
            assert!(!is_open(&mut harness)?);
            assert!(!harness.tbuf().contains_text("Pick"));
        }
        Ok(())
    }

    #[test]
    fn the_call_of_a_row_can_open_the_next_modal() -> Result<()> {
        let (mut harness, _) = hosting()?;
        press(&mut harness, &["Escape"])?;
        harness.with_root_widget_context(|host: &mut MenuHost, ctx| {
            let call = MenuHost::call_next().with_target(CommandTarget::Exact(ctx.node_id()));
            let items = vec![MenuItem::new(MenuRow::new(Some('n'), "next"), call)];
            host.open(ctx, MenuRequest::new("Pick", items)).map(drop)
        })?;
        press(&mut harness, &["n"])?;
        assert!(is_open(&mut harness)?);
        assert!(harness.tbuf().contains_text("the next menu"));
        Ok(())
    }

    #[test]
    fn a_frame_names_the_menu_by_its_title_and_the_selection_by_its_index() -> Result<()> {
        let (mut harness, list) = hosting()?;
        let titled = WidgetSemantics {
            role: Some("menu".into()),
            label: Some("Pick".into()),
            ..WidgetSemantics::default()
        };
        for (row, label) in [(1_usize, "b"), (2, "a note")] {
            assert_eq!(
                published(&mut harness, "menu")?,
                WidgetSemantics {
                    value: Some(label.into()),
                    selected_keys: vec![row.to_arg_value()],
                    ..titled.clone()
                }
            );
            press(&mut harness, &["End"])?;
        }
        harness.with_widget(list, |list: &mut MenuList| list.selectable = false);
        assert_eq!(
            published(&mut harness, "menu")?,
            titled,
            "a list without selection selects nothing"
        );
        Ok(())
    }

    #[test]
    fn a_note_and_a_missing_row_do_nothing() -> Result<()> {
        let (mut harness, _) = hosting()?;
        press(&mut harness, &["End", "Enter"])?;
        for (index, reason) in [(2, "the row has no call"), (3, "no row 3")] {
            let refused = harness
                .script(&format!("menu.activate({index})"))
                .expect_err("the row does nothing")
                .to_string();
            assert!(refused.contains(reason), "{refused}");
        }
        assert_eq!(chosen(&mut harness), [""; 0]);
        assert!(is_open(&mut harness)?);

        // The first activation closes the menu, so the second finds none, also
        // in the same dispatch.
        let menu = harness.with_root_widget(|host: &mut MenuHost| host.menu())?;
        for rows in [[1, 0], [0, 1]] {
            harness.canopy.with_context(menu, |ctx| {
                ctx.with_widget_mut(menu, |menu: &mut Menu, ctx| {
                    for row in rows {
                        menu.activate(ctx, row)?;
                    }
                    menu.cancel(ctx)
                })
            })?;
            assert_eq!(chosen(&mut harness), ["b"], "a closed menu gives nothing");
        }
        Ok(())
    }

    #[test]
    fn an_activation_says_whether_its_row_does_anything_now() -> Result<()> {
        let (mut harness, list) = hosting()?;
        let menu: NodeId = harness
            .with_root_widget(|host: &mut MenuHost| host.menu())?
            .into();
        let status = |harness: &Harness, call: CommandCall, node: NodeId| {
            let call = call.with_target(CommandTarget::Exact(node));
            harness
                .canopy
                .with_root_view(|ctx| ctx.command_status(&call))
        };
        let row = |harness: &Harness, index| status(harness, Menu::call_activate(index), menu);
        let selected = |harness: &Harness| status(harness, MenuList::call_activate(), list);
        let disabled = |reason: &str| CommandStatus::Disabled(reason.into());

        assert_eq!(row(&harness, 0)?, CommandStatus::Enabled);
        assert_eq!(row(&harness, 2)?, disabled("the row has no call"));
        assert_eq!(row(&harness, 3)?, disabled("no row 3"));
        assert_eq!(selected(&harness)?, CommandStatus::Enabled);
        press(&mut harness, &["End"])?;
        assert_eq!(selected(&harness)?, disabled("the row has no call"));

        harness.with_widget(list, |list: &mut MenuList| list.selectable = false);
        assert_eq!(selected(&harness)?, disabled("no row is selected"));
        press(&mut harness, &["Escape"])?;
        harness.with_root_widget_context(|host: &mut MenuHost, ctx| {
            host.session.close(ctx).map(drop)
        })?;
        assert_eq!(row(&harness, 0)?, disabled("the menu is not open"));

        // A list of its own, with no menu around it.
        harness.with_widget(list, |list: &mut MenuList| {
            *list = MenuList::new();
            assert_eq!(list.selected(), None);
            let call = Menu::call_activate(0);
            list.set_items(
                "Own".into(),
                vec![MenuItem::new(MenuRow::default(), call)],
                0,
            );
        });
        assert_eq!(selected(&harness)?, disabled("the list has no activation"));
        Ok(())
    }

    #[test]
    fn a_click_selects_a_row_and_a_second_activates_it() -> Result<()> {
        let (mut harness, list) = hosting()?;
        harness.click_text("a note")?;
        harness.click_text("a note")?;
        assert_eq!(
            selected(&mut harness, list),
            Some(2),
            "the cursor stands on it"
        );
        assert!(is_open(&mut harness)?, "a note does nothing");

        harness.click_text("a")?;
        assert_eq!(selected(&mut harness, list), Some(0));
        assert!(chosen(&mut harness).is_empty(), "the first click selects");
        harness.click_text("a")?;
        assert_eq!(chosen(&mut harness), ["a"]);
        assert!(!is_open(&mut harness)?);

        // The accelerator of a row works wherever the cursor stands.
        open(&mut harness, &['a', 'b'])?;
        harness.click_text("a")?;
        press(&mut harness, &["b"])?;
        assert_eq!(chosen(&mut harness), ["a", "b"]);
        Ok(())
    }

    #[test]
    fn one_click_activates_a_row_that_shows_no_cursor() -> Result<()> {
        let (mut harness, list) = hosting()?;
        harness.with_widget(list, |list: &mut MenuList| list.selectable = false);
        harness.click_text("a note")?;
        assert!(chosen(&mut harness).is_empty());
        harness.click_text("a")?;
        assert_eq!(chosen(&mut harness), ["a"]);
        Ok(())
    }

    #[test]
    fn a_long_menu_of_notes_scrolls_with_the_keys() -> Result<()> {
        let (mut harness, list) = hosting()?;
        harness.with_widget(list, |list: &mut MenuList| {
            let note = |row| MenuRow::new(None, format!("note {row}"));
            list.set_rows("Notes".into(), (0..30).map(note).collect());
        });
        harness.render()?;
        assert!(!harness.tbuf().contains_text("note 29"));
        harness.key(Key::parse_spec("End")?)?;
        assert!(harness.tbuf().contains_text("note 29"));
        Ok(())
    }

    #[test]
    fn escape_and_q_close_the_menu_unless_a_row_takes_the_key() -> Result<()> {
        for (keys, spec, ran) in [
            (['a', 'b'], "Escape", [].as_slice()),
            (['a', 'b'], "q", &[]),
            (['a', 'q'], "q", &["q"]),
        ] {
            let (mut harness, _) = hosting_keys(&keys)?;
            press(&mut harness, &[spec])?;
            assert_eq!(chosen(&mut harness), ran, "{spec} with rows {keys:?}");
            assert!(!is_open(&mut harness)?);
            assert_eq!(focused(&harness), Some(harness.root));
        }
        Ok(())
    }

    #[test]
    fn an_open_menu_dims_the_node_that_its_request_names() -> Result<()> {
        let (mut harness, _) = hosting()?;
        press(&mut harness, &["Escape"])?;
        let ground = harness.with_root_widget_context(|_: &mut MenuHost, ctx| {
            ctx.add_child(ctx.node_id(), Text::new("ground"))
        })?;
        harness.render()?;
        let plain = harness.tbuf().style_of("ground");
        harness.with_root_widget_context(|host: &mut MenuHost, ctx| {
            let request = MenuRequest::new("Pick", items(ctx.node_id(), &['a']));
            host.open(ctx, request.with_dim_target(ground)).map(drop)
        })?;
        harness.render()?;
        assert_ne!(harness.tbuf().style_of("ground"), plain);
        press(&mut harness, &["Escape"])?;
        assert_eq!(harness.tbuf().style_of("ground"), plain);
        Ok(())
    }

    #[test]
    fn a_refused_call_keeps_the_menu_open() -> Result<()> {
        let (mut harness, list) = hosting()?;
        press(&mut harness, &["Escape"])?;
        harness.with_root_widget_context(|host: &mut MenuHost, ctx| {
            // The call names the list, which does not own the command, so the
            // post refuses it.
            let call = MenuHost::call_chose("a".into()).with_target(CommandTarget::Exact(list));
            let items = vec![MenuItem::new(MenuRow::new(Some('a'), "refused"), call)];
            host.open(ctx, MenuRequest::new("Pick", items)).map(drop)
        })?;
        press(&mut harness, &["a"])?;
        assert_eq!(harness.canopy.notices().len(), 1, "the refusal shows");
        assert!(is_open(&mut harness)?);
        assert!(harness.tbuf().contains_text("refused"));
        assert_eq!(focused(&harness), Some(list));
        press(&mut harness, &["Escape"])?;
        assert!(!is_open(&mut harness)?);
        Ok(())
    }

    #[test]
    fn an_open_that_fails_leaves_the_menu_as_it_was() -> Result<()> {
        let (mut harness, list) = hosting()?;
        let other = |ctx: &mut dyn Context, menu, owner| {
            let items = vec![MenuItem::note(MenuRow::new(None, "other"))];
            Menu::open(ctx, menu, owner, MenuRequest::new("Other", items))
        };
        harness.with_root_widget_context(|host: &mut MenuHost, ctx| {
            let (menu, owner) = (host.menu()?, ctx.node_id());
            let refused = other(ctx, menu, owner).expect_err("the menu is open");
            assert_eq!(refused.to_string(), "invalid: the menu is already open");
            host.session.close(ctx)?;
            let refused = other(ctx, menu, owner).expect_err("the menu still closes");
            assert!(matches!(refused, Error::ModalClosing));
            Ok(())
        })?;
        harness.with_root_widget_context(|host: &mut MenuHost, ctx| {
            let detached = ctx.create_detached(Menu::new())?;
            assert!(other(ctx, host.menu()?, detached.into()).is_err());
            assert!(host.session.can_open(ctx));
            Ok(())
        })?;
        assert_eq!(focused(&harness), Some(harness.root));
        let rows = harness.with_widget(list, |list: &mut MenuList| list.items.len());
        assert_eq!(rows, 3, "no refused open changed the rows");
        Ok(())
    }

    #[test]
    fn a_row_takes_its_letter_and_the_others_move_the_selection() -> Result<()> {
        let keys = ['g', 'j', 'c'];
        let (mut harness, list) = hosting_keys(&keys)?;
        for (key, row) in [('k', 0), ('G', 3), ('k', 2)] {
            harness.key(key)?;
            assert_eq!(selected(&mut harness, list), Some(row), "after {key}");
        }
        assert!(chosen(&mut harness).is_empty(), "these are keys of no row");
        harness.key(' ')?;
        assert_eq!(chosen(&mut harness), ["c"]);
        for key in ['g', 'j'] {
            open(&mut harness, &keys)?;
            harness.key(key)?;
            assert!(!is_open(&mut harness)?, "{key} activates its row");
        }
        assert_eq!(chosen(&mut harness), ["c", "g", "j"]);
        Ok(())
    }

    #[test]
    fn regression_a_row_keeps_its_letter_when_a_menu_key_moves_onto_it() -> Result<()> {
        // The key of a navigation intent, and the key of a command.
        for from in ["Down", "Enter"] {
            let (mut harness, list) = hosting()?;
            press(&mut harness, &["Home"])?;
            harness.script(&format!(
                r#"
                canopy.rebind("{from}", {{ "b", "F8" }}, {{ group = "menu" }})
                for _, binding in canopy.available_bindings().bindings do
                    canopy.assert(binding.input ~= "b", "the row takes the letter")
                end
                "#
            ))?;
            press(&mut harness, &["b"])?;
            assert_eq!(chosen(&mut harness), ["b"], "{from} moved onto b");

            // The other key of the binding acts.
            open(&mut harness, &['a', 'b'])?;
            press(&mut harness, &["Home", "F8"])?;
            if from == "Down" {
                assert_eq!(selected(&mut harness, list), Some(1));
            } else {
                assert_eq!(chosen(&mut harness), ["b", "a"]);
            }
        }
        Ok(())
    }

    #[test]
    fn a_menu_taller_than_its_dialog_scrolls_to_its_selection() -> Result<()> {
        // Twenty-six rows and a note, in a dialog that shows eight.
        let keys: Vec<char> = ('a'..='z').collect();
        let (mut harness, list) = hosting_keys(&keys)?;
        assert!(
            !harness.tbuf().contains_text("a note"),
            "the note is past the view"
        );

        harness.key(Key::parse_spec("End")?)?;
        assert_eq!(
            selected(&mut harness, list),
            Some(26),
            "the selection reaches the last row"
        );
        assert!(
            harness.tbuf().contains_text("a note"),
            "the last row scrolls into view"
        );
        let (top, height) = shown_rows(&harness, list);
        assert_eq!(top + height, 27, "the view ends at the last row");

        harness.key(Key::parse_spec("Home")?)?;
        assert_eq!(shown_rows(&harness, list).0, 0, "the list scrolls back");
        assert!(!harness.tbuf().contains_text("a note"));
        Ok(())
    }

    #[test]
    fn a_menu_that_gets_shorter_shows_its_selection() -> Result<()> {
        let keys: Vec<char> = ('a'..='z').collect();
        let (mut harness, list) = hosting_keys(&keys)?;
        press(&mut harness, &["End"])?;
        harness.canopy.set_screen_size(Size::new(40, 8))?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("a note"));
        let (top, height) = shown_rows(&harness, list);
        assert_eq!(top + height, 27, "the view ends at the last row");
        Ok(())
    }

    #[test]
    fn new_rows_of_an_open_menu_stay_where_the_user_scrolled() -> Result<()> {
        let keys: Vec<char> = ('a'..='z').collect();
        let (mut harness, list) = hosting_keys(&keys)?;
        harness.with_widget(list, |list: &mut MenuList| {
            let rows = (0..27).map(|row| MenuRow::new(None, format!("row {row}")));
            list.set_rows("Pick".into(), rows.collect());
        });
        harness.render()?;
        harness.with_root_widget_context(|_: &mut MenuHost, ctx| {
            ctx.scroll_node(list, ScrollOp::Bottom).map(drop)
        })?;
        harness.render()?;
        let (top, _) = shown_rows(&harness, list);
        assert!(top > 0, "the menu scrolls");
        harness.canopy.set_screen_size(Size::new(40, 8))?;
        harness.render()?;
        assert_eq!(shown_rows(&harness, list).0, top);
        Ok(())
    }

    #[test]
    fn a_menu_opens_with_its_selection_in_view() -> Result<()> {
        let keys: Vec<char> = ('a'..='z').collect();
        let (mut harness, list) = hosting_keys(&keys)?;
        press(&mut harness, &["End", "Escape"])?;
        // The earlier open scrolled the list to its end.
        for (selected, shown) in [(20, 20), (99, 29), (0, 0)] {
            harness.with_root_widget_context(|host: &mut MenuHost, ctx| {
                let rows = (0..30)
                    .map(|row| MenuItem::note(MenuRow::new(None, format!("row {row}"))))
                    .collect();
                let request = MenuRequest::new("Again", rows).with_selected(selected);
                host.open(ctx, request).map(drop)
            })?;
            harness.render()?;
            let (top, height) = shown_rows(&harness, list);
            assert!(
                (top..top + height).contains(&shown),
                "row {shown} shows in rows {top}..{}",
                top + height
            );
            assert!(harness.tbuf().contains_text(&format!("row {shown}")));
            press(&mut harness, &["Escape"])?;
        }
        Ok(())
    }

    #[test]
    fn a_rolled_back_menu_reads_unmounted_and_mounts_again() -> Result<()> {
        let (mut harness, _) = hosting()?;
        press(&mut harness, &["Escape"])?;
        harness.with_root_widget_context(|_: &mut MenuHost, ctx| {
            let owner = ctx.node_id();
            let request = || {
                let item = MenuItem::note(MenuRow::new(None, "a note"));
                MenuRequest::new("Again", vec![item])
            };
            let menu = ctx.create_detached(Menu::new())?;
            attach_and_roll_back(ctx, menu.into());
            let unmounted = Menu::open(ctx, menu, owner, request());
            assert!(unmounted.is_err(), "a rolled-back menu does not open");
            ctx.attach(owner, menu)?;
            Menu::open(ctx, menu, owner, request()).map(drop)
        })?;
        harness.render()?;
        assert!(
            harness.tbuf().contains_text("Again"),
            "the second mount builds a menu that opens"
        );
        Ok(())
    }

    #[test]
    fn a_row_measures_its_parts() {
        let row = MenuRow::new(Some('c'), "columns").with_value("...");
        let plain = RowLayout::fit([&row]);
        assert_eq!(row.width(plain), 2 + 7 + 3 + 2);
        let marked = RowLayout {
            marks: true,
            ..plain
        };
        assert_eq!(row.width(marked), 2 + 7 + 3 + 2 + 2);
        assert_eq!(MenuRow::new(None, "note").width(plain), 2 + 4 + 1);
        let next = MenuRow::keyed("j, down", "next");
        let wide = RowLayout::fit([&row, &next]);
        assert_eq!(wide.key_columns, 8, "the widest key sets the column");
        let owned = MenuRow::new(None, "note").with_mark(String::from("●"));
        assert!(RowLayout::fit([&owned]).marks, "a mark can be computed");
    }

    #[test]
    fn a_selection_past_the_end_opens_on_the_last_row() {
        let notes = |count: usize| {
            (0..count)
                .map(|row| MenuItem::note(MenuRow::new(None, row.to_string())))
                .collect()
        };
        let mut list = MenuList::new();
        list.set_items("Notes".into(), notes(3), 9);
        assert_eq!(list.selected(), Some(2));
        list.set_items("Notes".into(), notes(3), 1);
        assert_eq!(list.selected(), Some(1));
        list.set_items("Notes".into(), notes(0), 1);
        assert_eq!(list.selected(), None);
    }

    #[test]
    fn a_list_without_selection_takes_no_keys() -> Result<()> {
        let mut list = MenuList::new().with_selection(false);
        list.set_rows("Keys".into(), vec![MenuRow::keyed("f", "files")]);
        assert_eq!(list.selected(), None);
        assert_eq!(list.accelerated(Key::parse_spec("f")?), None);
        Ok(())
    }
}
