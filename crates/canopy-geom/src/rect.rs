use super::{Line, LineSegment, Point, Size};

/// A half-open rectangle with an unsigned origin and size.
#[derive(Debug, Clone, Copy, Default, Hash, PartialEq, Eq)]
pub struct Rect {
    /// Top-left corner
    pub tl: Point,
    /// Width
    pub w: u32,
    /// Height
    pub h: u32,
}

impl Rect {
    /// Empty rectangle at the origin.
    pub const ZERO: Self = Self {
        tl: Point::ZERO,
        w: 0,
        h: 0,
    };

    /// Construct a rectangle from coordinates and size.
    pub const fn new(x: u32, y: u32, w: u32, h: u32) -> Self {
        Self {
            tl: Point { x, y },
            w,
            h,
        }
    }

    /// The exclusive right edge, saturated at `u32::MAX`.
    pub fn right(&self) -> u32 {
        self.tl.x.saturating_add(self.w)
    }

    /// The exclusive bottom edge, saturated at `u32::MAX`.
    pub fn bottom(&self) -> u32 {
        self.tl.y.saturating_add(self.h)
    }

    /// Return the exclusive right edge using widened arithmetic.
    fn wide_right(&self) -> u64 {
        u64::from(self.tl.x) + u64::from(self.w)
    }

    /// Return the exclusive bottom edge using widened arithmetic.
    fn wide_bottom(&self) -> u64 {
        u64::from(self.tl.y) + u64::from(self.h)
    }

    /// Does this half-open rectangle contain the point?
    pub fn contains_point(&self, p: Point) -> bool {
        if self.is_empty() {
            false
        } else {
            p.x >= self.tl.x
                && u64::from(p.x) < self.wide_right()
                && p.y >= self.tl.y
                && u64::from(p.y) < self.wide_bottom()
        }
    }

    /// Does this rectangle completely enclose the other's half-open bounds?
    ///
    /// Empty rectangles are treated as anchored bounds. They are contained
    /// when their coincident edges fall within this rectangle's closed edge
    /// bounds, including the far edge.
    pub fn contains_rect(&self, other: Self) -> bool {
        self.tl.x <= other.tl.x
            && self.tl.y <= other.tl.y
            && self.wide_right() >= other.wide_right()
            && self.wide_bottom() >= other.wide_bottom()
    }

    /// Move the rectangle and keep its size. The corner clamps as
    /// [`Point::translate`] does.
    #[must_use]
    pub fn translate(&self, dx: i64, dy: i64) -> Self {
        Self {
            tl: self.tl.translate(dx, dy),
            ..*self
        }
    }

    /// Return a rectangle of `size` in the middle of this one, cut to fit. An
    /// odd cell goes right and down.
    #[must_use]
    pub fn centered(&self, size: Size) -> Self {
        let (w, h) = (size.w.min(self.w), size.h.min(self.h));
        Self::new(
            self.tl.x.saturating_add((self.w - w) / 2),
            self.tl.y.saturating_add((self.h - h) / 2),
            w,
            h,
        )
    }

    /// Return the point in the middle of this rectangle. An even extent has two
    /// middle cells, and the point is the right or the lower of them. The
    /// middle of an empty rectangle is outside it, as all its points are.
    pub fn center(&self) -> Point {
        self.centered(Size::ZERO).tl
    }

    /// The horizontal extent of this rect.
    pub fn hextent(&self) -> LineSegment {
        LineSegment {
            off: self.tl.x,
            len: self.w,
        }
    }

    /// Calculate the intersection of this rectangle and another.
    pub fn intersect(&self, other: Self) -> Option<Self> {
        let h = self.hextent().intersection(other.hextent())?;
        let v = self.vextent().intersection(other.vextent())?;
        Some(Self::new(h.off, v.off, h.len, v.len))
    }

    /// The vertical extent of this rect.
    pub fn vextent(&self) -> LineSegment {
        LineSegment {
            off: self.tl.y,
            len: self.h,
        }
    }

    /// Return the row `off` below the top. A row outside the rectangle is an
    /// empty line at the bottom edge, which paints nothing.
    pub fn line(&self, off: u32) -> Line {
        let w = if off < self.h { self.w } else { 0 };
        Line::new(self.tl.x, self.tl.y.saturating_add(off.min(self.h)), w)
    }

    /// Return the rows from top to bottom, each of the full width. A rectangle
    /// of no height has none.
    pub fn rows(&self) -> impl Iterator<Item = Line> + use<> {
        let rect = *self;
        (0..rect.h).map(move |off| rect.line(off))
    }

