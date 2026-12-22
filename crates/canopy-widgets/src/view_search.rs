//! What every searchable view shares, so a search reads the same in each.
//!
//! [`Searchable`] is the search of a view: the [`Editor`](crate::Editor), the
//! [`TableReader`](crate::TableReader), the [`DiffView`](crate::DiffView), and a
//! rendered Markdown document each find a [`SearchQuery`] in what they show. A
//! [`SearchTarget`] names such a view whatever its widget, so a
//! [`SearchBar`](crate::SearchBar) or a host drives them all with one path.
//!
//! The views follow five conventions:
//!
//! - A view paints the current match with [`CURRENT`] and every other match
//!   with [`MATCH`]. The theme gives both roles one hue, and the current match
//!   takes it at full strength.
//! - A new search makes the first match at or below the top of the view
//!   current, as [`first_at_or_below`] finds it. [`Keep::Place`] searches again
//!   without moving the reader.
//! - It moves between matches as [`step`] does, wrapping at either end.
//! - It reveals the current match with [`REVEAL`], so the match lands near the
//!   middle of the view with its surroundings on both sides.
//! - It reports one scrollbar mark per row that holds a match, through
//!   [`marks`], from its
//!   [`Widget::scroll_marks`](canopy::Widget::scroll_marks).

use canopy::{
    Context, NodeId, TypedId, ViewContext, Widget,
    error::Result,
    layout::{RevealAlign, ScrollMark},
};

use crate::{regex_search::SearchQuery, scrollbar::ScrollbarGlyphs};

/// What a view keeps when it searches again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Keep {
    /// Nothing. The first match at or below the top of the view becomes
    /// current, and the view reveals it.
    #[default]
    Nothing,
    /// The reader's place. The view does not move. The first match at or after
    /// the one that was current becomes current, or the first match when none
    /// follows. None becomes current when none was.
    Place,
}

/// What a view shows of its search. A query that cannot run has no matches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchStatus {
    /// How many matches the view shows.
    pub count: usize,
    /// The one-based position of the current match, or 0 with none.
    pub position: usize,
    /// Whether the view has yet to publish the matches.
    pub pending: bool,
    /// Why the query cannot run, in one line.
    pub error: Option<String>,
}

/// A view that finds a query in what it shows, with the conventions of this
/// module.
///
/// A view whose content changes drops its matches, unless it searches by
/// itself, and its host searches again. The place of the match that was current
/// then waits for that search, which uses it up. An error stays until the next
/// search, whatever the content does.
///
/// A hidden or detached view searches too, and reveals the match when it shows.
pub trait Searchable: Widget {
    /// Highlight the matches of `query` in place of those of the query before.
    ///
    /// An empty query clears the search and forgets the place, whatever `keep`
    /// says, and the view does not move. A query that cannot run highlights
    /// nothing, and is no `Err`: [`Searchable::search_status`] has the reason.
    fn set_search(&mut self, ctx: &mut dyn Context, query: SearchQuery, keep: Keep) -> Result<()>;

    /// Make the match `delta` steps away current, and reveal it. It wraps at
    /// either end. With no match, it does nothing.
    fn search_next(&mut self, ctx: &mut dyn Context, delta: i32) -> Result<()>;

    /// Return what the view shows of its search.
    fn search_status(&self) -> SearchStatus;
}

/// A searchable node, whatever its widget. Two targets are equal when they name
/// one node.
#[derive(Clone, Copy, Debug)]
pub struct SearchTarget {
    /// The node of the view.
    node: NodeId,
    /// The search of its widget.
    ops: &'static Ops,
}

/// The search of one type of widget, on a node that holds one.
#[derive(Debug)]
struct Ops {
    /// Runs [`Searchable::set_search`].
    set: fn(NodeId, &mut dyn Context, SearchQuery, Keep) -> Result<()>,
    /// Runs [`Searchable::search_next`].
    next: fn(NodeId, &mut dyn Context, i32) -> Result<()>,
    /// Runs [`Searchable::search_status`].
    status: fn(NodeId, &dyn ViewContext) -> Result<SearchStatus>,
    /// Returns whether the node holds a widget of the type.
    holds: fn(NodeId, &dyn ViewContext) -> bool,
}

impl PartialEq for SearchTarget {
    fn eq(&self, other: &Self) -> bool {
        self.node == other.node
    }
}

impl Eq for SearchTarget {}

impl SearchTarget {
    /// Name the view `view`.
    pub fn new<W: Searchable + 'static>(view: TypedId<W>) -> Self {
        Self {
            node: view.into(),
            ops: &Ops {
                set: |node, ctx, query, keep| {
                    ctx.with_widget_mut(node, |view: &mut W, ctx| {
                        Searchable::set_search(view, ctx, query, keep)
                    })
                },
                next: |node, ctx, delta| {
                    ctx.with_widget_mut(node, |view: &mut W, ctx| {
                        Searchable::search_next(view, ctx, delta)
                    })
                },
                status: |node, ctx| {
                    ctx.with_widget(node, |view: &W| Ok(Searchable::search_status(view)))
                },
                holds: |node, ctx| ctx.typed_id::<W>(node).is_ok(),
            },
        }
    }

    /// Return the node of the view.
    pub fn node(self) -> NodeId {
        self.node
    }

    /// Return whether the node still holds the view.
    pub(crate) fn is_live(self, ctx: &dyn ViewContext) -> bool {
        (self.ops.holds)(self.node, ctx)
    }

    /// Run [`Searchable::set_search`] on the view. This fails when the node is
    /// gone, and while a callback of the view runs, as every call on a target
    /// does.
    pub fn set_search(self, ctx: &mut dyn Context, query: SearchQuery, keep: Keep) -> Result<()> {
        (self.ops.set)(self.node, ctx, query, keep)
    }

    /// Run [`Searchable::search_next`] on the view.
    pub fn search_next(self, ctx: &mut dyn Context, delta: i32) -> Result<()> {
        (self.ops.next)(self.node, ctx, delta)
    }

    /// Return [`Searchable::search_status`] of the view.
    pub fn search_status(self, ctx: &dyn ViewContext) -> Result<SearchStatus> {
        (self.ops.status)(self.node, ctx)
    }
}

