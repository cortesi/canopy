//! A keyed read-only table with one scrolling body and fixed chrome.

use std::{cell::RefCell, collections::VecDeque, rc::Rc, sync::Arc};

use canopy::{
    Context, ContextExt, EventOutcome, NodeId, NodeName, Register, Setup, TypedId, ViewContext,
    Widget,
    commands::CommandStatus,
    derive_commands,
    error::{Error, Result},
    geom::{Line, Point, Rect, Size},
    input::{
        Event, NavIntent,
        key::{Key, KeyCode},
        mouse,
    },
    layout::{
        CanvasContext, Constraint, Edges, Layout, MeasureConstraints, Measurement, RevealAlign,
        ScrollAxis, ScrollOp,
    },
    render::Render,
    runtime::{NodeWakeHandle, WidgetSemantics},
};

use crate::{
    CLEAR_INTENT, register_clear_intent,
    scrollbar::Scrollbar,
    table::{
        CellKey, PreparedTable, TableCopy, TableData, TableEvent, TableGlyphs, TableHit,
        TableOverlay, TablePaintStats, TableSelection, TableViewOptions, TableWindow,
        display_control, style_rules,
    },
};

/// Default bindings exposed through `table_view.default_bindings()`.
///
/// They bind at the view's own node, which takes the focus, so they reach a
/// table wherever it is mounted. The keys that move the cursor alone offer the
/// navigation intents, and Escape offers [`CLEAR_INTENT`], which a view with
/// nothing to clear leaves to the nodes around it. The rest run the view's
/// commands. The bindings are ordinary application records, so an application
/// can rebind or unbind them like any other.
const DEFAULT_BINDINGS: &str = r#"
local cells = command.table_view

-- A move stops at the edge of the table, so one of this length reaches it.
local far = 2147483647

canopy.keymap({
    path = "**/table_view/",
    { key = { "Up", "k" }, description = "Up", action = "canopy.nav.up" },
    { key = { "Down", "j" }, description = "Down", action = "canopy.nav.down" },
    { key = { "Left", "h" }, description = "Left", action = "canopy.nav.left" },
    { key = { "Right", "l" }, description = "Right", action = "canopy.nav.right" },
    { key = "PageUp", description = "Page up", action = "canopy.nav.page_up" },
    { key = { "PageDown", "Space" }, description = "Page down", action = "canopy.nav.page_down" },
    { key = { "g", "ctrl-Home" }, description = "First row", action = "canopy.nav.first" },
    { key = { "G", "ctrl-End" }, description = "Last row", action = "canopy.nav.last" },
    { key = { "0", "Home" }, description = "First column", action = cells.move_cursor(0, -far, false) },
    { key = { "$", "End" }, description = "Last column", action = cells.move_cursor(0, far, false) },
    { key = "Tab", description = "Next cell", action = cells.next_cell(1) },
    { key = "shift-Tab", description = "Previous cell", action = cells.next_cell(-1) },
    { key = ":", description = "Go to row and column", action = cells.coordinate_prompt() },
    { key = { "K", "shift-Up" }, description = "Extend up", action = cells.move_cursor(-1, 0, true) },
    { key = { "J", "shift-Down" }, description = "Extend down", action = cells.move_cursor(1, 0, true) },
    { key = { "H", "shift-Left" }, description = "Extend left", action = cells.move_cursor(0, -1, true) },
    { key = { "L", "shift-Right" }, description = "Extend right", action = cells.move_cursor(0, 1, true) },
    { key = "shift-PageUp", description = "Extend a page up", action = cells.page(-1, true) },
    { key = { "shift-PageDown", "shift-Space" }, description = "Extend a page down", action = cells.page(1, true) },
    { key = "ctrl-shift-Home", description = "Extend to first row", action = cells.move_cursor(-far, 0, true) },
    { key = "ctrl-shift-End", description = "Extend to last row", action = cells.move_cursor(far, 0, true) },
    { key = "shift-Home", description = "Extend to first column", action = cells.move_cursor(0, -far, true) },
    { key = "shift-End", description = "Extend to last column", action = cells.move_cursor(0, far, true) },
    { key = "V", description = "Select row", action = cells.select_row() },
    { key = "v", description = "Select column", action = cells.select_column() },
    { key = "ctrl-a", description = "Select all", action = cells.select_all() },
    { key = "Escape", description = "Clear selection", action = "canopy.clear" },
    { key = "Enter", description = "Open cell", action = cells.activate() },
    { key = { "y", "ctrl-c" }, description = "Copy", action = cells.copy_current() },
    { key = "Y", description = "Copy rows", action = cells.copy_rows(false) },
})
"#;

/// Scrollbar targets and their shell-local tracks.
type Tracks = Vec<(NodeId, Rect)>;

/// The pointer gesture that holds the view's mouse capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gesture {
    /// No gesture holds capture.
    Idle,
    /// A press on a cell selects the rectangle it drags out.
    Cells,
    /// The scrollbar on an axis drags its thumb.
    Scrollbar(ScrollAxis),
}

impl Gesture {
    /// Return the gesture after the scrollbar on `axis` used an event, where
    /// `dragging` is whether that scrollbar now holds a drag.
    ///
    /// Only a scrollbar that holds a drag enters its gesture. A scrollbar
    /// that used an event without a drag, as a press on a full track or a
    /// press while another gesture holds capture, leaves another gesture as
    /// it is, and ends its own.
    fn after_scrollbar(self, axis: ScrollAxis, dragging: bool) -> Self {
        match self {
            _ if dragging => Self::Scrollbar(axis),
            Self::Scrollbar(held) if held == axis => Self::Idle,
            gesture => gesture,
        }
    }
}

