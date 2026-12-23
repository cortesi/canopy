//! A deterministic standalone table host. It needs no worker or timer.

use std::sync::Arc;

use canopy::{
    CanopyBuilder, Context, Register, ScriptRecord, Setup, TypedId, ViewContext, Widget,
    derive_commands,
    error::{Error, Result},
    geom::Line,
    layout::{Edges, Layout},
    render::Render,
    style::themes,
};
use canopy_widgets::{
    TableView,
    table::{
        self, CellKey, PreparedTable, TableCell, TableColumn, TableData, TableGlyphs,
        TableLayoutOptions, TableRow, TableViewOptions,
    },
};

/// Initial deterministic body row count.
const FIRST_ROWS: usize = 64;
/// Bound on synchronous gym data preparation.
const MAX_ROWS: usize = 256;
/// Maximum bytes of one copy.
const COPY_LIMIT: usize = 64 * 1024;
/// The navigation keys, the table's default keys, and the publication controls,
/// scoped to the gym so plain letters stay local.
/// Presentation toggles share one which-key menu, as in the Markdown gym.
const BINDINGS: &str = r#"
root.default_bindings()
nav.default_bindings()
table_view.default_bindings()
canopy.keymap({
    path = "table_gym",
    { key = "a", description = "Append keyed row", action = command.table_gym.append() },
    { key = "r", description = "Reverse keyed rows", action = command.table_gym.reorder() },
    { key = "p", description = "Presentation", action = canopy.menu("presentation") },
})
canopy.keymap({
    mode = "presentation",
    { key = "g", description = "ASCII / Unicode glyphs", action = command.table_gym.toggle_ascii() },
    { key = "w", description = "Compact / wide columns", action = command.table_gym.toggle_widths() },
    { key = "t", description = "Light / dark theme", action = command.table_gym.theme() },
})
"#;

/// What the table shows, and what its host recorded.
#[derive(Clone, Debug, PartialEq, Eq, ScriptRecord)]
pub struct TableGymState {
    /// The revision of the data.
    pub revision: u64,
    /// How many rows the data has.
    pub rows: usize,
    // A Luau number would round the 64-bit key.
    /// The key of the geometry, as hexadecimal digits. It changes with the
    /// widths of the columns and with the glyphs.
    pub geometry: String,
    /// The key of the row at the cursor. Absent without a cursor.
    pub row_key: Option<String>,
    /// The key of the column at the cursor. Absent without a cursor.
    pub column_key: Option<String>,
    /// The place of the cursor's row, from 1.
    pub row: Option<usize>,
    /// The place of the cursor's column, from 1.
    pub column: Option<usize>,
    /// How many rows the selection covers.
    pub selected_rows: usize,
    /// How many columns the selection covers.
    pub selected_columns: usize,
    /// Cells that the body is scrolled to the right. Absent while the table has
    /// no body.
    pub scroll_x: Option<u32>,
    /// Rows that the body is scrolled down. Absent while the table has no body.
    pub scroll_y: Option<u32>,
    /// Whether the geometry uses ASCII glyphs.
    pub ascii: bool,
    /// Whether the columns have their compact widths.
    pub compact: bool,
    /// How many cells the table activated.
    pub activations: usize,
    /// The whole text of the last activated cell, or an empty string.
    pub detail: String,
}

/// The host records the cells that the table activates, so a script can read
/// them. The table copies through the runtime, without the host.
pub struct TableGym {
    /// Mounted public table widget.
    table: Option<TypedId<TableView>>,
    /// Stable row identities in current display order.
    order: Vec<usize>,
    /// Identity assigned to the next appended row.
    next_row: usize,
    /// Current dataset revision.
    revision: u64,
    /// Whether the current geometry uses ASCII glyphs.
    ascii: bool,
    /// Whether alternate explicit widths are selected.
    compact: bool,
    /// Whether the live palette uses the light theme.
    light: bool,
    /// Number of cell activations recorded.
    activations: usize,
    /// Shared full value of the most recently activated cell.
    last_detail: Arc<str>,
    /// Bounded host feedback painted below the table.
    status: String,
}
impl Default for TableGym {
    fn default() -> Self {
        Self::new()
    }
}

