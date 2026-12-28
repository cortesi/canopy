//! One directory listing, shown in a pane with its own viewport.

use std::{cell::Cell, collections::BTreeMap, path::PathBuf, rc::Rc, sync::Arc, time::SystemTime};

use canopy::{
    Context, NodeName, ViewContext, Widget,
    error::Result,
    geom::{Line, Point, PointI32, Rect, Size},
    layout::{CanvasContext, Layout, MeasureConstraints, Measurement, RevealAlign, ScrollOp, View},
    render::Render,
    style::{WidgetState, roles},
    text,
};
use canopy_widgets::{PaneKeys, fuzzy, pane_has_keys};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    column_metadata::{
        COLUMN_GAP, ChangeLabel, Column, ColumnSet, ColumnWidths, MetadataLayout, block_width,
        draw_headings,
    },
    entry::{DIRECTORY_ENTRY_LIMIT, Listing, SortDirection},
};

/// Columns an entry row spends on its blank lead column and a gutter before
/// the divider.
const ENTRY_PADDING: u32 = 2;
/// Smallest preferred listing width, applied before any cap.
const MIN_PANE_WIDTH: u32 = 4;
/// Listings a column holds its width through before it refits.
///
/// A column widens the moment a listing needs the room, and keeps that width
/// while listings that need less come and go, so a visit to a small directory
/// leaves the columns where they are. Once this many listings in a row have
/// not needed the width, the column gives it back in one move. Counting
/// listings rather than measuring the width left over matters most where the
/// gap is widest: an empty directory would otherwise collapse a column that
/// the next directory needs again.
const HOLD_LISTINGS: u32 = 5;
/// Style of a selected row, the same in every listing.
const SELECTION: &str = roles::selection(true);

/// Width history shared by alternate presentations of the same column.
#[derive(Clone, Copy, Default)]
struct HeldWidth {
    value: u32,
    unused_listings: u32,
}

/// The listing a column shows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    /// The parent directory.
    Parent,
    /// The current directory.
    Current,
    /// Recursive find results, with paths trimmed at their left edge.
    Find,
    /// The selected directory, shown in the view.
    View,
}

/// A directory listing and its selection, scrolled by its own viewport.
///
/// The column renders the rows its view shows, and asks for the width its
/// listing fits in, held steady across listings by [`HOLD_LISTINGS`]. A
/// truncated listing ends with a notice row, and an empty listing shows a
/// placeholder row. Neither row can be selected. The column renders under a
/// style layer named for its role, so a theme can style one column apart from
/// the others, and under a `focused` layer within it while the navigation keys
/// move it.
pub(crate) struct ListingColumn {
    /// The listing this column shows.
    role: Role,
    /// Entries shown in the column.
    listing: Listing,
    /// Text shown in place of an empty listing.
    placeholder: &'static str,
    /// Nonselectable scan status rendered as a band of chrome.
    status: Option<String>,
    /// Index of the selected entry.
    selected: Option<usize>,
    /// Listing generation and selection last shown.
    shown: Option<(u64, Option<usize>)>,
    /// Width that shows this listing unclipped, measured once per listing.
    fitted_width: u32,
    /// Normal browsing and find share the current listing's width history.
    width: Rc<Cell<HeldWidth>>,
    /// The focus that gives this column the keys. A column outside a browser,
    /// as in a test, has the keys by its role: the current listing and the
    /// find results have them, and the others do not.
    keys: Option<PaneKeys>,
    /// Whether the rows sit as a column in the middle of the pane, as the
    /// directory view's do in centered mode.
    centered: bool,
    /// Whether find results stand in for the current listing, as the
    /// go-to-entry jump does when it filters in place. Such a column keeps the
    /// listing's colors and clipping instead of the results' path trimming.
    in_place: bool,
    /// Flat browsing trims relative paths at the left edge, including metadata
    /// rows.
    flat: bool,
    /// A flat navigation reveal not yet settled by layout. Its prior offset
    /// distinguishes a reveal lost to an intervening listing publication from
    /// one already applied before a later scan update.
    pending_flat_reveal: Option<(PathBuf, Point)>,
    /// Metadata columns the current listing shows, empty in other roles.
    columns: ColumnSet,
    /// Width of each column's widest value in the shown listing.
    column_widths: ColumnWidths,
    /// Column the active order sorts on, with its direction.
    sort: Option<(Column, SortDirection)>,
    /// Per-file labels the host supplies for the git column.
    change_labels: Arc<BTreeMap<PathBuf, ChangeLabel>>,
    /// Width of the widest row's name, so a view can keep its columns
    /// beside the names.
    name_width: u32,
    /// Ranking revision of the find results shown.
    results_revision: u64,
    /// Grapheme positions each find row's name matched, beside the rows.
    positions: Vec<Box<[u32]>>,
}

/// The rows a find snapshot shows.
#[derive(Clone, Copy)]
pub(crate) struct ResultRows<'a> {
    pub(crate) entries: &'a [crate::entry::Entry],
    /// For each row, the grapheme positions in its name that the query
    /// matched. Rows past its end, or with no positions, highlight nothing.
    pub(crate) positions: &'a [Box<[u32]>],
}

/// How a find snapshot relates to the results a column shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResultsRefresh {
    /// A new search: clear the rows and scroll to the top.
    Restart,
    /// A new ranking of the same search, such as a fuzzy rerank: replace
    /// the rows in place, keeping the scroll position and the width.
    Replace {
        /// The ranking's revision.
        revision: u64,
    },
    /// The same ranking with more rows after the `from` rows the column
    /// was given. The column checks that it holds those rows, at
    /// `revision`, before it appends, and replaces the rows otherwise.
    Append {
        /// The rows the column was given before.
        from: usize,
        /// The ranking's revision.
        revision: u64,
    },
}

impl ListingColumn {
    /// Construct an empty column.
    pub(crate) fn new(role: Role) -> Self {
        Self {
            role,
            listing: Listing::default(),
            placeholder: "",
            status: None,
            selected: None,
            shown: None,
            fitted_width: 0,
            width: Rc::default(),
            keys: None,
            centered: false,
            in_place: false,
            flat: false,
            pending_flat_reveal: None,
            columns: ColumnSet::default(),
            column_widths: ColumnWidths::default(),
            sort: None,
            change_labels: Arc::default(),
            name_width: 0,
            results_revision: 0,
            positions: Vec::new(),
        }
    }

    /// Return the widths the metadata cells take in the shown listing.
    pub(crate) fn metadata_widths(&self) -> ColumnWidths {
        self.column_widths
    }

