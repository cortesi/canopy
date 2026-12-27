//! Help over shared pane dividers, including scroll thumbs and opaque writes.

use canopy::{
    ViewContext, Widget,
    error::Result,
    geom::{Point, Rect, Size},
    input::ModalOptions,
    layout::{Direction, Edges, FrameMode, Layout, LayoutOverride, ScrollOp},
    render::Render,
    runtime::TurnInput,
    style::{Color, GradientSpec, GradientStop},
    testing::harness::Harness,
};
use itty_protocol::{Outside, Style};

use super::{PITCH, Replay};
use crate::{BoxGlyphs, Columns, Container, Dialog, FrameSpec, Text, frame_paint::BoxPaint};

#[test]
fn help_keeps_both_joins_when_a_wider_thumb_scrolls_behind_it() -> Result<()> {
    let size = Size::new(80, 24);
    let mut h = Harness::builder(Container::stack())
        .size(size.w, size.h)
        .frame_mode(FrameMode::Precise)
        .build()?;
    let mut features = h.canopy.frame_features();
    features.pitch = Some(PITCH);
    h.canopy.set_frame_features(features);
    // Each pane starts blue and ends green. The divider has two distinct
    // grounds even after the dialog takes focus from the columns.
    let pane = GradientSpec::with_stops(
        0.0,
        vec![
            GradientStop::new(0.0, Color::DarkBlue),
            GradientStop::new(1.0, Color::DarkGreen),
        ],
    );
    h.canopy
        .style_mut()
        .rules()
        .bg("pane/background", pane)
        .fg("columns/divider", Color::Grey)
        .fg("columns/thumb", Color::Red)
        .bg("dialog/background", Color::DarkMagenta)
        .fg("dialog/frame/focused", Color::Yellow)
        .apply();
    let body = h.canopy.with_root_context(|ctx| {
        let row = ctx.add_child(
            ctx.node_id(),
            Columns::new().with_frame(BoxGlyphs::ROUND, BoxGlyphs::ROUND),
        )?;
        ctx.add_child(row, Container::column())?;
        let middle = ctx.add_child(row, Container::column())?;
        ctx.add_child(row, Container::column())?;
        let text = (0..65)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let body = ctx.add_child(middle, Text::new(text).with_focusable(true))?;
        ctx.set_layout_override(body, LayoutOverride::fill())?;
        ctx.set_focus(body)?;
        Ok(body)
    })?;
    let mut replay = Replay::new(size);
    replay.draw(&mut h, "panes", TurnInput::Prepare)?;
    let original = h.buf().capture();
    let (dialog, token) = h.canopy.with_root_context(|ctx| {
        let root = ctx.node_id();
        let (dialog, help) = Dialog::new()
            .with_margin(Edges::new(5, 23, 6, 17))
            .with_title("Help")
            .add(
                ctx,
                root,
                Text::new("Keyboard shortcuts").with_focusable(true),
            )?;
        let frame = Dialog::frame(ctx, dialog)?;
        ctx.set_layout_override(frame, LayoutOverride::fill())?;
        let token = ctx.open_modal(ModalOptions::new(root, dialog, help))?;
        Ok((dialog, token))
    })?;
    replay.draw(&mut h, "open Help", TurnInput::Prepare)?;
    check_joins(&replay, [64, 24]);
    // The middle pane's thumb crosses the upper bar, disappears behind
    // Help, and then emerges through the lower bar.
    for (scroll, upper, lower) in [
        (9, 64, 24),
        (23, 24, 24),
        (34, 24, 64),
        (44, 24, 64),
        (0, 64, 24),
    ] {
        h.canopy
            .with_root_context(|ctx| ctx.scroll_node(body, ScrollOp::To(Point::new(0, scroll))))?;
        replay.draw(&mut h, "scroll behind Help", TurnInput::Prepare)?;
        check_joins(&replay, [upper, lower]);
    }
    let open = h.buf().capture();
    let mask = h
        .canopy
        .with_root_context(|ctx| ctx.add_child(ctx.node_id(), Blank))?;
    replay.draw(&mut h, "blank over one stem", TurnInput::Prepare)?;
    let remaining = replay.peer.visible_borders();
    assert!(!remaining.iter().any(|cell| (cell.col, cell.row) == (27, 5)));
    assert_eq!(h.buf().get(Point::new(27, 5)).unwrap().ch, ' ');
    h.canopy.with_root_context(|ctx| ctx.remove_subtree(mask))?;
    replay.draw(&mut h, "remove blank", TurnInput::Prepare)?;
    assert_eq!(open, h.buf().capture());
    let mut restored = replay.peer.visible_borders();
    restored.retain(|cell| (cell.col, cell.row) != (27, 5));
    assert_eq!(remaining, restored);
    h.canopy.with_root_context(|ctx| {
        ctx.set_layout_override(
            dialog,
            LayoutOverride::fill().padding(Edges::new(5, 20, 6, 20)),
        )
    })?;
    replay.draw(&mut h, "move Help", TurnInput::Prepare)?;
    check_joins(&replay, [64, 24]);
    assert!(
        replay
            .peer
            .visible_borders()
            .iter()
            .any(|cell| (cell.col, cell.row) == (20, 5))
    );
    h.canopy.with_root_context(|ctx| {
        ctx.close_modal(token)?;
        ctx.remove_subtree(dialog)
    })?;
    replay.draw(&mut h, "dismiss Help", TurnInput::Prepare)?;
    assert_eq!(original, h.buf().capture());
    Ok(())
}

