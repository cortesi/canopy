//! The rows of a list that draws itself: their keys, their lines, and the
//! cursor over them.
//!
//! A widget that draws each of its rows, rather than hold a node for each,
//! embeds a [`Rows`]. The engine knows which row is selected, which lines each
//! row covers, which row a press lands on, and which rows are in view. It is
//! not a widget, and it draws nothing. A list whose rows are nodes is a
//! [`List`](crate::List).
//!
//! Each row has a key that stays the same when the row moves, so new rows keep
//! the selection on the same row. A row without a key is a heading, and the
//! cursor passes over it.
//!
//! A widget that holds rows must do three things:
//!
//! - return [`Rows::anchor`] from [`Widget::reveal_anchor`]. Without it, a move
//!   of the cursor does not scroll the view.
//! - return [`Rows::height`] from [`Widget::canvas`]. Without it, the view does
//!   not scroll at all.
//! - observe its own layout, and call [`Rows::keep_in_view`] from
//!   [`Widget::poll`]. Without it, a view that gets shorter can lose the
//!   selection.
//!
//! [`Widget::reveal_anchor`]: canopy::Widget::reveal_anchor
//! [`Widget::canvas`]: canopy::Widget::canvas
//! [`Widget::poll`]: canopy::Widget::poll
//!
//! ```
//! use std::time::Duration;
//!
//! use canopy::{
//!     Context, EventOutcome, ViewContext, Widget,
//!     error::Result,
//!     geom::{Rect, Size},
//!     input::{Event, Intent},
//!     layout::CanvasContext,
//!     render::Render,
//!     style::roles,
//! };
//! use canopy_widgets::rows::{Row, Rows};
//!
//! /// A list of names, one on each line.
//! struct Names {
//!     names: Vec<String>,
//!     rows: Rows<String>,
//! }
//!
//! impl Names {
//!     fn new() -> Self {
//!         Self {
//!             names: Vec::new(),
//!             rows: Rows::new(),
//!         }
//!     }
//!
//!     /// Show `names`, and keep the selected name if it is still here.
//!     fn set(&mut self, names: Vec<String>) {
//!         self.rows.set(names.iter().cloned().map(Row::new));
//!         self.names = names;
//!     }
//! }
//!
//! impl Widget for Names {
//!     fn canvas(&self, view: Size, _ctx: &CanvasContext) -> Size {
//!         Size::new(view.w, self.rows.height())
//!     }
//!
//!     fn reveal_anchor(&self, content: Size) -> Option<Rect> {
//!         self.rows.anchor(content)
//!     }
//!
//!     fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
//!         ctx.observe_layout(ctx.node_id())
//!     }
//!
//!     fn poll(&mut self, ctx: &mut dyn Context) -> Result<Option<Duration>> {
//!         self.rows.keep_in_view(ctx);
//!         Ok(None)
//!     }
//!
//!     fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
//!         true
//!     }
//!
//!     fn accepts_intent(&self, intent: Intent, _ctx: &dyn ViewContext) -> bool {
//!         intent.nav().is_some_and(|nav| self.rows.accepts(nav))
//!     }
//!
//!     fn on_intent(&mut self, intent: Intent, ctx: &mut dyn Context) -> Result<()> {
//!         if let Some(nav) = intent.nav() {
//!             self.rows.navigate(ctx, nav);
//!         }
//!         Ok(())
//!     }
//!
//!     fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
//!         let Event::Mouse(mouse) = event else {
//!             return Ok(EventOutcome::Ignore);
//!         };
//!         Ok(EventOutcome::from_handled(
//!             self.rows.press(ctx, mouse).is_some(),
//!         ))
//!     }
//!
//!     fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
//!         for visible in self.rows.visible(&ctx.view()) {
//!             let style = if visible.selected {
//!                 roles::selection(ctx.is_focused())
//!             } else {
//!                 roles::TEXT
//!             };
//!             render.fill(style, visible.area, ' ')?;
//!             render.text(style, visible.area.line(0), &self.names[visible.row])?;
//!         }
//!         Ok(())
//!     }
//! }
//! ```

use std::{borrow::Borrow, cmp::Ordering, collections::HashMap, hash::Hash, mem, ops::Range};

use canopy::{
    Context,
    geom::{Rect, Size},
    input::{NavIntent, mouse},
    layout::{RevealAlign, View},
};

/// One row for [`Rows::set`]: its key and its height.
///
/// A row without a key is a heading: the cursor passes over it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row<K> {
    /// The key, or `None` for a heading.
    key: Option<K>,
    /// Height in lines, at least one.
    height: u32,
}

impl<K> Row<K> {
    /// Return a row of one line that the cursor can select by `key`.
    pub const fn new(key: K) -> Self {
        Self {
            key: Some(key),
            height: 1,
        }
    }

    /// Return a heading of one line.
    pub const fn heading() -> Self {
        Self {
            key: None,
            height: 1,
        }
    }