    pub(crate) fn set_flat(&mut self, active: bool) {
        self.flat = active;
        if !active {
            self.pending_flat_reveal = None;
        }
    }

    pub(crate) fn set_status(&mut self, status: Option<String>) {
        if self.status == status {
            return;
        }
        self.status = status;
        if let Some(status) = &self.status {
            self.fitted_width = self
                .fitted_width
                .max(text::width(status).saturating_add(ENTRY_PADDING));
            if self.fitted_width >= self.width.get().value {
                self.reset_width();
            }
        }
    }

    /// Set the metadata columns the current listing shows.
    pub(crate) fn set_columns(&mut self, columns: ColumnSet) {
        if self.columns == columns {
            return;
        }
        self.columns = columns;
        self.refit(false);
        self.reset_width();
    }

    /// Set the per-file labels the git column shows.
    ///
    /// The host owns this content, so the browser reads no Git itself. A
    /// label change rewidens the column when the new text is wider.
    pub(crate) fn set_change_labels(&mut self, labels: Arc<BTreeMap<PathBuf, ChangeLabel>>) {
        self.change_labels = labels;
        if self.columns.get(Column::Git) {
            self.refit(false);
        }
    }

    /// Set the sorted column and direction the heading shows.
    pub(crate) fn set_sort(&mut self, sort: Option<(Column, SortDirection)>) {
        self.sort = sort;
    }

    /// Return whether this column draws a metadata block.
    ///
    /// The current listing and the directory view show the same columns,
    /// so a directory selected in the view reads like a listing.
    fn draws_metadata(&self) -> bool {
        matches!(self.role, Role::Current | Role::View | Role::Find) && self.columns.any()
    }

    /// Build another presentation of this column with the same width history.
    pub(crate) fn alternate(&self, role: Role) -> Self {
        let mut column = Self::new(role);
        column.width = Rc::clone(&self.width);
        column
    }

    /// Light the column while `keys` give it the navigation keys.
    pub(crate) fn with_keys(mut self, keys: PaneKeys) -> Self {
        self.keys = Some(keys);
        self
    }

    /// Light the column while `keys` give it the navigation keys.
    pub(crate) fn set_keys(&mut self, keys: PaneKeys) {
        self.keys = Some(keys);
    }

    /// Set whether the rows sit as a column in the middle of the pane.
    pub(crate) fn set_centered(&mut self, centered: bool) {
        self.centered = centered;
    }

    /// Return the part of `area` the rows take: a column as wide as the
    /// listing in the middle while centered, and all of `area` otherwise.
    ///
    /// The margin follows the centered text view's rule, half the width
    /// the column leaves. A listing wider than the pane fills it.
    fn rows_area(&self, area: Rect) -> Rect {
        if !self.centered || self.fitted_width >= area.w {
            return area;
        }
        area.centered(Size::new(self.fitted_width, area.h))
    }

    /// Return whether this is the pane the navigation keys move, which takes
    /// the focus ground.
    fn has_keys(&self, context: &dyn ViewContext) -> bool {
        match &self.keys {
            Some(keys) => pane_has_keys(context, context.node_id(), keys),
            None => matches!(self.role, Role::Current | Role::Find),
        }
    }

    /// Present find results as the current listing, as a jump that filters in
    /// place does, or return to the results presentation.
    pub(crate) fn set_in_place(&mut self, in_place: bool) {
        self.in_place = in_place;
    }

    /// Return whether rows render as find results rather than a listing.
    fn is_find_results(&self) -> bool {
        self.role == Role::Find && !self.in_place
    }

    /// Show a listing, its selection, and the placeholder an empty listing
    /// shows.
    ///
    /// `generation` changes whenever the listing does. A new listing or a new
    /// selection reveals the selected row, centered, once layout settles. An
    /// unchanged listing and selection leave the view where it is, and a
    /// listing without a selection returns to the top.
    pub(crate) fn show(
        &mut self,
        context: &mut dyn Context,
        listing: &Listing,
        generation: u64,
        selected: Option<usize>,
        placeholder: &'static str,
    ) {
        if self.shown == Some((generation, selected)) && self.placeholder == placeholder {
            return;
        }
        let new_listing = self.shown.is_none_or(|(shown, _)| shown != generation);
        let new_placeholder = self.placeholder != placeholder;
        let moved = self
            .selected
            .and_then(|index| self.listing.entries.get(index))
            .map(|entry| &entry.path)
            != selected
                .and_then(|index| listing.entries.get(index))
                .map(|entry| &entry.path);
        if moved && self.flat {
            self.pending_flat_reveal = selected
                .and_then(|index| listing.entries.get(index))
                .map(|entry| (entry.path.clone(), context.view().scroll));
        } else if moved || !self.flat {
            self.pending_flat_reveal = None;
        }
        let anchor = (self.flat && new_listing && (!moved || selected.is_none()))
            .then(|| {
                self.listing
                    .entries
                    .get(context.view().scroll.y as usize)
                    .map(|entry| entry.path.clone())
            })
            .flatten();
        if new_listing {
            self.listing = listing.clone();
        }
        self.shown = Some((generation, selected));
        self.selected = selected;
        self.placeholder = placeholder;
        if new_listing || new_placeholder {
            self.refit(true);
        }
        let anchor_index = anchor.and_then(|anchor| {
            self.listing
                .entries
                .iter()
                .position(|entry| entry.path == anchor)
        });
        let restore_pending_reveal = anchor_index.is_some()
            && self
                .pending_flat_reveal
                .as_ref()
                .is_some_and(|(path, before)| {
                    selected
                        .and_then(|index| self.listing.entries.get(index))
                        .is_some_and(|entry| &entry.path == path)
                        && context.view().scroll == *before
                });
        if let Some(index) = anchor_index {
            context.scroll(ScrollOp::To(Point {
                x: 0,
                y: u32::try_from(index).unwrap_or(u32::MAX),
            }));
            if restore_pending_reveal {
                // The navigation reveal was queued earlier in this turn, but
                // this anchor scroll supersedes it. Queue it again after the
                // anchor so the selection remains visible once layout settles.
                self.reveal_selection(context);
            }
        }
        if new_listing {
            // A publication is the only intervening operation that can replace
            // a queued navigation reveal with an anchor scroll.
            self.pending_flat_reveal = None;
        }
        if anchor_index.is_none() && self.selected.is_some() && (!self.flat || moved) {
            self.reveal_selection(context);
        } else if anchor_index.is_none() && self.selected.is_none() {
            self.pending_flat_reveal = None;
            context.scroll(ScrollOp::To(Point { x: 0, y: 0 }));
        }
    }

