use crate::{
    geom::{LineSegment, Point, PointI32, Rect, RectI32, Size},
    layout::FrameLayout,
};

/// Render-time view information for a node.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct View {
    /// Outer rect in screen coordinates (signed for scroll translations).
    pub outer: RectI32,
    /// Content rect in screen coordinates (outer inset by padding).
    pub content: RectI32,
    /// Viewport offset in content coordinates (scroll position).
    pub scroll: Point,
    /// Canvas size in content coordinates.
    pub canvas: Size,
    /// Frame geometry in outer-local coordinates, when the widget requests it.
    pub frame: Option<FrameLayout>,
}

impl View {
    /// Convert a screen point to viewport-local coordinates, before scroll.
    /// The result clamps to the signed range.
    pub fn screen_to_viewport(&self, point: PointI32) -> PointI32 {
        point.translate(-self.content.left(), -self.content.top())
    }

    /// Convert a viewport-local point to screen coordinates: the inverse of
    /// [`Self::screen_to_viewport`]. The result clamps to the signed range.
    pub fn viewport_to_screen(&self, point: PointI32) -> PointI32 {
        point.translate(self.content.left(), self.content.top())
    }

    /// Convert a viewport-local point to scrolled content coordinates. The
    /// result clamps to the signed range, so [`Self::content_point`] names the
    /// cell of a longer scroll.
    pub fn viewport_to_content(&self, point: PointI32) -> PointI32 {
        point.translate(self.scroll.x.into(), self.scroll.y.into())
    }

    /// Convert a viewport-local point to outer-local coordinates, including
    /// padding. The result clamps to the signed range.
    pub fn viewport_to_outer(&self, point: PointI32) -> PointI32 {
        point.translate(
            self.content.left() - self.outer.left(),
            self.content.top() - self.outer.top(),
        )
    }

    /// Clamp a scroll offset to `0..=canvas - content` on each axis. An axis
    /// with no visible cells takes 0.
    pub fn clamp_scroll(&self, offset: Point) -> Point {
        clamp_scroll(offset, self.content_size(), self.canvas)
    }

    /// Return the outer-local cell a widget-local location falls in, padding
    /// included, or `None` outside the outer rect.
    ///
    /// This is the space `outer_rect_local()` paints in.
    pub fn outer_point(&self, location: PointI32) -> Option<Point> {
        let point = Point::try_from(self.viewport_to_outer(location)).ok()?;
        (point.x < self.outer.w && point.y < self.outer.h).then_some(point)
    }

    /// Return the visible content cell a widget-local location falls in,
    /// before scroll, or `None` outside the content rect.
    pub fn viewport_point(&self, location: PointI32) -> Option<Point> {
        let point = Point::try_from(location).ok()?;
        (point.x < self.content.w && point.y < self.content.h).then_some(point)
    }

    /// Return the canvas cell under a widget-local location, scroll included,
    /// or `None` outside the visible content.
    pub fn content_point(&self, location: PointI32) -> Option<Point> {
        // A scroll can lie beyond the signed range, so the sum stays unsigned.
        let point = self.viewport_point(location)?;
        Some(point.translate(self.scroll.x.into(), self.scroll.y.into()))
    }

    /// Size of the outer rect.
    pub fn outer_size(&self) -> Size {
        self.outer.size()
    }

    /// Size of the content rect.
    pub fn content_size(&self) -> Size {
        self.content.size()
    }

    /// True if the view has no visible cells.
    pub fn is_empty(&self) -> bool {
        self.outer.is_empty()
    }

    /// Offset from the outer origin to the content origin, in local
    /// coordinates.
    pub fn content_origin(&self) -> Point {
        let dx = (i64::from(self.content.tl.x) - i64::from(self.outer.tl.x)).max(0) as u32;
        let dy = (i64::from(self.content.tl.y) - i64::from(self.outer.tl.y)).max(0) as u32;
        Point { x: dx, y: dy }
    }

    /// Visible view rectangle in content coordinates.
    pub fn view_rect(&self) -> Rect {
        Rect::new(self.scroll.x, self.scroll.y, self.content.w, self.content.h)
    }

