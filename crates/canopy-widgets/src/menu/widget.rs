use std::borrow::Cow;

use canopy::{
    Context, EventOutcome, Mount, NodeId, Register, Setup, TypedId, ViewContext, Widget,
    commands::CommandCall,
    derive_commands,
    error::Result,
    geom::{Line, Point, Rect, Size},
    input::{
        Event, FrameworkBindingGroup, Intent,
        key::{Key, KeyCode},
    },
    layout::{CanvasContext, Direction, Edges, Layout, MeasureConstraints, Measurement, ScrollOp},
    render::Render,
    style::{PartialStyle, StyleRules, roles, themes::Palette},
    text,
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
    render.text(value_style, Line::new(value_x, y, value_w), &value)?;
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

/// One row of a [`MenuList`], and what activating it posts.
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

/// A modal menu: a titled frame that holds a [`MenuList`].
///
/// The host fills the list with [`Menu::set_items`], opens the menu with
/// Canopy's modal, giving it [`Menu::list`] as the initial focus and
/// [`Menu::BINDINGS`] as its binding group, and closes it from the close call
/// that the list posts.
pub struct Menu {
    /// The title the frame shows, and the frame and the list once mounted.
    parts: Mount<String, Parts>,
}

/// The children a menu builds when it mounts.
struct Parts {
    /// The frame.
    frame: TypedId<Frame>,
    /// The list.
    list: TypedId<MenuList>,
}

impl Menu {
    /// The framework group a menu's modal admits.
    ///
    /// The arrows, `j` and `k`, the page keys, Home and `g`, and End and `G`
    /// move the selection, Enter and Space activate it, and Esc or `q` closes.
    /// A row whose key is `q` or a space takes that key instead. The keys that
    /// move the selection come before the rows, so `j`, `k`, `g`, and `G`
    /// activate no row.
    pub const BINDINGS: FrameworkBindingGroup = FrameworkBindingGroup::new("menu");

    /// Construct an empty menu titled `title`.
    #[must_use]
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            parts: Mount::new(title.into()),
        }
    }

    /// Return the list, which takes the keyboard while the menu is open, or
    /// an error before the menu mounts.
    pub fn list(&self) -> Result<NodeId> {
        Ok(self.parts.mounted()?.list.into())
    }

    /// Show `items` under `title`, with the row at `selected` selected.
    ///
    /// `close` is the call that closes the menu: the list posts it after an
    /// item's own call, and for Esc.
    pub fn set_items(
        &mut self,
        context: &mut dyn Context,
        title: impl Into<String>,
        items: Vec<MenuItem>,
        selected: usize,
        close: CommandCall,
    ) -> Result<()> {
        let title = title.into();
        self.parts.pending_mut().clone_from(&title);
        let &Parts { frame, list } = self.parts.mounted()?;
        context.update(frame, |frame: &mut Frame| frame.set_title(title))?;
        context.with_widget_mut(list, |list: &mut MenuList, context| {
            list.set_items(items, selected);
            list.set_on_close(Some(close));
            // New rows open at the top, scrolled only as far as the
            // selection needs.
            context.scroll(ScrollOp::To(Point::ZERO));
            list.rows.reveal(context);
            Ok(())
        })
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
        self.parts.mount(|title| {
            let (dialog, list) =
                Dialog::new()
                    .with_title(title.clone())
                    .add(context, me, MenuList::new())?;
            let frame = Dialog::frame(context, dialog.into())?;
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
    /// What each row shows and does.
    items: Vec<MenuItem>,
    /// The rows, keyed by their index in `items`. A note is a row that the
    /// cursor can stand on, so that a long menu of notes scrolls by its
    /// cursor.
    rows: Rows<usize>,
    /// The call that closes the menu.
    close: Option<CommandCall>,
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
            items: Vec::new(),
            rows: Rows::new(),
            close: None,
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

    /// Show `items`, with the row at `selected` selected. An index past the
    /// end selects the last row.
    pub fn set_items(&mut self, items: Vec<MenuItem>, selected: usize) {
        self.layout = RowLayout::fit(items.iter().map(|item| &item.row));
        self.rows = Rows::new();
        self.rows.set((0..items.len()).map(Row::new));
        self.rows
            .select_row(selected.min(items.len().saturating_sub(1)));
        self.items = items;
    }

    /// Show `rows`, which do nothing, as a list without selection does.
    pub fn set_rows(&mut self, rows: Vec<MenuRow>) {
        self.set_items(rows.into_iter().map(MenuItem::note).collect(), 0);
    }

    /// Set the call that closes the menu: the list posts it after a row's
    /// own call, and for Esc.
    pub fn set_on_close(&mut self, close: Option<CommandCall>) {
        self.close = close;
    }

    /// Return the index of the selected row, if the list has a selection.
    #[must_use]
    pub fn selected(&self) -> Option<usize> {
        self.rows.selected_row().filter(|_| self.selectable)
    }

    /// Activate the selected row: post its call, then the close call.
    #[command]
    pub fn activate(&mut self, context: &mut dyn Context) -> Result<()> {
        match self.selected() {
            Some(index) => self.activate_row(context, index),
            None => Ok(()),
        }
    }

    /// Close the menu by posting the close call.
    #[command]
    pub fn cancel(&mut self, context: &mut dyn Context) -> Result<()> {
        if let Some(call) = &self.close {
            context.post(call)?;
        }
        Ok(())
    }

    /// Post the call of the row at `index`, then the close call. A row with
    /// no call does nothing.
    fn activate_row(&mut self, context: &mut dyn Context, index: usize) -> Result<()> {
        let Some(call) = self.items.get(index).and_then(|item| item.call.clone()) else {
            return Ok(());
        };
        self.rows.select_row(index);
        context.post(&call)?;
        self.cancel(context)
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

impl Register for MenuList {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        setup.widget_styles(style_rules);
        // The commands run after the list, so a row's accelerator reaches the
        // list first. The navigation letters never do.
        setup
            .keys(Menu::BINDINGS, "**/menu/**/")
            .nav("row")
            .key("Enter", "Activate the selected row", Self::call_activate())
            .key("Space", "Activate the selected row", Self::call_activate())
            .key("Esc", "Close the menu", Self::call_cancel())
            .key("q", "Close the menu", Self::call_cancel())
            .bind()
    }
}

impl Widget for MenuList {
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

    fn accepts_intent(&self, intent: Intent, _context: &dyn ViewContext) -> bool {
        self.selectable && intent.nav().is_some_and(|nav| self.rows.accepts(nav))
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
        Context, NodeId, Widget,
        commands::CommandTarget,
        error::Result,
        input::{ModalOptions, key::Key},
        testing::harness::Harness,
    };

    use super::{Menu, MenuItem, MenuList, MenuRow, RowLayout};
    use crate::remount_test_support::attach_and_roll_back;

    /// Holds a menu, and records what its rows post.
    #[derive(Default)]
    struct MenuHost {
        /// The menu, once mounted.
        menu: Option<NodeId>,
        /// What each call posted, in order.
        posted: Vec<String>,
    }

    #[canopy::derive_commands]
    impl MenuHost {
        /// Record a chosen row.
        #[command]
        fn chose(&mut self, name: String) {
            self.posted.push(name);
        }

        /// Record a close.
        #[command]
        fn closed(&mut self) {
            self.posted.push("closed".into());
        }
    }

    impl Widget for MenuHost {
        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            self.menu = Some(ctx.add_modal(Menu::new("menu"))?.into());
            Ok(())
        }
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
            .register::<MenuList>()
            .size(40, 12)
            .build()?;
        harness.render()?;
        let root = harness.root;
        let menu = harness
            .with_root_widget(|host: &mut MenuHost| host.menu)
            .expect("the menu mounted");
        let owner = CommandTarget::Exact(root);
        let item = |key: char, name: &str| {
            MenuItem::new(
                MenuRow::new(Some(key), name),
                MenuHost::call_chose(name.to_owned()).with_target(owner),
            )
        };
        let mut items: Vec<MenuItem> = keys
            .iter()
            .map(|key| item(*key, &key.to_string()))
            .collect();
        items.push(MenuItem::note(MenuRow::new(None, "a note")));
        let list = harness.canopy.with_context(menu, |ctx| {
            ctx.with_widget_mut(menu, |menu: &mut Menu, ctx| {
                menu.set_items(
                    ctx,
                    "Pick",
                    items,
                    1,
                    MenuHost::call_closed().with_target(owner),
                )?;
                menu.list()
            })
        })?;
        harness.canopy.with_context(root, |ctx| {
            ctx.open_modal(ModalOptions::new(root, menu, list).with_groups([Menu::BINDINGS]))
                .map(|_| ())
        })?;
        harness.render()?;
        Ok((harness, list))
    }

    /// Return the first row the list shows, and how many rows it shows.
    fn shown_rows(harness: &Harness, list: NodeId) -> (u32, u32) {
        let view = harness
            .canopy
            .with_root_view(|ctx| ctx.view_of(list))
            .expect("the list has a view");
        (view.scroll.y, view.view_rect().h)
    }

    /// Return what the host recorded.
    fn posted(harness: &mut Harness) -> Vec<String> {
        harness.with_root_widget(|host: &mut MenuHost| host.posted.clone())
    }

    #[test]
    fn activating_a_row_posts_its_call_then_the_close() -> Result<()> {
        let (mut harness, list) = hosting()?;
        harness.canopy.with_context(list, |ctx| {
            ctx.with_widget_mut(list, |list: &mut MenuList, ctx| list.activate(ctx))
        })?;
        assert_eq!(posted(&mut harness), ["b", "closed"]);
        Ok(())
    }

    #[test]
    fn a_rows_key_activates_it_and_a_note_does_nothing() -> Result<()> {
        let (mut harness, list) = hosting()?;
        harness.key(Key::parse_spec("a")?)?;
        assert_eq!(posted(&mut harness), ["a", "closed"]);
        harness.canopy.with_context(list, |ctx| {
            ctx.with_widget_mut(list, |list: &mut MenuList, ctx| {
                assert!(list.rows.select_row(2));
                list.activate(ctx)?;
                list.cancel(ctx)
            })
        })?;
        assert_eq!(
            posted(&mut harness),
            ["a", "closed", "closed"],
            "a note posts nothing, and a cancel posts the close"
        );
        Ok(())
    }

    #[test]
    fn a_click_selects_a_row_and_a_second_activates_it() -> Result<()> {
        let (mut harness, list) = hosting()?;
        let selected = |harness: &mut Harness| {
            harness.with_widget(list, |list: &mut MenuList| list.selected())
        };
        assert_eq!(selected(&mut harness), Some(1));
        harness.click_text("a")?;
        assert_eq!(selected(&mut harness), Some(0));
        assert!(posted(&mut harness).is_empty(), "the first click selects");
        harness.click_text("a")?;
        assert_eq!(posted(&mut harness), ["a", "closed"]);

        harness.click_text("a note")?;
        harness.click_text("a note")?;
        assert_eq!(selected(&mut harness), Some(2), "the cursor stands on it");
        assert_eq!(posted(&mut harness).len(), 2, "a note posts nothing");

        // The accelerator of a row works wherever the cursor stands.
        harness.key('b')?;
        assert_eq!(posted(&mut harness), ["a", "closed", "b", "closed"]);
        Ok(())
    }

    #[test]
    fn one_click_activates_a_row_that_shows_no_cursor() -> Result<()> {
        let (mut harness, list) = hosting()?;
        harness.with_widget(list, |list: &mut MenuList| list.selectable = false);
        harness.click_text("a")?;
        assert_eq!(posted(&mut harness), ["a", "closed"]);
        harness.click_text("a note")?;
        assert_eq!(posted(&mut harness).len(), 2);
        Ok(())
    }

    #[test]
    fn a_long_menu_of_notes_scrolls_with_the_keys() -> Result<()> {
        let (mut harness, list) = hosting()?;
        harness.with_widget(list, |list: &mut MenuList| {
            let note = |row| MenuRow::new(None, format!("note {row}"));
            list.set_rows((0..30).map(note).collect());
        });
        harness.render()?;
        assert!(!harness.tbuf().contains_text("note 29"));
        harness.key(Key::parse_spec("End")?)?;
        assert!(harness.tbuf().contains_text("note 29"));
        Ok(())
    }

    #[test]
    fn q_closes_the_menu_unless_a_row_takes_it() -> Result<()> {
        let (mut harness, _) = hosting()?;
        harness.key(Key::parse_spec("q")?)?;
        assert_eq!(posted(&mut harness), ["closed"]);

        let (mut harness, _) = hosting_keys(&['a', 'q'])?;
        harness.key(Key::parse_spec("q")?)?;
        assert_eq!(posted(&mut harness), ["q", "closed"], "the row's key wins");
        Ok(())
    }

    #[test]
    fn the_navigation_letters_move_before_the_rows_and_space_activates() -> Result<()> {
        let (mut harness, list) = hosting_keys(&['g', 'j', 'c'])?;
        let selected = |harness: &mut Harness| {
            harness.with_widget(list, |list: &mut MenuList| list.selected())
        };
        for (key, row) in [('g', 0), ('j', 1), ('G', 3), ('k', 2)] {
            harness.key(key)?;
            assert_eq!(selected(&mut harness), Some(row), "after {key}");
        }
        assert!(posted(&mut harness).is_empty(), "no letter activates a row");
        harness.key(' ')?;
        assert_eq!(posted(&mut harness), ["c", "closed"]);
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
        let selected = harness.with_widget(list, |list: &mut MenuList| list.selected());
        assert_eq!(selected, Some(26), "the selection reaches the last row");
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
    fn a_menu_opens_with_its_selection_in_view() -> Result<()> {
        let keys: Vec<char> = ('a'..='z').collect();
        let (mut harness, list) = hosting_keys(&keys)?;
        harness.key(Key::parse_spec("End")?)?;
        let menu = harness
            .with_root_widget(|host: &mut MenuHost| host.menu)
            .expect("the menu mounted");
        harness.canopy.with_context(menu, |ctx| {
            ctx.with_widget_mut(menu, |menu: &mut Menu, ctx| {
                let rows = (0..30)
                    .map(|row| MenuItem::note(MenuRow::new(None, format!("row {row}"))))
                    .collect();
                menu.set_items(ctx, "Again", rows, 20, MenuHost::call_closed())
            })
        })?;
        harness.render()?;
        let (top, height) = shown_rows(&harness, list);
        assert!(
            (top..top + height).contains(&20),
            "row 20 shows in rows {top}..{}",
            top + height
        );
        assert!(harness.tbuf().contains_text("row 20"));
        Ok(())
    }

    #[test]
    fn a_rolled_back_menu_reads_unmounted_and_mounts_again() -> Result<()> {
        let (mut harness, _) = hosting()?;
        harness.with_root_widget_context(|_: &mut MenuHost, ctx| {
            let menu = ctx.create_detached(Menu::new("again"))?;
            attach_and_roll_back(ctx, menu.into());
            let unmounted = ctx.with_widget(menu, |menu: &Menu| Ok(menu.list().is_err()))?;
            assert!(unmounted, "a rolled-back menu has no list");
            ctx.attach(ctx.node_id(), menu)?;
            let list = ctx.with_widget_mut(menu, |menu: &mut Menu, ctx| {
                let item = MenuItem::note(MenuRow::new(None, "a note"));
                menu.set_items(ctx, "Again", vec![item], 0, MenuHost::call_closed())?;
                menu.list()
            })?;
            let rows = ctx.with_widget(list, |list: &MenuList| Ok(list.items.len()))?;
            assert_eq!(rows, 1, "the second mount builds a list that takes items");
            Ok(())
        })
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
        list.set_items(notes(3), 9);
        assert_eq!(list.selected(), Some(2));
        list.set_items(notes(3), 1);
        assert_eq!(list.selected(), Some(1));
        list.set_items(notes(0), 1);
        assert_eq!(list.selected(), None);
    }

    #[test]
    fn a_list_without_selection_takes_no_keys() -> Result<()> {
        let mut list = MenuList::new().with_selection(false);
        list.set_rows(vec![MenuRow::keyed("f", "files")]);
        assert_eq!(list.selected(), None);
        assert_eq!(list.accelerated(Key::parse_spec("f")?), None);
        Ok(())
    }
}
