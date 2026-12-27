//! Dedicated frame cells, shared columns and their fallback geometry.

use std::time::{Duration, Instant};

use itty_protocol::Placement;

use super::{FrameFeatures, TermBuf};
use crate::{
    error::Result,
    geom::{Line, Point, Rect, Size},
    render::{EdgeStroke, Outline, Pattern, Render, Side},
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
    let mut buf = TermBuf::new(
        Size::new(9, 5),
        ' ',
        ResolvedStyle {
            fg: Color::White,
            bg: Color::Black,
            attrs: Default::default(),
        },
    )?;
    let mut manager = StyleManager::new();
    let area = buf.rect();
    let mut render = Render::new(&styles, &mut manager, &mut buf, area, Point::ZERO);
    body(&mut render)?;
    Ok(buf)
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