/// A later ordinary write must erase this one crossing.
struct Blank;

impl Widget for Blank {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn render(&mut self, r: &mut Render, _: &dyn ViewContext) -> Result<()> {
        r.fill("mask", Rect::new(27, 5, 1, 1), ' ')
    }
}

/// The horizontal rule owns the T, even when the incoming stem is wider.
/// Return its pane grounds so the solid-color case can check their order.
fn check_joins(replay: &Replay, thumb: [u8; 2]) -> [[Outside; 2]; 2] {
    let cells = replay.peer.visible_borders();
    let at = |x, y| {
        cells
            .iter()
            .find(|cell| (cell.col, cell.row) == (x, y))
            .and_then(|cell| cell.set.junction)
            .unwrap_or_else(|| panic!("missing rule at {x}, {y}"))
    };
    [27, 53].map(|x| {
        let widths = if x == 27 { [24; 2] } else { thumb };
        let [west, east, _, _] = at(x, 4).fills;
        assert_ne!(west, east);
        for (y, exterior, width) in [(5, 4, widths[0]), (17, 18, widths[1])] {
            let top = y == 5;
            let join = at(x, y);
            let stem = at(x, exterior);
            let bar = at(x - 1, y);
            assert_eq!((stem.arms, stem.x, stem.width), (3072, 128, width));
            assert_eq!(stem.fills, [west, east, east, west]);
            assert_eq!(
                (join.arms, join.x, join.width),
                (if top { 1792 } else { 2816 }, 128, 24)
            );
            // 17 x 37. Round stroke thickness to nearest, position ties
            // down. The two-pixel stem and bar have no gap or round cap.
            let pixels = (17 * u16::from(join.width) + 128) / 256;
            let start = |size: u16, position: u16| ((size - pixels) * position + 127) / 256;
            let above = start(37, join.y);
            assert_eq!((pixels, start(17, join.x)), (2, 7));
            assert_eq!(if top { above } else { 37 - pixels - above }, 27);
            assert_eq!((join.style, join.radius, join.gap), (Style::Solid, 0, None));
            assert_eq!(join.arm_colors[..2], [None, None]);
            assert_eq!((join.y, join.color), (bar.y, bar.color));
            let right = at(x + 1, y);
            assert_eq!((join.y, join.color), (right.y, right.color));
            assert_eq!(join.arm_colors[if top { 2 } else { 3 }], Some(stem.color));
            let inside = bar.fills[if top { 2 } else { 0 }];
            assert!(inside.is_some() && inside != west && inside != east);
            let expected = if top {
                [west, east, inside, inside]
            } else {
                [inside, inside, east, west]
            };
            assert_eq!(join.fills, expected);
        }
        [west.unwrap(), east.unwrap()]
    })
}

