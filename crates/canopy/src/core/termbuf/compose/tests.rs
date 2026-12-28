//! A single junction per cell after resolving surfaces, tracks and backdrop
//! spans.

use std::time::{Duration, Instant};

use itty_protocol::{Color as Ink, Junction, Layer, Outside, Style};

use super::{FrameFeatures, TermBuf};
use crate::{
    backend::crossterm::CrosstermRender,
    core::{id::NodeArena, termbuf::MotionStyle},
    error::Result,
    geom::{Line, Point, Rect, Size},
    render::{
        EdgeRole, EdgeStroke, GraphicId, GraphicPlacement, Outline, Pattern, Render, RenderBackend,
        ScreenCapture, Side,
    },
    style::{
        Animation, AttrSet, Color, GradientSpec, GradientStop, MotionClocks, Paint, ResolvedStyle,
        StyleManager, StyleMap,
    },
};

const LINE: EdgeStroke<'static> = EdgeStroke {
    style: "line",
    width: 24,
    pattern: Pattern::Solid,
    role: EdgeRole::Frame,
};

fn paint(body: impl FnOnce(&mut Render<'_>) -> Result<()>) -> Result<TermBuf> {
    sized(5, body)
}

fn sized(height: u32, body: impl FnOnce(&mut Render<'_>) -> Result<()>) -> Result<TermBuf> {
    let mut buf = TermBuf::new(
        Size::new(9, height),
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
        .bg("panel", Color::Magenta)
        .fg("modal", Color::Cyan)
        .fg("thumb", Color::DarkYellow)
        .fg("line", Color::White)
        .fg("focus", Color::Yellow)
        .fg("flash", blink.clone())
        .bg("flash", Color::Green)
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
    render.frame_ground(outline, [true; 4], Some("blink"), false);
    render.fill("blink", Rect::new(3, 2, 3, 1), ' ')?;
    box_strokes(render, outline, rect, LINE);
    render.edge(
        outline,
        Side::Right,
        2..3,
        EdgeStroke {
            style: "blink",
            role: EdgeRole::Thumb,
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
            let j = buf.borders[&index];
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
fn a_new_image_revision_behind_the_same_rim_needs_no_rule_repairs() -> Result<()> {
    let mut first = picture()?;
    paint_on(&mut first, dialog)?;
    first.compose_borders(FrameFeatures::default(), |_, _| false);
    let mut next = first.clone();
    let mut replacement = first.graphics()[0].clone();
    replacement.revision += 1;
    replacement.rgba = vec![24, 32, 56, 255].into();
    next.register_graphic(replacement);
    let mut backend = CrosstermRender::capturing();
    next.emit_diff(&first, &mut backend)?;
    RenderBackend::flush(&mut backend)?;
    assert!(backend.capture().bytes.is_empty());
    Ok(())
}

#[test]
fn monochrome_clears_picture_cells_and_uses_terminal_colors() -> Result<()> {
    let mut buf = picture()?;
    paint_on(&mut buf, dialog)?;
    buf.compose_borders(
        FrameFeatures {
            color: false,
            pitch: None,
        },
        |_, _| false,
    );
    assert_eq!(buf.borders.len(), 12);
    for (&index, rule) in &buf.borders {
        assert_eq!(buf.cells[index].ch, ' ');
        assert_eq!(rule.color, Ink::Foreground);
        assert_eq!(rule.gap, None);
        assert!(
            rule.fills
                .iter()
                .flatten()
                .all(|fill| *fill == Outside::Default)
        );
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
    assert!(buf.borders[&13].overlay_fills);
    for i in [19, 20, 24, 25] {
        assert_eq!(buf.cells[i].ch, ' ');
        if let Some(rule) = buf.borders.get(&i) {
            assert_eq!(rule.gap, None);
        }
    }
    Ok(())
}

#[test]
fn picture_rim_continues_across_the_ends_of_a_shared_divider() -> Result<()> {
    let mut buf = picture()?;
    let before = buf.clone();
    paint_on(&mut buf, |render| {
        pair(render, 5, [0, 1], None)?;
        Ok(())
    })?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    let west = Some(Color::Red.outside());
    let east = Some(Color::Blue.outside());
    for (i, fills) in [
        (4, [None, None, east, west]),
        (40, [west, east, None, None]),
    ] {
        let tee = buf.borders[&i];
        assert!(tee.overlay_fills && tee.layer == Layer::Above);
        assert_eq!(tee.fills, fills);
        assert_eq!(buf.cells[i], before.cells[i]);
    }
    assert_eq!(buf.borders[&13].fills, [west, east, east, west]);
    assert_eq!(buf.cells[13].ch, ' ');
    Ok(())
}

#[test]
fn edges_keep_backdrop_letters_only_on_the_horizontal_rim() -> Result<()> {
    for overlay in [false, true] {
        let mut arena = NodeArena::new();
        let mut buf = paint(|render| render.fill("under", Rect::new(0, 0, 9, 5), 'q'))?;
        buf.begin_node(arena.insert(()), overlay);
        paint_on(&mut buf, dialog)?;
        buf.compose_borders(FrameFeatures::default(), |_, _| false);
        check_letters_on_the_rim(&buf);
    }
    Ok(())
}

/// Check a dialog over a field of letters.
fn check_letters_on_the_rim(buf: &TermBuf) {
    for index in 11..=15 {
        for edge in [index, index + 18] {
            assert_eq!(buf.cells[edge].ch, 'q');
            let j = buf.borders[&edge];
            assert_eq!(j.gap, Some(Color::Green.outside()));
            assert!(j.overlay_fills && j.layer == Layer::Above);
        }
    }
    for cell in &buf.cells[20..=24] {
        assert_eq!(cell.ch, ' ');
    }
    let bottom = buf.borders[&31];
    assert_eq!(
        (bottom.arms, bottom.x, bottom.y, bottom.width),
        (768, 128, 59, 24)
    );
    assert_eq!(bottom.fills[0], bottom.fills[1]);
    assert!(bottom.fills[0].is_some());
    assert_eq!(&bottom.fills[2..], &[None, None]);
}

#[test]
fn horizontal_overlay_thumb_leaves_text_clear_at_both_ends() -> Result<()> {
    check_thumb_clearance(true)
}

#[test]
fn horizontal_thumb_over_other_content_leaves_text_clear_at_both_ends() -> Result<()> {
    check_thumb_clearance(false)
}

/// Check the thumbs of a box over text at several pitches.
fn check_thumb_clearance(overlay: bool) -> Result<()> {
    use itty_protocol::{Features, band_start, band_thickness};
    for (w, h) in [(17, 37), (16, 39), (9, 18), (8, 16)] {
        for cut in [0..256, 0..128, 128..256] {
            let mut buf = paint(|r| r.fill("under", Rect::new(0, 0, 9, 5), 'M'))?;
            buf.set_border_features(Some(Features::ALL));
            let mut arena = NodeArena::new();
            buf.begin_node(arena.insert(()), overlay);
            paint_on(&mut buf, |r| {
                let box_id = panel(r, Rect::new(1, 1, 7, 3), LINE)?;
                for side in [Side::Top, Side::Bottom] {
                    r.edge_span(
                        box_id,
                        side,
                        4..5,
                        EdgeStroke {
                            role: EdgeRole::Thumb,
                            width: 128,
                            style: "thumb",
                            ..LINE
                        },
                        cut.clone(),
                    );
                }
                Ok(())
            })?;
            buf.compose_borders(
                FrameFeatures {
                    pitch: Some((w, h)),
                    ..Default::default()
                },
                |_, _| false,
            );
            let h = i32::from(h);
            for (i, top) in [(13, true), (31, false)] {
                let rail = buf.borders[&(i - 1)];
                let thumb = buf.borders[&i];
                for index in i - 1..=i + 1 {
                    assert_eq!(buf.cells[index].ch, 'M');
                    assert!(buf.borders[&index].gap.is_some());
                }
                let extent = |j: Junction| {
                    let t = band_thickness(i32::from(w), j.width, j.style);
                    let start = band_start(h, t, j.y).unwrap();
                    let inner = if top { h - start - t } else { start };
                    assert!(inner > 0);
                    (inner + t, t)
                };
                let (edge, gap) = extent(rail);
                let (end, thickness) = extent(thumb);
                assert!(thickness > gap);
                assert!(
                    end < edge + gap,
                    "{w}×{h}, top={top}, thumb ends at {end}, text begins at {}",
                    edge + gap
                );
                if cut != (0..256) {
                    let rest = thumb.span.unwrap();
                    assert_eq!((rest.position, rest.width), (rail.y, rail.width));
                }
            }
        }
    }
    Ok(())
}

#[test]
fn moving_overlay_thumb_keeps_its_cut_across_a_pane_divider() -> Result<()> {
    for cut in [0..15, 0..128, 117..256, 245..256] {
        let mut buf = sized(7, |r| pair(r, 7, [0, 1], Some(1)).map(|_| ()))?;
        buf.set_border_features(Some(itty_protocol::Features::ALL));
        let mut arena = NodeArena::new();
        buf.begin_node(arena.insert(()), true);
        paint_on(&mut buf, |r| {
            let id = panel(r, Rect::new(1, 2, 7, 3), LINE)?;
            r.edge_span(
                id,
                Side::Bottom,
                4..5,
                EdgeStroke {
                    role: EdgeRole::Thumb,
                    width: 128,
                    style: "thumb",
                    ..LINE
                },
                cut.clone(),
            );
            Ok(())
        })?;
        buf.compose_borders(FrameFeatures::default(), |_, _| false);
        let edge = buf.borders[&40];
        assert_eq!(edge.span.map(|s| s.start..s.end), Some(cut));
        assert_eq!(edge.arms, 2816);
        assert_eq!(buf.borders[&22].arms, 1792);
        check_rules(&buf)?;
    }
    Ok(())
}

#[test]
fn text_behind_a_rule_requires_color_and_room_for_the_gap() -> Result<()> {
    let mut arena = NodeArena::new();
    let mut scene = paint(|r| r.fill("under", Rect::new(0, 0, 9, 5), 'q'))?;
    scene.begin_node(arena.insert(()), true);
    paint_on(&mut scene, dialog)?;
    for features in [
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
        assert_eq!(buf.borders[&13].gap, None);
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
        let j = visible.borders[&i];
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
            assert!(
                covered
                    .borders
                    .get(&11)
                    .is_none_or(|node| node.gap.is_none())
            );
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
fn a_masked_bar_cannot_retain_only_half_of_a_wide_letter() -> Result<()> {
    let mut arena = NodeArena::new();
    let mut buf = paint(|r| {
        r.text("under", Line::new(2, 0, 3), "a界")?;
        r.text("under", Line::new(4, 4, 3), "界b")
    })?;
    buf.begin_node(arena.insert(()), true);
    paint_on(&mut buf, |r| {
        let rect = Rect::new(0, 0, 9, 5);
        let outline = panel(r, rect, LINE)?;
        for side in [Side::Top, Side::Bottom] {
            r.mask_edge(outline, side, 4);
        }
        Ok(())
    })?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    buf.validate_canonical()?;
    for i in [3, 4, 40, 41] {
        assert_eq!(buf.cells[i].ch, ' ');
        assert!(!buf.cells[i].continuation);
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
        pair(r, 5, [0, 1], None)?;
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
            let j = buf.borders[&i];
            assert_eq!(j.gap, Some(color.outside()));
            assert_eq!(buf.cells[i].ch, 'W');
            assert_eq!(buf.cells[i].style.bg, color);
        }
        assert_eq!(buf.cells[13].ch, ' ');
        assert_eq!(buf.borders[&13].gap, None);
    }
    Ok(())
}

/// Two frames with one common column. Declare both grounds before any writes.
fn pair(
    r: &mut Render<'_>,
    height: u32,
    order: [usize; 2],
    focus: Option<usize>,
) -> Result<[Outline; 2]> {
    let rects = [Rect::new(0, 0, 5, height), Rect::new(4, 0, 5, height)];
    let outlines = [
        r.frame_outline(rects[0], [Some(96); 4], 128, [false, true]),
        r.frame_outline(rects[1], [Some(96); 4], 128, [true, false]),
    ];
    let grounds = ["west", "east"];
    for pane in order {
        r.frame_ground(
            outlines[pane],
            [true; 4],
            Some(grounds[pane]),
            focus == Some(pane),
        );
    }
    for pane in order {
        let rect = rects[pane];
        r.fill(
            grounds[pane],
            Rect::new(rect.tl.x + 1, 1, 3, height - 2),
            ' ',
        )?;
        let ink = EdgeStroke {
            style: ["line", "focus"][pane],
            ..LINE
        };
        box_strokes(r, outlines[pane], rect, ink);
    }
    Ok(outlines)
}

fn panel(r: &mut Render<'_>, rect: Rect, ink: EdgeStroke<'_>) -> Result<Outline> {
    let radii = if ink.pattern == Pattern::Solid {
        [Some(96); 4]
    } else {
        [None; 4]
    };
    let outline = r.frame_outline(rect, radii, 128, [false; 2]);
    r.frame_ground(outline, [true; 4], Some("panel"), false);
    let inner = Rect::new(rect.tl.x + 1, rect.tl.y + 1, rect.w - 2, rect.h - 2);
    r.fill("panel", inner, ' ')?;
    box_strokes(r, outline, rect, ink);
    Ok(outline)
}

#[test]
fn thumb_width_and_span_follow_receiver_capabilities() -> Result<()> {
    use itty_protocol::Features;
    for (wide, partial, width) in [(false, false, 64), (true, false, 128), (true, true, 128)] {
        let mut buf = paint(|_| Ok(()))?;
        buf.set_border_features(Some(Features {
            wide_junction: wide,
            junction_span: partial,
            ..Features::ALL
        }));
        paint_on(&mut buf, |r| {
            let outline = panel(r, Rect::new(1, 0, 7, 5), LINE)?;
            r.edge_span(
                outline,
                Side::Right,
                1..2,
                EdgeStroke {
                    role: EdgeRole::Thumb,
                    width: 128,
                    style: "thumb",
                    ..LINE
                },
                96..256,
            );
            Ok(())
        })?;
        buf.compose_borders(FrameFeatures::default(), |_, _| false);
        let j = buf.borders[&16];
        assert_eq!(j.width, width);
        assert_eq!(
            j.span.map(|s| (s.start, s.end, s.width)),
            partial.then_some((96, 256, 24))
        );
        assert_eq!(buf.borders[&25].width, 24);
    }
    Ok(())
}

#[test]
fn trace_distinguishes_the_modal_bar_from_a_pane_thumb_stem() -> Result<()> {
    use crate::{
        CanopyBuilder,
        render::Arms,
        runtime::{FrameContent, FrameId},
    };

    let mut arena = NodeArena::new();
    let columns = arena.insert(());
    let pane = arena.insert(());
    let help = arena.insert(());
    let mut buf = sized(7, |r| r.fill("under", Rect::new(0, 0, 9, 7), 'q'))?;
    buf.observe_frames(Some(Point::new(4, 2)), true);
    buf.begin_node(columns, false);
    paint_on(&mut buf, |r| {
        let [west, _] = pair(r, 7, [0, 1], Some(1))?;
        r.frame_target(west, pane);
        r.edge(
            west,
            Side::Right,
            2..3,
            EdgeStroke {
                role: EdgeRole::Thumb,
                width: 64,
                style: "thumb",
                ..LINE
            },
        );
        Ok(())
    })?;
    buf.begin_node(help, true);
    paint_on(&mut buf, |r| {
        panel(r, Rect::new(2, 2, 5, 3), LINE)?;
        Ok(())
    })?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    let session = CanopyBuilder::new().build()?.frame_session();
    let cell = buf.finish_trace(FrameId(7), session, Some(help)).unwrap();
    assert_eq!(cell.rule.unwrap().directions(), Some(Arms::LEFT_RIGHT_UP));
    assert_eq!(cell.panel, Some(help));
    assert_eq!(
        (cell.bar, cell.bar_role),
        (Some(help), Some(EdgeRole::Frame))
    );
    assert_eq!(
        (cell.stem, cell.stem_role),
        (Some(pane), Some(EdgeRole::Thumb))
    );
    assert_eq!(cell.under, FrameContent::Text);
    assert_eq!(cell.content, FrameContent::Blank);
    assert_eq!(cell.clearance, Some(128));
    assert_eq!(cell.gap, 0);
    assert_eq!(cell.horizontal.unwrap().thickness, 2);
    assert_eq!(cell.vertical.unwrap().thickness, 2);
    assert!(buf.observations().is_some());
    Ok(())
}

#[test]
fn trace_reports_the_exterior_text_gap_or_why_a_rule_is_missing() -> Result<()> {
    use crate::{
        CanopyBuilder,
        runtime::{FrameContent, FrameId},
    };

    let mut arena = NodeArena::new();
    let mut session = CanopyBuilder::new().build()?.frame_session();
    for (pitch, mask, reason) in [
        ((17, 37), false, None),
        ((17, 3), false, Some("unsafe_horizontal_pitch")),
        ((17, 37), true, Some("masked_top")),
    ] {
        let mut buf = paint(|r| r.fill("under", Rect::new(0, 0, 9, 5), 'q'))?;
        buf.observe_frames(Some(Point::new(4, 1)), false);
        buf.begin_node(arena.insert(()), true);
        paint_on(&mut buf, |r| {
            let outline = panel(r, Rect::new(2, 1, 5, 3), LINE)?;
            if mask {
                r.mask_edge(outline, Side::Top, 4);
            }
            Ok(())
        })?;
        session.pitch = Some(pitch);
        buf.compose_borders(
            FrameFeatures {
                pitch: Some(pitch),
                color: true,
            },
            |_, _| false,
        );
        let cell = buf.finish_trace(FrameId(1), session, None).unwrap();
        assert!(buf.observations().is_none());
        assert_eq!(cell.under, FrameContent::Text);
        if let Some(reason) = reason {
            assert!(cell.omissions.iter().any(|s| s == reason), "{cell:?}");
            assert!(cell.rule.is_none());
            assert_eq!(cell.gap, 0);
        } else {
            assert!(cell.rule.unwrap().gap.is_some());
            assert_eq!(cell.gap, 2);
            assert_eq!(cell.content, FrameContent::Text);
            assert_eq!(cell.text, "q");
        }
    }
    Ok(())
}

#[test]
fn trace_explains_a_clipped_edge_without_claiming_the_hidden_pane() -> Result<()> {
    use crate::{CanopyBuilder, runtime::FrameId};

    let mut buf = paint(|_| Ok(()))?;
    buf.observe_frames(Some(Point::new(6, 0)), false);
    let mut arena = NodeArena::new();
    buf.begin_node(arena.insert(()), false);
    let styles = StyleMap::new();
    let mut manager = StyleManager::new();
    let mut render = Render::new(
        &styles,
        &mut manager,
        &mut buf,
        Rect::new(0, 0, 4, 3),
        Point::new(2, 0),
    );
    panel(&mut render, Rect::new(0, 0, 7, 3), LINE)?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    let session = CanopyBuilder::new().build()?.frame_session();
    let cell = buf.finish_trace(FrameId(1), session, None).unwrap();
    assert_eq!(cell.omissions, ["clipped_top"]);
    assert!(cell.rule.is_none());
    assert!(cell.panel.is_none());
    Ok(())
}

#[test]
fn trace_keeps_glyph_decorations_distinct_from_text_and_overwriting_tabs() -> Result<()> {
    use crate::{
        CanopyBuilder,
        layout::FrameMode,
        render::Arms,
        runtime::{FrameContent, FrameId},
    };
    let session = CanopyBuilder::new().build()?.frame_session();
    let mut arena = NodeArena::new();
    let owner = arena.insert(());
    let mut buf = paint(|_| Ok(()))?;
    buf.observe_frames(Some(Point::new(2, 1)), false);
    buf.begin_node(owner, false);
    paint_on(&mut buf, |r| {
        let row = Rect::new(0, 1, 9, 1);
        r.frame_panel(Rect::new(0, 1, 9, 3), FrameMode::Glyphs);
        r.fill("line", row, '─')?;
        r.frame_glyphs(row, Arms::LEFT_RIGHT, EdgeRole::Frame);
        r.fill("line", Rect::new(2, 1, 3, 1), ' ')?;
        let text = Rect::new(3, 1, 1, 1);
        r.fill("line", text, 'A')?;
        r.frame_caption(text, Some(Rect::new(2, 1, 3, 1)), "inline", "inline");
        r.fill("line", Rect::new(1, 2, 1, 1), '─')
    })?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    let cell = buf.finish_trace(FrameId(1), session, None).unwrap();
    assert!(cell.local_fallback);
    assert_eq!(cell.mode, FrameMode::Glyphs);
    assert_eq!(cell.panel, Some(owner));
    assert_eq!(cell.content, FrameContent::Blank);
    assert!(cell.bar.is_none());
    assert_eq!(cell.caption.unwrap().tab, Some(Rect::new(2, 1, 3, 1)));
    let content = |point| {
        cell.neighbors
            .iter()
            .find(|n| n.point == point)
            .unwrap()
            .content
    };
    assert_eq!(content(Point::new(1, 1)), FrameContent::Glyph);
    assert_eq!(content(Point::new(3, 1)), FrameContent::Caption);
    assert_eq!(content(Point::new(1, 2)), FrameContent::Text);
    Ok(())
}

#[test]
fn a_blank_panel_row_uses_one_style_from_edge_to_edge() -> Result<()> {
    let mut buf = paint(|r| panel(r, Rect::new(0, 0, 9, 5), LINE).map(|_| ()))?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    let row = buf.row(2);
    assert_eq!(row[1].style.bg, Color::Magenta);
    assert!(row.iter().all(|cell| cell.style == row[1].style));
    Ok(())
}

fn check_rules(buf: &TermBuf) -> Result<()> {
    buf.validate_canonical()?;
    for (&index, rule) in &buf.borders {
        assert!(rule.is_valid(), "invalid rule at {index}: {rule:?}");
        assert_eq!(rule.layer, Layer::Above);
        assert!(rule.overlay_fills);
    }
    Ok(())
}

fn arm(rule: Junction, index: usize) -> Ink {
    assert_ne!(rule.arms & (256 << index), 0);
    rule.arm_colors[index].unwrap_or(rule.color)
}

#[test]
fn pane_focus_chooses_the_stem_while_each_arm_keeps_its_ink() -> Result<()> {
    let outside = Some(Color::Green.outside());
    let west = Some(Color::Red.outside());
    let east = Some(Color::Blue.outside());
    for order in [[0, 1], [1, 0]] {
        for focus in [None, Some(0), Some(1)] {
            let mut buf = paint(|r| {
                r.fill("under", Rect::new(0, 0, 9, 5), ' ')?;
                pair(r, 5, order, focus)?;
                Ok(())
            })?;
            buf.compose_borders(FrameFeatures::default(), |_, _| false);
            check_rules(&buf)?;
            assert_eq!(buf.borders.len(), 27);
            let corner = buf.borders[&0];
            assert_eq!(
                (corner.arms, corner.radius, corner.x, corner.y),
                (2560, 96, 119, 197)
            );
            assert_eq!(corner.fills, [outside, outside, west, outside]);
            let owner = if focus == Some(0) {
                Color::White
            } else {
                Color::Yellow
            };
            for (index, arms, y, fills) in [
                (4, 2816, 197, [outside, outside, east, west]),
                (13, 3072, 128, [west, east, east, west]),
                (40, 1792, 59, [west, east, outside, outside]),
            ] {
                let rule = buf.borders[&index];
                assert_eq!((rule.arms, rule.x, rule.y, rule.width), (arms, 128, y, 24));
                assert_eq!(rule.fills, fills);
                assert_eq!(rule.color, owner.border_color());
                if arms != 3072 {
                    assert_eq!(arm(rule, 0), Color::White.border_color());
                    assert_eq!(arm(rule, 1), Color::Yellow.border_color());
                    assert_eq!(arm(rule, if index == 4 { 3 } else { 2 }), rule.color);
                }
            }
        }
    }
    Ok(())
}

#[test]
fn incomplete_shared_bars_fold_into_elbows_with_one_exterior_region() -> Result<()> {
    let outside = Some(Color::Green.outside());
    for (bar, top, bottom, inner, top_quadrant, bottom_quadrant) in [
        (0, 2304, 1280, Color::Red, 3, 0),
        (1, 2560, 1536, Color::Blue, 2, 1),
    ] {
        for peer_present in [true, false] {
            let mut buf = paint(|r| {
                r.fill("under", Rect::new(0, 0, 9, 5), ' ')?;
                let rects = [Rect::new(0, 0, 5, 5), Rect::new(4, 0, 5, 5)];
                let outlines = [
                    r.frame_outline(rects[0], [None; 4], 128, [false, true]),
                    r.frame_outline(rects[1], [None; 4], 128, [true, false]),
                ];
                for (pane, outline) in outlines.into_iter().enumerate() {
                    if pane == bar || peer_present {
                        r.frame_ground(
                            outline,
                            [pane == bar, pane == 0, pane == bar, pane == 1],
                            Some(["west", "east"][pane]),
                            false,
                        );
                    }
                }
                for (pane, outline) in outlines.into_iter().enumerate() {
                    if pane == bar || peer_present {
                        r.edge(outline, [Side::Right, Side::Left][pane], 0..5, LINE);
                    }
                }
                for side in [Side::Top, Side::Bottom] {
                    r.edge(outlines[bar], side, 0..9, LINE);
                }
                Ok(())
            })?;
            buf.compose_borders(FrameFeatures::default(), |_, _| false);
            check_rules(&buf)?;
            for (index, arms, quadrant) in [(4, top, top_quadrant), (40, bottom, bottom_quadrant)] {
                let mut fills = [outside; 4];
                fills[quadrant] = Some(inner.outside());
                let rule = buf.borders[&index];
                assert_eq!((rule.arms, rule.fills), (arms, fills));
            }
        }
    }
    Ok(())
}

#[test]
fn track_ink_precedence_is_independent_of_pane_ownership_and_declaration_order() -> Result<()> {
    let mut buf = paint(|r| {
        let [left, _] = pair(r, 5, [0, 1], Some(1))?;
        for (role, style, width, end) in [
            (EdgeRole::HeldThumb, "modal", 64, 2),
            (EdgeRole::Thumb, "thumb", 64, 3),
            (EdgeRole::Mark, "line", 40, 4),
            (EdgeRole::Track, "focus", 24, 4),
        ] {
            r.edge(
                left,
                Side::Right,
                1..end,
                EdgeStroke {
                    role,
                    style,
                    width,
                    ..LINE
                },
            );
        }
        Ok(())
    })?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    check_rules(&buf)?;
    let west = Some(Color::Red.outside());
    let east = Some(Color::Blue.outside());
    for (index, width, color) in [
        (13, 64, Color::Cyan),
        (22, 64, Color::DarkYellow),
        (31, 40, Color::White),
    ] {
        let rule = buf.borders[&index];
        assert_eq!((rule.arms, rule.x, rule.width), (3072, 128, width));
        assert_eq!(rule.fills, [west, east, east, west]);
        assert_eq!(rule.color, color.border_color());
    }
    Ok(())
}

#[test]
fn monochrome_track_and_mark_stay_distinct_from_a_thumb_of_the_same_pixel_width() -> Result<()> {
    let mut buf = paint(|r| {
        let [left, _] = pair(r, 5, [0, 1], Some(1))?;
        for (role, width, rows) in [
            (EdgeRole::Track, 24, 1..4),
            (EdgeRole::Mark, 40, 2..3),
            (EdgeRole::Thumb, 64, 3..4),
        ] {
            r.edge(
                left,
                Side::Right,
                rows,
                EdgeStroke {
                    role,
                    width,
                    ..LINE
                },
            );
        }
        Ok(())
    })?;
    // At four pixels per column all three bands are one pixel wide.
    buf.compose_borders(
        FrameFeatures {
            color: false,
            pitch: Some((4, 10)),
        },
        |_, _| false,
    );
    check_rules(&buf)?;
    for (index, style) in [
        (4, Style::Solid),
        (13, Style::Dashed),
        (22, Style::Dashed),
        (31, Style::Solid),
        (40, Style::Solid),
    ] {
        let rule = buf.borders[&index];
        assert_eq!(rule.color, Ink::Foreground);
        assert_eq!(rule.style, style);
    }
    Ok(())
}

#[test]
fn modal_closes_both_tees_over_a_moving_thumb_without_moving_the_bar() -> Result<()> {
    let west = Some(Color::Red.outside());
    let east = Some(Color::Blue.outside());
    let panel_bg = Some(Color::Magenta.outside());
    for thumb in [1..2, 1..3, 3..5, 4..6, 5..6] {
        let mut buf = sized(7, |r| {
            let [left, _] = pair(r, 7, [0, 1], Some(1))?;
            r.edge(
                left,
                Side::Right,
                thumb.clone(),
                EdgeStroke {
                    role: EdgeRole::Thumb,
                    width: 64,
                    style: "thumb",
                    ..LINE
                },
            );
            Ok(())
        })?;
        let mut arena = NodeArena::new();
        buf.begin_node(arena.insert(()), true);
        paint_on(&mut buf, |r| {
            panel(
                r,
                Rect::new(2, 2, 5, 3),
                EdgeStroke {
                    style: "modal",
                    ..LINE
                },
            )?;
            Ok(())
        })?;
        buf.compose_borders(FrameFeatures::default(), |_, _| false);
        check_rules(&buf)?;
        for (row, arms, stem, y, fills) in [
            (2, 1792, 2, 197, [west, east, panel_bg, panel_bg]),
            (4, 2816, 3, 59, [panel_bg, panel_bg, east, west]),
        ] {
            let index = row * 9 + 4;
            let rule = buf.borders[&index];
            assert_eq!((rule.arms, rule.x, rule.y, rule.width), (arms, 128, y, 24));
            assert_eq!(rule.fills, fills);
            assert_eq!(rule.color, Color::Cyan.border_color());
            assert_eq!(arm(rule, 0), rule.color);
            assert_eq!(arm(rule, 1), rule.color);
            let color = if thumb.contains(&(row as u32)) {
                Color::DarkYellow
            } else {
                Color::Yellow
            };
            assert_eq!(arm(rule, stem), color.border_color());
            assert_eq!(rule.gap, None);
            for adjacent in [index - 1, index + 1] {
                let bar = buf.borders[&adjacent];
                assert_eq!((bar.arms, bar.width, bar.y), (768, rule.width, rule.y));
            }
        }
        assert!(!buf.borders.contains_key(&31));
        for row in [1, 5] {
            let stem = buf.borders[&(9 * row + 4)];
            let width = if thumb.contains(&(row as u32)) {
                64
            } else {
                24
            };
            assert_eq!((stem.arms, stem.x, stem.width), (3072, 128, width));
        }
    }
    Ok(())
}

#[test]
fn modal_sides_and_corners_use_the_exterior_pane_even_when_the_other_has_focus() -> Result<()> {
    let west = Some(Color::Red.outside());
    let east = Some(Color::Blue.outside());
    let inside = Some(Color::Magenta.outside());
    for focus in [0, 1] {
        for (left, x, outside, fills) in [
            (4, 119, west, [west, inside, inside, west]),
            (1, 137, east, [inside, east, east, inside]),
        ] {
            let mut buf = paint(|r| {
                pair(r, 5, [0, 1], Some(focus))?;
                Ok(())
            })?;
            let mut arena = NodeArena::new();
            buf.begin_node(arena.insert(()), true);
            paint_on(&mut buf, |r| {
                panel(r, Rect::new(left, 1, 4, 3), LINE)?;
                Ok(())
            })?;
            buf.compose_borders(FrameFeatures::default(), |_, _| false);
            check_rules(&buf)?;
            let rule = buf.borders[&22];
            assert_eq!((rule.arms, rule.x, rule.y), (3072, x, 128));
            assert_eq!(rule.fills, fills);
            for index in [13, 31] {
                let corner = buf.borders[&index];
                assert_eq!(corner.radius, 96);
                assert_eq!(
                    corner
                        .fills
                        .iter()
                        .filter(|&&color| color == outside)
                        .count(),
                    3
                );
                assert_eq!(
                    corner
                        .fills
                        .iter()
                        .filter(|&&color| color == inside)
                        .count(),
                    1
                );
            }
        }
    }
    Ok(())
}

#[test]
fn nested_vertical_sides_continue_the_lower_horizontal_line_on_both_sides() -> Result<()> {
    let mut arena = NodeArena::new();
    let mut buf = paint(|r| r.fill("under", Rect::new(0, 0, 9, 5), ' '))?;
    buf.begin_node(arena.insert(()), true);
    paint_on(&mut buf, |r| {
        let outline = r.frame_outline(Rect::new(0, 2, 9, 3), [None; 4], 128, [false; 2]);
        r.frame_ground(outline, [true, false, false, false], Some("west"), false);
        r.edge(outline, Side::Top, 0..9, LINE);
        Ok(())
    })?;
    buf.begin_node(arena.insert(()), true);
    paint_on(&mut buf, |r| {
        panel(
            r,
            Rect::new(2, 1, 5, 3),
            EdgeStroke {
                style: "modal",
                ..LINE
            },
        )?;
        Ok(())
    })?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    check_rules(&buf)?;
    let outside = Some(Color::Green.outside());
    let below = Some(Color::Red.outside());
    let inside = Some(Color::Magenta.outside());
    for (index, arms, x, stem, fills) in [
        (20, 3328, 119, 0, [outside, inside, inside, below]),
        (24, 3584, 137, 1, [inside, outside, below, inside]),
    ] {
        let rule = buf.borders[&index];
        assert_eq!((rule.arms, rule.x, rule.y), (arms, x, 197));
        assert_eq!(rule.fills, fills);
        assert_eq!(arm(rule, stem), Color::White.border_color());
        assert_eq!(rule.color, Color::Cyan.border_color());
    }
    Ok(())
}

#[test]
fn decorated_tees_keep_the_track_and_both_pane_grounds() -> Result<()> {
    let west = Some(Color::Red.outside());
    let east = Some(Color::Blue.outside());
    let inside = Some(Color::Magenta.outside());
    for (pattern, style) in [
        (Pattern::Dotted, Style::Dotted),
        (Pattern::Dashed, Style::Dashed),
        (Pattern::Double, Style::Double),
    ] {
        let mut buf = paint(|r| pair(r, 5, [1, 0], Some(1)).map(|_| ()))?;
        buf.set_border_features(Some(itty_protocol::Features::ALL));
        let mut arena = NodeArena::new();
        buf.begin_node(arena.insert(()), true);
        paint_on(&mut buf, |r| {
            let id = panel(r, Rect::new(2, 1, 5, 3), EdgeStroke { pattern, ..LINE })?;
            r.edge_span(
                id,
                Side::Bottom,
                4..5,
                EdgeStroke {
                    role: EdgeRole::Thumb,
                    width: 128,
                    style: "thumb",
                    ..LINE
                },
                0..120,
            );
            Ok(())
        })?;
        buf.compose_borders(FrameFeatures::default(), |_, _| false);
        check_rules(&buf)?;
        let top = buf.borders[&13];
        assert_eq!((top.arms, top.style), (1792, style));
        assert_eq!(top.fills, [west, east, inside, inside]);
        let bottom = buf.borders[&31];
        assert_eq!((bottom.arms, bottom.width), (2816, 128));
        assert_eq!(bottom.fills, [inside, inside, east, west]);
        let rest = bottom.span.unwrap();
        assert_eq!((rest.start, rest.end, rest.style), (0, 120, style));
        assert_eq!(rest.position, buf.borders[&30].y);
    }
    Ok(())
}

#[test]
fn patterned_bars_without_stem_support_use_the_divider_owners_ground() -> Result<()> {
    for (pattern, style) in [
        (Pattern::Dotted, Style::Dotted),
        (Pattern::Dashed, Style::Dashed),
        (Pattern::Double, Style::Double),
    ] {
        for focus in [0, 1] {
            let mut buf = paint(|r| {
                pair(r, 5, [1, 0], Some(focus))?;
                Ok(())
            })?;
            buf.set_border_features(Some(itty_protocol::Features {
                junction_stem: false,
                ..itty_protocol::Features::ALL
            }));
            let mut arena = NodeArena::new();
            buf.begin_node(arena.insert(()), true);
            paint_on(&mut buf, |r| {
                panel(r, Rect::new(2, 1, 5, 3), EdgeStroke { pattern, ..LINE })?;
                Ok(())
            })?;
            buf.compose_borders(FrameFeatures::default(), |_, _| false);
            check_rules(&buf)?;
            let inside = Some(Color::Magenta.outside());
            let owner = Some([Color::Red, Color::Blue][focus].outside());
            for (index, fills) in [
                (13, [owner, owner, inside, inside]),
                (31, [inside, inside, owner, owner]),
            ] {
                let rule = buf.borders[&index];
                assert_eq!((rule.arms, rule.style, rule.fills), (768, style, fills));
                assert_eq!(rule.gap, None);
            }
            for index in [11, 12, 13, 14, 15, 20, 24, 29, 30, 31, 32, 33] {
                let rule = buf.borders[&index];
                assert_eq!((rule.style, rule.radius), (style, 0));
                assert_eq!(rule.arms.count_ones(), 2);
            }
        }
    }
    Ok(())
}

#[test]
fn a_mask_removes_both_claims_and_cannot_leave_a_phantom_tee() -> Result<()> {
    let scene = paint(|r| {
        let [left, _] = pair(r, 5, [1, 0], Some(1))?;
        for row in [0, 1, 2] {
            r.mask_edge(left, Side::Right, row);
        }
        Ok(())
    })?;
    let mut base = scene.clone();
    base.compose_borders(FrameFeatures::default(), |_, _| false);
    assert_eq!(base.borders[&4].arms, 768);
    assert!(!base.borders.contains_key(&13));
    assert!(!base.borders.contains_key(&22));
    assert_eq!(base.borders[&31].arms, 3072);
    let mut buf = scene;
    let mut arena = NodeArena::new();
    buf.begin_node(arena.insert(()), true);
    paint_on(&mut buf, |r| {
        panel(r, Rect::new(2, 1, 5, 3), LINE)?;
        Ok(())
    })?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    check_rules(&buf)?;
    assert_eq!(buf.borders[&13].arms, 768);
    assert_eq!(buf.borders[&31].arms, 2816);
    Ok(())
}

#[test]
fn a_later_blank_reads_the_declared_ground_and_keeps_its_animation() -> Result<()> {
    let mut arena = NodeArena::new();
    let mut buf = paint(|r| r.fill("under", Rect::new(0, 0, 9, 5), 'q'))?;
    buf.begin_node(arena.insert(()), true);
    paint_on(&mut buf, dialog)?;
    // While the rim is pending its original glyph is still intact.
    assert_eq!(buf.cells[13].ch, 'q');
    buf.begin_node(arena.insert(()), true);
    paint_on(&mut buf, |r| r.blank(Rect::new(4, 1, 1, 1)))?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    assert!(!buf.borders.contains_key(&13));
    assert_eq!(buf.cells[13].ch, ' ');
    let start = Instant::now();
    for (ms, color) in [(0, Color::Red), (100, Color::Yellow)] {
        buf.apply_motion(&MotionClocks {
            now: start + Duration::from_millis(ms),
            ..MotionClocks::at(start)
        });
        assert_eq!(buf.cells[13].style.bg, color);
        assert_eq!(buf.cells[12].ch, 'q');
        assert_eq!(buf.borders[&12].fills[2], Some(color.outside()));
    }
    Ok(())
}

#[test]
fn descendants_keep_blank_rims_but_later_siblings_hide_them_even_with_spaces() -> Result<()> {
    let mut arena = NodeArena::new();
    let parent = arena.insert(());
    let child = arena.insert(());
    let sibling = arena.insert(());
    let mut scene = paint(|_| Ok(()))?;
    scene.begin_node(parent, false);
    paint_on(&mut scene, |r| {
        panel(r, Rect::new(0, 0, 9, 5), LINE)?;
        Ok(())
    })?;
    for (node, ch, survives) in [
        (parent, ' ', false),
        (child, ' ', true),
        (child, 'x', false),
        (sibling, ' ', false),
    ] {
        let mut buf = scene.clone();
        buf.begin_node(node, false);
        paint_on(&mut buf, |r| r.fill("east", Rect::new(4, 0, 1, 1), ch))?;
        buf.compose_borders(FrameFeatures::default(), |a, b| {
            a == b || (a == parent && b == child)
        });
        assert_eq!(buf.borders.contains_key(&4), survives);
        assert_eq!(buf.cells[4].ch, ch);
        if !survives {
            assert_eq!(buf.cells[4].style.bg, Color::Blue);
        }
        for index in [3, 5] {
            assert_eq!(buf.borders.contains_key(&index), ch == ' ');
        }
        assert!(buf.borders.contains_key(&2) && buf.borders.contains_key(&6));
    }
    Ok(())
}

#[test]
fn an_open_divider_stops_before_a_caption_and_a_wide_continuation() -> Result<()> {
    let mut buf = paint(|r| {
        r.fill("west", Rect::new(4, 0, 1, 1), 'x')?;
        r.text("east", Line::new(3, 4, 2), "界")?;
        let outline = r.frame_outline(Rect::new(4, 1, 1, 3), [None; 4], 128, [false, true]);
        r.frame_ground(outline, [false, true, false, false], None, false);
        r.edge(outline, Side::Right, 1..4, LINE);
        Ok(())
    })?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    check_rules(&buf)?;
    assert_eq!(buf.borders.keys().copied().collect::<Vec<_>>(), [22]);
    assert_eq!((buf.borders[&22].arms, buf.borders[&22].x), (3072, 128));
    Ok(())
}

#[test]
fn open_ends_can_meet_image_tiles_but_neither_column_of_an_icon() -> Result<()> {
    let mut scene = picture()?;
    for icons in [true, false] {
        let mut buf = scene.clone();
        if icons {
            buf.set_icon_text(Point::new(0, 2), 2, "ab");
            buf.set_icon_text(Point::new(7, 2), 2, "cd");
        }
        paint_on(&mut buf, |r| {
            let outline = r.frame_outline(Rect::new(2, 2, 5, 1), [None; 4], 128, [false; 2]);
            r.frame_ground(outline, [true, false, false, false], Some("panel"), false);
            r.edge(outline, Side::Top, 2..7, LINE);
            Ok(())
        })?;
        buf.compose_borders(FrameFeatures::default(), |_, _| false);
        check_rules(&buf)?;
        for index in [20, 24] {
            assert_eq!(buf.borders.contains_key(&index), !icons);
        }
        assert!(buf.borders.contains_key(&22));
    }
    // An opaque overwrite of only the second cell must retire the icon's
    // first placeholder too. The overwritten cell belongs to the later writer.
    scene.set_icon_text(Point::new(2, 1), 2, "ab");
    let mut arena = NodeArena::new();
    scene.begin_node(arena.insert(()), true);
    paint_on(&mut scene, dialog)?;
    scene.begin_node(arena.insert(()), true);
    paint_on(&mut scene, |r| r.fill("east", Rect::new(3, 1, 1, 1), 'x'))?;
    scene.compose_borders(FrameFeatures::default(), |_, _| false);
    assert_eq!(scene.cells[11].ch, ' ');
    assert_eq!(scene.cells[12].ch, 'x');
    assert!(!scene.borders.contains_key(&12));
    Ok(())
}

#[test]
fn pitch_controls_clearance_and_omits_an_entire_unsafe_side() -> Result<()> {
    let scene = paint(|r| {
        panel(r, Rect::new(0, 0, 9, 5), LINE)?;
        Ok(())
    })?;
    for (pitch, x, y) in [((17, 37), 119, 197), ((10, 20), 114, 189)] {
        let mut buf = scene.clone();
        buf.compose_borders(
            FrameFeatures {
                color: true,
                pitch: Some(pitch),
            },
            |_, _| false,
        );
        check_rules(&buf)?;
        assert_eq!(buf.borders[&18].x, x);
        assert_eq!(buf.borders[&26].x, 256 - x);
        assert_eq!(buf.borders[&4].y, y);
        assert_eq!(buf.borders[&40].y, 256 - y);
    }
    for (pitch, vertical, horizontal) in [
        ((2, 10), false, true),
        ((10, 2), true, false),
        ((1, 1), false, false),
    ] {
        let mut buf = scene.clone();
        buf.compose_borders(
            FrameFeatures {
                color: true,
                pitch: Some(pitch),
            },
            |_, _| false,
        );
        for idx in [9, 17, 18, 26, 27, 35] {
            assert_eq!(buf.borders.contains_key(&idx), vertical);
        }
        for idx in [1, 4, 7, 37, 40, 43] {
            assert_eq!(buf.borders.contains_key(&idx), horizontal);
        }
        for corner in [0, 8, 36, 44] {
            assert!(buf.borders.get(&corner).is_none_or(|r| r.radius == 0));
        }
    }
    Ok(())
}

#[test]
fn oversized_thumb_uses_the_widest_safe_stroke_without_losing_its_track() -> Result<()> {
    let mut buf = paint(|r| {
        let outline = panel(r, Rect::new(0, 0, 9, 5), LINE)?;
        r.edge(
            outline,
            Side::Bottom,
            2..5,
            EdgeStroke {
                role: EdgeRole::Thumb,
                width: 64,
                ..LINE
            },
        );
        Ok(())
    })?;
    // At three pixels high the underlying rule itself would leave room
    // on only one side. Suppress the entire edge, including its thumb.
    let mut tiny = buf.clone();
    tiny.compose_borders(
        FrameFeatures {
            color: true,
            pitch: Some((17, 3)),
        },
        |_, _| false,
    );
    assert!(tiny.borders.range(37..44).next().is_none());
    assert_eq!(tiny.borders[&18].arms, 3072);
    buf.compose_borders(
        FrameFeatures {
            color: true,
            pitch: Some((17, 5)),
        },
        |_, _| false,
    );
    let rule = buf.borders[&39];
    // Width 52 snaps to three pixels. At 53 it becomes four, with only
    // one pixel left for the two sides.
    assert_eq!((rule.width, rule.y), (52, 128));
    assert_eq!(buf.borders[&42].width, 24);
    Ok(())
}

#[test]
fn clipping_preserves_the_original_corner_and_does_not_close_the_cut() -> Result<()> {
    let mut buf = TermBuf::new(
        Size::new(8, 6),
        ' ',
        ResolvedStyle::new(Color::White, Color::Black, AttrSet::default()),
    )?;
    let styles = StyleMap::new();
    let mut manager = StyleManager::new();
    let mut render = Render::new(
        &styles,
        &mut manager,
        &mut buf,
        Rect::new(5, 4, 6, 4),
        Point::new(1, 1),
    );
    render.with_origin(Point::new(2, 1), |r| {
        for rect in [
            Rect::new(1, 2, 5, 4),
            Rect::new(u32::MAX - 1, u32::MAX - 1, 4, 4),
        ] {
            let outline = r.frame_outline(rect, [Some(96); 4], 128, [false; 2]);
            r.frame_ground(outline, [true; 4], None, false);
            box_strokes(r, outline, rect, LINE);
        }
    });
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    // The top and left were cut off, leaving one elbow at physical (3,3).
    check_rules(&buf)?;
    assert_eq!(buf.borders.len(), 5);
    assert_eq!((buf.borders[&27].arms, buf.borders[&27].radius), (1280, 96));
    for (&index, rule) in &buf.borders {
        if index != 27 {
            assert_eq!(rule.arms, if index % 8 == 3 { 3072 } else { 768 });
        }
    }
    Ok(())
}

#[test]
fn an_animated_arm_tracks_its_own_paint_through_a_color_match() -> Result<()> {
    let mut buf = paint(|r| {
        r.fill("blink", Rect::new(0, 0, 9, 5), ' ')?;
        let west = Rect::new(0, 0, 5, 5);
        let east = Rect::new(4, 0, 5, 5);
        let left = r.frame_outline(west, [None; 4], 128, [false, true]);
        let right = r.frame_outline(east, [None; 4], 128, [true, false]);
        r.frame_ground(left, [true; 4], Some("blink"), false);
        r.frame_ground(right, [true; 4], Some("east"), true);
        box_strokes(
            r,
            left,
            west,
            EdgeStroke {
                style: "blink",
                ..LINE
            },
        );
        box_strokes(
            r,
            right,
            east,
            EdgeStroke {
                style: "focus",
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
        check_rules(&buf)?;
        let moving = Some(color.outside());
        let blue = Some(Color::Blue.outside());
        assert_eq!(buf.borders[&6].fills, [moving, moving, blue, blue]);
        assert_eq!(buf.borders[&4].fills, [moving, moving, blue, moving]);
        assert_eq!(buf.borders[&13].fills, [moving, blue, blue, moving]);
        for i in [4, 40] {
            let tee = buf.borders[&i];
            assert_eq!(arm(tee, 0), color.border_color());
            assert_eq!(arm(tee, 1), Color::Yellow.border_color());
            assert_eq!(tee.color, Color::Yellow.border_color());
        }
    }
    Ok(())
}

#[test]
fn corner_samples_and_motion_survive_a_wide_cut_at_the_left_edge() -> Result<()> {
    // A corner over a letter keeps the letter, and its color fills the gap.
    check_corner_samples(['a', 'b', 'c'])?;
    check_corner_samples([' '; 3])
}

/// Check the colors outside the corners of a dialog over three cells.
fn check_corner_samples(under: [char; 3]) -> Result<()> {
    let mut buf = paint(|r| {
        r.text("blink", Line::new(1, 1, 2), "界")?;
        r.fill("east", Rect::new(6, 1, 1, 1), under[0])?;
        r.fill("under", Rect::new(6, 3, 1, 1), under[1])?;
        r.fill("panel", Rect::new(2, 3, 1, 1), under[2])?;
        dialog(r)
    })?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    check_rules(&buf)?;
    let tick = Duration::from_millis(100);
    let start = MotionClocks::at(Instant::now());
    let later = MotionClocks {
        now: start.now + tick,
        ..start
    };
    buf.apply_motion(&start);
    assert_eq!(buf.borders[&11].fills[0], Some(Color::Red.outside()));
    for (i, corner, color, ch) in [
        (15, 1, Color::Blue, under[0]),
        (33, 2, Color::Green, under[1]),
        (29, 3, Color::Magenta, under[2]),
    ] {
        let rule = buf.borders[&i];
        let color = Some(color.outside());
        let blank = ch == ' ';
        assert_eq!(buf.cells[i].ch, ch);
        assert_eq!(rule.fills[corner], color.filter(|_| blank));
        assert_eq!(rule.gap, color.filter(|_| !blank));
    }
    assert_eq!(buf.cells[10].ch, ' ');
    assert_eq!(buf.next_motion_change(&start, tick), Some(later.now));
    let previous = buf.clone();
    assert!(buf.motion_differs(&previous, &later));
    buf.apply_motion(&later);
    assert!(!buf.motion_differs(&buf, &later));
    assert_eq!(buf.borders[&11].fills[0], Some(Color::Yellow.outside()));
    assert_eq!(buf.cells[10].style.bg, Color::Yellow);
    Ok(())
}

#[test]
fn gradient_and_moving_ink_do_not_change_base_cells() -> Result<()> {
    let mut buf = paint(|_| Ok(()))?;
    let mut styles = StyleMap::new();
    let tick = Duration::from_millis(100);
    let gradient: Paint = GradientSpec::with_stops(
        0.0,
        vec![
            GradientStop::new(0.0, Color::Red),
            GradientStop::new(1.0, Color::Blue),
        ],
    )
    .into();
    styles
        .rules()
        .fg("line", gradient)
        .fg(
            "blink",
            Paint::animated(Animation::blink(Color::Blue, Color::Red, tick, tick)),
        )
        .apply();
    let area = buf.rect();
    let mut manager = StyleManager::new();
    let mut r = Render::new(&styles, &mut manager, &mut buf, area, Point::ZERO);
    let outline = r.frame_outline(area, [None; 4], 128, [false; 2]);
    r.frame_ground(outline, [true, false, true, false], None, false);
    r.edge(outline, Side::Top, 0..9, LINE);
    r.edge(
        outline,
        Side::Bottom,
        0..9,
        EdgeStroke {
            style: "blink",
            ..LINE
        },
    );
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    assert_ne!(buf.borders[&0].color, buf.borders[&8].color);
    assert!(buf.has_motion());
    let start = MotionClocks::at(Instant::now());
    let later = MotionClocks {
        now: start.now + tick,
        ..start
    };
    buf.apply_motion(&start);
    let first = buf.clone();
    assert!(buf.motion_differs(&first, &later));
    buf.apply_motion(&later);
    assert_ne!(buf.borders[&36], first.borders[&36]);
    assert_eq!(buf.cells, first.cells);
    let size = buf.size();
    let style = buf.cells[0].style;
    let spare = TermBuf::reuse_with_limits(Some(buf), size, ' ', style, Default::default())?;
    assert!(!spare.has_motion() && spare.borders.is_empty());
    Ok(())
}

#[test]
fn blanks_keep_the_inherited_background_and_its_motion() -> Result<()> {
    let rect = Rect::new(1, 0, 2, 1);
    let tick = Duration::from_millis(100);
    let mut buf = paint(|r| r.text("line", Line::new(0, 0, 5), "a界de"))?;
    buf.set_motion(rect, |point| MotionStyle::Paint {
        fg: Paint::Solid(Color::White),
        bg: Paint::animated(Animation::blink(Color::Yellow, Color::Blue, tick, tick)),
        attrs: AttrSet::default(),
        rect,
        point,
        coverage: None,
    });
    paint_on(&mut buf, |r| r.blank(rect))?;
    let start = MotionClocks::at(Instant::now());
    buf.apply_motion(&start);
    assert!(buf.screen_text().starts_with("a  de"));
    assert_eq!(buf.cells[2].style.bg, Color::Yellow);
    buf.apply_motion(&MotionClocks {
        now: start.now + tick,
        ..start
    });
    assert_eq!(buf.cells[1].style.bg, Color::Blue);
    assert_eq!(buf.cells[2].style.bg, Color::Blue);
    buf.validate_canonical()
}

#[test]
fn inline_titles_center_the_top_band_across_panes_and_leave_every_other_edge_alone() -> Result<()> {
    for focus in [Some(0), Some(1)] {
        let mut regular = paint(|r| {
            pair(r, 5, [0, 1], focus)?;
            Ok(())
        })?;
        let mut centered = paint(|r| {
            for outline in pair(r, 5, [0, 1], focus)? {
                r.center_top(outline);
            }
            Ok(())
        })?;
        for buf in [&mut regular, &mut centered] {
            buf.compose_borders(FrameFeatures::default(), |_, _| false);
            check_rules(buf)?;
        }
        assert_eq!(regular.cells, centered.cells);
        assert_eq!(regular.borders.len(), centered.borders.len());
        for (index, mut rule) in regular.borders {
            if index < 9 {
                assert_eq!(rule.y, 197);
                rule.y = 128;
            }
            assert_eq!(centered.borders[&index], rule, "pane edge at {index}");
        }
    }
    Ok(())
}

/// A narrow modal over a movable divider. The title occupies columns
/// 2 through 7. The two spaces between words are part of the tab too.
fn inline_modal(divider: u32, title: &str, replace: bool) -> Result<TermBuf> {
    let mut buf = TermBuf::new(
        Size::new(10, 9),
        ' ',
        ResolvedStyle::new(Color::White, Color::Black, AttrSet::default()),
    )?;
    let mut arena = NodeArena::new();
    buf.begin_node(arena.insert(()), false);
    paint_on(&mut buf, |r| {
        let west = Rect::new(0, 0, divider + 1, 9);
        let east = Rect::new(divider, 0, 10 - divider, 9);
        let left = r.frame_outline(west, [None; 4], 128, [false, true]);
        let right = r.frame_outline(east, [None; 4], 128, [true, false]);
        r.frame_ground(left, [true; 4], Some("west"), true);
        r.frame_ground(right, [true; 4], Some("east"), false);
        box_strokes(r, left, west, LINE);
        box_strokes(r, right, east, LINE);
        Ok(())
    })?;
    buf.begin_node(arena.insert(()), true);
    paint_on(&mut buf, |r| {
        let outer = Rect::new(0, 3, 10, 3);
        let outline = panel(
            r,
            outer,
            EdgeStroke {
                style: "modal",
                ..LINE
            },
        )?;
        r.center_top(outline);
        r.frame_title(
            "focus",
            Line::new(2, 3, title.len() as u32),
            title,
            outer,
            Some("panel"),
        )
    })?;
    if replace {
        buf.begin_node(arena.insert(()), true);
        paint_on(&mut buf, |r| {
            r.fill("under", Rect::new(divider, 3, 1, 1), ' ')
        })?;
    }
    buf.compose_borders(FrameFeatures::default(), |a, b| a == b);
    check_rules(&buf)?;
    Ok(buf)
}

#[test]
fn inline_title_stops_the_stem_at_every_letter_and_space_without_shortening_the_bar() -> Result<()>
{
    for column in 2..=7 {
        let buf = inline_modal(column, " A  B ", false)?;
        let x = column as usize;
        assert_eq!(buf.borders[&(10 + x)].arms, 3072);
        assert!(
            !buf.borders.contains_key(&(20 + x)),
            "stem touching tab at {column}"
        );
        assert_eq!(buf.borders[&(50 + x)].arms, 2816);
        assert_eq!(buf.borders[&(50 + x)].y, 59);
        for (i, ch) in " A  B ".chars().enumerate() {
            assert!(!buf.borders.contains_key(&(32 + i)));
            let cell = &buf.cells[32 + i];
            assert_eq!(
                (cell.ch, cell.style.fg, cell.style.bg),
                (ch, Color::Yellow, Color::Magenta)
            );
        }
        for bar in [31, 38] {
            assert_eq!((buf.borders[&bar].arms, buf.borders[&bar].y), (768, 128));
        }
    }
    Ok(())
}

#[test]
fn inline_title_clears_one_glyph_above_each_tab_column_and_restores_it_on_shrink() -> Result<()> {
    use crate::render::Arms;

    let draw = |x, title: &str| -> Result<TermBuf> {
        let mut buf = paint(|r| {
            let divider = Rect::new(x, 0, 1, 5);
            r.fill("under", divider, '│')?;
            r.frame_glyphs(divider, Arms::UP_DOWN, EdgeRole::Frame);
            let outer = Rect::new(0, 2, 9, 3);
            r.fill("panel", outer, ' ')?;
            let bar = Rect::new(0, 2, 9, 1);
            r.fill("line", bar, '─')?;
            r.frame_glyphs(bar, Arms::LEFT_RIGHT, EdgeRole::Frame);
            r.frame_title(
                "focus",
                Line::new(1, 2, title.len() as u32),
                title,
                outer,
                Some("panel"),
            )
        })?;
        assert!(buf.observations().is_none());
        buf.compose_borders(FrameFeatures::default(), |_, _| false);
        Ok(buf)
    };
    let title = " A  B ";
    for (i, ch) in title.chars().enumerate() {
        let x = i + 1;
        let buf = draw(x as u32, title)?;
        assert_eq!(buf.cells[x].ch, '│');
        assert_eq!(buf.cells[9 + x].ch, ' ', "stem at {x}");
        assert_eq!(buf.cells[9 + x].style.bg, Color::Green);
        assert_eq!(buf.cells[18 + x].ch, ch);
        assert_eq!((buf.cells[18].ch, buf.cells[25].ch), ('─', '─'));
    }
    let short = draw(5, " A ")?;
    assert_eq!((short.cells[14].ch, short.cells[23].ch), ('│', '─'));
    Ok(())
}

#[test]
fn inline_title_keeps_the_custom_animated_glyph_bar_when_it_removes_a_tee_stem() -> Result<()> {
    use crate::{
        CanopyBuilder,
        render::Arms,
        runtime::{FrameContent, FrameId},
    };

    let mut arena = NodeArena::new();
    let owner = arena.insert(());
    for (row, arms) in [(1, Arms::LEFT_RIGHT_DOWN), (3, Arms::LEFT_RIGHT_UP)] {
        let mut buf = paint(|_| Ok(()))?;
        let at = Point::new(4, row);
        buf.observe_frames(Some(at), true);
        buf.begin_node(owner, false);
        paint_on(&mut buf, |r| {
            let bar = Rect::new(0, row, 9, 1);
            r.fill("flash", bar, '~')?;
            r.frame_glyphs(bar, Arms::LEFT_RIGHT, EdgeRole::Frame);
            r.fill("flash", Rect::new(4, row, 1, 1), '+')?;
            r.frame_tee(at, arms, '~')
        })?;
        buf.begin_node(arena.insert(()), true);
        paint_on(&mut buf, |r| {
            let tab = Line::new(2, 2, 6);
            r.frame_title("focus", tab, " A  B ", tab.rect(), Some("panel"))
        })?;
        buf.compose_borders(FrameFeatures::default(), |_, _| false);
        let index = buf.idx(at).unwrap();
        assert_eq!(buf.observations().unwrap().glyphs[&index], Arms::LEFT_RIGHT);
        let session = CanopyBuilder::new().build()?.frame_session();
        let trace = buf.finish_trace(FrameId(1), session, None).unwrap();
        assert_eq!(trace.content, FrameContent::Glyph);
        assert_eq!(trace.bar, Some(owner));
        assert_eq!(trace.stem, None);

        let start = Instant::now();
        for (ms, fg) in [(0, Color::Red), (100, Color::Yellow)] {
            buf.apply_motion(&MotionClocks {
                now: start + Duration::from_millis(ms),
                ..MotionClocks::at(start)
            });
            let cell = &buf.cells[index];
            assert_eq!(
                (cell.ch, cell.style.fg, cell.style.bg),
                ('~', fg, Color::Green)
            );
        }
    }
    Ok(())
}

#[test]
fn inline_title_clears_only_visible_glyph_arms_and_updates_the_audit() -> Result<()> {
    use crate::{render::Arms, runtime::FrameContent};

    let mut buf = paint(|_| Ok(()))?;
    buf.observe_frames(None, true);
    paint_on(&mut buf, |r| {
        let ends = Rect::new(1, 1, 6, 1);
        r.fill("under", ends, '│')?;
        r.frame_glyphs(ends, Arms::UP_DOWN, EdgeRole::Frame);
        let tab = Line::new(1, 2, 6);
        r.frame_title("focus", tab, " A  B ", tab.rect(), None)?;
        // Same characters, but a later writer owns both cells as content.
        r.fill("under", Rect::new(2, 1, 1, 1), '│')?;
        r.fill("panel", Rect::new(3, 2, 1, 1), ' ')?;
        let away = Rect::new(4, 1, 1, 1);
        r.fill("under", away, '┘')?;
        r.frame_glyphs(away, Arms::LEFT_UP, EdgeRole::Frame);
        Ok(())
    })?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    let content = |x| buf.frame_content(Point::new(x, 1));
    assert_eq!(content(1), Some(FrameContent::Blank));
    assert_eq!(content(2), Some(FrameContent::Text));
    assert_eq!(content(3), Some(FrameContent::Glyph));
    assert_eq!(content(4), Some(FrameContent::Glyph));
    assert_eq!(content(5), Some(FrameContent::Blank));
    assert_eq!(content(6), Some(FrameContent::Blank));
    Ok(())
}

#[test]
fn inline_title_shrink_restores_the_full_tee_and_a_later_blank_replaces_the_tab() -> Result<()> {
    let short = inline_modal(6, " A ", false)?;
    let tee = short.borders[&36];
    assert_eq!((tee.arms, tee.x, tee.y, tee.width), (1792, 128, 128, 24));
    assert_eq!(tee.color, Color::Cyan.border_color());
    assert_eq!(arm(tee, 2), Color::White.border_color());
    let panel = Some(Color::Magenta.outside());
    assert_eq!(
        tee.fills,
        [
            Some(Color::Red.outside()),
            Some(Color::Blue.outside()),
            panel,
            panel
        ]
    );
    assert_eq!(short.borders[&26].arms, 3072);
    assert_eq!(short.borders[&35].arms, 768);
    let replaced = inline_modal(6, " A  B ", true)?;
    assert_eq!(replaced.borders[&26].arms, 3072);
    assert!(!replaced.borders.contains_key(&36));
    assert_eq!(replaced.cells[36].style.bg, Color::Green);
    Ok(())
}

#[test]
fn inline_title_is_opaque_over_text_and_image_tiles_but_both_preserve_the_exposed_rim() -> Result<()>
{
    for mut buf in [
        picture()?,
        paint(|r| r.fill("under", Rect::new(0, 0, 9, 5), 'q'))?,
    ] {
        let original = buf.clone();
        let mut arena = NodeArena::new();
        buf.begin_node(arena.insert(()), true);
        paint_on(&mut buf, |r| {
            let rect = Rect::new(0, 1, 9, 3);
            let outline = panel(r, rect, LINE)?;
            r.center_top(outline);
            r.frame_title(
                "line",
                Line::new(2, 1, 5),
                " 界e\u{301} ",
                rect,
                Some("panel"),
            )
        })?;
        buf.compose_borders(Default::default(), |_, _| false);
        check_rules(&buf)?;
        for index in 11..=15 {
            assert_eq!(buf.cells[index].style.bg, Color::Magenta);
            assert!(!buf.borders.contains_key(&index));
        }
        assert_eq!(buf.cells[12].ch, '界');
        assert!(buf.cells[13].continuation);
        assert_eq!(buf.cells[14].rendered_text(), "e\u{301}");
        for index in [9, 10, 16, 17] {
            assert_eq!(buf.cells[index], original.cells[index]);
            let rule = buf.borders[&index];
            assert_eq!(rule.y, 128);
            assert_eq!(
                rule.gap,
                (original.cells[index].ch == 'q').then(|| Color::Green.outside())
            );
        }
    }
    Ok(())
}

#[test]
fn inline_title_checks_the_origin_of_the_background_even_when_it_equals_the_root() -> Result<()> {
    let mut buf = paint(|_| Ok(()))?;
    let mut styles = StyleMap::new();
    styles
        .rules()
        .bg("panel", Color::Green)
        .fg("frame/title", Color::Yellow)
        .fg("custom", Color::Cyan)
        .bg("custom", Color::Black)
        .bg("dialog/frame", Color::Blue)
        .apply();
    let mut manager = StyleManager::new();
    let area = buf.rect();
    let mut r = Render::new(&styles, &mut manager, &mut buf, area, Point::ZERO);
    for (row, style) in [(0, "/frame/title"), (1, "custom"), (2, "frame/title")] {
        if row == 2 {
            r.push_layer("dialog");
        }
        r.frame_title(style, Line::new(2, row, 5), " Tab ", area, Some("panel"))?;
    }
    for (row, fg, bg) in [
        (0, Color::Yellow, Color::Green),
        (1, Color::Cyan, Color::Black),
        (2, Color::Yellow, Color::Blue),
    ] {
        for cell in &buf.row(row)[2..7] {
            assert_eq!((cell.style.fg, cell.style.bg), (fg, bg));
        }
    }
    Ok(())
}

#[test]
fn inline_title_samples_the_full_frame_gradient_through_a_translated_clip() -> Result<()> {
    let mut buf = paint(|_| Ok(()))?;
    let mut styles = StyleMap::new();
    let gradient: Paint = GradientSpec::with_stops(
        0.0,
        vec![
            GradientStop::new(0.0, Color::Red),
            GradientStop::new(1.0, Color::Blue),
        ],
    )
    .into();
    styles
        .rules()
        .bg("panel", gradient.clone())
        .fg("frame/title", gradient.clone())
        .apply();
    let mut manager = StyleManager::new();
    let outer = Rect::new(1, 4, 9, 3);
    let mut r = Render::new(
        &styles,
        &mut manager,
        &mut buf,
        Rect::new(3, 4, 5, 1),
        Point::new(2, 1),
    );
    r.frame_title(
        "frame/title",
        Line::new(2, 4, 7),
        " a   b ",
        outer,
        Some("panel"),
    )?;
    for (offset, ch) in "a   b".chars().enumerate() {
        let cell = &buf.row(1)[offset + 2];
        let point = Point::new(3 + offset as u32, 4);
        let bg = gradient.resolve(outer, point);
        let fg = gradient.resolve(Rect::new(2, 4, 7, 1), point);
        assert_eq!((cell.ch, cell.style.fg, cell.style.bg), (ch, fg, bg));
    }
    assert_ne!(buf.row(1)[2].style.fg, buf.row(1)[2].style.bg);
    assert_ne!(buf.row(1)[2].style.bg, buf.row(1)[6].style.bg);
    Ok(())
}

#[test]
fn inline_title_inherits_each_column_and_its_motion_before_overwriting_a_wide_letter() -> Result<()>
{
    for native in [false, true] {
        let mut buf = paint(|r| {
            r.text("blink", Line::new(1, 0, 3), "界a")?;
            r.fill("east", Rect::new(4, 0, 3, 1), 'e')?;
            let outer = Rect::new(0, 0, 9, 5);
            if native {
                let outline = r.frame_outline(outer, [None; 4], 128, [false; 2]);
                r.center_top(outline);
                r.frame_ground(outline, [true, false, false, false], None, false);
                r.edge(outline, Side::Top, 0..9, LINE);
            }
            r.frame_title("line", Line::new(2, 0, 5), " Tab ", outer, None)
        })?;
        buf.compose_borders(FrameFeatures::default(), |_, _| false);
        check_rules(&buf)?;
        let start = Instant::now();
        for (ms, west) in [(0, Color::Red), (100, Color::Yellow)] {
            buf.apply_motion(&MotionClocks {
                now: start + Duration::from_millis(ms),
                ..MotionClocks::at(start)
            });
            for (column, ch) in (2..7).zip(" Tab ".chars()) {
                let cell = &buf.cells[column];
                assert_eq!((cell.ch, cell.style.fg), (ch, Color::White));
                assert_eq!(cell.style.bg, if column < 4 { west } else { Color::Blue });
                assert!(!buf.borders.contains_key(&column));
            }
        }
    }
    Ok(())
}

#[test]
fn inline_title_and_padded_spaces_share_the_panels_animation() -> Result<()> {
    let mut buf = paint(|r| {
        let outer = Rect::new(0, 0, 9, 5);
        let outline = r.frame_outline(outer, [None; 4], 128, [false; 2]);
        r.center_top(outline);
        r.frame_ground(outline, [true, false, false, false], Some("blink"), false);
        r.edge(outline, Side::Top, 0..9, LINE);
        r.frame_title("line", Line::new(2, 0, 5), " Tab ", outer, Some("blink"))
    })?;
    buf.compose_borders(FrameFeatures::default(), |_, _| false);
    let start = Instant::now();
    for (ms, bg) in [(0, Color::Red), (100, Color::Yellow)] {
        buf.apply_motion(&MotionClocks {
            now: start + Duration::from_millis(ms),
            ..MotionClocks::at(start)
        });
        for cell in &buf.cells[2..7] {
            assert_eq!((cell.style.fg, cell.style.bg), (Color::White, bg));
        }
        assert_eq!(buf.borders[&1].fills[2], Some(bg.outside()));
        assert_eq!(buf.borders[&7].fills[3], Some(bg.outside()));
    }
    Ok(())
}
