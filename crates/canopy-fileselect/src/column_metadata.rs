//! Optional metadata columns for the current listing: the column model, its
//! measurement, and the heading bar drawn over it. The listing's metadata
//! option turns columns on and off.

use std::{collections::BTreeMap, path::PathBuf, time::SystemTime};

use canopy::{
    ViewContext, Widget,
    commands::ScriptEnum,
    error::Result,
    geom::Line,
    icon::Icon,
    layout::Layout,
    render::Render,
    text::{self, Span, SpanLine},
};
use canopy_options::OptionEnum;
use canopy_widgets::format::{self, AgeFormat};

use crate::{
    entry::{Detail, Entry, EntryKind, LineCount, SortDirection},
    format::mode_string,
};

/// Stand-in for a value the entry or platform cannot report.
///
/// ASCII only: a font that draws a dash as a wide glyph would spill the cell
/// past the pane's edge.
const ABSENT: &str = "-";
/// Style of a value the entry or platform cannot report, and of a
/// permission the mode leaves unset.
const ABSENT_STYLE: &str = "metadata/absent";
/// Styles of a time's number and its unit suffix.
const TIME_STYLES: (&str, &str) = ("metadata/time", "metadata/time/unit");
/// Styles of a size's number and its unit suffix.
const SIZE_STYLES: (&str, &str) = ("metadata/size", "metadata/size/unit");
/// Styles of a line count's number and its unit suffix.
const LINE_STYLES: (&str, &str) = ("metadata/lines", "metadata/lines/unit");

/// Blank columns between a name and the metadata block, and between cells.
pub(crate) const COLUMN_GAP: u32 = 2;
/// Smallest name width that keeps a metadata column on screen.
const MIN_NAME_WIDTH: u32 = 8;

/// One optional metadata column. Scripts name it in `snake_case`, such as
/// `"size"`.
///
/// The variants are in display order, left to right.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, OptionEnum)]
pub enum Column {
    /// Per-file changes the host supplies; the browser reads no Git itself.
    Git,
    /// Unix permission bits.
    Permissions,
    /// Size in bytes.
    Size,
    /// Line count of a text file.
    Lines,
    /// Modification time.
    Modified,
    /// Creation time.
    Created,
}

impl Column {
    /// Return the abbreviated heading shown over the column.
    pub(crate) fn heading(self) -> &'static str {
        match self {
            Self::Created => "cre",
            Self::Git => "git",
            Self::Lines => "ln",
            Self::Modified => "mod",
            Self::Permissions => "perms",
            Self::Size => "sz",
        }
    }

    /// Return whether an order can sort on this column.
    fn sortable(self) -> bool {
        !matches!(self, Self::Permissions | Self::Git | Self::Lines)
    }

    /// Return this column's index in the width table.
    fn index(self) -> usize {
        self as usize
    }

    /// Return the column's bit in a set.
    fn bit(self) -> u8 {
        1 << self as u8
    }

    /// Return whether the column's values align to the right edge.
    pub(crate) fn right_aligned(self) -> bool {
        !matches!(self, Self::Permissions)
    }

    /// Return the cell of one entry, or [`ABSENT`].
    ///
    /// Each part of a value takes its own colour: a permission letter apart
    /// from an unset bit, a number apart from its unit. `labels` holds the
    /// host's per-file marks for [`Self::Git`], keyed by the entry's path. An
    /// entry the host does not mark renders empty.
    pub(crate) fn spans(
        self,
        entry: &Entry,
        labels: &BTreeMap<PathBuf, ChangeLabel>,
        now: SystemTime,
    ) -> SpanLine<'static> {
        match (self, entry.metadata.as_ref()) {
            (Self::Git, _) => labels.get(&entry.path).map_or_default(ChangeLabel::spans),
            (_, None) => absent(),
            (Self::Permissions, Some(metadata)) => {
                metadata.mode.map_or_else(absent, permission_spans)
            }
            (Self::Size, Some(_)) if entry.kind == EntryKind::Directory => absent(),
            (Self::Size, Some(metadata)) => quantity(format::bytes(metadata.len), SIZE_STYLES),
            (Self::Lines, Some(metadata)) => metadata
                .lines
                .map_or_else(absent, |count| quantity(lines_label(count), LINE_STYLES)),
            (Self::Modified, Some(metadata)) => metadata
                .modified
                .map_or_else(absent, |time| quantity(age(now, time), TIME_STYLES)),
            (Self::Created, Some(metadata)) => metadata
                .created
                .map_or_else(absent, |time| quantity(age(now, time), TIME_STYLES)),
        }
    }
}

