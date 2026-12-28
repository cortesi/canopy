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
use itty_protocol::{Arms, Outside, Style};

use super::{PITCH, Replay};
use crate::{
    BoxGlyphs, CaptionPlacement, Columns, Container, Dialog, FrameSpec, Text, frame_paint::BoxPaint,
};

/// Preserve the dedicated-row baseline and exercise the actual stock default.
fn help(placement: CaptionPlacement) -> Dialog {
    match placement {
        CaptionPlacement::Separate => {
            Dialog::new().with_caption_placement(CaptionPlacement::Separate)
        }
        CaptionPlacement::Inline => Dialog::new(),
    }
    .with_margin(Edges::new(5, 23, 6, 17))
    .with_title("Help")
}

#[test]
fn help_keeps_both_joins_when_a_wider_thumb_scrolls_behind_it() -> Result<()> {
    scroll_behind_help(CaptionPlacement::Separate)?;
    scroll_behind_help(CaptionPlacement::Inline)
}

/// Exercise every thumb position, an intervening blank and dismissal.
fn scroll_behind_help(placement: CaptionPlacement) -> Result<()> {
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
        let (dialog, help) = help(placement).add(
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
    check_joins(&replay, placement, [128, 24]);
    // The middle pane's thumb crosses the upper bar, disappears behind
    // Help, and then emerges through the lower bar.
    for (scroll, upper, lower) in [
        (9, 128, 24),
        (23, 24, 24),
        (34, 24, 128),
        (44, 24, 128),
        (0, 128, 24),
    ] {
        h.canopy
            .with_root_context(|ctx| ctx.scroll_node(body, ScrollOp::To(Point::new(0, scroll))))?;
        replay.draw(&mut h, "scroll behind Help", TurnInput::Prepare)?;
        check_joins(&replay, placement, [upper, lower]);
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
    // Leave a cell of horizontal rule between the inline tab and x=27.
    let x = if placement == CaptionPlacement::Inline {
        18
    } else {
        20
    };
    h.canopy.with_root_context(|ctx| {
        ctx.set_layout_override(
            dialog,
            LayoutOverride::fill().padding(Edges::new(5, 40 - x, 6, x)),
        )
    })?;
    replay.draw(&mut h, "move Help", TurnInput::Prepare)?;
    check_joins(&replay, placement, [128, 24]);
    assert!(
        replay
            .peer
            .visible_borders()
            .iter()
            .any(|cell| (cell.col, cell.row) == (x as usize, 5))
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
fn check_joins(replay: &Replay, placement: CaptionPlacement, thumb: [u8; 2]) -> [[Outside; 2]; 2] {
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
            if top && placement == CaptionPlacement::Inline {
                assert_eq!(join.y, 128);
                assert_eq!(above, (35 * 128 + 127) / 256);
                assert_eq!((above, above + pixels, 37 - above - pixels), (17, 19, 18));
            } else {
                assert_eq!(if top { above } else { 37 - pixels - above }, 27);
            }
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
    three_grounds(CaptionPlacement::Separate)?;
    three_grounds(CaptionPlacement::Inline)
}

/// Both sides of each stem retain the original adjacent colors.
fn three_grounds(placement: CaptionPlacement) -> Result<()> {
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
        let (dialog, _) = help(placement).add(ctx, root, Text::new("Keyboard shortcuts"))?;
        ctx.set_layout_override(Dialog::frame(ctx, dialog)?, LayoutOverride::fill())?;
        Ok(dialog)
    })?;
    replay.draw(&mut h, "Help before focus transfer", TurnInput::Prepare)?;
    let middle = Outside::Rgb(70, 85, 120);
    assert_eq!(
        check_joins(&replay, placement, [24; 2]),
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

#[test]
fn sliding_a_tab_interrupts_the_divider_even_under_spaces() -> Result<()> {
    for mode in [FrameMode::Precise, FrameMode::Glyphs] {
        let size = Size::new(80, 24);
        let mut h = Harness::builder(Container::stack())
            .size(size.w, size.h)
            .frame_mode(mode)
            .build()?;
        let mut features = h.canopy.frame_features();
        features.pitch = Some(PITCH);
        h.canopy.set_frame_features(features);
        h.canopy
            .style_mut()
            .rules()
            .fg("dialog/frame/title", Color::White)
            .bg("dialog/frame/title", Color::DarkRed)
            .apply();
        h.canopy.with_root_context(|ctx| {
            let row = ctx.add_child(
                ctx.node_id(),
                Columns::new().with_frame(BoxGlyphs::ROUND, BoxGlyphs::ROUND),
            )?;
            ctx.add_child(row, Container::column())?;
            let middle = ctx.add_child(row, Container::column().with_focusable(true))?;
            ctx.add_child(row, Container::column())?;
            ctx.set_focus(middle)
        })?;
        let mut replay = Replay::new(size);
        replay.draw(&mut h, "before sliding tab", TurnInput::Prepare)?;
        let panes = h.buf().capture();
        let (dialog, token) = h.canopy.with_root_context(|ctx| {
            let root = ctx.node_id();
            let (dialog, body) = help(CaptionPlacement::Inline).add(
                ctx,
                root,
                Text::new("Body").with_focusable(true),
            )?;
            ctx.set_layout_override(Dialog::frame(ctx, dialog)?, LayoutOverride::fill())?;
            let token = ctx.open_modal(ModalOptions::new(root, dialog, body))?;
            Ok((dialog, token))
        })?;
        replay.draw(&mut h, "short title", TurnInput::Prepare)?;
        let short = h.buf().capture();
        // Move a letter, the internal space, the leading and trailing
        // spaces and finally a letter back across the same divider.
        h.canopy
            .with_root_context(|ctx| Dialog::set_title(ctx, dialog, "File browser"))?;
        // At a one-row margin the next cell is the tee of the pane
        // itself. Keep its bar continuous where the tab stops the stem.
        h.canopy.with_root_context(|ctx| {
            ctx.set_layout_override(
                dialog,
                LayoutOverride::fill().padding(Edges::new(1, 23, 10, 17)),
            )
        })?;
        replay.draw(&mut h, "tab directly below pane tee", TurnInput::Prepare)?;
        if mode == FrameMode::Glyphs {
            assert_eq!(
                h.buf().get(Point::new(27, 0)).unwrap().ch,
                BoxGlyphs::ROUND.horizontal
            );
        } else {
            let bar = replay
                .peer
                .visible_borders()
                .into_iter()
                .find(|c| (c.col, c.row) == (27, 0))
                .and_then(|c| c.set.junction)
                .expect("pane bar survives the masked stem");
            assert_eq!(bar.directions(), Some(Arms::LEFT_RIGHT));
            assert!(bar.is_valid());
        }
        for x in [17, 20, 25, 12, 17] {
            h.canopy.with_root_context(|ctx| {
                ctx.set_layout_override(
                    dialog,
                    LayoutOverride::fill().padding(Edges::new(5, 40 - x, 6, x)),
                )
            })?;
            replay.draw(&mut h, "slide File browser", TurnInput::Prepare)?;
            check_tab(&h, &replay, x + 2);
        }
        h.canopy
            .with_root_context(|ctx| Dialog::set_title(ctx, dialog, "Help"))?;
        replay.draw(&mut h, "shrink tab", TurnInput::Prepare)?;
        assert_eq!(short, h.buf().capture());
        if mode == FrameMode::Glyphs {
            assert_eq!(
                h.buf().get(Point::new(27, 4)).unwrap().ch,
                BoxGlyphs::ROUND.vertical
            );
        } else {
            let cells = replay.peer.visible_borders();
            for (row, arms) in [(4, Arms::UP_DOWN), (5, Arms::LEFT_RIGHT_UP)] {
                let join = cells
                    .iter()
                    .find(|c| (c.col, c.row) == (27, row))
                    .unwrap()
                    .set
                    .junction
                    .unwrap();
                assert_eq!(join.arms, arms.bits());
                assert_eq!(join.y, 128);
            }
        }
        h.canopy.with_root_context(|ctx| {
            ctx.close_modal(token)?;
            ctx.remove_subtree(dialog)
        })?;
        replay.draw(&mut h, "close sliding tab", TurnInput::Prepare)?;
        assert_eq!(panes, h.buf().capture());
    }
    Ok(())
}

/// The stem stops one cell short. Both horizontal arms meet the padded tab.
fn check_tab(h: &Harness, replay: &Replay, left: u32) {
    let title = " File browser ";
    let right = left + title.len() as u32;
    assert!((left..right).contains(&27));
    let cells = replay.peer.visible_borders();
    let at = |x: u32, y| {
        cells
            .iter()
            .find(|c| (c.col, c.row) == (x as usize, y))
            .and_then(|c| c.set.junction)
    };
    for (x, ch) in (left..right).zip(title.chars()) {
        let cell = h.buf().get(Point::new(x, 5)).unwrap();
        assert_eq!(
            (cell.ch, cell.style.fg, cell.style.bg),
            (ch, Color::White, Color::DarkRed),
            "tab x={x}"
        );
        assert!(at(x, 5).is_none());
    }
    if h.canopy.frame_mode() == FrameMode::Glyphs {
        assert_eq!(
            h.buf().get(Point::new(27, 3)).unwrap().ch,
            BoxGlyphs::ROUND.vertical
        );
        assert_eq!(h.buf().get(Point::new(27, 4)).unwrap().rendered_text(), " ");
        for x in [left - 1, right] {
            assert_eq!(
                h.buf().get(Point::new(x, 5)).unwrap().ch,
                BoxGlyphs::ROUND.horizontal
            );
        }
    } else {
        assert_eq!(at(27, 3).unwrap().arms, Arms::UP_DOWN.bits());
        assert!(
            at(27, 4).is_none(),
            "stem touches the tab at {left}..{right}"
        );
        for x in [left - 1, right] {
            let bar = at(x, 5).unwrap();
            assert_eq!((bar.arms, bar.y), (Arms::LEFT_RIGHT.bits(), 128));
        }
    }
}