    /// Return the row with `height` lines. A height of 0 counts as 1.
    #[must_use]
    pub const fn with_height(mut self, height: u32) -> Self {
        self.height = if height == 0 { 1 } else { height };
        self
    }
}

/// What a press on a row did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    /// The row took the selection.
    Selected,
    /// The row had the selection already.
    Again,
}

/// A row in view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisibleRow {
    /// Index of the row among all rows, headings included.
    pub row: usize,
    /// The part of the row in view, in the coordinates that a widget renders
    /// in. It is as wide as the view.
    pub area: Rect,
    /// Lines of the row above the view.
    pub skip: u32,
    /// Whether the row is selected.
    pub selected: bool,
}

/// The cursor, the lines, and the scroll of rows with stable keys.
///
/// A row is named by its key, or by its index among all rows, headings
/// included. There is always a selected row while some row has a key, so
/// [`Rows::selected`] is `None` exactly when [`Rows::is_empty`]. Two rows can
/// have equal keys, and then a key names the first of them.
///
/// Heights add up to `u32::MAX` lines, and the cursor cannot show a row past
/// that line.
///
/// The rows are state of the widget that holds them. A command that fails
/// leaves them as it leaves any other field, so change them last. A list that
/// opens anew starts from a new `Rows`, so that it opens on its first row.
///
/// See the [module](self) for what the widget must do.
#[derive(Clone, Debug)]
pub struct Rows<K> {
    /// The key of each row, or `None` for a heading.
    keys: Vec<Option<K>>,
    /// The lines of each row, in order, without its gap.
    lines: Vec<Range<u32>>,
    /// Blank lines between two rows.
    gap: u32,
    /// The selected row, which has a key.
    selected: Option<usize>,
    /// Lines of the view when [`Rows::keep_in_view`] last saw it, or `None`
    /// before that and while the view has none.
    view_height: Option<u32>,
}