/// Return the cell of a value that cannot be reported.
fn absent() -> SpanLine<'static> {
    Span::new(ABSENT_STYLE, ABSENT).into()
}

/// Return a line count in three significant digits, with a `+` when the
/// file goes on past the bytes counted.
fn lines_label(count: LineCount) -> String {
    let mut label = format::count(count.lines);
    if count.partial {
        label.push('+');
    }
    label
}

/// Return the age of `time` at `now` in the compact form. A stamp in the
/// future reads as no age.
fn age(now: SystemTime, time: SystemTime) -> String {
    AgeFormat::COMPACT.format(now.duration_since(time).unwrap_or_default())
}

/// Split a humanized quantity into its number and its unit suffix.
///
/// `3.4k` is `3.4` and `k`, and `5mo` is `5` and `mo`. A label with no leading
/// number, such as `now`, is all number, because nothing in it is a unit.
fn quantity(label: String, (number, unit): (&'static str, &'static str)) -> SpanLine<'static> {
    let split = label
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(label.len());
    if split == 0 || split == label.len() {
        return Span::new(number, label).into();
    }
    let (value, suffix) = label.split_at(split);
    [
        Span::new(number, value.to_owned()),
        Span::new(unit, suffix.to_owned()),
    ]
    .into()
}

/// Return a mode's permission letters, each styled by the right it grants.
///
/// Read, write, and execute take their own colours, a setuid, setgid, or
/// sticky letter takes another, and an unset bit is absent. Neighbouring
/// letters of one style share a span.
fn permission_spans(mode: u32) -> SpanLine<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    for letter in mode_string(mode).chars() {
        let style = match letter {
            'r' => "metadata/read",
            'w' => "metadata/write",
            'x' => "metadata/execute",
            's' | 'S' | 't' | 'T' => "metadata/special",
            _ => ABSENT_STYLE,
        };
        match spans.last_mut() {
            Some(last) if last.style == style => last.text.to_mut().push(letter),
            _ => spans.push(Span::new(style, letter.to_string())),
        }
    }
    spans.into()
}

/// The active columns of one browser.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ColumnSet {
    bits: u8,
}

impl ColumnSet {
    /// Return whether `column` is active.
    #[must_use]
    pub(crate) fn get(self, column: Column) -> bool {
        self.bits & column.bit() != 0
    }

    /// Activate or deactivate `column`.
    pub(crate) fn set(&mut self, column: Column, active: bool) {
        if active {
            self.bits |= column.bit();
        } else {
            self.bits &= !column.bit();
        }
    }

    /// Return whether any column is active.
    #[must_use]
    pub(crate) fn any(self) -> bool {
        self.bits != 0
    }

    /// Return what a read must learn of each entry for the active columns.
    /// The git column shows the host's marks, so it needs no stat.
    #[must_use]
    pub(crate) fn detail(self) -> Detail {
        if self.get(Column::Lines) {
            Detail::Lines
        } else if self.active().any(|column| column != Column::Git) {
            Detail::Stat
        } else {
            Detail::Plain
        }
    }

    /// Return the active columns in display order.
    pub(crate) fn active(self) -> impl Iterator<Item = Column> {
        Column::ALL
            .iter()
            .copied()
            .filter(move |column| self.get(*column))
    }