    /// Does this rect have a zero size?
    pub fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }

    /// Return the `Size` of this rectangle, which has the same size as the
    /// `Rect` but no location.
    pub const fn size(&self) -> Size {
        Size::new(self.w, self.h)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn rect_strategy() -> impl Strategy<Value = Rect> {
        (0u32..200, 0u32..200, 0u32..100, 0u32..100).prop_map(|(x, y, w, h)| Rect::new(x, y, w, h))
    }

    fn boundary_u32() -> impl Strategy<Value = u32> {
        prop_oneof![
            Just(0),
            Just(1),
            Just(i32::MAX as u32),
            Just(u32::MAX - 1),
            Just(u32::MAX),
            any::<u32>(),
        ]
    }

    fn boundary_rect_strategy() -> impl Strategy<Value = Rect> {
        (
            boundary_u32(),
            boundary_u32(),
            boundary_u32(),
            boundary_u32(),
        )
            .prop_map(|(x, y, w, h)| Rect::new(x, y, w, h))
    }

    #[test]
    fn extreme_rect_arithmetic_saturates() {
        let rect = Rect::new(u32::MAX - 1, u32::MAX - 1, 10, 10);
        assert!(rect.contains_point((u32::MAX - 1, u32::MAX - 1).into()));
        assert!(!rect.contains_point((0, 0).into()));
    }

    proptest! {
        #[test]
        fn boundary_intersection_and_containment_agree(
            a in boundary_rect_strategy(),
            b in boundary_rect_strategy(),
        ) {
            let intersection = a.intersect(b);
            prop_assert_eq!(intersection, b.intersect(a));
            if let Some(intersection) = intersection {
                prop_assert!(!intersection.is_empty());
                prop_assert!(a.contains_rect(intersection));
                prop_assert!(b.contains_rect(intersection));
            }
            if a.contains_rect(b) && !b.is_empty() {
                prop_assert_eq!(a.intersect(b), Some(b));
            }
        }

        #[test]
        fn intersection_is_commutative_and_contained(a in rect_strategy(), b in rect_strategy()) {
            let ab = a.intersect(b);
            let ba = b.intersect(a);
            prop_assert_eq!(ab, ba);
            if let Some(intersection) = ab {
                prop_assert!(a.contains_rect(intersection));
                prop_assert!(b.contains_rect(intersection));
            }
        }

        #[test]
        fn rows_cover_the_rectangle(rect in rect_strategy()) {
            let rows: Vec<Line> = rect.rows().collect();
            prop_assert_eq!(rows.len(), rect.h as usize);
            for (row, y) in rows.iter().zip(rect.tl.y..) {
                prop_assert_eq!(row.rect(), Rect::new(rect.tl.x, y, rect.w, 1));
                prop_assert!(rect.contains_rect(row.rect()));
            }
        }

        #[test]
        fn a_centered_rectangle_leaves_even_room(rect in rect_strategy(), w in 0u32..120, h in 0u32..120) {
            let inner = rect.centered(Size::new(w, h));
            prop_assert_eq!(inner.size(), Size::new(w.min(rect.w), h.min(rect.h)));
            prop_assert!(rect.contains_rect(inner));
            for (before, after) in [
                (inner.tl.x - rect.tl.x, rect.right() - inner.right()),
                (inner.tl.y - rect.tl.y, rect.bottom() - inner.bottom()),
            ] {
                prop_assert!(after == before || after == before + 1);
            }
        }
    }

    #[test]
    fn intersect() {
        let r = Rect::new(10, 10, 10, 10);
        let r2 = Rect::new(11, 11, 2, 2);
        assert_eq!(r.intersect(r2), Some(r2));
        assert_eq!(r2.intersect(r), Some(r2));
        assert_eq!(r.intersect(r), Some(r));
        assert_eq!(
            r.intersect(Rect::new(9, 9, 3, 3)),
            Some(Rect::new(10, 10, 2, 2))
        );
        assert_eq!(
            r.intersect(Rect::new(19, 19, 3, 3)),
            Some(Rect::new(19, 19, 1, 1))
        );
    }

    #[test]
    fn a_line_past_the_bottom_is_empty_at_the_bottom_edge() {
        let rect = Rect::new(3, 4, 10, 2);
        assert_eq!(rect.line(0), Line::new(3, 4, 10));
        assert_eq!(rect.line(1), Line::new(3, 5, 10));
        assert_eq!(rect.line(2), Line::new(3, 6, 0));
        assert_eq!(rect.line(u32::MAX), Line::new(3, 6, 0));
        assert_eq!(Rect::ZERO.line(0), Line::new(0, 0, 0));
    }

    #[test]
    fn translation_keeps_the_size_and_clamps_the_corner() {
        let rect = Rect::new(3, 4, 10, 2);
        assert_eq!(rect.translate(-1, 2), Rect::new(2, 6, 10, 2));
        assert_eq!(
            rect.translate(i64::MIN, i64::MAX),
            Rect::new(0, u32::MAX, 10, 2)
        );
    }

    #[test]
    fn a_centered_rectangle_is_cut_to_fit() {
        let rect = Rect::new(3, 4, 10, 5);
        assert_eq!(rect.centered(Size::new(4, 1)), Rect::new(6, 6, 4, 1));
        // An odd cell of room goes right and down.
        assert_eq!(rect.centered(Size::new(3, 2)), Rect::new(6, 5, 3, 2));
        assert_eq!(rect.centered(Size::new(20, 1)), Rect::new(3, 6, 10, 1));
        assert_eq!(rect.centered(Size::new(4, 9)), Rect::new(6, 4, 4, 5));
    }

    #[test]
    fn the_center_is_the_middle_cell() {
        assert_eq!(Rect::new(3, 4, 5, 3).center(), Point { x: 5, y: 5 });
        assert_eq!(Rect::new(3, 4, 4, 2).center(), Point { x: 5, y: 5 });
        assert_eq!(Rect::new(3, 4, 1, 1).center(), Point { x: 3, y: 4 });
        assert_eq!(Rect::new(3, 4, 0, 0).center(), Point { x: 3, y: 4 });
    }

    #[test]
    fn contains() {
        let r = Rect::new(10, 10, 10, 10);
        assert!(r.contains_point((10, 10).into()));
        assert!(!r.contains_point((9, 10).into()));
        assert!(!r.contains_point((20, 20).into()));
        assert!(r.contains_point((19, 19).into()));
        assert!(!r.contains_point((20, 21).into()));

        assert!(r.contains_rect(Rect::new(10, 10, 1, 1)));
        assert!(r.contains_rect(Rect::new(10, 10, 0, 0)));
        assert!(r.contains_rect(r));

        let r = Rect::new(0, 0, 0, 0);
        assert!(!r.contains_point((0, 0).into()));
        assert!(r.contains_rect(r));
    }
}