    /// Reveal the selected row, centered, once layout settles.
    ///
    /// The heading bar keeps the viewport's top row, so an entry's canvas
    /// row is one past its index.
    pub(crate) fn reveal_selection(&self, context: &mut dyn Context) {
        let Some(index) = self.selected else {
            return;
        };
        let row = u32::try_from(index)
            .unwrap_or(u32::MAX)
            .saturating_add(self.heading_rows());
        context.reveal_area(Rect::new(0, row, 1, 1), RevealAlign::Center);
    }

    /// Return the names of the rows and the selected row, for tests.
    #[cfg(test)]
    pub(crate) fn shown_rows(&self) -> (Vec<String>, Option<usize>) {
        let names = self.listing.entries.iter().map(|entry| entry.name.clone());
        (names.collect(), self.selected)
    }

    /// Show a search snapshot without disturbing a user's scroll position.
    /// A restart clears the view, and a new ranking replaces the rows in
    /// place; only a changed selection reveals a row.
    pub(crate) fn show_results(
        &mut self,
        context: &mut dyn Context,
        rows: ResultRows<'_>,
        selected: Option<usize>,
        placeholder: &'static str,
        refresh: ResultsRefresh,
        chrome_width: u32,
    ) {
        let entries = rows.entries;
        let (reset, revision) = match refresh {
            ResultsRefresh::Restart => (true, 0),
            ResultsRefresh::Replace { revision } | ResultsRefresh::Append { revision, .. } => {
                (false, revision)
            }
        };
        // An append holds only when the column has the rows it builds on.
        let appends = match refresh {
            ResultsRefresh::Append { from, revision } => {
                let shown = &self.listing.entries;
                revision == self.results_revision
                    && from == shown.len()
                    && from <= entries.len()
                    && from
                        .checked_sub(1)
                        .is_none_or(|last| shown[last].path == entries[last].path)
            }
            ResultsRefresh::Restart | ResultsRefresh::Replace { .. } => false,
        };
        let reranked = !reset && !appends;
        if appends
            && self.listing.entries.len() == entries.len()
            && self.selected == selected
            && self.placeholder == placeholder
            && self.fitted_width >= chrome_width
        {
            return;
        }
        // A restart returns to the top, so its selection shows again even in
        // the row where the last search left one.
        let moved = reset || self.selected != selected;
        let changed = reset || reranked || self.listing.entries.len() != entries.len();
        if reset {
            self.listing = Listing::default();
            self.fitted_width = MIN_PANE_WIDTH;
            context.scroll(ScrollOp::To(Point { x: 0, y: 0 }));
        } else if reranked {
            // A ranking reorders rows the column already measured, so it
            // keeps their width and the scroll position.
            self.listing = Listing::default();
        }
        if reset || reranked {
            self.positions = rows.positions.to_vec();
        }
        self.results_revision = revision;
        for entry in &entries[self.listing.entries.len()..] {
            let width = text::width(&entry.label()).saturating_add(ENTRY_PADDING);
            self.fitted_width = self.fitted_width.max(width);
            self.listing.entries.push(entry.clone());
        }
        if changed && self.draws_metadata() {
            self.refit(true);
        }
        self.fitted_width = self.fitted_width.max(chrome_width);
        if entries.is_empty() {
            self.fitted_width = self
                .fitted_width
                .max(text::width(placeholder).saturating_add(ENTRY_PADDING));
        }
        if self.fitted_width >= self.width.get().value {
            self.reset_width();
        }
        self.selected = selected;
        self.placeholder = placeholder;
        if moved {
            self.reveal_selection(context);
        }
    }

    /// Return the row count: one per entry, the notice after
    /// them, and the heading row a metadata listing keeps on screen.
    fn rows(&self) -> u32 {
        let rows = self.listing.entries.len() + usize::from(self.notice().is_some());
        u32::try_from(rows)
            .unwrap_or(u32::MAX)
            .saturating_add(self.heading_rows())
    }

    /// Return the viewport rows the heading bar takes.
    fn heading_rows(&self) -> u32 {
        // Find owns a separate fixed heading above its scrolling rows.
        u32::from(self.role != Role::Find && self.draws_metadata())
    }

    /// Return the entry under a screen point, excluding headings and notices.
    pub(crate) fn entry_at(&self, view: &View, screen: PointI32) -> Option<usize> {
        let point = view.viewport_point(view.screen_to_viewport(screen))?;
        // Headings stay at the top of the viewport while entries scroll.
        let row = point.y.checked_sub(self.heading_rows())?;
        let index = usize::try_from(view.scroll.y.saturating_add(row)).ok()?;
        (index < self.listing.entries.len()).then_some(index)
    }

    /// Measure the listing, and widen or refit the column around it.
    ///
    /// The width follows a listing up at once, and down only after
    /// [`HOLD_LISTINGS`] listings in a row have not needed it, which it then
    /// gives back in one move. Only a new listing counts, so moving the
    /// selection within one never refits the column. Rows change with the
    /// listing, so the measurement costs one pass over it rather than one per
    /// layout.
    fn refit(&mut self, new_listing: bool) {
        self.column_widths = ColumnWidths::measure(
            &self.listing.entries,
            self.columns,
            &self.change_labels,
            SystemTime::now(),
        );
        if new_listing {
            let widest = self
                .listing
                .entries
                .iter()
                .map(|entry| text::width(&entry.label()))
                .chain(self.notice().map(|(_, notice)| text::width(&notice)))
                .max()
                .unwrap_or(0);
            self.name_width = widest.saturating_add(ENTRY_PADDING);
        }
        self.fit_width(new_listing);
    }

    /// Apply cached measurements without visiting the entries again.
    fn fit_width(&mut self, new_listing: bool) {
        let metadata = self.active_metadata_width();
        self.fitted_width = self.name_width.saturating_add(metadata);
        let mut width = self.width.get();
        if self.fitted_width >= width.value {
            self.reset_width();
        } else if new_listing {
            width.unused_listings += 1;
            self.width.set(width);
            if width.unused_listings >= HOLD_LISTINGS {
                self.reset_width();
            }
        }
    }

    /// Return the metadata width the column tries to fit, gutter included.
    fn active_metadata_width(&self) -> u32 {
        let columns = self.columns.active().collect::<Vec<_>>();
        if columns.is_empty() {
            return 0;
        }
        block_width(&columns, &self.column_widths).saturating_add(COLUMN_GAP)
    }