    /// Return the active names, comma-separated for scripts.
    #[must_use]
    pub(crate) fn names(self) -> String {
        self.active()
            .map(Column::name)
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// The width each column's widest value takes in one listing.
#[derive(Clone, Copy, Default)]
pub(crate) struct ColumnWidths {
    /// Width per column, indexed by [`Column::index`].
    widths: [u32; Column::ALL.len()],
}

impl ColumnWidths {
    /// Measure every active column over `entries`.
    ///
    /// A column is at least as wide as its directed heading, so the heading
    /// centered over it always fits, arrow included.
    pub(crate) fn measure(
        entries: &[Entry],
        columns: ColumnSet,
        labels: &BTreeMap<PathBuf, ChangeLabel>,
        now: SystemTime,
    ) -> Self {
        let mut widths = [0_u32; Column::ALL.len()];
        for column in columns.active() {
            let heading = column.heading();
            let arrow = u32::from(column.sortable()) * 2;
            let width = text::width(heading).saturating_add(arrow);
            widths[column.index()] = width;
        }
        if !columns.any() {
            return Self { widths };
        }
        for entry in entries {
            for column in columns.active() {
                let width = column.spans(entry, labels, now).width();
                widths[column.index()] = widths[column.index()].max(width);
            }
        }
        Self { widths }
    }

    /// Return one column's width.
    #[must_use]
    pub(crate) fn get(&self, column: Column) -> u32 {
        self.widths[column.index()]
    }
}

/// How the active metadata columns fit one view.
///
/// The listing rows and the heading bar share this layout, so the headings
/// stay centered over the cells they name.
#[derive(Clone, Debug)]
pub(crate) struct MetadataLayout {
    /// Columns that fit, in display order.
    pub(crate) columns: Vec<Column>,
    /// X offset of the block in the view.
    pub(crate) block_x: u32,
    /// Width left for a name before the block.
    pub(crate) name_width: u32,
}

impl MetadataLayout {
    /// Fit the active columns right after a listing's own name width.
    ///
    /// The view uses this, so a wide pane keeps its columns beside the
    /// names instead of pinning them to the far edge. Columns still drop from
    /// the right when the name and the block cannot share the view, and a
    /// listing with no room at all falls back to [`Self::new`].
    pub(crate) fn compact(
        view_width: u32,
        columns: ColumnSet,
        widths: &ColumnWidths,
        name: u32,
    ) -> Self {
        let mut shown = columns.active().collect::<Vec<_>>();
        while !shown.is_empty() {
            let block = block_width(&shown, widths);
            if name.saturating_add(COLUMN_GAP).saturating_add(block) <= view_width {
                break;
            }
            shown.pop();
        }
        if shown.is_empty() {
            return Self::new(view_width, columns, widths);
        }
        Self {
            name_width: name,
            block_x: name.saturating_add(COLUMN_GAP),
            columns: shown,
        }
    }

    /// Fit the active columns beside a minimum name width.
    ///
    /// Columns drop from the right until the block leaves that much name, so
    /// a narrow pane keeps its names whole rather than its last column.
    pub(crate) fn new(view_width: u32, columns: ColumnSet, widths: &ColumnWidths) -> Self {
        let mut shown = columns.active().collect::<Vec<_>>();
        while !shown.is_empty() {
            let needed = block_width(&shown, widths).saturating_add(COLUMN_GAP);
            if view_width.saturating_sub(needed) >= MIN_NAME_WIDTH {
                break;
            }
            shown.pop();
        }
        let block = block_width(&shown, widths);
        Self {
            name_width: view_width.saturating_sub(block.saturating_add(COLUMN_GAP)),
            block_x: view_width.saturating_sub(block),
            columns: shown,
        }
    }

    /// Return the x offset of one shown column's cell inside the block.
    fn cell_x(&self, column: Column, widths: &ColumnWidths) -> u32 {
        let mut x = 0_u32;
        for shown in &self.columns {
            if *shown == column {
                break;
            }
            x = x
                .saturating_add(widths.get(*shown))
                .saturating_add(COLUMN_GAP);
        }
        x
    }
}

/// How a file differs from the version it is compared with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    /// The file is new.
    Added,
    /// The file is gone.
    Removed,
    /// The file's content changed.
    Modified,
    /// The file was renamed.
    Renamed,
    /// The file changed in kind, such as a file that became a symlink.
    TypeChanged,
}

impl ChangeKind {
    /// Return the letter that stands for the kind.
    fn letter(self) -> char {
        match self {
            Self::Added => 'A',
            Self::Removed => 'D',
            Self::Modified => 'M',
            Self::Renamed => 'R',
            Self::TypeChanged => 'T',
        }
    }