impl<K> Default for Rows<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K> Rows<K> {
    /// Return an empty list with no gap between rows.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            keys: Vec::new(),
            lines: Vec::new(),
            gap: 0,
            selected: None,
            view_height: None,
        }
    }

    /// Return the list with `gap` blank lines between two rows, which the next
    /// [`Rows::set`] leaves.
    #[must_use]
    pub const fn with_gap(mut self, gap: u32) -> Self {
        self.gap = gap;
        self
    }

    /// Replace the rows, and keep the selection.
    ///
    /// The row with the key of the selected row takes the selection. If it is
    /// gone, the selection moves to the first old row below it that is still
    /// here, or else to the nearest old row above it that is, or else to the
    /// first row.
    ///
    /// Call this again with the same keys when heights change, as after a
    /// change of width. A widget that learns its width where it cannot change,
    /// as in `canvas`, keeps its rows in a `RefCell`. This reveals nothing. Its
    /// cost is linear in the number of rows.
    pub fn set(&mut self, rows: impl IntoIterator<Item = Row<K>>)
    where
        K: Eq + Hash,
    {
        let old = mem::take(&mut self.keys);
        self.lines.clear();
        let mut top = 0_u32;
        for Row { key, height } in rows {
            let end = top.saturating_add(height);
            self.keys.push(key);
            self.lines.push(top..end);
            top = end.saturating_add(self.gap);
        }
        let mut here = HashMap::new();
        for (row, key) in self.keys.iter().enumerate() {
            if let Some(key) = key {
                here.entry(key).or_insert(row);
            }
        }
        let kept = self.selected.and_then(|selected| {
            let (above, below) = old.split_at(selected);
            below
                .iter()
                .chain(above.iter().rev())
                .flatten()
                .find_map(|key| here.get(key).copied())
        });
        self.selected = kept.or_else(|| self.first());
    }

    /// Return whether no row can be selected. Headings alone are empty.
    pub const fn is_empty(&self) -> bool {
        self.selected.is_none()
    }

    /// Return the number of rows, headings included.
    pub const fn len(&self) -> usize {
        self.keys.len()
    }

    /// Return the lines of all rows and the gaps between them, which is the
    /// height of the canvas.
    pub fn height(&self) -> u32 {
        self.lines.last().map_or(0, |lines| lines.end)
    }

    /// Return the content lines of `row`, without its gap, or `None` past the
    /// last row.
    pub fn lines(&self, row: usize) -> Option<Range<u32>> {
        self.lines.get(row).cloned()
    }

    /// Return the row on content line `y`, or `None` on a gap and past the last
    /// row. A heading is a row.
    pub fn row_at(&self, y: u32) -> Option<usize> {
        let row = self.lines.partition_point(|lines| lines.end <= y);
        self.lines
            .get(row)
            .is_some_and(|lines| lines.contains(&y))
            .then_some(row)
    }

    /// Return the key of the selected row.
    pub fn selected(&self) -> Option<&K> {
        self.keys.get(self.selected?)?.as_ref()
    }

    /// Return the index of the selected row among all rows.
    pub const fn selected_row(&self) -> Option<usize> {
        self.selected
    }

    /// Select the row with `key`, and return whether it is here. Otherwise
    /// nothing changes. This reveals nothing.
    pub fn select<Q>(&mut self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Eq + ?Sized,
    {
        let row = self
            .keys
            .iter()
            .position(|known| known.as_ref().is_some_and(|known| known.borrow() == key));
        row.is_some_and(|row| self.select_row(row))
    }

    /// Select the row at index `row`, and return whether it is here and is no
    /// heading. Otherwise nothing changes. This reveals nothing.
    pub fn select_row(&mut self, row: usize) -> bool {
        let selectable = self.keys.get(row).is_some_and(Option::is_some);
        if selectable {
            self.selected = Some(row);
        }
        selectable
    }

    /// Move the cursor by `delta` rows, down for a positive count, and stop at
    /// both ends. The count leaves headings out.
    ///
    /// Like every move, this reveals the selection even when it stays, and
    /// returns whether it moved.
    pub fn select_by(&mut self, ctx: &mut dyn Context, delta: i32) -> bool {
        let rows = delta.unsigned_abs() as usize;
        let target = self.selected.and_then(|row| {
            if delta < 0 {
                self.above(row).take(rows).last()
            } else {
                self.below(row).take(rows).last()
            }
        });
        self.go(ctx, target)
    }

    /// Move the cursor by `pages` views, down for a positive count, and stop at
    /// both ends.
    ///
    /// Down goes to the last row whose top is at most that many view heights
    /// below the top of the selected row, and up mirrors it. A move that is not
    /// at an end passes at least one row, also in a view that has no height
    /// yet. For rows of one line, a page is as many rows as the view shows.
    pub fn page(&mut self, ctx: &mut dyn Context, pages: i32) -> bool {
        let height = ctx.view().content_size().h.max(1);
        let span = height.saturating_mul(pages.unsigned_abs());
        let target = self.selected.and_then(|row| {
            let top = self.lines[row].start;
            match pages.cmp(&0) {
                Ordering::Less => {
                    let limit = top.saturating_sub(span);
                    self.above(row)
                        .take_while(|&row| self.lines[row].start >= limit)
                        .last()
                        .or_else(|| self.above(row).next())
                }
                Ordering::Equal => None,
                Ordering::Greater => {
                    let limit = top.saturating_add(span);
                    self.below(row)
                        .take_while(|&row| self.lines[row].start <= limit)
                        .last()
                        .or_else(|| self.below(row).next())
                }
            }
        });
        self.go(ctx, target)
    }

    /// Move the cursor to the first row that is no heading. See
    /// [`Rows::select_by`].
    pub fn select_first(&mut self, ctx: &mut dyn Context) -> bool {
        let target = self.first();
        self.go(ctx, target)
    }

    /// Move the cursor to the last row that is no heading. See
    /// [`Rows::select_by`].
    pub fn select_last(&mut self, ctx: &mut dyn Context) -> bool {
        let target = self.above(self.len()).next();
        self.go(ctx, target)
    }

    /// Return whether [`Rows::navigate`] takes `nav`: a vertical one, while the
    /// rows are not empty.
    pub const fn accepts(&self, nav: NavIntent) -> bool {
        !self.is_empty() && is_vertical(nav)
    }

    /// Make the move that `nav` asks for, and return whether the cursor moved.
    /// A horizontal one does nothing.
    pub fn navigate(&mut self, ctx: &mut dyn Context, nav: NavIntent) -> bool {
        match nav {
            NavIntent::Up => self.select_by(ctx, -1),
            NavIntent::Down => self.select_by(ctx, 1),
            NavIntent::PageUp => self.page(ctx, -1),
            NavIntent::PageDown => self.page(ctx, 1),
            NavIntent::First => self.select_first(ctx),
            NavIntent::Last => self.select_last(ctx),
            NavIntent::Left | NavIntent::Right => false,
        }
    }

    /// Take a press of the left button on a row that can be selected: select
    /// the row, and reveal it.
    ///
    /// Any other event gives `None` and changes nothing, and so does a press on
    /// a heading, on a gap, or outside the rows.
    pub fn press(&mut self, ctx: &mut dyn Context, event: &mouse::MouseEvent) -> Option<Press> {
        if !is_primary_click(*event) {
            return None;
        }
        let row = self.row_at(ctx.view().content_point(event.location)?.y)?;
        let press = if self.selected == Some(row) {
            Press::Again
        } else {
            Press::Selected
        };
        if !self.select_row(row) {
            return None;
        }
        self.reveal(ctx);
        Some(press)
    }

    /// Ask for the selection to show after the next layout, by the least
    /// scroll. The widget must return [`Rows::anchor`] from its
    /// `reveal_anchor`.
    pub fn reveal(&self, ctx: &mut dyn Context) {
        ctx.reveal_anchor(RevealAlign::Nearest);
    }

    /// Keep the selection in view when the height of the view changed.
    ///
    /// A widget calls `Context::observe_layout` with its own node when it
    /// mounts, and this from each poll. A selection that showed at the old
    /// height shows at the new one, by the least scroll. A selection that the
    /// user scrolled away from stays away. The first height shows the
    /// selection, and so does one after a view that was hidden or had no
    /// lines, because such a view keeps no scroll.
    pub fn keep_in_view(&mut self, ctx: &mut dyn Context) {
        let view = ctx.view();
        let height = Some(view.content_size().h).filter(|&height| height > 0);
        let before = mem::replace(&mut self.view_height, height);
        if height.is_none() || height == before {
            return;
        }
        // A view that gets shorter keeps its top line. One that gets taller
        // moves up at most as far as it grows, so it loses no row.
        let showed = before.is_none_or(|before| {
            let top = view.scroll.y;
            self.selected
                .and_then(|row| self.lines(row))
                .is_some_and(|lines| lines.end > top && lines.start < top.saturating_add(before))
        });
        if showed {
            self.reveal(ctx);
        }
    }

    /// Return the area for `Widget::reveal_anchor`, which passes `content`: the
    /// selected row, and the heading directly above it when `content` has room
    /// for both.
    ///
    /// The area starts at column 0 and is as wide as `content`. A row that is
    /// taller than the view leaves a view inside it alone, and otherwise shows
    /// its nearer end.
    pub fn anchor(&self, content: Size) -> Option<Rect> {
        let row = self.selected?;
        let mut shown = self.lines(row)?;
        if let Some(above) = row.checked_sub(1)
            && self.keys[above].is_none()
            && shown.end - self.lines[above].start <= content.h
        {
            shown.start = self.lines[above].start;
        }
        Some(Rect::new(
            0,
            shown.start,
            content.w,
            shown.end - shown.start,
        ))
    }

    /// Return the rows in view, from the top.
    ///
    /// The first is found by binary search, so the cost is that of the rows in
    /// view. A view without cells shows no row.
    pub fn visible(&self, view: &View) -> impl Iterator<Item = VisibleRow> + use<'_, K> {
        let area = view.view_rect_local();
        let top = view.scroll.y;
        let bottom = top.saturating_add(area.h);
        let first = if area.is_empty() {
            self.len()
        } else {
            self.lines.partition_point(|lines| lines.end <= top)
        };
        (first..self.len())
            .map_while(move |row| Some((row, self.lines(row)?)))
            .take_while(move |(_, lines)| lines.start < bottom)
            .map(move |(row, lines)| {
                let start = lines.start.max(top);
                VisibleRow {
                    row,
                    area: Rect::new(
                        area.tl.x,
                        area.tl.y.saturating_add(start - top),
                        area.w,
                        lines.end.min(bottom) - start,
                    ),
                    skip: start - lines.start,
                    selected: self.selected == Some(row),
                }
            })
    }

    /// Move the cursor to `target`, or leave it, and reveal the selection.
    /// Return whether it moved.
    fn go(&mut self, ctx: &mut dyn Context, target: Option<usize>) -> bool {
        let moved = target.is_some() && target != self.selected;
        if moved {
            self.selected = target;
        }
        self.reveal(ctx);
        moved
    }

    /// Return the first row that can be selected.
    fn first(&self) -> Option<usize> {
        self.keys.iter().position(Option::is_some)
    }

    /// Return the rows below `row` that can be selected, nearest first.
    fn below(&self, row: usize) -> impl Iterator<Item = usize> {
        (row + 1..self.len()).filter(|&row| self.keys[row].is_some())
    }

    /// Return the rows above `row` that can be selected, nearest first.
    fn above(&self, row: usize) -> impl Iterator<Item = usize> {
        (0..row).rev().filter(|&row| self.keys[row].is_some())
    }
}

