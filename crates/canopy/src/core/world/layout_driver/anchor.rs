use crate::geom::{Rect, Size};

/// Return the place in `area` of content that needs `content` cells, against
/// `anchor`.
///
/// The place is at least as wide as the anchor. It lies directly below the
/// anchor when it fits there or when there is at least as much room as above,
/// and otherwise directly above it. The side it takes cuts its height. It
/// starts at the left edge of the anchor, and moves left to stay in the area.
///
/// Without an anchor, or with one that leaves no row above or below it, the
/// place is the middle of the area. The place never passes the area, so an
/// empty area gives an empty place.
pub(super) fn anchored(area: Rect, anchor: Option<Rect>, content: Size) -> Rect {
    let Some(anchor) = anchor else {
        return area.centered(content);
    };
    let (top, bottom) = (area.tl.y, area.bottom());
    let above = anchor.tl.y.clamp(top, bottom) - top;
    let start = anchor.bottom().clamp(top, bottom);
    let below = bottom - start;
    if above == 0 && below == 0 {
        return area.centered(content);
    }
    let w = content.w.max(anchor.w).min(area.w);
    let x = anchor.tl.x.clamp(area.tl.x, area.right() - w);
    if content.h <= below || below >= above {
        Rect::new(x, start, w, content.h.min(below))
    } else {
        let h = content.h.min(above);
        Rect::new(x, top + above - h, w, h)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    use proptest::prelude::*;

    use super::*;
    use crate::{
        NodeId,
        core::world::{
            Core,
            test_support::{TestWidget, fixed_leaf},
        },
        error::{Error, Result},
        geom::{Point, RectI32},
        layout::{
            Direction, Edges, Layout, LayoutOverride, MeasureConstraints, Measurement, RevealAlign,
        },
    };

    #[test]
    fn the_place_by_an_anchor() {
        let area = Rect::new(0, 0, 20, 10);
        let anchor = |x, y| Some(Rect::new(x, y, 6, 1));
        let menu = Size::new(8, 3);
        let table = [
            ("below", area, anchor(3, 2), menu, [3, 3, 8, 3]),
            (
                "as wide as the anchor",
                area,
                anchor(3, 2),
                Size::new(4, 3),
                [3, 3, 6, 3],
            ),
            (
                "below, where it just fits, with more room above",
                area,
                anchor(3, 6),
                menu,
                [3, 7, 8, 3],
            ),
            ("above", area, anchor(3, 7), menu, [3, 4, 8, 3]),
            (
                "cut below",
                area,
                anchor(3, 2),
                Size::new(8, 20),
                [3, 3, 8, 7],
            ),
            (
                "cut above",
                area,
                anchor(3, 7),
                Size::new(8, 20),
                [3, 0, 8, 7],
            ),
            (
                "below, with equal room",
                Rect::new(0, 0, 20, 11),
                anchor(3, 5),
                Size::new(8, 9),
                [3, 6, 8, 5],
            ),
            ("moved left", area, anchor(14, 2), menu, [12, 3, 8, 3]),
            (
                "wider than the area",
                area,
                anchor(3, 2),
                Size::new(30, 3),
                [0, 3, 20, 3],
            ),
            (
                "in an area with a margin",
                Rect::new(1, 1, 18, 8),
                anchor(0, 0),
                menu,
                [1, 1, 8, 3],
            ),
            ("no anchor", area, None, menu, [6, 3, 8, 3]),
            (
                "an anchor that leaves no row",
                area,
                Some(area),
                menu,
                [6, 3, 8, 3],
            ),
            (
                "an area without cells",
                Rect::new(4, 4, 0, 0),
                anchor(3, 2),
                menu,
                [4, 4, 0, 0],
            ),
        ];
        for (name, area, anchor, content, [x, y, w, h]) in table {
            assert_eq!(
                anchored(area, anchor, content),
                Rect::new(x, y, w, h),
                "{name}"
            );
        }
    }

    /// A rectangle that is small, or that lies at the end of the range.
    fn rect() -> impl Strategy<Value = Rect> {
        let part = || prop_oneof![0u32..12, Just(u32::MAX / 2), Just(u32::MAX)];
        (part(), part(), part(), part())
            .prop_map(|(x, y, w, h)| Rect::new(x, y, w.min(u32::MAX - x), h.min(u32::MAX - y)))
    }

    proptest! {
        #[test]
        fn a_place_stays_in_its_area_and_off_its_anchor(
            area in rect(),
            anchor in prop::option::of(rect()),
            content in rect(),
        ) {
            let place = anchored(area, anchor, content.size());
            prop_assert!(area.contains_rect(place), "{place:?}");
            if let Some(anchor) = anchor
                && place.intersect(anchor).is_some()
            {
                prop_assert!(
                    anchor.tl.y <= area.tl.y && anchor.bottom() >= area.bottom(),
                    "{place:?} covers an anchor that leaves room",
                );
            }
        }
    }

    /// A field in an application, and a popup over it that holds a list.
    struct Scene {
        /// The tree. Its root stacks the popup over the application.
        core: Core,
        /// The application, whose padding places the field.
        app: NodeId,
        /// The field, 6 cells wide, which anchors the popup.
        field: NodeId,
        /// The popup, which fills the screen.
        popup: NodeId,
        /// The list, 8 cells wide, which fills the content box of the popup.
        list: NodeId,
        /// The measurements of the popup.
        measured: Arc<Mutex<Vec<MeasureConstraints>>>,
        /// How often layout asked for the canvas of the list, once in a pass.
        passes: Arc<AtomicUsize>,
    }

    impl Scene {
        /// Build a scene with the field at `x`, `y`, and a list of `rows`.
        fn new(x: u32, y: u32, rows: u32) -> Result<Self> {
            let mut core = Core::new();
            let (app, _) = TestWidget::with_canvas(
                |_| Measurement::Wrap,
                |view, _| Size::new(view.w, view.h + 10),
            );
            let app = core.create_detached(app)?;
            let field = fixed_leaf(&mut core, 6, 1)?;
            let (popup, measured) = TestWidget::new(|_| Measurement::Wrap);
            let popup = core.create_detached(popup)?;
            let passes = Arc::new(AtomicUsize::new(0));
            let counted = Arc::clone(&passes);
            let (list, _) = TestWidget::with_canvas(
                move |c| c.clamp(Size::new(8, rows)),
                move |view, _| {
                    counted.fetch_add(1, Ordering::Relaxed);
                    Size::new(view.w, rows)
                },
            );
            let list = core.create_detached(list)?;
            core.set_layout_override(list, LayoutOverride::fill())?;
            core.set_layout_override(popup, LayoutOverride::fill())?;
            core.set_layout_of(core.root, Layout::fill().direction(Direction::Stack))?;
            core.set_children(core.root, vec![app, popup])?;
            core.set_children(app, vec![field])?;
            core.set_children(popup, vec![list])?;
            core.set_layout_anchor(popup, Some(field))?;
            let mut scene = Self {
                core,
                app,
                field,
                popup,
                list,
                measured,
                passes,
            };
            scene.move_field(x, y)?;
            Ok(scene)
        }

        /// Move the field to `x`, `y`.
        fn move_field(&mut self, x: u32, y: u32) -> Result<()> {
            let layout = Layout::fill().padding(Edges::new(y, 0, 0, x));
            self.core.set_layout_of(self.app, layout)
        }

        /// Lay out a screen of `w` by `h`, and return the place of the list.
        fn place(&mut self, w: u32, h: u32) -> Result<RectI32> {
            self.core.update_layout(Size::new(w, h))?;
            Ok(self.core.nodes[self.list].view.outer)
        }
    }

    #[test]
    fn content_follows_its_anchor() -> Result<()> {
        let mut scene = Scene::new(3, 2, 3)?;
        assert_eq!(scene.place(20, 10)?, RectI32::new(3, 3, 8, 3));
        scene.move_field(4, 8)?;
        assert_eq!(scene.place(20, 10)?, RectI32::new(4, 5, 8, 3), "above");
        assert_eq!(scene.place(10, 14)?, RectI32::new(2, 9, 8, 3), "a resize");
        scene.core.set_layout_anchor(scene.popup, None)?;
        assert_eq!(scene.place(10, 14)?, RectI32::new(0, 0, 10, 14), "cleared");
        Ok(())
    }

    #[test]
    fn content_keeps_the_padding_of_its_node() -> Result<()> {
        let mut scene = Scene::new(0, 0, 30)?;
        let popup = Layout::fill().padding(Edges::new(2, 1, 3, 4));
        scene.core.set_layout_of(scene.popup, popup)?;
        assert_eq!(scene.place(20, 10)?, RectI32::new(4, 2, 8, 5));
        Ok(())
    }

    #[test]
    fn content_centers_while_no_part_of_its_anchor_shows() -> Result<()> {
        let mut scene = Scene::new(3, 2, 3)?;
        let (by, centered) = (RectI32::new(3, 3, 8, 3), RectI32::new(6, 3, 8, 3));
        scene.core.set_hidden(scene.field, true)?;
        assert_eq!(scene.place(20, 10)?, centered, "hidden");
        scene.core.set_hidden(scene.field, false)?;
        assert_eq!(scene.place(20, 10)?, by);

        // The application scrolls the field up, under its own padding.
        scene.core.nodes[scene.app].set_scroll(Point::new(0, 1));
        assert_eq!(scene.place(20, 10)?, centered, "out of view");
        scene.core.nodes[scene.app].set_scroll(Point::ZERO);
        assert_eq!(scene.place(20, 10)?, by);

        scene.core.detach(scene.field)?;
        assert_eq!(scene.place(20, 10)?, centered, "detached");
        scene.core.set_children(scene.app, vec![scene.field])?;
        assert_eq!(scene.place(20, 10)?, by);

        scene.core.remove_subtree(scene.field)?;
        assert_eq!(scene.place(20, 10)?, centered, "removed");
        Ok(())
    }

    #[test]
    fn content_follows_an_anchor_that_a_reveal_moves() -> Result<()> {
        let mut scene = Scene::new(3, 2, 3)?;
        scene.core.nodes[scene.app].set_scroll(Point::new(0, 1));
        scene.core.reveal_node(scene.field, RevealAlign::Nearest)?;
        assert_eq!(scene.place(20, 10)?, RectI32::new(3, 3, 8, 3));
        Ok(())
    }

    #[test]
    fn content_that_is_cut_keeps_its_scroll() -> Result<()> {
        // Five rows are left above the field, and four below it.
        let mut scene = Scene::new(0, 5, 12)?;
        assert_eq!(scene.place(20, 10)?, RectI32::new(0, 0, 8, 5));
        let end = Point::new(0, 7);
        scene.core.nodes[scene.list].set_scroll(end);
        for _ in 0..2 {
            assert_eq!(scene.place(20, 10)?, RectI32::new(0, 0, 8, 5));
            assert_eq!(scene.core.nodes[scene.list].scroll, end);
        }
        Ok(())
    }

    #[test]
    fn a_resize_keeps_the_scroll_of_content_that_keeps_its_place() -> Result<()> {
        // Twenty rows are left above the field, and fewer below it.
        let mut scene = Scene::new(0, 20, 40)?;
        let place = RectI32::new(0, 0, 8, 20);
        assert_eq!(scene.place(20, 30)?, place);
        let end = Point::new(0, 20);
        scene.core.nodes[scene.list].set_scroll(end);
        for h in [35, 24, 40] {
            assert_eq!(scene.place(20, h)?, place, "{h} rows");
            assert_eq!(scene.core.nodes[scene.list].scroll, end, "{h} rows");
        }
        Ok(())
    }

    #[test]
    fn a_place_that_stays_costs_one_measurement_and_no_pass() -> Result<()> {
        let mut scene = Scene::new(3, 2, 3)?;
        let cost = |scene: &mut Scene| -> Result<(usize, usize)> {
            scene.passes.store(0, Ordering::Relaxed);
            scene.measured.lock().unwrap().clear();
            scene.place(20, 10)?;
            let measured = scene.measured.lock().unwrap().len();
            Ok((scene.passes.load(Ordering::Relaxed), measured))
        };
        assert_eq!(cost(&mut scene)?.0, 2, "the first frame finds the place");
        assert_eq!(cost(&mut scene)?, (1, 1));
        scene.move_field(4, 2)?;
        assert_eq!(cost(&mut scene)?.0, 2, "the field moved");
        scene.core.set_hidden(scene.popup, true)?;
        assert_eq!(cost(&mut scene)?, (0, 0), "a hidden popup has no place");
        Ok(())
    }

    #[test]
    fn a_replaced_widget_keeps_the_anchor_of_its_node() -> Result<()> {
        let mut scene = Scene::new(3, 2, 3)?;
        scene.place(20, 10)?;
        let (popup, _) = TestWidget::new(|_| Measurement::Wrap);
        scene.core.replace_subtree(scene.popup, popup)?;
        scene
            .core
            .set_layout_override(scene.popup, LayoutOverride::fill())?;
        scene.list = fixed_leaf(&mut scene.core, 8, 4)?;
        scene.core.set_children(scene.popup, vec![scene.list])?;
        assert_eq!(scene.place(20, 10)?, RectI32::new(3, 3, 8, 4));
        Ok(())
    }

    #[test]
    fn a_failed_edit_restores_the_anchor() -> Result<()> {
        let mut scene = Scene::new(3, 2, 3)?;
        let place = scene.place(20, 10)?;
        let popup = scene.popup;
        let failed: Result<()> = scene.core.with_tree_edit("failing edit", |core| {
            core.set_layout_anchor(popup, None)?;
            Err(Error::Invalid("the edit fails".into()))
        });
        assert!(failed.is_err());
        assert_eq!(scene.place(20, 10)?, place);

        scene.core.remove_subtree(popup)?;
        assert!(matches!(
            scene.core.set_layout_anchor(popup, None),
            Err(Error::NodeNotFound(_))
        ));
        Ok(())
    }
}