    /// Return the metadata layout for a view of `width`.
    ///
    /// The current listing pins its columns to the right edge of its pane.
    /// The view keeps them beside the names, because its pane is wide and
    /// the columns would otherwise sit far from the rows they describe.
    fn metadata_layout(&self, width: u32) -> MetadataLayout {
        match self.role {
            Role::View => {
                MetadataLayout::compact(width, self.columns, &self.column_widths, self.name_width)
            }
            Role::Parent | Role::Current | Role::Find => {
                MetadataLayout::new(width, self.columns, &self.column_widths)
            }
        }
    }

    /// Draw the heading bar across `area`, with the headings over the
    /// metadata cells of rows drawn in `rows`.
    fn render_headings(&self, render: &mut Render, area: Rect, rows: Rect) -> Result<()> {
        let line = Rect::new(area.tl.x, area.tl.y, area.w, 1);
        render.fill("heading", line, ' ')?;
        let layout = self.metadata_layout(rows.w);
        draw_headings(
            render,
            rows.tl.x,
            rows.tl.y,
            &layout,
            &self.column_widths,
            self.sort,
        )
    }

    /// Draw one current-listing row with its metadata block to the right.
    fn render_metadata(
        &self,
        render: &mut Render,
        line: Line,
        style: &'static str,
        row_text: &str,
        index: usize,
    ) -> Result<()> {
        let width = usize::try_from(line.w).unwrap_or(usize::MAX);
        let layout = self.metadata_layout(line.w);
        if layout.columns.is_empty() {
            if self.flat || self.is_find_results() {
                return self.render_result(render, line, style, &row_text[1..], index);
            }
            let shown = text::slice_by_columns(row_text, 0, width).0;
            return render.text(style, line, &shown);
        }
        let name_width = usize::try_from(layout.name_width).unwrap_or(usize::MAX);
        if self.flat || self.is_find_results() {
            let line = Line::new(line.tl.x, line.tl.y, layout.name_width);
            render.text(style, line, &pad_to("", name_width))?;
            self.render_result(render, line, style, &row_text[1..], index)?;
        } else {
            let name = text::truncate_end(row_text, name_width);
            render.text(style, line, &pad_to(&name, name_width))?;
        }

        let Some(entry) = self.listing.entries.get(index) else {
            return Ok(());
        };
        let now = SystemTime::now();
        // Over the selection every span takes the row's one colour, as the
        // name beside it does. Elsewhere each span keeps its own.
        let plain = self.selected == Some(index);
        let meta_style = if plain {
            "metadata/selected"
        } else {
            "metadata"
        };
        let mut x = line.tl.x.saturating_add(layout.block_x);
        for (position, column) in layout.columns.iter().enumerate() {
            if position > 0 {
                x = x.saturating_add(COLUMN_GAP);
            }
            let width = self.column_widths.get(*column);
            let cell = column.spans(entry, &self.change_labels, now);
            let pad = if column.right_aligned() {
                width.saturating_sub(cell.width())
            } else {
                0
            };
            let room = Line::new(x.saturating_add(pad), line.tl.y, width.saturating_sub(pad));
            // The spans keep the row's ground, so a selected row stays whole.
            render.spans_over(
                room,
                meta_style,
                cell.into_iter().map(|span| {
                    if plain {
                        span.with_style(meta_style)
                    } else {
                        span
                    }
                }),
            )?;
            x = x.saturating_add(width);
        }
        Ok(())
    }

    /// Draw one find result: a blank lead column, then the identifying tail
    /// of `label`, with the graphemes the query matched highlighted.
    fn render_result(
        &self,
        render: &mut Render,
        line: Line,
        style: &'static str,
        label: &str,
        index: usize,
    ) -> Result<()> {
        let budget = usize::try_from(line.w)
            .unwrap_or(usize::MAX)
            .saturating_sub(2);
        let (marker, tail) = text::split_start(label, budget);
        let lead = format!(" {marker}");
        render.text(style, line, &lead)?;
        let positions = self
            .positions
            .get(index)
            .map_or(&[][..], |positions| positions);
        // The match reads over the row's own ground, so a selected row stays
        // one band. Over the accent selection the letters keep the row's
        // colour and take the match's weight alone.
        let match_style = if style == SELECTION {
            "match/selected"
        } else {
            "match"
        };
        // The tail borrows from the label, so the graphemes before it are
        // the ones the marker replaced.
        let dropped = label[..label.len() - tail.len()].graphemes(true).count();
        let lead_width = text::width(&lead).min(line.w);
        fuzzy::paint_matched(
            render,
            Point {
                x: line.tl.x.saturating_add(lead_width),
                y: line.tl.y,
            },
            line.w - lead_width,
            tail,
            u32::try_from(dropped).unwrap_or(u32::MAX),
            positions,
            style,
            match_style,
        )
    }

    /// Give back the width the column holds beyond its listing.
    pub(crate) fn reset_width(&mut self) {
        self.width.set(HeldWidth {
            value: self.fitted_width,
            unused_listings: 0,
        });
    }

    /// Return the style and text of the row at `index`, or `None` past the
    /// last row.
    ///
    /// Every listing marks its selection alike, whether or not it has the
    /// keys: the listing that has them stands apart by its ground.
    fn row(&self, index: usize) -> Option<(&'static str, String)> {
        let (style, text) = match self.listing.entries.get(index) {
            Some(entry) if self.selected == Some(index) => (SELECTION, entry.label()),
            Some(entry) => (entry.style(), entry.label()),
            None if index == self.listing.entries.len() => self.notice()?,
            None => return None,
        };
        Some((style, format!(" {text}")))
    }

    /// Return the column's node name, which is also its style layer.
    fn layer(&self) -> &'static str {
        match self.role {
            Role::Parent => "parent_listing",
            Role::Current => "current_listing",
            Role::Find => "find_results",
            Role::View => "view_listing",
        }
    }

    /// Return the style and text of the row after the entries: the notice
    /// that ends a truncated listing, or the placeholder of an empty one.
    fn notice(&self) -> Option<(&'static str, String)> {
        if let Some(status) = &self.status {
            Some(("notice", status.clone()))
        } else if self.listing.truncated {
            Some(("notice", format!("… {DIRECTORY_ENTRY_LIMIT}+ entries")))
        } else if self.listing.entries.is_empty() {
            Some(("placeholder", self.placeholder.to_owned()))
        } else {
            None
        }
    }
}

impl Widget for ListingColumn {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn measure(&self, c: MeasureConstraints) -> Measurement {
        c.clamp(Size::new(
            self.width.get().value.max(MIN_PANE_WIDTH),
            self.rows(),
        ))
    }

    fn canvas(&self, view: Size, _context: &CanvasContext) -> Size {
        // The canvas holds the rows themselves, so it follows the listing
        // rather than the width the column is holding. A metadata block is
        // pinned to the view, so that mode never overflows sideways.
        let width = if self.flat || self.is_find_results() || self.draws_metadata() {
            view.w
        } else {
            self.fitted_width.max(view.w)
        };
        Size::new(width, self.rows().max(view.h))
    }