#[derive_commands]
impl TableGym {
    /// Start with 64 keyed rows, six columns, and a deliberately long full
    /// value.
    pub fn new() -> Self {
        Self {
            table: None,
            order: (0..FIRST_ROWS).collect(),
            next_row: FIRST_ROWS,
            revision: 1,
            ascii: false,
            compact: false,
            light: false,
            activations: 0,
            last_detail: "".into(),
            status: String::new(),
        }
    }
    /// Append one stable row, preserving cursor and selection keys.
    #[command]
    pub fn append(&mut self, c: &mut dyn Context) -> Result<()> {
        if self.order.len() >= MAX_ROWS {
            return Err(Error::Invalid(format!(
                "table gym is limited to {MAX_ROWS} rows"
            )));
        }
        self.order.push(self.next_row);
        self.next_row += 1;
        self.revision += 1;
        self.publish(c)?;
        self.status = "Appended one keyed row".into();
        Ok(())
    }
    /// Reverse display order while preserving surviving keyed state.
    #[command]
    pub fn reorder(&mut self, c: &mut dyn Context) -> Result<()> {
        self.order.reverse();
        self.revision += 1;
        self.publish(c)?;
        self.status = "Reversed rows; stable cursor and selection keys survived".into();
        Ok(())
    }
    /// Republish geometry at the same data revision with the other glyph
    /// preset.
    #[command]
    pub fn toggle_ascii(&mut self, c: &mut dyn Context) -> Result<()> {
        self.ascii = !self.ascii;
        self.publish(c)?;
        self.status = if self.ascii {
            "ASCII separators and scrollbar tracks"
        } else {
            "Unicode separators and scrollbar tracks"
        }
        .into();
        Ok(())
    }
    /// Republish alternate explicit widths at the same data revision.
    #[command]
    pub fn toggle_widths(&mut self, c: &mut dyn Context) -> Result<()> {
        self.compact = !self.compact;
        self.publish(c)?;
        self.status = "Changed prepared column widths without changing the data revision".into();
        Ok(())
    }
    /// Toggle the live palette between dark and light.
    #[command]
    pub fn theme(&mut self, c: &mut dyn Context) -> Result<()> {
        self.light = !self.light;
        c.set_theme(if self.light {
            themes::solarized_light()
        } else {
            themes::default_dark()
        });
        self.status = if self.light {
            "Light theme"
        } else {
            "Dark theme"
        }
        .into();
        Ok(())
    }
    /// Move to one-based display coordinates through TableView's public API.
    #[command]
    pub fn cursor(&self, c: &mut dyn Context, row: usize, column: usize) -> Result<()> {
        let table = self.table_id()?;
        c.with_widget_mut(table, |table: &mut TableView, c| table.goto(c, row, column))
    }
    /// Read what the table shows, and the last activated value.
    #[command]
    pub fn state(&self, c: &dyn ViewContext) -> Result<TableGymState> {
        c.with_widget(self.table_id()?, |table: &TableView| {
            let data = table.table().data();
            let cursor = table.cursor();
            let index = table.cursor_index();
            let scroll = table
                .body()
                .and_then(|body| c.view_of(body))
                .map(|view| view.scroll);
            Ok(TableGymState {
                revision: data.revision(),
                rows: data.rows().len(),
                geometry: format!("{:016x}", table.table().geometry_key()),
                row_key: cursor.as_ref().map(|key| key.row.to_string()),
                column_key: cursor.as_ref().map(|key| key.column.to_string()),
                row: index.map(|(row, _)| row + 1),
                column: index.map(|(_, column)| column + 1),
                selected_rows: table.selection().rows().len(),
                selected_columns: table.selection().columns().len(),
                scroll_x: scroll.map(|scroll| scroll.x),
                scroll_y: scroll.map(|scroll| scroll.y),
                ascii: self.ascii,
                compact: self.compact,
                activations: self.activations,
                detail: self.last_detail.to_string(),
            })
        })
    }
    /// Record the full value of an activated cell. The table calls this.
    ///
    /// It does nothing for a cell that the published data does not have.
    #[command(hidden)]
    #[allow(
        clippy::needless_pass_by_value,
        reason = "command arguments are owned values"
    )]
    pub fn cell_activated(&mut self, c: &dyn ViewContext, cell: CellKey) -> Result<()> {
        let detail = c.with_widget(self.table_id()?, |table: &TableView| {
            Ok(table.table().data().cell(&cell).map(TableCell::shared_text))
        })?;
        if let Some(detail) = detail {
            self.activations += 1;
            self.status = format!(
                "Cell detail {} / {}: {} full bytes at revision {}",
                cell.row,
                cell.column,
                detail.len(),
                self.revision
            );
            self.last_detail = detail;
        }
        Ok(())
    }
    /// Return the mounted table node or a clear lifecycle error.
    fn table_id(&self) -> Result<TypedId<TableView>> {
        self.table
            .ok_or_else(|| Error::NotFound("table gym body".into()))
    }
    /// Build the bounded deterministic snapshot and its explicit geometry.
    fn prepared(&self) -> Result<Arc<PreparedTable>> {
        let columns = [
            ("id", "ID"),
            ("name", "Name"),
            ("empty", "Empty"),
            ("lines", "Multiline"),
            ("quotes", "Quoted / tabs"),
            ("detail", "Full value"),
        ]
        .into_iter()
        .map(|(key, label)| TableColumn::new(key, label))
        .collect();
        let rows = self
            .order
            .iter()
            .map(|row| TableRow::new(format!("row-{row:03}"), values(*row)))
            .collect();
        let data = Arc::new(TableData::new("table", self.revision, columns, rows)?);
        Ok(Arc::new(table::prepare(
            data,
            TableLayoutOptions {
                widths: if self.compact {
                    vec![5, 16, 5, 12, 18, 100]
                } else {
                    vec![12, 20, 10, 16, 18, 200]
                },
                glyphs: if self.ascii {
                    TableGlyphs::ASCII
                } else {
                    TableGlyphs::UNICODE
                },
                ..Default::default()
            },
        )?))
    }
    /// Publish the gym's current keyed model through the public table API.
    fn publish(&self, c: &mut dyn Context) -> Result<()> {
        let prepared = self.prepared()?;
        c.with_widget_mut(self.table_id()?, |table: &mut TableView, c| {
            table.publish(c, prepared)
        })
    }
}
/// Generate one deterministic row, including the long-cell fixture.
fn values(row: usize) -> Vec<TableCell> {
    let name = match row {
        0 => "Alpha 界".into(),
        1 => "Beta e\u{301}".into(),
        _ => format!("Report {row:03} · 界"),
    };
    let detail = if row == 0 {
        "Full value: Unicode 界, emoji 🦀, combining e\u{301}; tabs\tand newlines\nremain exact. "
            .repeat(40)
    } else {
        format!("Deterministic row {row}: score {}", (row * 17) % 101)
    };
    vec![
        row.to_string().into(),
        name.into(),
        "".into(),
        "line\nnext".into(),
        "say \"yes\"\tthen".into(),
        detail.into(),
    ]
}
impl Register for TableGym {
    fn register(setup: &mut Setup) -> Result<()> {
        TableView::register(setup)?;
        setup.add_commands::<Self>()
    }
}
impl Widget for TableGym {
    fn layout(&self) -> Layout {
        Layout::fill().padding(Edges::new(1, 0, 1, 0))
    }
    fn on_mount(&mut self, c: &mut dyn Context) -> Result<()> {
        let table = TableView::new(
            self.prepared()?,
            TableViewOptions {
                copy_bytes: COPY_LIMIT,
                ..Default::default()
            },
        )
        .with_label("Keyed rows")
        .with_on_activate(Self::callback_cell_activated(c));
        self.table = Some(c.add_child(c.node_id(), table)?);
        Ok(())
    }
    fn render(&mut self, r: &mut Render, c: &dyn ViewContext) -> Result<()> {
        let area = c.view().outer_rect_local();
        r.text(
            "table/gutter",
            Line::new(0, 0, area.w),
            &format!(
                "{} rows · revision {} · {} · {} widths",
                self.order.len(),
                self.revision,
                if self.ascii { "ASCII" } else { "Unicode" },
                if self.compact { "compact" } else { "wide" }
            ),
        )?;
        if area.h > 0 {
            r.text(
                "table/gutter",
                Line::new(0, area.h - 1, area.w),
                &self.status,
            )?;
        }
        Ok(())
    }
}

/// Keep the real table input active while exposing the gym's publication
/// controls.
#[must_use]
pub fn binding_setup(builder: CanopyBuilder) -> CanopyBuilder {
    builder.script("table", BINDINGS)
}