/// Style role of a match that is not current.
pub const MATCH: &str = "search/match";

/// Style role of the current match.
pub const CURRENT: &str = "search/current";

/// Style role of a scrollbar mark beside a row that holds a match.
///
/// The role carries the match colour as a foreground: a block thumb glyph
/// hides the background, so a mark that slides under the thumb shows its
/// colour only through the foreground.
pub const MARK: &str = "search/mark";

/// Glyph of a match mark on a scrollbar track.
///
/// This is the thin track vertical, so a mark blends into the surrounding
/// divider or border and only its colour stands out.
pub(crate) const MARK_GLYPH: char = ScrollbarGlyphs::THIN.track_vertical;

/// How a view reveals the current match: centred, so the text before and
/// after it both show.
pub const REVEAL: RevealAlign = RevealAlign::Center;

/// Return the match `delta` steps from `current` among `count` matches,
/// wrapping at either end.
///
/// With no current match, a forward step counts from before the first match
/// and a backward step from after the last, so `1` gives the first match
/// and `-1` the last. With no matches, there is no current match.
pub fn step(current: Option<usize>, count: usize, delta: i32) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let count = count as i64;
    let from = current.map_or(if delta < 0 { count } else { -1 }, |index| index as i64);
    Some((from + i64::from(delta)).rem_euclid(count) as usize)
}

/// Return the index of the first match at or below the view's `top` row,
/// from the canvas rows of the matches in order, or the first match when
/// none lies below. With no matches, there is none.
pub fn first_at_or_below(rows: impl IntoIterator<Item = u32>, top: u32) -> Option<usize> {
    let mut any = false;
    for (index, row) in rows.into_iter().enumerate() {
        if row >= top {
            return Some(index);
        }
        any = true;
    }
    any.then_some(0)
}

/// Return the index of the match that [`Keep::Place`] makes current: the first
/// in the text at or after `place`, or the first match when none follows.
///
/// `starts` are where the matches start in the text, in the order that the view
/// steps through them, which need not be that of the text.
pub(crate) fn first_at_or_after<P: Ord>(
    starts: impl IntoIterator<Item = P>,
    place: &P,
) -> Option<usize> {
    let mut any = false;
    let next = starts
        .into_iter()
        .enumerate()
        .inspect(|_| any = true)
        .filter(|(_, start)| start >= place)
        .min_by(|(_, a), (_, b)| a.cmp(b))
        .map(|(index, _)| index);
    next.or(any.then_some(0))
}

/// Return one scrollbar mark for each distinct row in `rows`.
///
/// `rows` are canvas rows in ascending order, one per match. Matches that
/// share a row give one mark.
pub fn marks(rows: impl IntoIterator<Item = u32>) -> Vec<ScrollMark> {
    let mut marks: Vec<ScrollMark> = Vec::new();
    for row in rows {
        if marks.last().is_some_and(|mark| mark.start == row) {
            continue;
        }
        marks.push(ScrollMark {
            start: row,
            end: row.saturating_add(1),
            style: MARK,
            glyph: MARK_GLYPH,
        });
    }
    marks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_wrap_and_start_outside_the_matches() {
        assert_eq!(step(None, 3, 1), Some(0));
        assert_eq!(step(None, 3, -1), Some(2));
        assert_eq!(step(Some(2), 3, 1), Some(0));
        assert_eq!(step(Some(0), 3, -1), Some(2));
        assert_eq!(step(Some(1), 3, 7), Some(2));
        assert_eq!(step(Some(1), 3, 0), Some(1));
        assert_eq!(step(None, 0, 1), None);
    }

    #[test]
    fn the_first_match_at_or_below_the_top_wraps_to_the_first() {
        assert_eq!(first_at_or_below([2, 5, 9], 0), Some(0));
        assert_eq!(first_at_or_below([2, 5, 9], 5), Some(1));
        assert_eq!(first_at_or_below([2, 5, 9], 10), Some(0));
        assert_eq!(first_at_or_below([], 3), None);
    }

    #[test]
    fn a_kept_place_takes_the_match_that_follows_it_in_the_text() {
        assert_eq!(first_at_or_after([2, 5, 9], &5), Some(1));
        assert_eq!(first_at_or_after([2, 5, 9], &6), Some(2));
        assert_eq!(first_at_or_after([2, 5, 9], &10), Some(0));
        assert_eq!(first_at_or_after([2, 9, 5, 5], &3), Some(2));
        assert_eq!(first_at_or_after([], &3), None);
    }

    #[test]
    fn marks_collapse_rows_that_share_matches() {
        let rows = marks([1, 1, 4, 9, 9]);
        assert_eq!(
            rows.iter().map(|mark| mark.start).collect::<Vec<_>>(),
            [1, 4, 9]
        );
        assert!(rows.iter().all(|mark| mark.end == mark.start + 1
            && mark.style == MARK
            && mark.glyph == MARK_GLYPH));
    }
}