    /// Visible view rectangle in local outer coordinates.
    pub fn view_rect_local(&self) -> Rect {
        let origin = self.content_origin();
        Rect::new(origin.x, origin.y, self.content.w, self.content.h)
    }

    /// Local outer rectangle with origin at (0,0).
    pub fn outer_rect_local(&self) -> Rect {
        Rect::new(0, 0, self.outer.w, self.outer.h)
    }

    /// Build a view from signed outer and content rects, a scroll offset, and a
    /// canvas size.
    pub fn new(outer: RectI32, content: RectI32, scroll: Point, canvas: Size) -> Self {
        Self {
            outer,
            content,
            scroll,
            canvas,
            frame: None,
        }
    }

    /// Return the (pre, active, post) rectangles that draw a vertical scroll
    /// bar for this view in `margin`, or `None` when the view shows the whole
    /// height of its canvas or no part of it.
    pub fn vactive(&self, margin: Rect) -> Option<(Rect, Rect, Rect)> {
        let view = self.view_rect();
        if view.h == self.canvas.h {
            return None;
        }
        let (pre, active, post) = margin
            .vextent()
            .split_active(view.vextent(), self.canvas.rect().vextent())?;
        let part = |rows: LineSegment| Rect::new(margin.tl.x, rows.off, margin.w, rows.len);
        Some((part(pre), part(active), part(post)))
    }

    /// Return the (pre, active, post) rectangles that draw a horizontal scroll
    /// bar for this view in `margin`, or `None` when the view shows the whole
    /// width of its canvas or no part of it.
    pub fn hactive(&self, margin: Rect) -> Option<(Rect, Rect, Rect)> {
        let view = self.view_rect();
        if view.w == self.canvas.w {
            return None;
        }
        let (pre, active, post) = margin
            .hextent()
            .split_active(view.hextent(), self.canvas.rect().hextent())?;
        let part =
            |columns: LineSegment| Rect::new(columns.off, margin.tl.y, columns.len, margin.h);
        Some((part(pre), part(active), part(post)))
    }
}