/// Return whether `nav` moves a cursor over rows, rather than sideways.
pub(crate) const fn is_vertical(nav: NavIntent) -> bool {
    !matches!(nav, NavIntent::Left | NavIntent::Right)
}

/// Return whether `event` is the press of the left button that selects or
/// activates a row.
pub(crate) fn is_primary_click(event: mouse::MouseEvent) -> bool {
    event.action == mouse::Action::Down && event.button == mouse::Button::Left
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use canopy::{
        CanopyBuilder, EventOutcome, ViewContext, Widget,
        error::Result,
        geom::{Line, Point, PointI32, RectI32},
        input::{Event, Intent, key},
        layout::{CanvasContext, Edges, Layout, ScrollOp},
        render::Render,
        style::roles,
        testing::harness::Harness,
    };

    use super::*;

    /// A list that draws the key of each row, and `=` for a heading, on the
    /// first line of the row.
    struct Names {
        /// The rows.
        rows: Rows<&'static str>,
        /// What each press on the list did.
        presses: Vec<Option<Press>>,
    }

    impl Widget for Names {
        fn layout(&self) -> Layout {
            // The padding sets the content apart from the outer box, so a mixup
            // of the two shows.
            Layout::fill().padding(Edges::new(1, 0, 0, 2))
        }

        fn canvas(&self, view: Size, _ctx: &CanvasContext) -> Size {
            Size::new(view.w, self.rows.height())
        }

        fn reveal_anchor(&self, content: Size) -> Option<Rect> {
            self.rows.anchor(content)
        }

        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            ctx.observe_layout(ctx.node_id())
        }

        fn poll(&mut self, ctx: &mut dyn Context) -> Result<Option<Duration>> {
            self.rows.keep_in_view(ctx);
            Ok(None)
        }

        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            true
        }

        fn accepts_intent(&self, intent: Intent, _ctx: &dyn ViewContext) -> bool {
            intent.nav().is_some_and(|nav| self.rows.accepts(nav))
        }

        fn on_intent(&mut self, intent: Intent, ctx: &mut dyn Context) -> Result<()> {
            if let Some(nav) = intent.nav() {
                self.rows.navigate(ctx, nav);
            }
            Ok(())
        }

        fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
            let Event::Mouse(mouse) = event else {
                return Ok(EventOutcome::Ignore);
            };
            let press = self.rows.press(ctx, mouse);
            self.presses.push(press);
            Ok(EventOutcome::from_handled(press.is_some()))
        }

        fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
            for visible in self.rows.visible(&ctx.view()) {
                let style = if visible.selected {
                    roles::selection(ctx.is_focused())
                } else {
                    roles::TEXT
                };
                render.fill(style, visible.area, '.')?;
                if visible.skip == 0 {
                    let text = self.rows.keys[visible.row].unwrap_or("=");
                    render.text(
                        style,
                        Line::new(visible.area.tl.x, visible.area.tl.y, 1),
                        text,
                    )?;
                }
            }
            Ok(())
        }
    }

    /// Return rows of one line with `keys`, where `=` is a heading.
    fn named(keys: &[&'static str]) -> Vec<Row<&'static str>> {
        keys.iter()
            .map(|&key| match key {
                "=" => Row::heading(),
                key => Row::new(key),
            })
            .collect()
    }

    /// Return a list of `rows` with `gap` lines between them.
    fn list(gap: u32, rows: Vec<Row<&'static str>>) -> Rows<&'static str> {
        let mut list = Rows::new().with_gap(gap);
        list.set(rows);
        list
    }

    /// Show `rows` in a view of `height` lines, rendered once.
    fn show(rows: Rows<&'static str>, height: u32) -> Result<Harness> {
        let names = Names {
            rows,
            presses: Vec::new(),
        };
        let mut harness = Harness::builder(names).size(6, height + 1).build()?;
        harness.render()?;
        Ok(harness)
    }

    /// Run `act` on the rows, render, and return what it returned.
    fn with_rows<R>(
        harness: &mut Harness,
        act: impl FnOnce(&mut Rows<&'static str>, &mut dyn Context) -> R,
    ) -> Result<R> {
        let result = harness
            .with_root_widget_context(|names: &mut Names, ctx| Ok(act(&mut names.rows, ctx)))?;
        harness.render()?;
        Ok(result)
    }

    /// Return the selected key.
    fn selected(harness: &mut Harness) -> Option<&'static str> {
        harness.with_root_widget(|names: &mut Names| names.rows.selected().copied())
    }

    /// Return the first character of each line of the view.
    fn first_column(harness: &Harness) -> String {
        let lines = harness.tbuf().lines();
        lines
            .iter()
            .skip(1)
            .filter_map(|line| line.chars().nth(2))
            .collect()
    }

    /// Return a view of `height` lines at `scroll`, inset by one cell.
    fn view(scroll: u32, height: u32) -> View {
        View::new(
            RectI32::new(0, 0, 12, height + 2),
            RectI32::new(1, 1, 10, height),
            Point::new(0, scroll),
            Size::new(10, 1000),
        )
    }

    #[test]
    fn new_rows_keep_the_selection_by_key_and_then_by_neighbor() {
        for (selected, new, expected, why) in [
            ("c", &["x", "a", "c", "d"][..], Some("c"), "the row moved"),
            ("c", &["a", "b", "d", "e"], Some("d"), "the next row"),
            ("c", &["a", "b", "e"], Some("e"), "the next row still here"),
            ("c", &["e", "b"], Some("e"), "below comes before above"),
            ("c", &["a", "b"], Some("b"), "the nearest row above"),
            ("c", &["b", "a"], Some("b"), "nearest in the old order"),
            ("c", &["y", "z"], Some("y"), "the first row"),
            (
                "c",
                &["=", "y", "z"],
                Some("y"),
                "the first that is no heading",
            ),
            (
                "c",
                &["c", "a", "c"],
                Some("c"),
                "a key that two rows share",
            ),
            ("c", &["=", "="], None, "headings alone"),
            ("c", &[], None, "no rows"),
        ] {
            let mut rows = list(0, named(&["a", "b", "c", "d", "e"]));
            assert!(rows.select(selected), "{why}");
            rows.set(named(new));
            assert_eq!(rows.selected().copied(), expected, "{why}");
            assert_eq!(
                rows.selected_row(),
                expected.and_then(|key| new.iter().position(|new| *new == key)),
                "{why}: the first row with the key"
            );
            assert_eq!(rows.is_empty(), expected.is_none(), "{why}");
            assert_eq!(rows.len(), new.len(), "{why}: every row counts");
        }
    }

    #[test]
    fn an_emptied_list_opens_on_its_first_row_when_rows_return() {
        let mut rows = list(0, named(&["a", "b"]));
        assert!(rows.select("b"));
        rows.set([]);
        assert_eq!((rows.selected(), rows.height()), (None, 0));
        rows.set(named(&["=", "a", "b"]));
        assert_eq!(rows.selected(), Some(&"a"));
    }

    #[test]
    fn a_selection_by_key_or_index_leaves_headings_and_strangers_alone() {
        let mut rows: Rows<String> = Rows::new();
        rows.set([
            Row::heading(),
            Row::new("a".to_owned()),
            Row::new("b".to_owned()),
        ]);
        assert!(rows.select("b"), "a borrowed key selects");
        assert_eq!(rows.selected_row(), Some(2));
        assert!(!rows.select("c"));
        assert!(!rows.select_row(0), "a heading");
        assert!(!rows.select_row(3), "past the end");
        assert_eq!(rows.selected_row(), Some(2), "a refusal changes nothing");
        assert!(rows.select_row(1));
        assert_eq!(rows.selected().map(String::as_str), Some("a"));
    }

    #[test]
    fn the_cursor_passes_over_headings_and_stops_at_the_ends() -> Result<()> {
        let rows = list(0, named(&["=", "a", "=", "=", "b", "c", "="]));
        let mut harness = show(rows, 7)?;
        let mut moves = |delta: i32| -> Result<(bool, Option<&'static str>)> {
            let moved = with_rows(&mut harness, |rows, ctx| rows.select_by(ctx, delta))?;
            Ok((moved, selected(&mut harness)))
        };
        assert_eq!(moves(-1)?, (false, Some("a")), "a heading is no first row");
        assert_eq!(moves(1)?, (true, Some("b")));
        assert_eq!(moves(5)?, (true, Some("c")), "the count stops at the end");
        assert_eq!(moves(1)?, (false, Some("c")), "a heading is no last row");
        assert_eq!(moves(-2)?, (true, Some("a")), "a count leaves headings out");
        assert_eq!(moves(0)?, (false, Some("a")));
        assert_eq!(moves(i32::MAX)?, (true, Some("c")));
        assert_eq!(moves(i32::MIN)?, (true, Some("a")));
        Ok(())
    }

    #[test]
    fn navigation_moves_the_cursor_up_and_down_and_leaves_the_rest() -> Result<()> {
        let mut harness = show(list(0, named(&["=", "a", "b", "c", "d"])), 2)?;
        for (nav, moved, expected) in [
            (NavIntent::Down, true, "b"),
            (NavIntent::Up, true, "a"),
            (NavIntent::PageDown, true, "c"),
            (NavIntent::PageUp, true, "a"),
            (NavIntent::Last, true, "d"),
            (NavIntent::Last, false, "d"),
            (NavIntent::Left, false, "d"),
            (NavIntent::Right, false, "d"),
            (NavIntent::First, true, "a"),
        ] {
            let result = with_rows(&mut harness, |rows, ctx| {
                (rows.accepts(nav), rows.navigate(ctx, nav))
            })?;
            let sideways = matches!(nav, NavIntent::Left | NavIntent::Right);
            assert_eq!(result, (!sideways, moved), "{nav:?}");
            assert_eq!(selected(&mut harness), Some(expected), "{nav:?}");
        }
        let headings = list(0, named(&["=", "="]));
        assert!(
            !NavIntent::ALL.into_iter().any(|nav| headings.accepts(nav)),
            "headings alone take no navigation"
        );
        let mut harness = show(headings, 2)?;
        let moved = with_rows(&mut harness, |rows, ctx| {
            NavIntent::ALL.map(|nav| rows.navigate(ctx, nav))
        })?;
        assert_eq!(moved, [false; 8]);
        Ok(())
    }

    /// Rows of one, two, and three lines, with a gap of one line: `a` covers
    /// line 0, the heading lines 2 and 3, `b` lines 5 to 7, and `c` line 9.
    fn uneven() -> Rows<&'static str> {
        list(
            1,
            vec![
                Row::new("a").with_height(0),
                Row::heading().with_height(2),
                Row::new("b").with_height(3),
                Row::new("c"),
            ],
        )
    }

    #[test]
    fn rows_cover_their_lines_and_a_gap_belongs_to_none() {
        let rows = uneven();
        assert_eq!(rows.height(), 10, "the last row has no gap below it");
        let lines: Vec<_> = (0..5).map(|row| rows.lines(row)).collect();
        assert_eq!(
            lines,
            [Some(0..1), Some(2..4), Some(5..8), Some(9..10), None]
        );
        let at: Vec<_> = (0..11).map(|y| rows.row_at(y)).collect();
        let (a, heading, b, c) = (Some(0), Some(1), Some(2), Some(3));
        assert_eq!(
            at,
            [a, None, heading, heading, None, b, b, b, None, c, None]
        );
        assert_eq!(Rows::<u8>::new().height(), 0);
        assert_eq!(Rows::<u8>::new().row_at(0), None);
    }

    #[test]
    fn heights_past_the_last_line_saturate() {
        let mut rows = Rows::new().with_gap(1);
        rows.set([1, 2, 3].map(|key| Row::new(key).with_height(u32::MAX - 2)));
        assert_eq!(rows.height(), u32::MAX);
        assert_eq!(rows.lines(0), Some(0..u32::MAX - 2));
        assert_eq!(rows.row_at(u32::MAX - 1), Some(1));
        assert_eq!(rows.visible(&view(u32::MAX - 4, 4)).count(), 2);
    }

    #[test]
    fn a_page_shows_its_target_and_passes_at_least_one_row() -> Result<()> {
        // Rows of 1, 2, and 3 lines in turn, a line apart, start at lines 0, 2,
        // 5, 9, 11, 14, and 18.
        let keys = ["a", "b", "c", "d", "e", "f", "g"];
        let rows = keys.iter().zip((1..4).cycle());
        let rows = rows.map(|(&key, height)| Row::new(key).with_height(height));
        let rows = list(1, rows.collect());
        for (height, down) in [
            // The top of `d` is within nine lines of the top of `a`.
            (9, &["d", "g", "g"][..]),
            (5, &["c", "d", "f"]),
            // No other row starts within one line.
            (1, &["b", "c", "d"]),
        ] {
            let mut harness = show(rows.clone(), height)?;
            for &expected in down {
                with_rows(&mut harness, |rows, ctx| rows.page(ctx, 1))?;
                assert_eq!(selected(&mut harness), Some(expected), "{height} lines");
                assert!(
                    first_column(&harness).contains(expected),
                    "{expected} shows in {height} lines: {}",
                    first_column(&harness)
                );
            }
        }
        let mut harness = show(rows, 9)?;
        with_rows(&mut harness, |rows, ctx| rows.page(ctx, 1))?;
        with_rows(&mut harness, |rows, ctx| rows.page(ctx, -1))?;
        assert_eq!(selected(&mut harness), Some("a"), "up undoes down");
        with_rows(&mut harness, |rows, ctx| rows.page(ctx, 2))?;
        assert_eq!(selected(&mut harness), Some("g"), "two pages");
        assert!(!with_rows(&mut harness, |rows, ctx| rows.page(ctx, 0))?);
        Ok(())
    }

    #[test]
    fn a_page_without_a_view_moves_by_one_row() -> Result<()> {
        let names = Names {
            rows: list(0, named(&["a", "b", "c"])),
            presses: Vec::new(),
        };
        // The canopy has not laid the tree out, so no node has a size.
        CanopyBuilder::new().build()?.with_root_context(|ctx| {
            let node = ctx.create_detached(names)?;
            ctx.with_widget_mut(node, |names: &mut Names, ctx| {
                assert!(names.rows.page(ctx, 1));
                assert_eq!(names.rows.selected(), Some(&"b"));
                Ok(())
            })
        })
    }

    #[test]
    fn the_visible_rows_carry_their_cut_parts() {
        let shown = |scroll, height| -> Vec<(usize, u32, u32, u32)> {
            uneven()
                .visible(&view(scroll, height))
                .map(|row| {
                    assert_eq!((row.area.tl.x, row.area.w), (1, 10));
                    (row.row, row.area.tl.y, row.area.h, row.skip)
                })
                .collect()
        };
        // The content starts at line 1 of the coordinates of a render.
        assert_eq!(shown(0, 5), [(0, 1, 1, 0), (1, 3, 2, 0)]);
        assert_eq!(
            shown(3, 4),
            [(1, 1, 1, 1), (2, 3, 2, 0)],
            "the heading loses its first line, and `b` its last"
        );
        assert_eq!(shown(6, 1), [(2, 1, 1, 1)], "a row cut at both ends");
        assert!(shown(8, 1).is_empty(), "a gap");
        assert!(shown(10, 5).is_empty(), "past the end");
        assert!(shown(6, 0).is_empty(), "a view without lines");

        let selected: Vec<bool> = uneven()
            .visible(&view(0, 10))
            .map(|row| row.selected)
            .collect();
        assert_eq!(selected, [true, false, false, false]);
    }

    #[test]
    fn a_view_of_many_rows_yields_only_its_own() {
        let mut rows = Rows::new();
        rows.set((0..100_000).map(Row::new));
        let shown: Vec<usize> = rows.visible(&view(50_000, 20)).map(|row| row.row).collect();
        assert_eq!(shown, (50_000..50_020).collect::<Vec<_>>());
    }

    #[test]
    fn a_press_selects_its_row_and_tells_a_second_one_apart() -> Result<()> {
        let mut harness = show(uneven(), 12)?;
        let mut press = |action, button, y: i32| -> Result<(Option<Press>, Option<&'static str>)> {
            harness.mouse(mouse::MouseEvent {
                action,
                button,
                modifiers: key::Empty,
                // The content starts one line below the top of the screen.
                location: PointI32::new(3, y + 1),
            })?;
            let press = harness.with_root_widget(|names: &mut Names| names.presses.pop());
            Ok((press.flatten(), selected(&mut harness)))
        };
        let (down, left) = (mouse::Action::Down, mouse::Button::Left);
        assert_eq!(press(down, left, 7)?, (Some(Press::Selected), Some("b")));
        assert_eq!(
            press(down, left, 5)?,
            (Some(Press::Again), Some("b")),
            "another line of the row"
        );
        for (y, why) in [
            (1, "a gap"),
            (2, "a heading"),
            (10, "below the rows"),
            (-1, "the padding"),
        ] {
            assert_eq!(press(down, left, y)?, (None, Some("b")), "{why}");
        }
        for (action, button) in [
            (down, mouse::Button::Right),
            (mouse::Action::Up, left),
            (mouse::Action::Drag, left),
        ] {
            assert_eq!(press(action, button, 0)?, (None, Some("b")), "{action:?}");
        }
        assert_eq!(press(down, left, 0)?, (Some(Press::Selected), Some("a")));
        Ok(())
    }

    #[test]
    fn a_press_finds_its_row_in_a_scrolled_view() -> Result<()> {
        let mut harness = show(uneven(), 4)?;
        harness.with_root_widget_context(|_: &mut Names, ctx| {
            ctx.scroll(ScrollOp::To(Point::new(0, 6)));
            Ok(())
        })?;
        harness.render()?;
        assert_eq!(first_column(&harness), ".. c", "`b` is cut at the top");
        harness.mouse(mouse::MouseEvent {
            action: mouse::Action::Down,
            button: mouse::Button::Left,
            modifiers: key::Empty,
            location: PointI32::new(3, 1),
        })?;
        assert_eq!(selected(&mut harness), Some("b"));
        harness.render()?;
        assert_eq!(first_column(&harness), "b.. ", "the press shows the row");
        Ok(())
    }

    #[test]
    fn the_heading_above_the_selection_shows_when_both_fit() -> Result<()> {
        for (height, expected) in [(2, "=a"), (1, "a")] {
            let mut harness = show(list(0, named(&["=", "a", "b", "c"])), height)?;
            with_rows(&mut harness, |rows, ctx| rows.select_last(ctx))?;
            assert!(first_column(&harness).ends_with('c'), "{height} lines");
            with_rows(&mut harness, |rows, ctx| rows.select_first(ctx))?;
            assert_eq!(first_column(&harness), expected, "{height} lines");
        }
        Ok(())
    }

    #[test]
    fn a_move_that_stays_still_reveals_the_selection() -> Result<()> {
        let mut harness = show(list(0, named(&["a", "b", "c", "d"])), 2)?;
        harness.with_root_widget_context(|_: &mut Names, ctx| {
            ctx.scroll(ScrollOp::Bottom);
            Ok(())
        })?;
        harness.render()?;
        assert_eq!(first_column(&harness), "cd");
        assert!(!with_rows(&mut harness, |rows, ctx| rows.select_by(ctx, -1))?);
        assert_eq!(first_column(&harness), "ab");
        Ok(())
    }

    /// Give the view of `harness` `height` lines, and render.
    fn resize(harness: &mut Harness, height: u32) -> Result<()> {
        harness.canopy.set_screen_size(Size::new(6, height + 1))?;
        harness.render()
    }

    #[test]
    fn a_view_of_a_new_height_keeps_the_selection_that_it_showed() -> Result<()> {
        let mut harness = show(list(0, named(&["a", "b", "c", "d", "e", "f"])), 4)?;
        with_rows(&mut harness, |rows, ctx| rows.select_by(ctx, 3))?;
        assert_eq!(first_column(&harness), "abcd");
        for (height, expected) in [(2, "cd"), (1, "d"), (3, "def"), (5, "bcdef")] {
            resize(&mut harness, height)?;
            assert_eq!(first_column(&harness), expected, "{height} lines");
        }

        // The user scrolls away from the selection, which stays away.
        with_rows(&mut harness, |rows, ctx| rows.select_first(ctx))?;
        resize(&mut harness, 3)?;
        harness.with_root_widget_context(|_: &mut Names, ctx| {
            ctx.scroll(ScrollOp::Bottom);
            Ok(())
        })?;
        harness.render()?;
        assert_eq!(first_column(&harness), "def");
        resize(&mut harness, 2)?;
        assert_eq!(first_column(&harness), "de");
        Ok(())
    }

    #[test]
    fn a_view_that_had_no_lines_shows_the_selection() -> Result<()> {
        let mut rows = list(0, named(&["a", "b", "c", "d"]));
        assert!(rows.select("d"));
        let mut harness = show(rows, 2)?;
        assert_eq!(first_column(&harness), "cd", "the first height");
        resize(&mut harness, 0)?;
        resize(&mut harness, 3)?;
        assert_eq!(first_column(&harness), "bcd");
        Ok(())
    }
}