    fn render(&mut self, render: &mut Render, context: &dyn ViewContext) -> Result<()> {
        render.push_layer(self.layer());
        let focused = self.has_keys(context);
        if focused {
            render.push_layer(WidgetState::Focused.layer());
        }
        let view = context.view();
        let area = view.view_rect_local();
        render.fill("background", area, ' ')?;
        let rows = self.rows_area(area);
        let visible = view.view_rect();
        let skip = usize::try_from(visible.tl.x).unwrap_or(usize::MAX);
        let width = usize::try_from(rows.w).unwrap_or(usize::MAX);
        let heading = self.heading_rows() != 0;
        if heading {
            self.render_headings(render, area, rows)?;
        }
        for offset in 0..visible.h {
            let row = if heading {
                if offset == 0 {
                    continue;
                }
                offset - 1
            } else {
                offset
            };
            let line = Line::new(rows.tl.x, rows.tl.y.saturating_add(offset), rows.w);
            let index = usize::try_from(visible.tl.y.saturating_add(row)).unwrap_or(usize::MAX);
            let Some((style, row_text)) = self.row(index) else {
                break;
            };
            if style == "notice" {
                render.fill(style, Rect::new(area.tl.x, line.tl.y, area.w, 1), ' ')?;
                render.text(style, line, &text::slice_by_columns(&row_text, 0, width).0)?;
                continue;
            }
            if style == SELECTION {
                render.fill(style, Rect::new(line.tl.x, line.tl.y, line.w, 1), ' ')?;
            }
            let file = self
                .listing
                .entries
                .get(index)
                .is_some_and(|entry| !entry.is_virtual());
            if self.draws_metadata() && file {
                self.render_metadata(render, line, style, &row_text, index)?;
                continue;
            }
            if self.is_find_results() || (self.flat && file) {
                self.render_result(render, line, style, &row_text[1..], index)?;
            } else {
                render.text(
                    style,
                    line,
                    &text::slice_by_columns(&row_text, skip, width).0,
                )?;
            }
        }
        Ok(())
    }

    fn name(&self) -> NodeName {
        NodeName::new(self.layer())
    }
}