/// Clamp a scroll offset to `0..=canvas - view` on each axis. An axis with no
/// visible cells takes 0.
///
/// The layout pass clamps the scroll of a node before the node has its new
/// [`View`]. Code that has the view calls [`View::clamp_scroll`].
pub fn clamp_scroll(offset: Point, view: Size, canvas: Size) -> Point {
    let clamp = |offset: u32, view: u32, canvas: u32| match view {
        0 => 0,
        view => offset.min(canvas.saturating_sub(view)),
    };
    Point {
        x: clamp(offset.x, view.w, canvas.w),
        y: clamp(offset.y, view.h, canvas.h),
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn signed_coordinate_conversions_preserve_padding_scroll_and_offscreen_points() {
        let view = View::new(
            RectI32::new(10, 4, 12, 8),
            RectI32::new(11, 5, 10, 6),
            Point { x: 0, y: 3 },
            Size::new(30, 20),
        );
        let screen = PointI32 { x: 13, y: 6 };
        let viewport = view.screen_to_viewport(screen);
        assert_eq!(viewport, PointI32 { x: 2, y: 1 });
        assert_eq!(view.viewport_to_outer(viewport), PointI32 { x: 3, y: 2 });
        let content = view.viewport_to_content(viewport);
        assert_eq!(content, PointI32 { x: 2, y: 4 });
        assert_eq!(
            view.screen_to_viewport(PointI32 { x: 9, y: 3 }),
            PointI32 { x: -2, y: -2 },
        );
    }

    #[test]
    fn mouse_locations_resolve_in_each_coordinate_space() {
        let view = View::new(
            RectI32::new(10, 4, 12, 8),
            RectI32::new(11, 5, 10, 6),
            Point { x: 0, y: 3 },
            Size::new(30, 20),
        );
        // The top-left padding cell lies one cell before the content origin.
        let padding = PointI32 { x: -1, y: -1 };
        assert_eq!(view.outer_point(padding), Some(Point { x: 0, y: 0 }));
        assert_eq!(view.viewport_point(padding), None);
        assert_eq!(view.content_point(padding), None);

        let inside = PointI32 { x: 2, y: 1 };
        assert_eq!(view.outer_point(inside), Some(Point { x: 3, y: 2 }));
        assert_eq!(view.viewport_point(inside), Some(Point { x: 2, y: 1 }));
        assert_eq!(view.content_point(inside), Some(Point { x: 2, y: 4 }));

        let right_padding = PointI32 { x: 10, y: 0 };
        assert_eq!(view.outer_point(right_padding), Some(Point { x: 11, y: 1 }));
        assert_eq!(view.content_point(right_padding), None);

        assert_eq!(view.outer_point(PointI32 { x: -5, y: 2 }), None);
    }

    #[test]
    fn signed_conversions_clamp_the_complete_translation() {
        let view = View::new(
            RectI32::new(i32::MIN, i32::MIN, 10, 10),
            RectI32::new(i32::MIN + 1, i32::MIN + 1, 8, 8),
            Point {
                x: u32::MAX,
                y: u32::MAX,
            },
            Size::new(u32::MAX, u32::MAX),
        );
        let near = PointI32::new(i32::MIN, i32::MIN);
        let far = PointI32::new(i32::MAX, i32::MAX);
        assert_eq!(view.screen_to_viewport(far), far);
        assert_eq!(view.viewport_to_screen(near), near);
        assert_eq!(view.viewport_to_content(PointI32::ZERO), far);
        assert_eq!(view.viewport_to_outer(far), far);
        // Only the result clamps, not a step on the way to it.
        assert_eq!(view.viewport_to_content(near), far);
        assert_eq!(view.viewport_to_outer(PointI32::ZERO), PointI32::new(1, 1));
    }

    #[test]
    fn content_points_are_exact_beyond_the_signed_range() {
        let content = RectI32::new(0, 0, 10, 10);
        let scroll = Point::new(i32::MAX as u32 + 7, u32::MAX - 20);
        let view = View::new(content, content, scroll, Size::new(u32::MAX, u32::MAX));
        assert_eq!(
            view.content_point(PointI32::new(2, 3)),
            Some(Point::new(i32::MAX as u32 + 9, u32::MAX - 17))
        );
    }

    #[test]
    fn a_view_with_no_cells_converts_points_and_keeps_no_scroll() {
        let view = View::default();
        let point = PointI32::new(-3, 7);
        assert_eq!(view.screen_to_viewport(point), point);
        assert_eq!(view.viewport_to_screen(point), point);
        assert_eq!(view.clamp_scroll(Point::new(4, 5)), Point::ZERO);
    }

    fn view_for_sizes(content: Size, canvas: Size, scroll: Point) -> View {
        View::new(
            RectI32::new(0, 0, content.w, content.h),
            RectI32::new(0, 0, content.w, content.h),
            scroll,
            canvas,
        )
    }

    fn vertical_part_fits_margin(part: Rect, margin: Rect) -> bool {
        if part.h == 0 {
            part.tl.x == margin.tl.x
                && part.w == margin.w
                && part.tl.y >= margin.tl.y
                && part.tl.y <= margin.bottom()
        } else {
            margin.contains_rect(part)
        }
    }

    fn horizontal_part_fits_margin(part: Rect, margin: Rect) -> bool {
        if part.w == 0 {
            part.tl.y == margin.tl.y
                && part.h == margin.h
                && part.tl.x >= margin.tl.x
                && part.tl.x <= margin.right()
        } else {
            margin.contains_rect(part)
        }
    }

    proptest! {
        #[test]
        fn vertical_scrollbar_parts_cover_margin(
            content_h in 1u32..50,
            extra_h in 1u32..50,
            raw_scroll_y in 0u32..100,
            margin_h in 1u32..50,
        ) {
            let content = Size::new(4, content_h);
            let canvas = Size::new(4, content_h.saturating_add(extra_h));
            let scroll_y = raw_scroll_y.min(canvas.h.saturating_sub(content.h));
            let view = view_for_sizes(content, canvas, Point { x: 0, y: scroll_y });
            let margin = Rect::new(7, 3, 1, margin_h);

            let Some((pre, active, post)) = view.vactive(margin) else {
                panic!("larger canvas should produce a vertical scrollbar");
            };

            prop_assert!(vertical_part_fits_margin(pre, margin));
            prop_assert!(vertical_part_fits_margin(active, margin));
            prop_assert!(vertical_part_fits_margin(post, margin));
            prop_assert_eq!(pre.h.saturating_add(active.h).saturating_add(post.h), margin.h);
            prop_assert_eq!(pre.tl.y, margin.tl.y);
            prop_assert_eq!(active.tl.y, pre.bottom());
            prop_assert_eq!(post.tl.y, active.bottom());
        }

        #[test]
        fn horizontal_scrollbar_parts_cover_margin(
            content_w in 1u32..50,
            extra_w in 1u32..50,
            raw_scroll_x in 0u32..100,
            margin_w in 1u32..50,
        ) {
            let content = Size::new(content_w, 4);
            let canvas = Size::new(content_w.saturating_add(extra_w), 4);
            let scroll_x = raw_scroll_x.min(canvas.w.saturating_sub(content.w));
            let view = view_for_sizes(content, canvas, Point { x: scroll_x, y: 0 });
            let margin = Rect::new(3, 7, margin_w, 1);

            let Some((pre, active, post)) = view.hactive(margin) else {
                panic!("larger canvas should produce a horizontal scrollbar");
            };

            prop_assert!(horizontal_part_fits_margin(pre, margin));
            prop_assert!(horizontal_part_fits_margin(active, margin));
            prop_assert!(horizontal_part_fits_margin(post, margin));
            prop_assert_eq!(pre.w.saturating_add(active.w).saturating_add(post.w), margin.w);
            prop_assert_eq!(pre.tl.x, margin.tl.x);
            prop_assert_eq!(active.tl.x, pre.right());
            prop_assert_eq!(post.tl.x, active.right());
        }

        #[test]
        fn screen_points_return_from_the_viewport(
            left in -50i32..50,
            top in -50i32..50,
            padding in 0i32..5,
            scroll_x in 0u32..100,
            scroll_y in 0u32..100,
            x in -200i32..200,
            y in -200i32..200,
        ) {
            let view = View::new(
                RectI32::new(left, top, 20, 20),
                RectI32::new(left + padding, top + padding, 10, 10),
                Point { x: scroll_x, y: scroll_y },
                Size::new(200, 200),
            );
            let screen = PointI32::new(x, y);
            let viewport = view.screen_to_viewport(screen);
            prop_assert_eq!(view.viewport_to_screen(viewport), screen);
        }

        #[test]
        fn clamp_scroll_stays_inside_canvas(
            scroll_x in 0u32..200,
            scroll_y in 0u32..200,
            view_w in 0u32..100,
            view_h in 0u32..100,
            canvas_w in 0u32..150,
            canvas_h in 0u32..150,
        ) {
            let offset = Point { x: scroll_x, y: scroll_y };
            let canvas = Size::new(canvas_w, canvas_h);
            let view = view_for_sizes(Size::new(view_w, view_h), canvas, Point::ZERO);

            let scroll = view.clamp_scroll(offset);

            let max_x = if view_w == 0 { 0 } else { canvas_w.saturating_sub(view_w) };
            let max_y = if view_h == 0 { 0 } else { canvas_h.saturating_sub(view_h) };
            prop_assert_eq!(scroll, Point { x: scroll_x.min(max_x), y: scroll_y.min(max_y) });
        }
    }

    #[test]
    fn scrollbars_are_absent_when_canvas_matches_view() {
        let view = view_for_sizes(Size::new(10, 5), Size::new(10, 5), Point::ZERO);
        assert!(view.vactive(Rect::new(0, 0, 1, 5)).is_none());
        assert!(view.hactive(Rect::new(0, 0, 10, 1)).is_none());
    }

    #[test]
    fn content_origins_cover_the_signed_coordinate_range() {
        for (outer, content, expected) in [
            (0, 0, 0),
            (8, 3, 0),
            (-8, -3, 5),
            (i32::MIN, i32::MAX, u32::MAX),
        ] {
            let view = View::new(
                RectI32::new(outer, outer, 10, 10),
                RectI32::new(content, content, 4, 3),
                Point::ZERO,
                Size::new(4, 3),
            );
            assert_eq!(
                view.content_origin(),
                Point {
                    x: expected,
                    y: expected
                }
            );
            assert_eq!(view.view_rect_local(), Rect::new(expected, expected, 4, 3));
        }
    }
}