    /// Return the style of the kind's letter.
    fn style(self) -> &'static str {
        match self {
            Self::Added => "metadata/added",
            Self::Removed => "metadata/removed",
            Self::Renamed => "metadata/renamed",
            Self::Modified | Self::TypeChanged => "metadata/modified",
        }
    }
}

/// One git-column mark supplied by the host.
///
/// The column owns the display text. Added lines, removed lines, a directory
/// file count, a change kind, and a conflict code stay separate so color does
/// not depend on parsing the cell.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeLabel {
    /// Lines the file adds.
    pub added: u64,
    /// Lines the file removes.
    pub removed: u64,
    /// Changed files under a directory, when this row summarizes one.
    pub files: Option<u64>,
    /// How the file changed.
    pub kind: Option<ChangeKind>,
    /// Code of an unresolved conflict, such as `UU`, shown instead of the
    /// line counts and the kind letter.
    pub conflict: Option<String>,
}

impl ChangeLabel {
    /// A directory row that counts `files` changed files beneath it.
    #[must_use]
    pub fn files(files: u64) -> Self {
        Self {
            files: Some(files),
            ..Self::default()
        }
    }

    /// Return the cell text.
    ///
    /// The kind letter leads, then the line counts as in [`line_counts`]. An
    /// edit with line counts omits its letter, so a letter marks every file
    /// that was added, removed, renamed, or changed in kind. A conflict shows
    /// only its code. A directory count is `Nf`.
    #[must_use]
    pub fn display(&self) -> String {
        self.spans().text()
    }

    /// Return the styled spans of [`Self::display`].
    ///
    /// Added lines are green and removed lines red, and a directory count has
    /// its own colour. A kind letter takes the colour of the change it names,
    /// and a conflict code a colour of its own.
    #[must_use]
    pub(crate) fn spans(&self) -> SpanLine<'static> {
        if let Some(files) = self.files {
            return Span::new("metadata/count", format!("{files}f")).into();
        }
        if let Some(code) = &self.conflict {
            return Span::new("metadata/conflict", code.clone()).into();
        }
        let counts = line_counts(self.added, self.removed, COUNT_STYLES);
        let mut spans = SpanLine::new();
        if let Some(kind) = self.kind
            && (kind != ChangeKind::Modified || counts.is_empty())
        {
            spans.push(kind.style(), kind.letter().to_string());
            if !counts.is_empty() {
                spans.push("metadata", " ");
            }
        }
        spans.extend(counts);
        spans
    }
}

/// Styles of the git column's line counts: added, separator, removed.
const COUNT_STYLES: [&str; 3] = ["metadata/added", "metadata", "metadata/removed"];

