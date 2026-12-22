//! The cursor over the open rows of a [`Dropdown`](crate::Dropdown).

use canopy::{
    Context,
    geom::{PointI32, Rect},
    input::{Intent, NavIntent},
    layout::{RevealAlign, View},
};

/// A cursor over a fixed count of rows.
///
/// The cursor holds no items of its own. The current row is `None` exactly
/// when there are no rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RowCursor {
    /// Row count the cursor moves over.
    len: usize,
    /// The current row, or `None` when there are no rows.
    index: Option<usize>,
}

impl RowCursor {
    /// Build a cursor over `len` rows, positioned at the first row.
    pub fn new(len: usize) -> Self {
        let mut cursor = Self {
            len: 0,
            index: None,
        };
        cursor.set_len(len);
        cursor
    }

    /// True when there are no rows to select.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The current row, or `None` when there are no rows.
    pub fn index(&self) -> Option<usize> {
        self.index
    }

    /// Set the current row directly, clamped to the last row.
    ///
    /// Does nothing when there are no rows.
    pub fn set_index(&mut self, index: usize) {
        if !self.is_empty() {
            self.index = Some(index.min(self.len - 1));
        }
    }

    /// Change the row count, keeping the current row in range.
    ///
    /// A current row past the new end moves back to the last row. A cursor
    /// gaining rows after standing empty opens at the first one.
    pub fn set_len(&mut self, len: usize) {
        self.len = len;
        self.index = match (self.index, len) {
            (_, 0) => None,
            (Some(index), len) => Some(index.min(len - 1)),
            (None, _) => Some(0),
        };
    }

    /// Move the current row by a signed offset, saturating at both ends.
    pub fn select_by(&mut self, delta: i32) {
        if self.is_empty() {
            return;
        }
        let current = self.index.unwrap_or(0);
        self.index = Some(
            current
                .saturating_add_signed(delta as isize)
                .min(self.len - 1),
        );
    }

    /// Move by whole pages of `page_rows` visible rows.
    pub fn page(&mut self, delta: i32, page_rows: u32) {
        let page = i32::try_from(page_rows.max(1)).unwrap_or(i32::MAX);
        self.select_by(delta.saturating_mul(page));
    }

    /// Reveal the current row without changing horizontal scroll.
    ///
    /// Does nothing when there is no current row.
    pub fn reveal(&self, c: &mut dyn Context) {
        let Some(index) = self.index else {
            return;
        };
        let Ok(row) = u32::try_from(index) else {
            return;
        };
        c.reveal_area(
            Rect::new(c.view().scroll.x, row, 1, 1),
            RevealAlign::Nearest,
        );
    }

    /// Return the row a click landed on, or `None` outside the rows.
    pub fn row_at(&self, view: &View, location: PointI32) -> Option<usize> {
        let point = view.content_point(location)?;
        let row = point.y as usize;
        (row < self.len).then_some(row)
    }
}

/// The selection move a navigation intent asks a cursor widget for.
///
/// Every cursor widget answers the vertical intents with the same clamped
/// commands; the horizontal ones fall through to the view's default scroll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorMove {
    /// Move by a signed row count.
    By(i32),
    /// Move by a signed page count.
    Page(i32),
    /// Move to the first row.
    First,
    /// Move to the last row.
    Last,
}

impl CursorMove {
    /// Return the move that `intent` asks for, if any.
    pub fn of(intent: Intent) -> Option<Self> {
        Some(match intent.nav()? {
            NavIntent::Up => Self::By(-1),
            NavIntent::Down => Self::By(1),
            NavIntent::PageUp => Self::Page(-1),
            NavIntent::PageDown => Self::Page(1),
            NavIntent::First => Self::First,
            NavIntent::Last => Self::Last,
            NavIntent::Left | NavIntent::Right => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_opens_at_the_first_row_or_none_when_empty() {
        assert_eq!(RowCursor::new(0).index(), None);
        assert_eq!(RowCursor::new(3).index(), Some(0));
        assert!(RowCursor::new(0).is_empty());
        assert!(!RowCursor::new(1).is_empty());
    }

    #[test]
    fn select_by_saturates_at_both_ends() {
        let mut cursor = RowCursor::new(3);
        cursor.select_by(1);
        assert_eq!(cursor.index(), Some(1));
        cursor.select_by(-99);
        assert_eq!(cursor.index(), Some(0));
        cursor.select_by(99);
        assert_eq!(cursor.index(), Some(2));
    }

    #[test]
    fn select_by_on_an_empty_cursor_does_nothing() {
        let mut cursor = RowCursor::new(0);
        cursor.select_by(1);
        assert_eq!(cursor.index(), None);
    }

    #[test]
    fn set_index_clamps_to_the_last_row() {
        let mut cursor = RowCursor::new(3);
        cursor.set_index(99);
        assert_eq!(cursor.index(), Some(2));

        let mut empty = RowCursor::new(0);
        empty.set_index(0);
        assert_eq!(empty.index(), None, "an empty cursor has no rows to select");
    }

    #[test]
    fn page_moves_by_whole_pages() {
        let mut cursor = RowCursor::new(20);
        cursor.page(1, 5);
        assert_eq!(cursor.index(), Some(5));
        cursor.page(1, 5);
        assert_eq!(cursor.index(), Some(10));
        cursor.page(-1, 5);
        assert_eq!(cursor.index(), Some(5));
        cursor.page(99, 5);
        assert_eq!(cursor.index(), Some(19));
    }

    #[test]
    fn page_treats_a_zero_page_size_as_one_row() {
        let mut cursor = RowCursor::new(5);
        cursor.page(2, 0);
        assert_eq!(cursor.index(), Some(2));
    }

    #[test]
    fn set_len_keeps_a_row_in_range_and_reopens_from_empty() {
        let mut cursor = RowCursor::new(5);
        cursor.set_index(4);
        cursor.set_len(2);
        assert_eq!(
            cursor.index(),
            Some(1),
            "a row past the new end moves back to the last row"
        );

        cursor.set_len(0);
        assert_eq!(cursor.index(), None, "no rows means no current row");

        cursor.set_len(3);
        assert_eq!(
            cursor.index(),
            Some(0),
            "gaining rows from empty opens at the first one"
        );

        let mut unchanged = RowCursor::new(5);
        unchanged.set_index(2);
        unchanged.set_len(5);
        assert_eq!(
            unchanged.index(),
            Some(2),
            "an untouched range keeps its row"
        );
    }
}