/// Immutable data and lightweight selection shared with the sole body node.
struct BodyPaint {
    /// Immutable publication shared with the shell.
    base: Arc<PreparedTable>,
    /// The geometry that shows: the publication, or for a wrapping table the
    /// publication refitted to the body's width.
    table: Arc<PreparedTable>,
    /// The body width the shown geometry was fitted to.
    fitted: Option<u32>,
    /// Stable keys of the current cursor.
    cursor: Option<CellKey>,
    /// Shared immutable axis membership.
    selection: TableSelection,
    /// What the host paints over the table's own styles.
    overlay: TableOverlay,
    /// Counters from the most recent visible body paint.
    stats: TablePaintStats,
}
/// The single scrolling canvas beneath TableView's fixed chrome.
struct TableBody {
    /// State shared with the owning TableView.
    paint: Rc<RefCell<BodyPaint>>,
}
impl Widget for TableBody {
    fn layout(&self) -> Layout {
        Layout::fill()
    }
    fn canvas(&self, view: Size, _ctx: &CanvasContext) -> Size {
        let mut paint = self.paint.borrow_mut();
        // A wrapping table widens its cut-back columns into the body, so it
        // refits whenever the body's width changes.
        if paint.base.wraps()
            && paint.fitted != Some(view.w)
            && let Ok(fitted) = paint.base.fit(view.w)
        {
            paint.table = Arc::new(fitted);
            paint.fitted = Some(view.w);
        }
        paint.table.size()
    }
    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let mut paint = self.paint.borrow_mut();
        let view = ctx.view();
        if view.content.w <= 1 {
            paint.stats = Default::default();
            return Ok(());
        }
        let stats = paint.table.paint(
            render,
            view.view_rect_local(),
            TableWindow {
                offset: view.scroll,
                header: false,
                row_numbers: false,
            },
            paint.cursor.as_ref(),
            &paint.selection,
            &paint.overlay,
        )?;
        paint.stats = stats;
        Ok(())
    }
    fn reveal_anchor(&self, _content: Size) -> Option<Rect> {
        let paint = self.paint.borrow();
        let key = paint.cursor.as_ref()?;
        paint.table.cell_rect(
            paint.table.data().row_index(&key.row)?,
            paint.table.data().column_index(&key.column)?,
        )
    }
    fn name(&self) -> NodeName {
        NodeName::convert("table_body")
    }
}

/// A reusable read-only spreadsheet surface. Its body owns both runtime scroll
/// offsets. Header, gutter, and tracks stay outside that body's canvas.
///
/// The view itself takes the focus, and the navigation intents move its
/// cursor. Its keys are bindings, which a host takes with
/// `table_view.default_bindings()` or replaces with its own. The view reads
/// keys only while its coordinate prompt is open: the prompt then takes every
/// key but the Ctrl and Alt chords.
pub struct TableView {
    /// Current atomic data and geometry publication.
    table: Arc<PreparedTable>,
    /// Interaction, fixed chrome, and action limits.
    options: TableViewOptions,
    /// Indexed cursor in the current publication.
    cursor: Option<(usize, usize)>,
    /// Explicit keyed Cartesian selection membership.
    selection: TableSelection,
    /// Indexed origin of the current rectangle gesture.
    anchor: Option<(usize, usize)>,
    /// The pointer gesture that holds capture.
    gesture: Gesture,
    /// Text of the optional coordinate prompt.
    prompt: Option<String>,
    /// Lightweight immutable paint state shared with the body.
    paint: Rc<RefCell<BodyPaint>>,
    /// The sole child and owner of both scroll offsets.
    body: Option<TypedId<TableBody>>,
    /// Vertical scrollbar track and capture state.
    vertical: Scrollbar,
    /// Horizontal scrollbar track and capture state.
    horizontal: Scrollbar,
    /// Bounded queue of complete host actions.
    events: VecDeque<TableEvent>,
    /// Aggregate key and text bytes retained by the action queue.
    event_bytes: usize,
    /// Whether the host admits copy actions.
    copy_enabled: bool,
    /// Optional host wake endpoint for queued actions.
    event_wake: Option<NodeWakeHandle>,
}