/// Return the styled spans of a pair of line counts, such as `12/3`.
///
/// Colour tells the sides apart, so the counts carry no sign. Added lines
/// lead, a `/` separates the sides, and a zero side is omitted. `styles`
/// holds the styles of the added count, the separator, and the removed count.
#[must_use]
pub fn line_counts(added: u64, removed: u64, styles: [&'static str; 3]) -> SpanLine<'static> {
    let [added_style, separator, removed_style] = styles;
    let mut spans = SpanLine::new();
    if added > 0 {
        spans.push(added_style, added.to_string());
    }
    if removed > 0 {
        if added > 0 {
            spans.push(separator, "/");
        }
        spans.push(removed_style, removed.to_string());
    }
    spans
}

/// Return the width of a block of cells, the gaps between them included.
pub(crate) fn block_width(columns: &[Column], widths: &ColumnWidths) -> u32 {
    let cells = columns
        .iter()
        .map(|column| widths.get(*column))
        .sum::<u32>();
    let gaps = u32::try_from(columns.len().saturating_sub(1)).unwrap_or(u32::MAX) * COLUMN_GAP;
    cells.saturating_add(gaps)
}

/// One-row heading bar over the metadata cells.
///
/// The find pane mounts its own copy between the field and the results. The
/// current listing draws the same headings as a sticky row of its own.
pub(crate) struct MetadataHeadings {
    /// Active columns to name.
    columns: ColumnSet,
    /// Width of each column's values.
    widths: ColumnWidths,
    /// Column the active order sorts on, with its direction.
    sort: Option<(Column, SortDirection)>,
}

impl MetadataHeadings {
    /// Build an empty heading bar.
    pub(crate) fn new() -> Self {
        Self {
            columns: ColumnSet::default(),
            widths: ColumnWidths::default(),
            sort: None,
        }
    }

    /// Set the columns, the widths their cells take, and the sorted column.
    pub(crate) fn set_state(
        &mut self,
        columns: ColumnSet,
        widths: ColumnWidths,
        sort: Option<(Column, SortDirection)>,
    ) {
        self.columns = columns;
        self.widths = widths;
        self.sort = sort;
    }
}

impl Widget for MetadataHeadings {
    fn layout(&self) -> Layout {
        Layout::column().flex_horizontal(1).fixed_height(1)
    }

    fn render(&mut self, render: &mut Render, context: &dyn ViewContext) -> Result<()> {
        render.push_layer("current_listing");
        let rect = context.view().view_rect_local();
        render.fill("heading", rect, ' ')?;
        if rect.w == 0 {
            return Ok(());
        }
        let layout = MetadataLayout::new(rect.w, self.columns, &self.widths);
        draw_headings(
            render,
            rect.tl.x,
            rect.tl.y,
            &layout,
            &self.widths,
            self.sort,
        )
    }
}

/// Draw the abbreviated headings over one metadata layout.
pub(crate) fn draw_headings(
    render: &mut Render,
    origin_x: u32,
    y: u32,
    layout: &MetadataLayout,
    widths: &ColumnWidths,
    sort: Option<(Column, SortDirection)>,
) -> Result<()> {
    for column in &layout.columns {
        let heading = match sort {
            Some((sorted, direction)) if sorted == *column => {
                let (icon_name, arrow) = match direction {
                    SortDirection::Ascending => ("arrow-up", "↑"),
                    SortDirection::Descending => ("arrow-down", "↓"),
                };
                let mut line = SpanLine::new();
                line.push("heading", format!("{} ", column.heading()));
                line.push_icon("heading", Icon::new(icon_name).with_cols(1), arrow);
                line
            }
            _ => SpanLine::from(Span::new("heading", column.heading())),
        };
        let width = widths.get(*column);
        let label_width = heading.width();
        let offset = width.saturating_sub(label_width) / 2;
        let x = origin_x
            .saturating_add(layout.block_x)
            .saturating_add(layout.cell_x(*column, widths))
            .saturating_add(offset);
        render.spans(Line::new(x, y, label_width), &heading)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use canopy::{
        commands::{ArgValue, FromArgValue, ScriptEnum, ToArgValue},
        text::{Span, SpanLine},
    };

    use super::{ChangeKind, ChangeLabel, Column, permission_spans, quantity};

    #[test]
    fn a_column_name_is_its_command_value() {
        for &column in Column::ALL {
            let value = column.to_arg_value();
            assert_eq!(value, ArgValue::String(column.name().to_string()));
            assert_eq!(Column::from_arg_value(&value).unwrap(), column);
        }
    }

    #[test]
    fn a_label_shows_lines_a_count_a_kind_or_a_conflict() {
        let lines = ChangeLabel {
            added: 2,
            removed: 1,
            kind: Some(ChangeKind::Modified),
            ..ChangeLabel::default()
        };
        assert_eq!(
            lines.display(),
            "2/1",
            "an edit with lines omits its letter"
        );
        assert_eq!(
            lines.spans(),
            spans([
                ("metadata/added", "2"),
                ("metadata", "/"),
                ("metadata/removed", "1"),
            ])
        );
        let count = ChangeLabel::files(3);
        assert_eq!(count.display(), "3f");
        assert_eq!(count.spans(), spans([("metadata/count", "3f")]));
        let kind = ChangeLabel {
            kind: Some(ChangeKind::Modified),
            ..ChangeLabel::default()
        };
        assert_eq!(kind.display(), "M");
        assert_eq!(
            kind.spans(),
            spans([("metadata/modified", "M")]),
            "a kind letter takes the colour of its change"
        );
        let conflict = ChangeLabel {
            added: 4,
            kind: Some(ChangeKind::Modified),
            conflict: Some("UU".to_owned()),
            ..ChangeLabel::default()
        };
        assert_eq!(conflict.display(), "UU", "a conflict hides counts and kind");
        assert_eq!(conflict.spans(), spans([("metadata/conflict", "UU")]));
    }

    #[test]
    fn added_removed_and_renamed_files_keep_their_letter_beside_lines() {
        let added = ChangeLabel {
            added: 12,
            kind: Some(ChangeKind::Added),
            ..ChangeLabel::default()
        };
        assert_eq!(
            added.spans(),
            spans([
                ("metadata/added", "A"),
                ("metadata", " "),
                ("metadata/added", "12"),
            ])
        );
        let removed = ChangeLabel {
            removed: 7,
            kind: Some(ChangeKind::Removed),
            ..ChangeLabel::default()
        };
        assert_eq!(removed.display(), "D 7");
        let renamed = ChangeLabel {
            added: 1,
            removed: 2,
            kind: Some(ChangeKind::Renamed),
            ..ChangeLabel::default()
        };
        assert_eq!(renamed.display(), "R 1/2");
        let one_sided = ChangeLabel {
            removed: 3,
            kind: Some(ChangeKind::Modified),
            ..ChangeLabel::default()
        };
        assert_eq!(
            one_sided.spans(),
            spans([("metadata/removed", "3")]),
            "a zero side and its separator are omitted"
        );
    }

    #[test]
    fn permission_letters_take_the_colour_of_their_right() {
        assert_eq!(
            permission_spans(0o754),
            spans([
                ("metadata/read", "r"),
                ("metadata/write", "w"),
                ("metadata/execute", "x"),
                ("metadata/read", "r"),
                ("metadata/absent", "-"),
                ("metadata/execute", "x"),
                ("metadata/read", "r"),
                ("metadata/absent", "--"),
            ]),
            "neighbouring unset bits share a span"
        );
        assert_eq!(
            permission_spans(0o1777).spans().last(),
            Some(&Span::new("metadata/special", "t")),
            "a sticky bit takes the special colour"
        );
    }

    #[test]
    fn a_quantity_splits_its_number_from_its_unit() {
        let styles = ("number", "unit");
        assert_eq!(
            quantity("3.4k".into(), styles),
            spans([("number", "3.4"), ("unit", "k")])
        );
        assert_eq!(
            quantity("5mo".into(), styles),
            spans([("number", "5"), ("unit", "mo")])
        );
        assert_eq!(quantity("812".into(), styles), spans([("number", "812")]));
        assert_eq!(quantity("now".into(), styles), spans([("number", "now")]));
    }

    /// Return a line of `spans`, each a style and its text.
    fn spans<const N: usize>(spans: [(&'static str, &'static str); N]) -> SpanLine<'static> {
        spans
            .into_iter()
            .map(|(style, text)| Span::new(style, text))
            .collect()
    }
}
