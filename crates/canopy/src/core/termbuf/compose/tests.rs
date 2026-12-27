//! Dedicated frame cells, shared columns and their fallback geometry.

use std::time::{Duration, Instant};

use itty_protocol::{Layer, Placement};

use super::{FrameFeatures, TermBuf};
use crate::{
    core::id::NodeArena,
    error::Result,
    geom::{Line, Point, Rect, Size},
    render::{
        EdgeStroke, GraphicId, GraphicPlacement, Outline, Pattern, Render, ScreenCapture, Side,
    },
    style::{Animation, Color, MotionClocks, Paint, ResolvedStyle, StyleManager, StyleMap},
};

const LINE: EdgeStroke<'static> = EdgeStroke {
    style: "line",
    width: 24,
    pattern: Pattern::Solid,
    priority: 0,
    gutter: false,
};

fn paint(body: impl FnOnce(&mut Render<'_>) -> Result<()>) -> Result<TermBuf> {
    let mut buf = TermBuf::new(
        Size::new(9, 5),
        ' ',
        ResolvedStyle {
            fg: Color::White,
            bg: Color::Black,
            attrs: Default::default(),
        },
    )?;
    paint_on(&mut buf, body)?;
    Ok(buf)
}

fn paint_on(buf: &mut TermBuf, body: impl FnOnce(&mut Render<'_>) -> Result<()>) -> Result<()> {
    let mut styles = StyleMap::new();
    let tick = Duration::from_millis(100);
    let blink = Paint::animated(Animation::blink(Color::Red, Color::Yellow, tick, tick));
    styles
        .rules()
        .bg("west", Color::Red)
        .bg("east", Color::Blue)
        .bg("under", Color::Green)
        .fg("line", Color::White)
        .fg("focus", Color::Yellow)
        .fg("blink", blink.clone())
        .bg("blink", blink)
        .apply();
    let mut manager = StyleManager::new();
    let area = buf.rect();
    body(&mut Render::new(
        &styles,
        &mut manager,
        buf,
        area,
        Point::ZERO,
    ))
}

fn box_strokes(render: &mut Render<'_>, outline: Outline, rect: Rect, ink: EdgeStroke<'_>) {
    for side in [Side::Top, Side::Bottom] {
        render.edge(outline, side, rect.tl.x..rect.right(), ink);
    }
    for side in [Side::Left, Side::Right] {
        render.edge(outline, side, rect.tl.y..rect.bottom(), ink);
    }
}

fn panes(order: [usize; 2], focus_width: u8) -> Result<TermBuf> {
    paint(|render| {
        render.fill("under", Rect::new(0, 0, 9, 5), ' ')?;
        let rects = [Rect::new(0, 0, 5, 5), Rect::new(4, 0, 5, 5)];
        let outlines = [
            render.frame_outline(rects[0], [Some(96); 4], 128, [false, true]),
            render.frame_outline(rects[1], [Some(96); 4], 128, [true, false]),
        ];
        let focused = EdgeStroke {
            style: "focus",
            width: focus_width,
            priority: 8,
            ..LINE
        };
        for pane in order {
            render.fill(["west", "east"][pane], rects[pane], ' ')?;
            box_strokes(render, outlines[pane], rects[pane], [LINE, focused][pane]);
        }
        render.edge(
            outlines[0],
            Side::Right,
            2..3,
            EdgeStroke {
                width: 64,
                priority: 14,
                gutter: true,
                ..LINE
            },
        );
        Ok(())
    })
}

#[test]
fn reserved_cells_match_the_two_pane_reference_and_follow_focus() -> Result<()> {
    let outside = Some(Color::Green.outside());
    let west = Some(Color::Red.outside());
    let east = Some(Color::Blue.outside());
    for order in [[0, 1], [1, 0]] {
        let mut buf = panes(order, 24)?;
        buf.compose_borders(FrameFeatures::default(), |_, _| false);
        assert_eq!(buf.borders.len(), 27);
        let corner = &buf.borders[&0];
        assert_eq!(
            (corner.joints, corner.radius, corner.outside),
            (1, Some(96), outside)
        );
        for segment in [0, 1, 6, 7] {
            let stroke = corner.segments[segment].unwrap();
            assert_eq!(stroke.placement, Placement::Inside);
            assert_eq!(stroke.offset, if segment < 2 { 197 } else { 119 });
        }
        for (row, arms, y, fills) in [
            (0, 2816, 197, [outside, outside, east, west]),
            (1, 3072, 128, [west, east, east, west]),
            (2, 3072, 128, [west, east, east, west]),
            (3, 3072, 128, [west, east, east, west]),
            (4, 1792, 59, [west, east, outside, outside]),
        ] {
            let set = &buf.borders[&(row * 9 + 4)];
            let junction = set.junction.unwrap();
            assert!(set.segments.iter().all(Option::is_none));
            assert!(junction.is_valid());
            assert_eq!((junction.arms, junction.x, junction.y), (arms, 128, y));
            assert_eq!(junction.fills, fills);
            let left = (arms != 3072).then(|| Color::White.border_color());
            assert_eq!(junction.arm_colors, [left, None, None, None]);
            let (width, color) = if row == 2 {
                (64, Color::White)
            } else {
                (24, Color::Yellow)
            };
            assert_eq!(
                (junction.width, junction.color),
                (width, color.border_color())
            );
        }
        for i in [1, 3, 5, 7] {
            let bar = &buf.borders[&i];
            assert_eq!(bar.outside, outside);
            let stroke = bar.segments[0].unwrap();
            assert_eq!((stroke.offset, stroke.width), (197, 24));
        }
    }
    Ok(())
}

#[test]
fn displaced_surfaces_repaint_independently_after_the_other_pane_overwrites_them() -> Result<()> {
    let mut buf = paint(|render| {
        let west = Rect::new(0, 0, 5, 5);
        let east = Rect::new(4, 0, 5, 5);
        let ink = EdgeStroke {
            style: "blink",
            ..LINE
        };
        render.fill("blink", Rect::new(0, 0, 9, 5), ' ')?;
        let left = render.frame_outline(west, [None; 4], 128, [false, true]);
        let right = render.frame_outline(east, [None; 4], 128, [true, false]);
        render.fill("blink", west, ' ')?;
        box_strokes(render, left, west, LINE);
        render.fill("east", east, ' ')?;
        box_strokes(render, right, east, ink);
        Ok(())
    })?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    let start = Instant::now();
    for (ms, color) in [(0, Color::Red), (100, Color::Yellow)] {
        buf.apply_motion(&MotionClocks {
            now: start + Duration::from_millis(ms),
            ..MotionClocks::at(start)
        });
        let moving = Some(color.outside());
        let blue = Some(Color::Blue.outside());
        assert_eq!(buf.borders[&6].outside, moving);
        let top = buf.borders[&4].junction.unwrap();
        assert_eq!(top.fills, [moving, moving, blue, moving]);
        assert_eq!(top.color, color.border_color());
        assert_eq!(
            top.arm_colors,
            [Some(Color::White.border_color()), None, None, None]
        );
        let middle = buf.borders[&13].junction.unwrap();
        assert_eq!(middle.fills, [moving, blue, blue, moving]);
        assert!(middle.is_valid() && top.is_valid());
    }
    Ok(())
}

#[test]
fn incompatible_bars_choose_one_connected_base_profile() -> Result<()> {
    let mut buf = panes([0, 1], 48)?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    assert_eq!(buf.borders[&3].segments[0].unwrap().width, 24);
    assert_eq!(buf.borders[&5].segments[0].unwrap().width, 48);
    assert!(buf.borders[&4].segments[10].is_some());
    for set in buf.borders.values() {
        assert!(set.junction.is_none());
        assert!(set.segments.iter().flatten().all(|s| s.offset == 0));
    }
    Ok(())
}

#[test]
fn animated_arm_does_not_inherit_a_stationary_divider() -> Result<()> {
    let mut buf = paint(|render| {
        let west = Rect::new(0, 0, 5, 5);
        let east = Rect::new(4, 0, 5, 5);
        let left = render.frame_outline(west, [None; 4], 128, [false, true]);
        let right = render.frame_outline(east, [None; 4], 128, [true, false]);
        box_strokes(
            render,
            left,
            west,
            EdgeStroke {
                style: "blink",
                ..LINE
            },
        );
        box_strokes(
            render,
            right,
            east,
            EdgeStroke {
                style: "focus",
                priority: 8,
                ..LINE
            },
        );
        Ok(())
    })?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    let start = Instant::now();
    for (ms, color) in [(0, Color::Red), (100, Color::Yellow), (200, Color::Red)] {
        buf.apply_motion(&MotionClocks {
            now: start + Duration::from_millis(ms),
            ..MotionClocks::at(start)
        });
        for i in [4, 40] {
            let tee = buf.borders[&i].junction.unwrap();
            assert_eq!(tee.arm_colors[0], Some(color.border_color()));
            assert_eq!(tee.color, Color::Yellow.border_color());
        }
    }
    Ok(())
}

#[test]
fn missing_junction_keeps_the_whole_row_on_the_base_grid() -> Result<()> {
    let mut buf = panes([0, 1], 24)?;
    let base = FrameFeatures {
        junction: false,
        ..Default::default()
    };
    buf.compose_borders(base, |_, _| false);
    for set in buf.borders.values() {
        assert!(set.junction.is_none());
        assert!(set.segments.iter().flatten().all(|s| s.offset == 0));
    }
    for row in 0..5 {
        let set = &buf.borders[&(row * 9 + 4)];
        for i in [10, 11] {
            assert!(set.segments[i].is_some());
        }
        for i in [2, 3, 6, 7] {
            assert!(set.segments[i].is_none());
        }
    }
    Ok(())
}

#[test]
fn standalone_divider_centers_even_without_a_peer_claim() -> Result<()> {
    let scene = paint(|render| {
        let rect = Rect::new(4, 0, 1, 5);
        let outline = render.frame_outline(rect, [None; 4], 128, [false, true]);
        render.fill("west", Rect::new(0, 0, 4, 5), 'x')?;
        render.fill("east", Rect::new(5, 0, 4, 5), 'y')?;
        render.edge(outline, Side::Right, 0..5, LINE);
        Ok(())
    })?;
    for junction in [true, false] {
        let mut buf = scene.clone();
        buf.compose_borders(
            FrameFeatures {
                junction,
                ..Default::default()
            },
            |_, _| false,
        );
        assert_eq!(buf.borders.len(), 5);
        let set = &buf.borders[&4];
        if junction {
            assert_eq!(set.junction.unwrap().arms, 3072);
        } else {
            assert!(set.segments[10].is_some() && set.segments[11].is_some());
        }
    }
    Ok(())
}

#[test]
fn open_ends_stop_short_of_a_caption_and_a_wide_continuation() -> Result<()> {
    let scene = paint(|render| {
        render.fill("west", Rect::new(4, 0, 1, 1), 'x')?;
        render.text("east", Line::new(3, 4, 2), "界")?;
        let rect = Rect::new(4, 1, 1, 3);
        let outline = render.frame_outline(rect, [None; 4], 128, [false, true]);
        render.edge(outline, Side::Right, 1..4, LINE);
        Ok(())
    })?;
    for offset in [true, false] {
        let mut buf = scene.clone();
        buf.compose_borders(
            FrameFeatures {
                offset,
                ..Default::default()
            },
            |_, _| false,
        );
        assert_eq!(buf.borders.keys().copied().collect::<Vec<_>>(), [22]);
    }
    Ok(())
}

#[test]
fn monochrome_gap_masks_the_opposite_pane_too() -> Result<()> {
    let mut buf = paint(|render| {
        let left = render.frame_outline(Rect::new(0, 0, 5, 5), [None; 4], 128, [false, true]);
        let right = render.frame_outline(Rect::new(4, 0, 5, 5), [None; 4], 128, [true, false]);
        render.edge(left, Side::Right, 0..5, LINE);
        render.edge(right, Side::Left, 0..5, LINE);
        render.mask_edge_half(left, Side::Right, 1, true);
        Ok(())
    })?;
    let features = FrameFeatures {
        color: false,
        style: false,
        ..Default::default()
    };
    buf.compose_borders(features, |_, _| false);
    assert!(buf.borders[&13].segments[10].is_some());
    assert!(buf.borders[&13].segments[11].is_none());
    assert!(buf.borders[&22].segments[11].is_some());
    Ok(())
}

#[test]
fn image_tiles_can_meet_a_base_rule_but_both_halves_of_an_icon_need_space() -> Result<()> {
    let mut scene = paint(|render| {
        let rect = Rect::new(2, 1, 5, 4);
        let outline = render.frame_outline(rect, [None; 4], 128, [false; 2]);
        box_strokes(render, outline, rect, LINE);
        Ok(())
    })?;
    for x in [0, 1, 7, 8] {
        scene.put_placeholder(Point::new(x, 2), '\u{305}', '\u{305}', scene.cells[0].style)?;
    }
    for icons in [false, true] {
        let mut buf = scene.clone();
        if icons {
            buf.set_icon_text(Point::new(0, 2), 2, "ab");
            buf.set_icon_text(Point::new(7, 2), 2, "cd");
        }
        buf.compose_borders(
            FrameFeatures {
                offset: false,
                junction: false,
                ..Default::default()
            },
            |_, _| false,
        );
        for x in [2, 6] {
            assert_eq!(buf.borders.contains_key(&(2 * 9 + x)), !icons);
        }
    }
    Ok(())
}

#[test]
fn exposed_text_suppresses_only_the_unsafe_side_on_base_hosts() -> Result<()> {
    let scene = paint(|render| {
        render.fill("under", Rect::new(4, 0, 1, 1), 'x')?;
        let rect = Rect::new(1, 1, 7, 4);
        let outline = render.frame_outline(rect, [Some(96); 4], 128, [false; 2]);
        render.fill("west", rect, ' ')?;
        box_strokes(render, outline, rect, LINE);
        Ok(())
    })?;
    for (offset, pitch, safe) in [
        (false, None, false),
        (true, Some((2, 3)), false),
        (true, Some((10, 20)), true),
    ] {
        let mut buf = scene.clone();
        let features = FrameFeatures {
            offset,
            pitch,
            junction: false,
            ..Default::default()
        };
        buf.compose_borders(features, |_, _| false);
        for i in 10..17 {
            assert_eq!(buf.borders.contains_key(&i), safe);
        }
        assert!(buf.borders.contains_key(&19));
        assert!(buf.borders.contains_key(&40));
        if safe {
            let top = &buf.borders[&13];
            assert_eq!(top.segments[0].unwrap().offset, 189);
            assert_eq!(top.outside, Some(Color::Black.outside()));
        }
    }
    Ok(())
}

/// A crop of a larger picture. Each rim tile must retain its own coordinates.
fn picture() -> Result<TermBuf> {
    paint(|render| {
        render.put_image(
            "under",
            Rect::new(0, 0, 9, 5),
            Point::new(3, 1),
            GraphicPlacement {
                id: GraphicId::allocate(),
                revision: 1,
                rgba: vec![255; 4].into(),
                width: 1,
                height: 1,
                cols: 12,
                rows: 6,
                src_x: 0,
                src_y: 0,
                src_width: 1,
                src_height: 1,
            },
        )
    })
}

fn dialog(render: &mut Render<'_>) -> Result<()> {
    let rect = Rect::new(2, 1, 5, 3);
    let outline = render.frame_outline(rect, [Some(96); 4], 128, [false; 2]);
    render.fill("blink", rect, ' ')?;
    box_strokes(render, outline, rect, LINE);
    render.edge(
        outline,
        Side::Right,
        2..3,
        EdgeStroke {
            style: "blink",
            priority: 13,
            gutter: true,
            ..LINE
        },
    );
    Ok(())
}

#[test]
fn picture_rim_keeps_the_crop_and_paints_the_panel_and_thumb_over_it() -> Result<()> {
    let mut buf = picture()?;
    let original = buf.clone();
    paint_on(&mut buf, dialog)?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    assert_eq!(buf.graphics(), original.graphics());
    assert_eq!(buf.borders.len(), 12);
    for (i, tile) in original.cells.iter().enumerate() {
        if (21..=23).contains(&i) {
            assert_eq!(buf.cells[i].ch, ' ');
        } else {
            assert_eq!(&buf.cells[i], tile, "tile at {i}");
        }
    }
    let start = Instant::now();
    for (ms, color) in [(0, Color::Red), (100, Color::Yellow)] {
        buf.apply_motion(&MotionClocks {
            now: start + Duration::from_millis(ms),
            ..MotionClocks::at(start)
        });
        let p = Some(color.outside());
        let c = None;
        for (index, arms, x, y, radius, fills) in [
            (11, 2560, 119, 197, 96, [c, c, p, c]),
            (12, 768, 128, 197, 0, [c, c, p, p]),
            (15, 2304, 137, 197, 96, [c, c, c, p]),
            (20, 3072, 119, 128, 0, [c, p, p, c]),
            (24, 3072, 137, 128, 0, [p, c, c, p]),
            (29, 1536, 119, 59, 96, [c, p, c, c]),
            (30, 768, 128, 59, 0, [p, p, c, c]),
            (33, 1280, 137, 59, 96, [p, c, c, c]),
        ] {
            let j = buf.borders[&index].junction.expect("picture overlay");
            assert!(j.is_valid() && j.overlay_fills);
            assert_eq!(j.gap, None);
            assert_eq!((j.layer, j.width), (Layer::Above, LINE.width));
            assert_eq!((j.arms, j.x, j.y, j.radius), (arms, x, y, radius));
            assert_eq!(j.fills, fills);
            let ink = if index == 24 { color } else { Color::White };
            assert_eq!(j.color, ink.border_color());
            assert_eq!(buf.cells[index], original.cells[index]);
        }
    }
    Ok(())
}

#[test]
fn picture_rim_requires_overlay_junctions_and_a_displaced_color_frame() -> Result<()> {
    let mut scene = picture()?;
    paint_on(&mut scene, dialog)?;
    for features in [
        FrameFeatures {
            overlay_fills: false,
            ..Default::default()
        },
        FrameFeatures {
            junction: false,
            ..Default::default()
        },
        FrameFeatures {
            color: false,
            ..Default::default()
        },
        FrameFeatures {
            pitch: Some((2, 3)),
            ..Default::default()
        },
    ] {
        let mut buf = scene.clone();
        buf.compose_borders(features, |_, _| false);
        let corner = &buf.borders[&11];
        assert_eq!((corner.junction, corner.joints), (None, 0));
        for &i in buf.borders.keys() {
            assert_eq!(buf.cells[i].ch, ' ');
        }
    }
    Ok(())
}

#[test]
fn a_later_surface_and_straddling_icons_never_reveal_a_picture_tile() -> Result<()> {
    let mut arena = NodeArena::new();
    let mut buf = picture()?;
    buf.set_icon_text(Point::new(1, 2), 2, "ab");
    buf.set_icon_text(Point::new(6, 2), 2, "cd");
    buf.begin_node(arena.insert(()), true);
    paint_on(&mut buf, dialog)?;
    buf.begin_node(arena.insert(()), true);
    let style = buf.cells[0].style;
    buf.fill(&style, Rect::new(3, 1, 1, 1), ' ')?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    assert_eq!(buf.cells[12].ch, ' ');
    assert!(!buf.borders.contains_key(&12));
    assert!(buf.borders[&13].junction.unwrap().overlay_fills);
    for i in [19, 20, 24, 25] {
        assert_eq!(buf.cells[i].ch, ' ');
        assert!(buf.borders.get(&i).is_none_or(|set| set.junction.is_none()));
    }
    Ok(())
}

#[test]
fn picture_rim_continues_across_the_ends_of_a_shared_divider() -> Result<()> {
    let mut buf = picture()?;
    let before = buf.clone();
    paint_on(&mut buf, |render| {
        let a = Rect::new(0, 0, 5, 5);
        let b = Rect::new(4, 0, 5, 5);
        let left = render.frame_outline(a, [None; 4], 128, [false, true]);
        let right = render.frame_outline(b, [None; 4], 128, [true, false]);
        render.fill("west", a, ' ')?;
        box_strokes(render, left, a, LINE);
        render.fill("east", b, ' ')?;
        box_strokes(render, right, b, LINE);
        Ok(())
    })?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    let west = Some(Color::Red.outside());
    let east = Some(Color::Blue.outside());
    for (i, fills) in [
        (4, [None, None, east, west]),
        (40, [west, east, None, None]),
    ] {
        let tee = buf.borders[&i].junction.unwrap();
        assert!(tee.overlay_fills && tee.layer == Layer::Above);
        assert_eq!(tee.fills, fills);
        assert_eq!(buf.cells[i], before.cells[i]);
    }
    assert!(!buf.borders[&13].junction.unwrap().overlay_fills);
    assert_eq!(buf.cells[13].ch, ' ');
    Ok(())
}

#[test]
fn modal_edges_keep_backdrop_letters_only_on_the_horizontal_rim() -> Result<()> {
    let mut buf = paint(|render| render.fill("under", Rect::new(0, 0, 9, 5), 'q'))?;
    let mut arena = NodeArena::new();
    buf.begin_node(arena.insert(()), true);
    paint_on(&mut buf, dialog)?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    for index in 11..=15 {
        for edge in [index, index + 18] {
            assert_eq!(buf.cells[edge].ch, 'q');
            let j = buf.borders[&edge].junction.expect("text overlay");
            assert_eq!(j.gap, Some(Color::Green.outside()));
            assert!(j.overlay_fills && j.layer == Layer::Above);
        }
    }
    for cell in &buf.cells[20..=24] {
        assert_eq!(cell.ch, ' ');
    }
    Ok(())
}

#[test]
fn text_overlay_requires_a_dialog_a_negotiated_gap_and_room_for_it() -> Result<()> {
    let original = paint(|r| r.fill("under", Rect::new(0, 0, 9, 5), 'q'))?;
    let mut arena = NodeArena::new();
    let mut ordinary = original.clone();
    paint_on(&mut ordinary, dialog)?;
    ordinary.compose_borders(FrameFeatures::default(), |_, _| false);
    assert_eq!(ordinary.cells[13].ch, ' ');
    let mut scene = original;
    scene.begin_node(arena.insert(()), true);
    paint_on(&mut scene, dialog)?;
    for features in [
        FrameFeatures {
            overlay_gap: false,
            ..Default::default()
        },
        FrameFeatures {
            overlay_fills: false,
            ..Default::default()
        },
        FrameFeatures {
            color: false,
            ..Default::default()
        },
        FrameFeatures {
            pitch: Some((17, 11)),
            ..Default::default()
        },
    ] {
        let mut buf = scene.clone();
        buf.compose_borders(features, |_, _| false);
        assert_eq!(buf.cells[13].ch, ' ');
        assert!(buf.borders[&13].junction.is_none());
    }
    Ok(())
}

#[test]
fn modal_retains_complete_graphemes_and_drops_spans_cut_by_a_corner_or_later_writer() -> Result<()>
{
    let mut arena = NodeArena::new();
    let mut scene = paint(|r| {
        r.text("under", Line::new(2, 1, 5), "界e\u{301}界")?;
        r.text("under", Line::new(1, 3, 7), "界abc界")?;
        r.text("under", Line::new(1, 2, 2), "界")?;
        Ok(())
    })?;
    let original = scene.clone();
    scene.begin_node(arena.insert(()), true);
    paint_on(&mut scene, dialog)?;
    let mut visible = scene.clone();
    visible.compose_borders(FrameFeatures::default(), |_, _| false);
    for i in 11..=15 {
        assert_eq!(visible.cells[i], original.cells[i]);
        let j = visible.borders[&i].junction.unwrap();
        assert!(j.gap.is_some());
        assert_eq!(j.radius > 0, i == 11 || i == 15);
    }
    for i in [19, 20, 28, 29, 33, 34] {
        assert!(!visible.cells[i].continuation);
        assert_eq!(visible.cells[i].rendered_text(), " ");
    }
    for ch in [' ', 'x'] {
        let mut covered = scene.clone();
        covered.begin_node(arena.insert(()), true);
        paint_on(&mut covered, |r| r.fill("west", Rect::new(3, 1, 1, 1), ch))?;
        covered.compose_borders(FrameFeatures::default(), |_, _| false);
        assert_eq!(covered.cells[11].ch, ' ');
        assert_eq!(covered.cells[12].ch, ch);
        if ch == ' ' {
            assert!(covered.borders[&11].junction.is_none());
            assert_eq!(covered.cells[13], original.cells[13]);
        } else {
            // An open stroke would touch the new letter at its end.
            assert!(!covered.borders.contains_key(&11));
            assert!(!covered.borders.contains_key(&13));
        }
    }
    Ok(())
}

#[test]
fn a_shared_bar_without_a_stem_cannot_restore_half_a_wide_letter() -> Result<()> {
    let mut arena = NodeArena::new();
    let mut buf = paint(|r| {
        r.text("under", Line::new(2, 0, 3), "a界")?;
        r.text("under", Line::new(4, 4, 3), "界b")
    })?;
    buf.begin_node(arena.insert(()), true);
    paint_on(&mut buf, |r| {
        let left = Rect::new(0, 0, 5, 5);
        let right = Rect::new(4, 0, 5, 5);
        let a = r.frame_outline(left, [None; 4], 128, [false, true]);
        let b = r.frame_outline(right, [None; 4], 128, [true, false]);
        for (style, rect, outline) in [("west", left, a), ("east", right, b)] {
            r.fill(style, rect, ' ')?;
            for side in [Side::Top, Side::Bottom] {
                r.edge(outline, side, rect.tl.x..rect.right(), LINE);
            }
        }
        Ok(())
    })?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    buf.validate_canonical()?;
    for i in [3, 4, 40, 41] {
        assert_eq!(buf.cells[i].ch, ' ');
    }
    assert_eq!(buf.cells[2].ch, 'a');
    assert_eq!(buf.cells[42].ch, 'b');
    Ok(())
}

fn animated_tee() -> Result<TermBuf> {
    let mut arena = NodeArena::new();
    let mut buf = paint(|r| r.fill("blink", Rect::new(0, 0, 9, 5), 'W'))?;
    buf.begin_node(arena.insert(()), true);
    paint_on(&mut buf, |r| {
        let left = Rect::new(0, 0, 5, 5);
        let right = Rect::new(4, 0, 5, 5);
        let a = r.frame_outline(left, [None; 4], 128, [false, true]);
        let b = r.frame_outline(right, [None; 4], 128, [true, false]);
        for (style, rect, outline) in [("west", left, a), ("east", right, b)] {
            r.fill(style, rect, ' ')?;
            box_strokes(r, outline, rect, LINE);
        }
        Ok(())
    })?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    Ok(buf)
}

#[test]
fn capture_round_trips_the_gap_at_the_tee_and_omits_it_on_the_stem() -> Result<()> {
    let capture = animated_tee()?.capture();
    let json = serde_json::to_value(&capture).unwrap();
    let junction = |row| {
        let index = capture
            .borders
            .iter()
            .position(|b| b.x == 4 && b.y == row)
            .unwrap();
        &json["borders"][index]["junction"]
    };
    assert!(junction(0).get("gap").is_some());
    assert!(junction(1).is_object() && junction(1).get("gap").is_none());
    assert_eq!(
        serde_json::from_value::<ScreenCapture>(json).unwrap(),
        capture
    );
    Ok(())
}

#[test]
fn overlay_gap_tracks_animated_text_across_a_shared_tee() -> Result<()> {
    let mut buf = animated_tee()?;
    let start = Instant::now();
    for (ms, color) in [(0, Color::Red), (100, Color::Yellow)] {
        buf.apply_motion(&MotionClocks {
            now: start + Duration::from_millis(ms),
            ..MotionClocks::at(start)
        });
        for i in [3, 4, 5, 39, 40, 41] {
            let j = buf.borders[&i].junction.unwrap();
            assert_eq!(j.gap, Some(color.outside()));
            assert_eq!(buf.cells[i].ch, 'W');
            assert_eq!(buf.cells[i].style.bg, color);
        }
        assert_eq!(buf.cells[13].ch, ' ');
        assert_eq!(buf.borders[&13].junction.unwrap().gap, None);
    }
    Ok(())
}