/// Pad `text` with spaces to `width` display columns.
fn pad_to(text: &str, width: usize) -> String {
    let pad = width.saturating_sub(text::width(text) as usize);
    format!("{text}{}", " ".repeat(pad))
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};

    use canopy::{
        NodeId,
        geom::{Point, PointI32},
        input::{key, mouse},
        testing::harness::Harness,
    };

    use super::*;
    use crate::{
        column_metadata::{ChangeLabel, Column},
        entry::{Entry, EntryKind, EntryMetadata, LineCount},
    };

    /// Build a listing of files with the given names.
    fn listing(names: &[&str], truncated: bool) -> Listing {
        Listing {
            entries: names
                .iter()
                .map(|name| Entry {
                    name: (*name).to_string(),
                    path: PathBuf::from(name),
                    kind: EntryKind::File,
                    metadata: None,
                })
                .collect(),
            truncated,
        }
    }

    /// Show a listing in the harness column and render it.
    fn show(
        harness: &mut Harness,
        shown: &Listing,
        generation: u64,
        selected: Option<usize>,
    ) -> anyhow::Result<()> {
        harness.with_root_widget_context(|column: &mut ListingColumn, context| {
            column.show(context, shown, generation, selected, "<empty>");
            Ok(())
        })?;
        harness.render()?;
        Ok(())
    }

    /// Return the column's scroll offset.
    fn offset(harness: &Harness) -> Point {
        let root: NodeId = harness.root;
        harness
            .canopy
            .with_root_view(|view| view.view_of(root).expect("column view").scroll)
    }

    #[test]
    fn a_truncated_listing_ends_with_a_notice_row() -> anyhow::Result<()> {
        let mut harness = Harness::builder(ListingColumn::new(Role::Current))
            .size(20, 4)
            .build()?;
        show(
            &mut harness,
            &listing(&["alpha.txt", "beta.txt"], true),
            1,
            Some(1),
        )?;
        let lines = harness.tbuf().lines();
        assert_eq!(lines[0].trim_end(), " alpha.txt");
        assert_eq!(lines[1].trim_end(), " beta.txt");
        assert_eq!(
            lines[2].trim_end(),
            format!(" … {DIRECTORY_ENTRY_LIMIT}+ entries")
        );
        Ok(())
    }

    #[test]
    fn an_empty_listing_shows_its_placeholder() -> anyhow::Result<()> {
        let mut harness = Harness::builder(ListingColumn::new(Role::Current))
            .size(20, 3)
            .build()?;
        show(&mut harness, &Listing::default(), 1, None)?;
        assert_eq!(harness.tbuf().lines()[0].trim_end(), " <empty>");
        let width = harness.with_root_widget(|column: &mut ListingColumn| column.fitted_width);
        assert_eq!(width, 9, "the placeholder is measured like an entry");
        Ok(())
    }

    #[test]
    fn a_column_holds_its_width_through_listings_that_do_not_need_it() -> anyhow::Result<()> {
        let mut harness = Harness::builder(ListingColumn::new(Role::Current))
            .size(40, 4)
            .build()?;
        // The widest names run 21 and 8 columns, and a row spends two more.
        let wide = listing(&["a-long-entry-name.txt"], false);
        let short = listing(&["tiny.txt", "small.md"], false);
        let widths = |harness: &mut Harness| {
            harness.with_root_widget(|column: &mut ListingColumn| {
                (column.fitted_width, column.width.get().value)
            })
        };

        show(&mut harness, &wide, 1, Some(0))?;
        assert_eq!(widths(&mut harness), (23, 23), "a listing sets the width");

        show(&mut harness, &short, 2, Some(0))?;
        assert_eq!(
            widths(&mut harness),
            (10, 23),
            "a listing that needs less leaves the width alone"
        );

        // Moving the selection stays within one listing, so it never counts.
        for selected in [1, 0, 1, 0, 1, 0] {
            show(&mut harness, &short, 2, Some(selected))?;
        }
        assert_eq!(
            widths(&mut harness).1,
            23,
            "moving within a listing holds the width"
        );

        for generation in 3..=5 {
            show(&mut harness, &short, generation, Some(0))?;
        }
        assert_eq!(
            widths(&mut harness).1,
            23,
            "four listings in a row still hold it"
        );

        show(&mut harness, &short, 6, Some(0))?;
        assert_eq!(
            widths(&mut harness),
            (10, 10),
            "the fifth gives the width back"
        );

        show(&mut harness, &wide, 7, Some(0))?;
        assert_eq!(
            widths(&mut harness),
            (23, 23),
            "a listing that needs the room widens it at once"
        );

        show(&mut harness, &short, 8, Some(0))?;
        harness.with_root_widget(ListingColumn::reset_width);
        assert_eq!(
            widths(&mut harness),
            (10, 10),
            "refitting gives the held columns back"
        );
        Ok(())
    }

    #[test]
    fn wide_rows_scroll_sideways_and_tiny_views_render() -> anyhow::Result<()> {
        let wide = listing(&["a-very-long-name.txt"], false);
        let mut harness = Harness::builder(ListingColumn::new(Role::Parent))
            .size(8, 2)
            .build()?;
        show(&mut harness, &wide, 1, Some(0))?;
        assert_eq!(harness.tbuf().lines()[0], " a-very-");

        harness.mouse(mouse::MouseEvent {
            offset: None,
            action: mouse::Action::ScrollRight,
            button: mouse::Button::None,
            modifiers: key::Empty,
            location: PointI32 { x: 1, y: 0 },
        })?;
        assert_eq!(harness.tbuf().lines()[0], "very-lon");

        let mut tiny = Harness::builder(ListingColumn::new(Role::Current))
            .size(1, 1)
            .build()?;
        show(&mut tiny, &wide, 1, Some(0))?;
        Ok(())
    }

    #[test]
    fn flat_paths_keep_the_tail_with_and_without_metadata() -> anyhow::Result<()> {
        let path = "a-very-long-directory/資料/cafe\u{301}.txt";
        for metadata in [false, true] {
            let mut column = ListingColumn::new(Role::Current);
            column.set_flat(true);
            if metadata {
                let mut columns = ColumnSet::default();
                columns.set(Column::Size, true);
                column.set_columns(columns);
            }
            let mut harness = Harness::builder(column).size(28, 3).build()?;
            let listing = Listing {
                entries: vec![metadata_entry(path, 42, Duration::from_secs(1), 0o644)],
                truncated: false,
            };
            show(&mut harness, &listing, 1, Some(0))?;
            let row: String = (0..28)
                .filter_map(|x| {
                    let cell = harness.buf().get(Point::new(x, u32::from(metadata)))?;
                    (!cell.continuation).then(|| format!("{}{}", cell.ch, cell.suffix))
                })
                .collect();
            assert!(row.contains("…"), "{row:?}");
            assert!(row.contains("cafe\u{301}.txt"), "{row:?}");
            assert!(!row.contains("a-very"), "{row:?}");
            assert_eq!(offset(&harness).x, 0);
        }
        Ok(())
    }

    #[test]
    fn flat_insertions_preserve_the_selected_file_and_visible_anchor() -> anyhow::Result<()> {
        let mut column = ListingColumn::new(Role::Current);
        column.set_flat(true);
        let mut harness = Harness::builder(column).size(20, 3).build()?;
        let before = listing(
            &["b.txt", "c.txt", "d.txt", "e.txt", "f.txt", "g.txt"],
            false,
        );
        show(&mut harness, &before, 1, Some(3))?;
        harness.with_root_widget_context(|_: &mut ListingColumn, context| {
            context.scroll(ScrollOp::To(Point::new(0, 1)));
            Ok(())
        })?;
        harness.render()?;
        assert_eq!(harness.tbuf().lines()[0].trim(), "c.txt");
        let after = listing(
            &[
                "a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt", "g.txt",
            ],
            false,
        );
        show(&mut harness, &after, 2, Some(4))?;
        assert_eq!(offset(&harness).y, 2);
        assert_eq!(harness.tbuf().lines()[0].trim(), "c.txt");
        assert_eq!(
            harness.with_root_widget(|column: &mut ListingColumn| {
                column.listing.entries[column.selected.unwrap()]
                    .name
                    .clone()
            }),
            "e.txt"
        );
        // Explicit navigation still reveals the selected row.
        show(&mut harness, &after, 2, Some(6))?;
        assert!(harness.tbuf().contains_text("g.txt"));
        Ok(())
    }

    #[test]
    fn flat_publication_keeps_a_navigation_reveal_queued_before_layout() -> anyhow::Result<()> {
        let mut column = ListingColumn::new(Role::Current);
        column.set_flat(true);
        let mut harness = Harness::builder(column).size(20, 3).build()?;
        let before = listing(&["b.txt", "c.txt", "d.txt", "e.txt", "f.txt"], false);
        show(&mut harness, &before, 1, Some(0))?;

        // Navigation queues its reveal, but a discovery update arrives before
        // Canopy settles layout. The update inserts an earlier sorted row,
        // so preserving the viewport's old path requires an explicit scroll
        // that would otherwise cancel the queued reveal.
        harness.with_root_widget_context(|column: &mut ListingColumn, context| {
            column.show(context, &before, 1, Some(3), "<empty>");
            Ok(())
        })?;
        let after = listing(
            &["a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt"],
            false,
        );
        harness.with_root_widget_context(|column: &mut ListingColumn, context| {
            column.show(context, &after, 2, Some(4), "<empty>");
            Ok(())
        })?;
        harness.render()?;

        assert!(harness.tbuf().contains_text("e.txt"));
        assert!(offset(&harness).y > 0);
        Ok(())
    }

    #[test]
    fn flat_window_eviction_preserves_the_visible_native_path() -> anyhow::Result<()> {
        let mut column = ListingColumn::new(Role::Current);
        column.set_flat(true);
        let mut harness = Harness::builder(column).size(20, 3).build()?;
        let before = listing(&["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"], false);
        show(&mut harness, &before, 1, Some(0))?;
        harness.with_root_widget_context(|_: &mut ListingColumn, context| {
            context.scroll(ScrollOp::To(Point::new(0, 2)));
            Ok(())
        })?;
        harness.render()?;
        assert_eq!(harness.tbuf().lines()[0].trim(), "c.txt");

        // The bounded window evicts the selected row while retaining the
        // native path at the top of the viewport.
        let after = listing(&["b.txt", "c.txt", "d.txt", "e.txt", "f.txt"], false);
        show(&mut harness, &after, 2, None)?;

        assert_eq!(offset(&harness).y, 1);
        assert_eq!(harness.tbuf().lines()[0].trim(), "c.txt");
        Ok(())
    }

    #[test]
    fn only_a_new_listing_or_selection_recenters_the_view() -> anyhow::Result<()> {
        let names = (0..20)
            .map(|index| format!("{index:02}.txt"))
            .collect::<Vec<_>>();
        let names = names.iter().map(String::as_str).collect::<Vec<_>>();
        let shown = listing(&names, false);
        let mut harness = Harness::builder(ListingColumn::new(Role::Current))
            .size(20, 4)
            .build()?;

        // Row 10 of a four-row view sits centered from offset 8.
        show(&mut harness, &shown, 1, Some(10))?;
        assert_eq!(offset(&harness).y, 8);

        harness.with_root_widget_context(|_: &mut ListingColumn, context| {
            context.scroll(ScrollOp::To(Point { x: 0, y: 0 }));
            Ok(())
        })?;
        show(&mut harness, &shown, 1, Some(10))?;
        assert_eq!(offset(&harness).y, 0, "an unchanged selection stays put");

        show(&mut harness, &shown, 2, Some(10))?;
        assert_eq!(offset(&harness).y, 8, "a new listing recenters");

        show(&mut harness, &shown, 3, None)?;
        assert_eq!(
            offset(&harness).y,
            0,
            "a listing without a selection starts at the top"
        );

        show(&mut harness, &shown, 4, Some(10))?;
        show(&mut harness, &Listing::default(), 5, None)?;
        assert_eq!(offset(&harness).y, 0, "an empty listing returns to the top");
        Ok(())
    }

    /// Build an entry carrying metadata the columns can render.
    fn metadata_entry(name: &str, len: u64, age: Duration, mode: u32) -> Entry {
        let now = SystemTime::now();
        Entry {
            name: name.to_string(),
            path: PathBuf::from(name),
            kind: EntryKind::File,
            metadata: Some(EntryMetadata {
                len,
                modified: Some(now - age),
                created: Some(now - age - Duration::from_secs(60)),
                mode: Some(mode),
                lines: None,
            }),
        }
    }

    /// Build a set from the given columns.
    fn column_set(columns: &[Column]) -> ColumnSet {
        let mut set = ColumnSet::default();
        for column in columns {
            set.set(*column, true);
        }
        set
    }

    /// Show one metadata entry in a column of `width`.
    fn show_metadata(width: u32, columns: &[Column]) -> anyhow::Result<Harness> {
        let shown = Listing {
            entries: vec![metadata_entry(
                "alpha.txt",
                3_481,
                Duration::from_hours(48),
                0o644,
            )],
            truncated: false,
        };
        let mut harness = Harness::builder(ListingColumn::new(Role::Current))
            .size(width, 2)
            .build()?;
        let set = column_set(columns);
        harness.with_root_widget_context(|column: &mut ListingColumn, _context| {
            column.set_columns(set);
            Ok(())
        })?;
        show(&mut harness, &shown, 1, None)?;
        Ok(harness)
    }

    /// Return the rendered entry row, which follows the heading bar.
    fn entry_line(harness: &Harness, needle: &str) -> String {
        harness
            .tbuf()
            .lines()
            .iter()
            .find(|line| line.contains(needle))
            .cloned()
            .unwrap_or_else(|| panic!("no rendered row contains {needle:?}"))
    }

    #[test]
    fn the_heading_shows_the_sort_direction() -> anyhow::Result<()> {
        let mut harness = show_metadata(30, &[Column::Permissions, Column::Size])?;
        for (direction, arrow) in [
            (SortDirection::Ascending, "sz ↑"),
            (SortDirection::Descending, "sz ↓"),
        ] {
            harness.with_root_widget_context(|column: &mut ListingColumn, _context| {
                column.set_sort(Some((Column::Size, direction)));
                Ok(())
            })?;
            harness.render()?;
            let heading = harness.tbuf().lines()[0].clone();
            assert!(
                heading.contains(arrow),
                "the sorted column shows {arrow}: {heading:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn metadata_columns_render_to_the_right() -> anyhow::Result<()> {
        let harness = show_metadata(30, &[Column::Permissions, Column::Size])?;
        assert_eq!(
            entry_line(&harness, "alpha.txt").trim_end(),
            " alpha.txt     rw-r--r--  3.4k",
            "the name stays left and the columns align right"
        );
        Ok(())
    }

    #[test]
    fn the_lines_column_counts_text_and_marks_a_partial_count() -> anyhow::Result<()> {
        let counted = |name: &str, lines: Option<LineCount>| {
            let mut entry = metadata_entry(name, 10, Duration::from_hours(1), 0o644);
            if let Some(metadata) = &mut entry.metadata {
                metadata.lines = lines;
            }
            entry
        };
        let whole = LineCount {
            lines: 812,
            partial: false,
        };
        let partial = LineCount {
            lines: 12_345,
            partial: true,
        };
        let shown = Listing {
            entries: vec![
                counted("short.txt", Some(whole)),
                counted("long.log", Some(partial)),
                counted("image.png", None),
            ],
            truncated: false,
        };
        let mut harness = Harness::builder(ListingColumn::new(Role::Current))
            .size(30, 4)
            .build()?;
        harness.with_root_widget_context(|column: &mut ListingColumn, _context| {
            column.set_columns(column_set(&[Column::Size, Column::Lines]));
            Ok(())
        })?;
        show(&mut harness, &shown, 1, None)?;
        let heading = harness.tbuf().lines()[0].clone();
        assert!(
            heading.contains("ln"),
            "the lines heading renders: {heading:?}"
        );
        for (name, cell) in [
            ("short.txt", " 812"),
            ("long.log", " 12.3k+"),
            ("image.png", " -"),
        ] {
            let row = entry_line(&harness, name);
            assert!(
                row.trim_end().ends_with(cell),
                "{name} shows {cell:?}: {row:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn metadata_headings_name_the_columns_above_the_rows() -> anyhow::Result<()> {
        let harness = show_metadata(30, &[Column::Permissions, Column::Size])?;
        let heading = harness.tbuf().lines()[0].clone();
        assert!(
            heading.contains("perms"),
            "the permissions heading renders: {heading:?}"
        );
        assert!(
            heading.contains("sz"),
            "the size heading renders: {heading:?}"
        );
        assert!(
            !heading.contains("alpha"),
            "the heading row holds labels alone: {heading:?}"
        );
        assert!(
            harness.tbuf().lines()[1].contains("alpha.txt"),
            "the entry follows the heading"
        );
        Ok(())
    }

    #[test]
    fn absent_values_render_an_ascii_dash_inside_the_pane() -> anyhow::Result<()> {
        let shown = Listing {
            entries: vec![Entry {
                name: "folder".to_string(),
                path: PathBuf::from("folder"),
                kind: EntryKind::Directory,
                metadata: Some(EntryMetadata {
                    len: 4096,
                    modified: Some(SystemTime::now() - Duration::from_hours(48)),
                    created: None,
                    mode: None,
                    lines: None,
                }),
            }],
            truncated: false,
        };
        let mut harness = Harness::builder(ListingColumn::new(Role::Current))
            .size(30, 2)
            .build()?;
        harness.with_root_widget_context(|column: &mut ListingColumn, _context| {
            column.set_columns(column_set(&[Column::Size, Column::Created]));
            Ok(())
        })?;
        show(&mut harness, &shown, 1, None)?;
        let line = entry_line(&harness, "folder");
        assert_eq!(
            line.matches('-').count(),
            2,
            "a directory size and an unreported time show dashes: {line:?}"
        );
        assert_eq!(
            text::width(&line),
            30,
            "the row stays inside the pane: {line:?}"
        );
        assert!(!line.contains('—'), "only ASCII stands in for a value");
        Ok(())
    }

    #[test]
    fn the_git_column_shows_host_labels_and_blank_cells() -> anyhow::Result<()> {
        let shown = Listing {
            entries: vec![
                metadata_entry("changed.txt", 10, Duration::from_hours(1), 0o644),
                metadata_entry("clean.txt", 10, Duration::from_hours(1), 0o644),
                Entry {
                    name: "folder".to_string(),
                    path: PathBuf::from("folder"),
                    kind: EntryKind::Directory,
                    metadata: Some(EntryMetadata {
                        len: 4096,
                        modified: Some(SystemTime::now()),
                        created: Some(SystemTime::now()),
                        mode: Some(0o755),
                        lines: None,
                    }),
                },
            ],
            truncated: false,
        };
        let mut harness = Harness::builder(ListingColumn::new(Role::Current))
            .size(30, 4)
            .build()?;
        harness.with_root_widget_context(|column: &mut ListingColumn, _context| {
            column.set_columns(column_set(&[Column::Git]));
            column.set_change_labels(Arc::new(BTreeMap::from([
                (
                    PathBuf::from("changed.txt"),
                    ChangeLabel {
                        added: 3,
                        removed: 1,
                        ..ChangeLabel::default()
                    },
                ),
                (PathBuf::from("folder"), ChangeLabel::files(3)),
            ])));
            Ok(())
        })?;
        show(&mut harness, &shown, 1, None)?;
        let changed = entry_line(&harness, "changed.txt");
        assert!(
            changed.ends_with("3/1"),
            "the host label renders in the column: {changed:?}"
        );
        let clean = entry_line(&harness, "clean.txt");
        assert!(
            clean.trim_end().ends_with("clean.txt"),
            "an entry without a label renders an empty cell: {clean:?}"
        );
        let folder = entry_line(&harness, "folder");
        assert!(
            folder.ends_with("3f"),
            "a directory shows its changed-file count: {folder:?}"
        );
        Ok(())
    }

    #[test]
    fn selection_covers_metadata_gaps_padding_and_empty_cells() -> anyhow::Result<()> {
        use canopy::style::themes;

        let palette = themes::default_dark();
        let shown = Listing {
            entries: vec![
                metadata_entry("changed.txt", 3481, Duration::from_hours(1), 0o644),
                metadata_entry("clean.txt", 1, Duration::from_hours(1), 0o644),
            ],
            truncated: false,
        };
        for role in [Role::Current, Role::Find, Role::View] {
            for flat in [false, true] {
                for width in [12, 30, 60] {
                    let mut column = ListingColumn::new(role);
                    let layer = column.layer();
                    column.set_flat(flat);
                    column.set_columns(column_set(&[Column::Git, Column::Size]));
                    column.set_change_labels(Arc::new(BTreeMap::from([(
                        PathBuf::from("changed.txt"),
                        ChangeLabel {
                            added: 3,
                            removed: 1,
                            ..ChangeLabel::default()
                        },
                    )])));
                    let heading = column.heading_rows();
                    let mut harness = Harness::builder(column).size(width, 3).build()?;
                    harness
                        .canopy
                        .style_mut()
                        .rules()
                        .bg("background", palette.bg)
                        .bg(SELECTION, palette.accent)
                        .bg("metadata/selected", palette.accent)
                        .apply();
                    for selected in [0, 1] {
                        show(&mut harness, &shown, 1, Some(selected))?;
                        for x in 0..width {
                            let selected_y = heading + u32::try_from(selected)?;
                            let cell = harness.buf().get(Point::new(x, selected_y)).unwrap();
                            assert_eq!(
                                cell.style.bg, palette.accent,
                                "selection has a gap at {x}, width={width}, flat={flat}, layer={layer}"
                            );
                            let other_y = heading + u32::try_from(1 - selected)?;
                            let other = harness.buf().get(Point::new(x, other_y)).unwrap();
                            assert_ne!(other.style.bg, palette.accent);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn a_view_listing_keeps_its_columns_beside_the_names() -> anyhow::Result<()> {
        let shown = Listing {
            entries: vec![
                metadata_entry("one.txt", 100, Duration::from_hours(1), 0o644),
                metadata_entry("two.txt", 100, Duration::from_hours(1), 0o644),
            ],
            truncated: false,
        };
        let mut harness = Harness::builder(ListingColumn::new(Role::View))
            .size(60, 3)
            .build()?;
        harness.with_root_widget_context(|column: &mut ListingColumn, _context| {
            column.set_columns(column_set(&[Column::Git, Column::Size]));
            column.set_change_labels(Arc::new(BTreeMap::from([(
                PathBuf::from("one.txt"),
                ChangeLabel {
                    added: 2,
                    removed: 1,
                    ..ChangeLabel::default()
                },
            )])));
            Ok(())
        })?;
        show(&mut harness, &shown, 1, None)?;
        assert_eq!(
            entry_line(&harness, "one.txt").trim_end(),
            " one.txt   2/1   100",
            "the view keeps its columns beside the names"
        );
        Ok(())
    }

    #[test]
    fn columns_drop_from_the_right_in_narrow_panes() -> anyhow::Result<()> {
        let harness = show_metadata(20, &[Column::Permissions, Column::Size])?;
        let line = entry_line(&harness, "alpha");
        assert_eq!(
            line.trim_end(),
            " alpha. …  rw-r--r--",
            "only permissions fit beside a truncated name"
        );
        assert!(!line.contains("3.4k"), "the size column dropped first");

        let harness = show_metadata(12, &[Column::Permissions, Column::Size])?;
        let line = entry_line(&harness, "alpha");
        assert_eq!(
            line.trim_end(),
            " alpha.txt",
            "no column fits beside the minimum name, so none shows"
        );
        Ok(())
    }
}