#[derive_commands]
impl TableView {
    /// Construct a view around one atomic prepared publication.
    pub fn new(table: Arc<PreparedTable>, options: TableViewOptions) -> Self {
        let cursor = initial_cursor(table.data());
        let (vertical, horizontal) = scrollbars(&table);
        let paint = Rc::new(RefCell::new(BodyPaint {
            cursor: cursor.and_then(|(r, c)| table.data().cell_key(r, c)),
            base: table.clone(),
            table: table.clone(),
            fitted: None,
            selection: TableSelection::default(),
            overlay: TableOverlay::default(),
            stats: Default::default(),
        }));
        Self {
            table,
            options,
            cursor,
            selection: TableSelection::default(),
            anchor: None,
            gesture: Gesture::Idle,
            prompt: None,
            paint,
            body: None,
            vertical,
            horizontal,
            events: VecDeque::new(),
            event_bytes: 0,
            copy_enabled: true,
            event_wake: None,
        }
    }
    /// Display one coherent snapshot. Older revisions of the same dataset
    /// reject without changing data, geometry, cursor, selection, or
    /// offsets.
    pub fn publish(&mut self, ctx: &mut dyn Context, table: Arc<PreparedTable>) -> Result<()> {
        let same = table.data().dataset() == self.table.data().dataset();
        if same && table.data().revision() < self.table.data().revision() {
            return Err(Error::Invalid(
                "table publication would roll back its revision".into(),
            ));
        }
        let old = self.cursor();
        let old_index = self.cursor;
        let offset = self
            .body
            .and_then(|id| ctx.view_of(id.into()))
            .map(|view| view.scroll)
            .unwrap_or(Point::ZERO);
        let top = row_or_above(&self.geometry(), offset.y)
            .and_then(|row| self.table.data().rows().get(row))
            .map(|row| row.key.clone());
        self.end_drag(ctx)?;
        if ctx.has_mouse_capture() {
            ctx.release_mouse()?;
        }
        self.table = table;
        (self.vertical, self.horizontal) = scrollbars(&self.table);
        if same {
            self.cursor = initial_cursor(self.table.data()).map(|_| {
                let (r, c) = old_index.unwrap_or((0, 0));
                let r = old
                    .as_ref()
                    .and_then(|key| self.table.data().row_index(&key.row))
                    .unwrap_or(r.min(self.table.data().rows().len() - 1));
                let c = old
                    .as_ref()
                    .and_then(|key| self.table.data().column_index(&key.column))
                    .unwrap_or(c.min(self.table.data().columns().len() - 1));
                (r, c)
            });
            self.selection.reconcile(self.table.data());
        } else {
            self.cursor = initial_cursor(self.table.data());
            self.selection = TableSelection::default();
        }
        self.anchor = None;
        self.prompt = None;
        self.sync_paint();
        if let Some(body) = self.body {
            let origin = if same {
                let y = top
                    .and_then(|key| self.table.data().row_index(&key))
                    .and_then(|row| self.geometry().row_lines(row))
                    .map_or(offset.y, |(top, _)| top);
                Point::new(offset.x, y)
            } else {
                Point::ZERO
            };
            ctx.scroll_node(body.into(), ScrollOp::To(origin))?;
            ctx.with_widget_mut(body, |_: &mut TableBody, ctx| {
                let width = ctx.view().content.w.max(1);
                ctx.reveal_area(Rect::new(origin.x, origin.y, width, 1), RevealAlign::Top(0));
                Ok(())
            })?;
        }
        Ok(())
    }
    /// Mounted body node, which owns both scroll offsets.
    pub fn body(&self) -> Option<NodeId> {
        self.body.map(Into::into)
    }
    /// Enable copy admission when the host provides a clipboard or copy sink.
    pub fn set_copy_enabled(&mut self, enabled: bool) {
        self.copy_enabled = enabled;
    }
    /// Set the host's maximum complete copy payload size in UTF-8 bytes.
    pub fn set_copy_limit(&mut self, bytes: usize) {
        self.options.copy_bytes = bytes;
    }
    /// Show or hide the fixed row-number gutter.
    pub fn set_row_numbers(&mut self, show: bool) {
        self.options.row_numbers = show;
    }
    /// Return whether the row-number gutter shows.
    pub fn row_numbers(&self) -> bool {
        self.options.row_numbers
    }
    /// Displayed geometry and data.
    pub fn table(&self) -> &Arc<PreparedTable> {
        &self.table
    }
    /// Current stable cell keys, or no cursor for an empty axis.
    pub fn cursor(&self) -> Option<CellKey> {
        self.cursor
            .and_then(|(r, c)| self.table.data().cell_key(r, c))
    }
    /// Work performed by the most recent body paint, independent of dataset
    /// size.
    pub fn paint_stats(&self) -> TablePaintStats {
        self.paint.borrow().stats
    }
    /// Indexed cursor position, useful for bounded status reporting.
    pub fn cursor_index(&self) -> Option<(usize, usize)> {
        self.cursor
    }
    /// Move to an existing keyed cell and reveal it.
    pub fn set_cursor(&mut self, ctx: &mut dyn Context, cell: &CellKey) -> Result<()> {
        let row = self
            .table
            .data()
            .row_index(&cell.row)
            .ok_or_else(|| Error::Invalid("unknown table row key".into()))?;
        let column = self
            .table
            .data()
            .column_index(&cell.column)
            .ok_or_else(|| Error::Invalid("unknown table column key".into()))?;
        self.move_to(ctx, row, column, false)
    }
    /// Explicit selection membership, independent of cursor and clipping.
    pub fn selection(&self) -> &TableSelection {
        &self.selection
    }
    /// Paint `overlay` over the table's own styles, such as the matches of a
    /// search. Its marks address rows of the current publication, so a
    /// publication drops them.
    pub fn set_overlay(&mut self, overlay: TableOverlay) {
        self.paint.borrow_mut().overlay = overlay;
    }
    /// Drain at most `limit` pending host actions.
    pub fn take_events(&mut self, limit: usize) -> Vec<TableEvent> {
        let events: Vec<_> = self.events.drain(..limit.min(self.events.len())).collect();
        for event in &events {
            self.event_bytes = self.event_bytes.saturating_sub(event_size(event));
        }
        events
    }
    /// Wake an owner whenever a complete host event enters the queue.
    pub fn set_event_wake(&mut self, wake: NodeWakeHandle) {
        self.event_wake = Some(wake);
    }
    /// Pending host event count and aggregate text/key bytes.
    pub fn pending_events(&self) -> (usize, usize) {
        (self.events.len(), self.event_bytes)
    }
    /// Return the cursor's one-based coordinates, for automation.
    /// @return "row,column", or "" when the table is empty.
    #[command]
    #[must_use]
    pub fn cursor_position(&self) -> String {
        self.cursor
            .map_or_else(String::new, |(r, c)| format!("{},{}", r + 1, c + 1))
    }
    /// Move by cells, clamping at every edge. Empty data consumes a no-op.
    /// @param rows Rows to move; negative values move up.
    /// @param columns Columns to move; negative values move left.
    /// @param extend Extend the selection to the new cell, rather than clear
    /// it.
    #[command]
    pub fn move_cursor(
        &mut self,
        ctx: &mut dyn Context,
        rows: i32,
        columns: i32,
        extend: bool,
    ) -> Result<()> {
        let Some((r, c)) = self.cursor else {
            return Ok(());
        };
        self.move_to(
            ctx,
            r.saturating_add_signed(rows as isize),
            c.saturating_add_signed(columns as isize),
            extend,
        )
    }
    /// Move by pages of the rows that fit in the view, clamping at either end.
    /// @param delta Pages to move; negative values move up.
    /// @param extend Extend the selection to the new cell, rather than clear
    /// it.
    #[command]
    pub fn page(&mut self, ctx: &mut dyn Context, delta: i32, extend: bool) -> Result<()> {
        let Some((mut row, column)) = self.cursor else {
            return Ok(());
        };
        let lines = self
            .body
            .and_then(|id| ctx.view_of(id.into()))
            .map_or(1, |view| view.content.h.max(1));
        let geometry = self.geometry();
        let last = self.table.data().rows().len() - 1;
        for _ in 0..delta.unsigned_abs() {
            row = if delta < 0 {
                row.saturating_sub(geometry.rows_before(row, lines))
            } else {
                row.saturating_add(geometry.rows_within(row, lines))
                    .min(last)
            };
            if row == 0 || row == last {
                break;
            }
        }
        self.move_to(ctx, row, column, extend)
    }
    /// Move by cells in reading order, from the end of one row to the start of
    /// the next, clamping at the first and the last cell.
    /// @param delta Cells to move; negative values move back.
    #[command]
    pub fn next_cell(&mut self, ctx: &mut dyn Context, delta: i32) -> Result<()> {
        let Some((row, column)) = self.cursor else {
            return Ok(());
        };
        let columns = self.table.data().columns().len();
        let last = self.table.data().rows().len().saturating_mul(columns) - 1;
        let cell = row
            .saturating_mul(columns)
            .saturating_add(column)
            .saturating_add_signed(delta as isize)
            .min(last);
        self.move_to(ctx, cell / columns, cell % columns, false)
    }
    /// Jump to one-based coordinates. Coordinates beyond the data clamp.
    #[command]
    pub fn goto(&mut self, ctx: &mut dyn Context, row: usize, column: usize) -> Result<()> {
        if row == 0 || column == 0 {
            return Err(Error::Invalid("table coordinates start at 1".into()));
        }
        self.move_to(ctx, row - 1, column - 1, false)
    }
    /// Select the current row across all columns.
    #[command]
    pub fn select_row(&mut self, _ctx: &mut dyn Context) -> Result<()> {
        if let Some((r, _)) = self.cursor {
            self.selection = TableSelection::new(
                Arc::from([self.table.data().rows()[r].key.clone()]),
                self.table.data().column_keys(),
            );
            self.sync_paint();
        }
        Ok(())
    }
    /// Select the current column across all rows.
    #[command]
    pub fn select_column(&mut self, _ctx: &mut dyn Context) -> Result<()> {
        if let Some((_, c)) = self.cursor {
            self.selection = TableSelection::new(
                self.table.data().row_keys(),
                Arc::from([self.table.data().columns()[c].key.clone()]),
            );
            self.sync_paint();
        }
        Ok(())
    }
    /// Select all axis keys without allocating a record for each cell.
    #[command]
    pub fn select_all(&mut self, _ctx: &mut dyn Context) -> Result<()> {
        self.selection = TableSelection::new(
            self.table.data().row_keys(),
            self.table.data().column_keys(),
        );
        self.sync_paint();
        Ok(())
    }
    /// Clear explicit membership, and end a pointer gesture.
    /// @return Whether there was a selection or a gesture.
    #[command]
    pub fn clear_selection(&mut self, ctx: &mut dyn Context) -> Result<bool> {
        let clears = self.clears();
        self.end_drag(ctx)?;
        self.selection = TableSelection::default();
        self.anchor = None;
        self.sync_paint();
        Ok(clears)
    }
    /// Emit one activation carrying the displayed revision and stable keys.
    #[command]
    pub fn activate(&mut self, _ctx: &mut dyn Context) -> Result<()> {
        if let Some(cell) = self.cursor() {
            self.push_event(TableEvent::Activate {
                dataset: self.table.data().dataset().clone(),
                revision: self.table.data().revision(),
                cell,
            })?;
        }
        Ok(())
    }
    /// Copy the full current value, with no TSV framing.
    #[command(enabled = "copy_status")]
    pub fn copy_cell(&mut self, _ctx: &mut dyn Context) -> Result<()> {
        self.copy(TableCopy::Cell, false)
    }
    /// Copy the selection as exact TSV, or the cursor's cell without one.
    #[command(enabled = "copy_status")]
    pub fn copy_current(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if self.selection.is_empty() {
            self.copy_cell(ctx)
        } else {
            self.copy_selection(ctx, false)
        }
    }
    /// Copy selected body fields as exact TSV.
    #[command(enabled = "copy_status")]
    pub fn copy_selection(&mut self, _ctx: &mut dyn Context, include_header: bool) -> Result<()> {
        self.copy(TableCopy::Selection, include_header)
    }
    /// Copy selected rows, or the cursor row, across every column.
    #[command(enabled = "copy_status")]
    pub fn copy_rows(&mut self, _ctx: &mut dyn Context, include_header: bool) -> Result<()> {
        self.copy(TableCopy::Rows, include_header)
    }
    /// Copy all labels and body rows as exact TSV.
    #[command(enabled = "copy_status")]
    pub fn copy_all(&mut self, _ctx: &mut dyn Context) -> Result<()> {
        self.copy(TableCopy::All, true)
    }
    /// Start a one-based `row,column` coordinate prompt. The view reads it
    /// from the keys while it has focus.
    #[command]
    pub fn coordinate_prompt(&mut self, _ctx: &mut dyn Context) -> Result<()> {
        self.prompt = Some(String::new());
        Ok(())
    }