/// Columns normally has just two looks. Use its pane painter with three
/// explicit fills so interchanging any two grounds becomes observable.
struct Panes;

impl Widget for Panes {
    fn layout(&self) -> Layout {
        Layout::fill().direction(Direction::Row)
    }

    fn render(&mut self, r: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let children = ctx.children_of(ctx.node_id());
        let focused = [0, 1, 2].map(|i| ctx.is_on_focus_path(children[i]));
        assert_eq!(focused, [false, true, false]);
        let specs = [0, 1, 2].map(|i| {
            let mut spec = FrameSpec::pane(BoxGlyphs::ROUND, focused[i]);
            spec.fill = Some(["left", "middle", "right"][i].into());
            spec
        });
        let panes = [0, 1, 2].map(|i| {
            let (x, w) = [(0, 28), (27, 27), (53, 27)][i];
            let spec = &specs[i];
            let layout =
                spec.insets()
                    .resolve(Rect::new(x, 0, w, 24), spec.padding, ctx.frame_mode());
            let mut pane = BoxPaint::new(spec, layout).focused(focused[i]);
            pane.shared = [i != 0, i != 2];
            pane
        });
        let outlines = panes.each_ref().map(|pane| pane.sample(r));
        for (pane, outline) in panes.iter().zip(outlines) {
            pane.paint_sampled(r, outline)?;
        }
        Ok(())
    }
}

#[test]
fn help_keeps_three_distinct_pane_grounds() -> Result<()> {
    let size = Size::new(80, 24);
    let mut h = Harness::builder(Container::stack())
        .size(size.w, size.h)
        .frame_mode(FrameMode::Precise)
        .build()?;
    let mut features = h.canopy.frame_features();
    features.pitch = Some(PITCH);
    h.canopy.set_frame_features(features);
    h.canopy
        .style_mut()
        .rules()
        .bg(
            "left",
            Color::Rgb {
                r: 49,
                g: 70,
                b: 88,
            },
        )
        .bg(
            "middle",
            Color::Rgb {
                r: 70,
                g: 85,
                b: 120,
            },
        )
        .bg(
            "right",
            Color::Rgb {
                r: 32,
                g: 96,
                b: 82,
            },
        )
        .bg("dialog/background", Color::DarkMagenta)
        .fg("columns/divider/focused", Color::Blue)
        .fg("dialog/frame", Color::Yellow)
        .apply();
    let mut replay = Replay::new(size);
    h.canopy.with_root_context(|ctx| {
        let panes = ctx.add_child(ctx.node_id(), Panes)?;
        ctx.add_child(panes, Container::column().with_focusable(true))?;
        let middle = ctx.add_child(panes, Container::column().with_focusable(true))?;
        ctx.add_child(panes, Container::column().with_focusable(true))?;
        ctx.set_focus(middle)
    })?;
    replay.draw(&mut h, "three pane grounds", TurnInput::Prepare)?;
    let original = h.buf().capture();
    let dialog = h.canopy.with_root_context(|ctx| {
        let root = ctx.node_id();
        let (dialog, _) = Dialog::new()
            .with_margin(Edges::new(5, 23, 6, 17))
            .with_title("Help")
            .add(ctx, root, Text::new("Keyboard shortcuts"))?;
        ctx.set_layout_override(Dialog::frame(ctx, dialog)?, LayoutOverride::fill())?;
        Ok(dialog)
    })?;
    replay.draw(&mut h, "Help before focus transfer", TurnInput::Prepare)?;
    let middle = Outside::Rgb(70, 85, 120);
    assert_eq!(
        check_joins(&replay, [24; 2]),
        [
            [Outside::Rgb(49, 70, 88), middle],
            [middle, Outside::Rgb(32, 96, 82)],
        ]
    );
    h.canopy
        .with_root_context(|ctx| ctx.remove_subtree(dialog))?;
    replay.draw(&mut h, "remove Help", TurnInput::Prepare)?;
    assert_eq!(original, h.buf().capture());
    Ok(())
}