    /// Return whether a selection or a pointer gesture waits to be cleared.
    fn clears(&self) -> bool {
        self.gesture != Gesture::Idle || !self.selection.is_empty()
    }
    /// Report the host copy capability to command discovery.
    fn copy_status(&self, _ctx: &dyn ViewContext) -> Result<CommandStatus> {
        Ok(if self.copy_enabled {
            CommandStatus::Enabled
        } else {
            CommandStatus::Disabled("Host copy is unavailable".into())
        })
    }
    /// Serialize one displayed operation and queue its complete host payload.
    fn copy(&mut self, operation: TableCopy, include_header: bool) -> Result<()> {
        if !self.copy_enabled {
            return Err(Error::Invalid("host copy is unavailable".into()));
        }
        let data = self.table.data();
        let text = if operation == TableCopy::Cell {
            let Some(cell) = self.cursor().and_then(|key| data.cell(&key)) else {
                return Ok(());
            };
            if cell.text().len() > self.options.copy_bytes {
                return Err(Error::Invalid(
                    "table cell exceeds the copy byte limit".into(),
                ));
            }
            cell.text().to_owned()
        } else {
            let selection = match operation {
                TableCopy::All => TableSelection::new(data.row_keys(), data.column_keys()),
                TableCopy::Rows => TableSelection::new(
                    if self.selection.rows().is_empty() {
                        self.cursor
                            .map(|(r, _)| Arc::from([data.rows()[r].key.clone()]))
                            .unwrap_or_default()
                    } else {
                        self.selection.rows().to_vec().into()
                    },
                    data.column_keys(),
                ),
                _ => self.selection.clone(),
            };
            self.table
                .tsv(&selection, include_header, self.options.copy_bytes)?
        };
        self.push_event(TableEvent::Copy {
            dataset: data.dataset().clone(),
            revision: data.revision(),
            text,
        })
    }
    /// Admit one complete event under both queue limits and wake its host.
    fn push_event(&mut self, event: TableEvent) -> Result<()> {
        let bytes = event_size(&event);
        if self.events.len() >= self.options.event_capacity
            || bytes > self.options.event_bytes.saturating_sub(self.event_bytes)
        {
            return Err(Error::Invalid("table host event queue is full".into()));
        }
        self.event_bytes += bytes;
        self.events.push_back(event);
        if let Some(wake) = &self.event_wake {
            wake.wake()?;
        }
        Ok(())
    }
    /// Return the geometry that shows, which a wrapping table refits to the
    /// body's width.
    fn geometry(&self) -> Arc<PreparedTable> {
        self.paint.borrow().table.clone()
    }
    /// Return the lines the fixed header takes.
    fn header_lines(&self) -> u32 {
        if self.options.header {
            self.geometry().header_lines()
        } else {
            0
        }
    }
    /// Publish lightweight cursor and membership state to the body.
    fn sync_paint(&self) {
        let mut paint = self.paint.borrow_mut();
        if !Arc::ptr_eq(&paint.base, &self.table) {
            paint.base = self.table.clone();
            // Marks address the rows of the publication they were made for.
            paint.overlay = TableOverlay::default();
            // A new table fits the body's width at once, so scrolling and
            // hits agree with what the next paint shows.
            let fitted = paint
                .fitted
                .filter(|_| self.table.wraps())
                .and_then(|width| Some((width, Arc::new(self.table.fit(width).ok()?))));
            (paint.table, paint.fitted) = match fitted {
                Some((width, table)) => (table, Some(width)),
                None => (self.table.clone(), None),
            };
        }
        paint.cursor = self.cursor();
        paint.selection = self.selection.clone();
    }
    /// Clamp indexed coordinates, update rectangle membership, and reveal the
    /// cursor.
    fn move_to(
        &mut self,
        ctx: &mut dyn Context,
        row: usize,
        column: usize,
        extend: bool,
    ) -> Result<()> {
        let Some((old_r, old_c)) = self.cursor else {
            return Ok(());
        };
        let row = row.min(self.table.data().rows().len() - 1);
        let column = column.min(self.table.data().columns().len() - 1);
        if extend {
            let (r, c) = *self.anchor.get_or_insert((old_r, old_c));
            self.selection = TableSelection::new(
                self.table.data().row_keys()[r.min(row)..=r.max(row)]
                    .to_vec()
                    .into(),
                self.table.data().column_keys()[c.min(column)..=c.max(column)]
                    .to_vec()
                    .into(),
            );
        } else {
            self.anchor = None;
            self.selection = TableSelection::default();
        }
        self.cursor = Some((row, column));
        self.sync_paint();
        self.reveal(ctx)
    }
    /// Schedule cursor reveal after final body geometry settles.
    fn reveal(&self, ctx: &mut dyn Context) -> Result<()> {
        if let Some(body) = self.body {
            ctx.with_widget_mut(body, |_: &mut TableBody, ctx| {
                ctx.reveal_anchor(RevealAlign::Nearest);
                Ok(())
            })?;
        }
        Ok(())
    }
    /// End either pointer gesture and release this shell's capture.
    fn end_drag(&mut self, ctx: &mut dyn Context) -> Result<()> {
        // Both bars cancel, whichever drags.
        let bar = self.vertical.cancel_drag() | self.horizontal.cancel_drag();
        if bar || self.gesture != Gesture::Idle {
            self.gesture = Gesture::Idle;
            if ctx.has_mouse_capture() {
                ctx.release_mouse()?;
            }
        }
        Ok(())
    }
    /// Resolve scrollbar tracks around the sole body viewport.
    fn tracks(&self, ctx: &dyn ViewContext) -> (Tracks, Tracks) {
        let Some(body) = self.body else {
            return (vec![], vec![]);
        };
        let outer = ctx.view().outer_rect_local();
        let Some(view) = ctx.view_of(body.into()) else {
            return (vec![], vec![]);
        };
        if self.narrow(ctx) {
            return (vec![], vec![]);
        }
        let x = self.gutter();
        let y = self.header_lines();
        (
            vec![(
                body.into(),
                Rect::new(outer.w.saturating_sub(1), y, 1, view.content.h),
            )],
            vec![(
                body.into(),
                Rect::new(x, outer.h.saturating_sub(1), view.content.w, 1),
            )],
        )
    }
    /// Return the fixed row-number gutter width.
    fn gutter(&self) -> u32 {
        if self.options.row_numbers {
            self.table.gutter_width()
        } else {
            0
        }
    }
    /// Return whether fixed chrome leaves no usable grid area.
    fn narrow(&self, ctx: &dyn ViewContext) -> bool {
        let area = ctx.view().outer;
        area.w <= self.gutter() + 2 || area.h <= self.header_lines() + 1
    }
    /// Return whether the coordinate prompt is open and takes `key`: every key
    /// but the Ctrl and Alt chords, so no table key acts beneath the prompt.
    fn prompt_takes(&self, key: Key) -> bool {
        self.prompt.is_some() && !key.mods.ctrl && !key.mods.alt
    }
    /// Edit, submit, or close the open coordinate prompt with a key that it
    /// takes. Coordinates that do not parse fail, and leave it open.
    fn prompt_key(&mut self, ctx: &mut dyn Context, key: Key) -> Result<()> {
        let Some(prompt) = self.prompt.as_mut() else {
            return Ok(());
        };
        match key.key {
            KeyCode::Esc => self.prompt = None,
            KeyCode::Backspace => {
                prompt.pop();
            }
            KeyCode::Enter => {
                let coords = prompt
                    .split_once(',')
                    .or_else(|| prompt.split_once(':'))
                    .and_then(|(r, c)| {
                        Some((
                            r.trim().parse::<usize>().ok()?,
                            c.trim().parse::<usize>().ok()?,
                        ))
                    });
                let Some((r, c)) = coords else {
                    return Err(Error::Invalid(
                        "enter table coordinates as row,column".into(),
                    ));
                };
                self.goto(ctx, r, c)?;
                self.prompt = None;
            }
            KeyCode::Char(c)
                if (c.is_ascii_digit() || [',', ':', ' '].contains(&c)) && prompt.len() < 64 =>
            {
                prompt.push(c)
            }
            _ => {}
        }
        Ok(())
    }
}
/// Construct scrollbar chrome for the prepared glyph preset.
fn scrollbars(table: &PreparedTable) -> (Scrollbar, Scrollbar) {
    let ascii = table.glyphs() == TableGlyphs::ASCII;
    (
        Scrollbar::vertical("table/scrollbar/thumb", if ascii { '#' } else { '█' })
            .with_track("table/scrollbar", if ascii { '|' } else { '│' }),
        Scrollbar::horizontal("table/scrollbar/thumb", if ascii { '#' } else { '▄' })
            .with_track("table/scrollbar", if ascii { '-' } else { '─' }),
    )
}
/// Bound and sanitize text for the narrow current-cell fallback.
fn safe_prefix(value: &str, width: u32) -> String {
    value
        .chars()
        .take((width as usize).saturating_mul(4))
        .map(|c| if display_control(c) { ' ' } else { c })
        .collect()
}
/// Return the body row at canvas line `y`. A rule between wrapped rows
/// belongs to the row above it.
fn row_or_above(geometry: &PreparedTable, y: u32) -> Option<usize> {
    geometry
        .row_at(y)
        .or_else(|| geometry.row_at(y.saturating_sub(1)))
}
/// Select the first body cell when both data axes are nonempty.
fn initial_cursor(data: &TableData) -> Option<(usize, usize)> {
    (!data.rows().is_empty() && !data.columns().is_empty()).then_some((0, 0))
}
/// Count retained action key and payload bytes for queue admission.
fn event_size(event: &TableEvent) -> usize {
    match event {
        TableEvent::Copy { dataset, text, .. } => dataset.len().saturating_add(text.len()),
        TableEvent::Activate { dataset, cell, .. } => dataset
            .len()
            .saturating_add(cell.row.len())
            .saturating_add(cell.column.len()),
    }
}
impl Register for TableView {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.widget_styles(style_rules);
        setup.add_commands::<Self>()?;
        register_clear_intent(setup)?;
        setup.register_default_bindings("table_view", DEFAULT_BINDINGS)
    }
}
impl Widget for TableView {
    fn semantics(&self, _ctx: &dyn ViewContext) -> Result<WidgetSemantics> {
        Ok(WidgetSemantics {
            role: Some("table".into()),
            label: Some("Read-only table".into()),
            value: Some(format!(
                "{} rows, {} columns; revision {}; cursor {}",
                self.table.data().rows().len(),
                self.table.data().columns().len(),
                self.table.data().revision(),
                self.cursor
                    .map_or_else(|| "none".into(), |(r, c)| format!("{},{}", r + 1, c + 1))
            )),
            ..Default::default()
        })
    }
    fn layout(&self) -> Layout {
        Layout::fill().padding(Edges::new(self.header_lines(), 1, 1, self.gutter()))
    }
    /// Under an unbounded width the view reports the width its table takes
    /// whole, so a parent can center a table narrower than itself.
    fn measure(&self, c: MeasureConstraints) -> Measurement {
        if c.width != Constraint::Unbounded {
            return c.wrap();
        }
        let height = c.height.limit().unwrap_or(self.table.size().h);
        c.clamp(Size::new(self.table.natural_width(), height))
    }
    fn owns_scrollbars(&self) -> bool {
        true
    }
    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        self.options.interactive
    }
    fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
        let body = ctx.add_child(
            ctx.node_id(),
            TableBody {
                paint: self.paint.clone(),
            },
        )?;
        self.body = Some(body);
        Ok(())
    }
    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let outer = ctx.view().outer_rect_local();
        render.fill("table", outer, ' ')?;
        if !ctx.has_mouse_capture() {
            self.gesture = Gesture::Idle;
        }
        if self.narrow(ctx) {
            if let Some((r, c)) = self.cursor {
                let col = &self.table.data().columns()[c];
                let cell = &self.table.data().rows()[r].cells[c];
                if outer.h > 1 {
                    let label = safe_prefix(col.label.text(), outer.w);
                    render.text(
                        "table/header",
                        Line::new(0, 0, outer.w),
                        &format!("{},{} {label}", r + 1, c + 1),
                    )?;
                }
                let value = safe_prefix(cell.text(), outer.w);
                render.text(
                    "table/cell",
                    Line::new(0, u32::from(outer.h > 1), outer.w),
                    &value,
                )?;
            } else {
                render.text(
                    "table/cell",
                    Line::new(outer.tl.x, outer.tl.y, outer.w),
                    "Empty table",
                )?;
            }
        } else if let Some(body) = self.body.and_then(|id| ctx.view_of(id.into())) {
            let geometry = self.geometry();
            let header = self.header_lines();
            let window = TableWindow {
                offset: body.scroll,
                header: self.options.header,
                row_numbers: false,
            };
            if self.options.header {
                // The band runs across the whole view, over the gutter and
                // the scrollbar column too, so it reads as one bar.
                render.fill("table/header", Rect::new(0, 0, outer.w, header), ' ')?;
                geometry.paint(
                    render,
                    Rect::new(self.gutter(), 0, body.content.w, header),
                    window,
                    None,
                    &TableSelection::default(),
                    &self.paint.borrow().overlay,
                )?;
            }
            if self.options.row_numbers {
                geometry.paint(
                    render,
                    Rect::new(0, header, self.gutter(), body.content.h),
                    TableWindow {
                        offset: body.scroll,
                        header: false,
                        row_numbers: true,
                    },
                    None,
                    &TableSelection::default(),
                    &TableOverlay::default(),
                )?;
            }
            let (vertical, horizontal) = self.tracks(ctx);
            self.vertical.render(render, ctx, &vertical)?;
            self.horizontal.render(render, ctx, &horizontal)?;
        }
        if let Some(prompt) = &self.prompt {
            render.text(
                "table/prompt",
                Line::new(0, 0, outer.w),
                &format!("Go to row,column: {prompt}"),
            )?;
        }
        Ok(())
    }
    /// The navigation intents move the cursor, and [`CLEAR_INTENT`] clears
    /// the selection when there is one. All stay dormant while the coordinate
    /// prompt reads the keys.
    fn accepts_intent(&self, intent: &str, _ctx: &dyn ViewContext) -> bool {
        self.options.interactive
            && self.prompt.is_none()
            && (NavIntent::from_name(intent).is_some() || (intent == CLEAR_INTENT && self.clears()))
    }
    fn on_intent(&mut self, intent: &str, ctx: &mut dyn Context) -> Result<EventOutcome> {
        if intent == CLEAR_INTENT {
            self.clear_selection(ctx)?;
            return Ok(EventOutcome::Handle);
        }
        let Some(nav) = NavIntent::from_name(intent) else {
            return Ok(EventOutcome::Ignore);
        };
        match nav {
            NavIntent::Left => self.move_cursor(ctx, 0, -1, false)?,
            NavIntent::Right => self.move_cursor(ctx, 0, 1, false)?,
            NavIntent::Up => self.move_cursor(ctx, -1, 0, false)?,
            NavIntent::Down => self.move_cursor(ctx, 1, 0, false)?,
            NavIntent::PageUp => self.page(ctx, -1, false)?,
            NavIntent::PageDown => self.page(ctx, 1, false)?,
            NavIntent::First => self.move_cursor(ctx, i32::MIN, 0, false)?,
            NavIntent::Last => self.move_cursor(ctx, i32::MAX, 0, false)?,
        }
        Ok(EventOutcome::Handle)
    }
    fn key_outcome(&self, key: Key, _ctx: &dyn ViewContext) -> EventOutcome {
        if self.prompt_takes(key) {
            EventOutcome::Handle
        } else {
            EventOutcome::Ignore
        }
    }
    fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        if let Event::Key(key) = event {
            if self.prompt_takes(*key) {
                self.prompt_key(ctx, *key)?;
                return Ok(EventOutcome::Handle);
            }
            return Ok(EventOutcome::Ignore);
        }
        let Event::Mouse(mouse) = event else {
            return Ok(EventOutcome::Ignore);
        };
        if !ctx.has_mouse_capture() {
            self.gesture = Gesture::Idle;
        }
        if self.gesture == Gesture::Cells && mouse.action == mouse::Action::Up {
            self.end_drag(ctx)?;
            return Ok(EventOutcome::Handle);
        }
        let (vertical, horizontal) = self.tracks(ctx);
        if self.vertical.handle_mouse(ctx, mouse, &vertical)? == EventOutcome::Handle {
            let dragging = self.vertical.is_dragging();
            self.gesture = self.gesture.after_scrollbar(ScrollAxis::Vertical, dragging);
            return Ok(EventOutcome::Handle);
        }
        if self.horizontal.handle_mouse(ctx, mouse, &horizontal)? == EventOutcome::Handle {
            let dragging = self.horizontal.is_dragging();
            self.gesture = self
                .gesture
                .after_scrollbar(ScrollAxis::Horizontal, dragging);
            return Ok(EventOutcome::Handle);
        }
        if !self.options.interactive {
            return Ok(EventOutcome::Ignore);
        }
        let Some(body) = self.body else {
            return Ok(EventOutcome::Ignore);
        };
        let Some(view) = ctx.view_of(body.into()) else {
            return Ok(EventOutcome::Ignore);
        };
        // Header, gutter, and body hits share the painted grid area, which
        // excludes the scrollbar row and column.
        let header = self.header_lines();
        let geometry = self.geometry();
        if mouse.action == mouse::Action::Down
            && mouse.button == mouse::Button::Left
            && let Some(point) = ctx.view().outer_point(mouse.location)
            && let Some(hit) = geometry.hit_test(
                Rect::new(
                    0,
                    0,
                    self.gutter().saturating_add(view.content.w),
                    header.saturating_add(view.content.h),
                ),
                TableWindow {
                    offset: view.scroll,
                    header: self.options.header,
                    row_numbers: self.options.row_numbers,
                },
                point,
            )
        {
            ctx.set_focus(ctx.node_id())?;
            match hit {
                TableHit::Cell { row, column } => {
                    let extend = mouse.modifiers.shift;
                    self.move_to(ctx, row, column, extend)?;
                    // A shift-click extends from the existing anchor.
                    if !extend {
                        self.anchor = Some((row, column));
                    }
                    self.gesture = Gesture::Cells;
                    ctx.capture_mouse()?;
                }
                TableHit::Header(column) => {
                    self.move_to(ctx, self.cursor.map_or(0, |(r, _)| r), column, false)?;
                    self.select_column(ctx)?;
                }
                TableHit::Row(row) => {
                    self.move_to(ctx, row, self.cursor.map_or(0, |(_, c)| c), false)?;
                    self.select_row(ctx)?;
                }
            }
            return Ok(EventOutcome::Handle);
        }
        if self.gesture == Gesture::Cells && mouse.action == mouse::Action::Drag {
            let point = view.viewport_to_outer(mouse.location)?.clamped_point();
            let x = point.x.saturating_add(view.scroll.x);
            let y = point.y.saturating_add(view.scroll.y);
            let row = row_or_above(&geometry, y).unwrap_or(usize::MAX);
            let column = geometry
                .column_at(x)
                .or_else(|| geometry.column_at(x.saturating_sub(1)))
                .unwrap_or(self.table.data().columns().len().saturating_sub(1));
            self.move_to(ctx, row, column, true)?;
            return Ok(EventOutcome::Handle);
        }
        Ok(EventOutcome::Ignore)
    }
    fn on_unmount(&mut self, _ctx: &mut dyn Context) {
        self.body = None;
        self.gesture = Gesture::Idle;
        self.events.clear();
        self.event_bytes = 0;
    }
    fn name(&self) -> NodeName {
        NodeName::convert("table_view")
    }
}

#[cfg(test)]
mod tests;
