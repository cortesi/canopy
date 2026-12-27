//! Ordered widget paints over moving panes, graphemes and live image tiles.

use std::{sync::Arc, time::Duration};

use canopy::{
    ViewContext, Widget,
    error::Result,
    geom::{Line, Point, Rect, Size},
    icon::{Icon, IconProvider, IconRaster, IconRequest},
    input::ModalOptions,
    layout::{Edges, FrameMode, Layout, LayoutOverride, ScrollOp},
    render::{GraphicId, GraphicPlacement, GraphicsCapabilities, PLACEHOLDER_CHAR, Render},
    runtime::TurnInput,
    style::{Animation, Color, effects},
    testing::{ManualClock, backend::TerminalOutput, harness::Harness},
};
use itty_core::{GraphicPlacement as Received, Session};

use super::{PITCH, Replay, occurrences, receiver};
use crate::{BoxGlyphs, Columns, Container, Dialog, Frame, FrameSpec, Text};

/// Drive the explicit paint transition and sample the independent pulses.
const FADE: Duration = Duration::from_millis(120);

/// Check exact storage and use the application's registration slot as
/// the canonical identity. Texture generations are local to a receiver.
/// Retain every placement field including fractional source clipping.
pub(super) fn placements(peer: &Session, h: &Harness) -> Vec<Received> {
    let mut placements = peer.renderable_graphics();
    for placement in &mut placements {
        let image = Arc::make_mut(&mut placement.image);
        assert_eq!(placement.image_id, image.id);
        assert_eq!(placement.generation, image.generation);
        let (slot, source) = h
            .buf()
            .graphics()
            .iter()
            .enumerate()
            .find(|(_, source)| source.id.get() == image.id)
            .expect("stale image");
        assert_eq!((image.width, image.height), (source.width, source.height));
        assert!(
            image.rgba.as_ref() == source.rgba.as_slice(),
            "wrong image bytes in slot {slot}"
        );
        // Both peers now agree with the source byte for byte. Keep
        // placement diffs readable even for a large video frame.
        image.rgba = Arc::default();
        image.id = slot as u32 + 1;
        placement.image_id = image.id;
        image.generation = 0;
        placement.generation = 0;
    }
    placements
}

/// A synthetic frame whose pixel colors identify the uncropped coordinates.
fn video(id: GraphicId, frame: u8) -> GraphicPlacement {
    // 14 x 5 cells at 17 x 37. A nonzero crop origin exposes off-by-one
    // source errors independently of the fresh paint comparison.
    let rgba = (0..191)
        .flat_map(|y| (0..242).flat_map(move |x| [x, y, frame, 255]))
        .collect();
    GraphicPlacement {
        id,
        revision: u64::from(frame),
        rgba: Arc::new(rgba),
        width: 242,
        height: 191,
        cols: 14,
        rows: 5,
        src_x: 2,
        src_y: 3,
        src_width: 238,
        src_height: 185,
    }
}

/// The column under the native dialog rule remains visible.
fn check_video(replay: &Replay, id: GraphicId, frame: u8, first: usize, masked: bool) {
    check_tiles(replay, id, frame, |x, y| {
        let hidden = masked && (12..14).contains(&y) && (54..60).contains(&x);
        x >= first && !hidden
    });
}

/// Check every exposed tile by screen coordinates. Gaps, duplicate tiles
/// and re-fitting after clipping are all failures.
fn check_tiles(replay: &Replay, id: GraphicId, frame: u8, expected: impl Fn(usize, usize) -> bool) {
    let mut seen = [[false; 14]; 5];
    for p in replay.peer.renderable_graphics() {
        assert!(p.is_placeholder);
        assert_eq!(p.image_id, id.get());
        assert_eq!(p.image.rgba[2], frame);
        let x = p.start_col - 48;
        let y = p.start_line - 10;
        assert_eq!(
            (p.src_x, p.src_y),
            ((2 + x * 17) as u32, (3 + y * 37) as u32)
        );
        assert_eq!(
            (p.src_width, p.src_height),
            ((p.cols * 17) as u32, (p.rows * 37) as u32)
        );
        assert_eq!(
            (
                p.cell_x_offset,
                p.cell_y_offset,
                p.pixel_width,
                p.pixel_height
            ),
            (0, 0, 0, 0)
        );
        for row in &mut seen[y..y + p.rows] {
            for tile in &mut row[x..x + p.cols] {
                assert!(!*tile);
                *tile = true;
            }
        }
    }
    for (row, tiles) in seen.iter().enumerate() {
        for (col, &visible) in tiles.iter().enumerate() {
            assert_eq!(
                visible,
                expected(col + 48, row + 10),
                "video tile {col},{row}"
            );
        }
    }
}

/// Text crosses the future top and bottom bars. The image continues
/// through the right edge into the exposed exterior.
struct Ground(GraphicPlacement);

impl Widget for Ground {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn render(&mut self, r: &mut Render, _: &dyn ViewContext) -> Result<()> {
        r.put_image(
            "video",
            Rect::new(48, 10, 14, 5),
            Point::ZERO,
            self.0.clone(),
        )?;
        for y in (3..10).chain(15..20) {
            r.text(
                "under",
                Line::new(18, y, 28),
                "界e\u{301}界 Wide ink under a title",
            )?;
        }
        Ok(())
    }
}

/// Later writes obscure parts of a rule, a dialog and a video.
struct Mask;

impl Widget for Mask {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn render(&mut self, r: &mut Render, _: &dyn ViewContext) -> Result<()> {
        r.fill("mask", Rect::new(26, 5, 4, 2), ' ')?;
        r.text("mask", Line::new(51, 16, 6), "界e\u{301}界")?;
        r.fill("mask", Rect::new(54, 12, 6, 2), ' ')
    }
}

/// A fixed-height dialog moved in both axes. The first frame is
/// x=17..56, y=5..17. Right and bottom are inclusive.
fn position(x: u32, y: u32) -> LayoutOverride {
    LayoutOverride::fill()
        .max_width(40 + x)
        .max_height(13 + y)
        .padding(Edges::new(y, 0, 0, x))
}

/// Use the same metrics in layout, Kitty and both terminal sessions.
fn setup(h: &mut Harness) {
    let mut features = h.canopy.frame_features();
    features.pitch = Some(PITCH);
    h.canopy.set_frame_features(features);
    h.canopy.set_graphics(GraphicsCapabilities {
        kitty_placeholders: true,
        cell_pixels: Some(PITCH),
    });
}

#[test]
fn full_repaint_populates_an_empty_kitty_store() -> Result<()> {
    let size = Size::new(80, 24);
    let source = video(GraphicId::allocate(), 1);
    let mut h = Harness::builder(Ground(source.clone()))
        .size(size.w, size.h)
        .build()?;
    setup(&mut h);
    h.canopy.turn(TurnInput::Prepare)?;
    let mut output = TerminalOutput::default();
    let first = output.emit(&mut h.canopy)?;
    assert_eq!(occurrences(&first, b"\x1b_Ga=t"), 1);
    let (clean, _) = receiver(size);
    clean
        .feed_stream_output(&TerminalOutput::repaint(&h.canopy)?)
        .unwrap();
    let tiles = clean.renderable_graphics();
    assert_eq!(tiles.len(), 1);
    let full = &tiles[0];
    assert_eq!(full.image_id, source.id.get());
    assert_eq!(
        (full.src_x, full.src_y, full.src_width, full.src_height),
        (2, 3, 238, 185)
    );
    assert!(full.image.rgba.as_ref() == source.rgba.as_slice());
    Ok(())
}

#[test]
fn nested_dialogs_move_over_a_live_image_and_wide_text() -> Result<()> {
    let size = Size::new(80, 24);
    let clock = Arc::new(ManualClock::new());
    let mut h = Harness::builder(Container::stack())
        .size(size.w, size.h)
        .motion(true)
        .clock(clock.clone())
        .frame_mode(FrameMode::Precise)
        .build()?;
    setup(&mut h);
    h.canopy
        .style_mut()
        .rules()
        .bg(
            "pane/background",
            Animation::pulse(Color::DarkBlue, Color::DarkGreen, FADE * 4),
        )
        .bg("pane/focused/background", Color::DarkCyan)
        .bg("under", Color::DarkGrey)
        .bg("video", Color::Blue)
        .bg("dialog/background", Color::DarkMagenta)
        .fg("dialog/frame/focused", Color::Yellow)
        .apply();
    let mut replay = Replay::new(size);
    let (row, panes) = h.canopy.with_root_context(|ctx| {
        let row = ctx.add_child(
            ctx.node_id(),
            Columns::new().with_frame(BoxGlyphs::ROUND, BoxGlyphs::ROUND),
        )?;
        let mut panes = Vec::new();
        for name in ["left", "middle", "right"] {
            let pane = ctx.add_child(row, Container::column().with_focusable(true))?;
            let rows = (0..65)
                .map(|i| format!("{name} {i:02} 界e\u{301} abcdef"))
                .collect::<Vec<_>>()
                .join("\n");
            let body = ctx.add_child(pane, Text::new(rows))?;
            ctx.set_layout_override(body, LayoutOverride::fill())?;
            panes.push((pane, body));
        }
        Ok((row, panes))
    })?;
    for i in [0, 1, 2, 1] {
        h.canopy
            .with_root_context(|ctx| ctx.set_focus(panes[i].0))?;
        replay.draw(&mut h, "pane focus", TurnInput::Prepare)?;
    }
    let id = GraphicId::allocate();
    let ground = h
        .canopy
        .with_root_context(|ctx| ctx.add_child(ctx.node_id(), Ground(video(id, 1))))?;
    replay.draw(&mut h, "video", TurnInput::Prepare)?;
    check_video(&replay, id, 1, 48, false);
    let (holder, body, token) = h.canopy.with_root_context(|ctx| {
        let root = ctx.node_id();
        let holder = ctx.add_child(root, Container::stack())?;
        ctx.set_layout_override(holder, position(17, 5))?;
        let words = (0..45)
            .map(|i| format!("Help {i:02}  界e\u{301} menu"))
            .collect::<Vec<_>>()
            .join("\n");
        let (dialog, body) = Dialog::new()
            .with_margin(Edges::all(0))
            .with_title("Help")
            .add(ctx, holder, Text::new(words).with_focusable(true))?;
        ctx.set_layout_override(Dialog::frame(ctx, dialog)?, LayoutOverride::fill())?;
        let fade = effects::transition(effects::brightness(0.5), FADE);
        ctx.set_effect(row, "test.fade", Some(fade))?;
        let token = ctx.open_modal(ModalOptions::new(root, holder, body))?;
        Ok((holder, body, token))
    })?;
    replay.draw(&mut h, "open", TurnInput::Prepare)?;
    check_video(&replay, id, 1, 56, false);
    let mut before = replay.peer.visible_borders();
    for label in ["half fade", "full fade"] {
        clock.advance(FADE / 2)?;
        let delta = replay.draw(&mut h, label, TurnInput::Wake)?;
        assert_eq!(occurrences(&delta, b"\x1b_Ga=t"), 0);
        let after = replay.peer.visible_borders();
        assert!(before != after, "unchanged border colors during {label}");
        before = after;
        check_video(&replay, id, 1, 56, false);
    }
    h.canopy
        .with_root_context(|ctx| ctx.scroll_node(body, ScrollOp::Bottom))?;
    replay.draw(&mut h, "dialog thumb", TurnInput::Prepare)?;
    h.canopy
        .with_root_context(|ctx| ctx.update(ground, |w: &mut Ground| w.0 = video(id, 2)))?;
    let update = replay.draw(&mut h, "replace live frame", TurnInput::Prepare)?;
    assert_eq!(occurrences(&update, b"\x1b_Ga=t"), 1);
    check_video(&replay, id, 2, 56, false);
    let mask = h
        .canopy
        .with_root_context(|ctx| ctx.add_child(ctx.node_id(), Mask))?;
    replay.draw(&mut h, "late mask", TurnInput::Prepare)?;
    check_video(&replay, id, 2, 56, true);
    h.canopy.with_root_context(|ctx| ctx.remove_subtree(mask))?;
    replay.draw(&mut h, "unmask", TurnInput::Prepare)?;
    check_video(&replay, id, 2, 56, false);
    h.canopy
        .with_root_context(|ctx| ctx.set_layout_override(holder, position(20, 5)))?;
    replay.draw(&mut h, "move", TurnInput::Prepare)?;
    check_video(&replay, id, 2, 59, false);
    let (nested, nested_token) = h.canopy.with_root_context(|ctx| {
        let (nested, text) = Dialog::new().with_title("Confirm").add(
            ctx,
            holder,
            Text::new("Nested\n  界  cancel").with_focusable(true),
        )?;
        ctx.set_layout_override(
            nested,
            LayoutOverride::fill().padding(Edges::new(2, 8, 2, 7)),
        )?;
        ctx.set_layout_override(Dialog::frame(ctx, nested)?, LayoutOverride::fill())?;
        let token = ctx.open_modal(ModalOptions::new(holder, nested, text))?;
        Ok((nested, token))
    })?;
    replay.draw(&mut h, "nested", TurnInput::Prepare)?;
    // Move in both axes until Help's top-right corner sits on the
    // exposed divider. A corner cannot keep a third arm from below.
    h.canopy
        .with_root_context(|ctx| ctx.set_layout_override(holder, position(14, 6)))?;
    replay.draw(&mut h, "nested corner on divider", TurnInput::Prepare)?;
    let cells = replay.peer.visible_borders();
    let arms = |row| {
        cells
            .iter()
            .find(|cell| (cell.col, cell.row) == (53, row))
            .and_then(|cell| cell.set.junction)
            .unwrap()
            .arms
    };
    assert_eq!(
        (arms(5), arms(6), arms(18), arms(19)),
        (3072, 2304, 1280, 3072)
    );
    check_video(&replay, id, 2, 53, false);
    h.canopy.with_root_context(|ctx| {
        ctx.close_modal(nested_token)?;
        ctx.remove_subtree(nested)
    })?;
    replay.draw(&mut h, "nested close", TurnInput::Prepare)?;
    h.canopy.with_root_context(|ctx| {
        ctx.close_modal(token)?;
        ctx.set_effect(row, "test.fade", None)?;
        ctx.remove_subtree(holder)
    })?;
    replay.draw(&mut h, "dismiss", TurnInput::Prepare)?;
    clock.advance(FADE)?;
    replay.draw(&mut h, "restore", TurnInput::Wake)?;
    check_video(&replay, id, 2, 48, false);
    h.canopy
        .with_root_context(|ctx| ctx.remove_subtree(ground))?;
    replay.draw(&mut h, "remove graphic", TurnInput::Prepare)?;
    assert_eq!(replay.peer.graphics_stats().image_count, 0);
    for y in [1, 22, 44, 0] {
        h.canopy
            .with_root_context(|ctx| ctx.scroll_node(panes[1].1, ScrollOp::To(Point::new(0, y))))?;
        replay.draw(&mut h, "scroll panes", TurnInput::Prepare)?;
    }
    for next in [Size::new(41, 11), Size::new(9, 4), size] {
        replay.resize(&mut h, next)?;
        replay.draw(&mut h, "clip panes", TurnInput::Prepare)?;
    }
    Ok(())
}

/// Fixed multicolor art. Text foreground changes never recolor this icon.
struct Art(GraphicId);

impl IconProvider for Art {
    fn resolve(&mut self, _: IconRequest<'_>) -> Option<IconRaster> {
        Some(IconRaster {
            id: self.0,
            revision: 1,
            width: 2,
            height: 1,
            rgba: Arc::new(vec![255, 0, 0, 255, 0, 0, 255, 255]),
        })
    }
}

/// A two-column icon followed by a single ordinary cell overwrite.
struct Badge(Option<u32>);

impl Widget for Badge {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn render(&mut self, r: &mut Render, _: &dyn ViewContext) -> Result<()> {
        r.icon(
            "sample",
            Point::new(2, 1),
            &Icon::new("badge").with_cols(2),
            "*",
        )?;
        if let Some(col) = self.0 {
            r.fill("sample", Rect::new(col, 1, 1, 1), '#')?;
        }
        Ok(())
    }
}

#[test]
fn inline_icon_is_one_span_and_keeps_its_id_through_recolor() -> Result<()> {
    let size = Size::new(20, 6);
    let mut h = Harness::builder(Frame::new())
        .size(size.w, size.h)
        .frame_mode(FrameMode::Precise)
        .build()?;
    setup(&mut h);
    let id = GraphicId::allocate();
    h.canopy.set_icons_enabled(true);
    h.canopy.set_icon_provider(Some(Box::new(Art(id))));
    let badge = h
        .canopy
        .with_root_context(|ctx| ctx.add_child(ctx.node_id(), Badge(None)))?;
    let mut replay = Replay::new(size);
    replay.draw(&mut h, "icon", TurnInput::Prepare)?;
    let original = replay.peer.renderable_graphics();
    assert_eq!(original.len(), 1);
    assert_eq!((original[0].image_id, original[0].cols), (id.get(), 2));
    h.canopy
        .style_mut()
        .rules()
        .fg("sample", Color::Yellow)
        .apply();
    let wire = replay.draw(&mut h, "icon foreground", TurnInput::Prepare)?;
    assert_eq!(occurrences(&wire, b"\x1b_Ga=t"), 0);
    assert_eq!(original, replay.peer.renderable_graphics());
    for col in [2, 3] {
        h.canopy
            .with_root_context(|ctx| ctx.update(badge, |b: &mut Badge| b.0 = Some(col)))?;
        replay.draw(&mut h, "partial icon overwrite", TurnInput::Prepare)?;
        assert!(replay.peer.renderable_graphics().is_empty());
        assert!(
            h.buf()
                .cells()
                .iter()
                .all(|cell| cell.ch != PLACEHOLDER_CHAR)
        );
        h.canopy
            .with_root_context(|ctx| ctx.update(badge, |b: &mut Badge| b.0 = None))?;
        replay.draw(&mut h, "restore icon", TurnInput::Prepare)?;
        assert_eq!(replay.peer.renderable_graphics()[0].image_id, id.get());
    }
    Ok(())
}

#[test]
fn inline_tab_covers_text_then_live_video_and_restores_both() -> Result<()> {
    for mode in [FrameMode::Precise, FrameMode::Glyphs] {
        tab_over_video(mode)?;
    }
    Ok(())
}

/// Move one opaque title from a wide continuation onto the top video
/// row. A glyph bar replaces image cells. Native ink retains the picture
/// beneath its exposed half, except across the complete tab.
fn tab_over_video(mode: FrameMode) -> Result<()> {
    let size = Size::new(80, 24);
    let clock = Arc::new(ManualClock::new());
    let mut h = Harness::builder(Container::stack().with_focusable(true))
        .size(size.w, size.h)
        .motion(true)
        .clock(clock.clone())
        .frame_mode(mode)
        .build()?;
    setup(&mut h);
    h.canopy
        .style_mut()
        .rules()
        .bg(
            "background",
            Animation::pulse(Color::DarkBlue, Color::DarkGreen, FADE * 4),
        )
        .bg("under", Color::DarkGrey)
        .bg("video", Color::DarkRed)
        .fg("frame/title", Color::Yellow)
        .apply();
    let id = GraphicId::allocate();
    let ground = h.canopy.with_root_context(|ctx| {
        let root = ctx.node_id();
        ctx.add_child(root, Frame::from_spec(FrameSpec::outline("base"))?)?;
        let ground = ctx.add_child(root, Ground(video(id, 1)))?;
        ctx.set_focus(root)?;
        Ok(ground)
    })?;
    let mut replay = Replay::new(size);
    replay.draw(&mut h, "unobstructed text and video", TurnInput::Prepare)?;
    check_video(&replay, id, 1, 48, false);
    let base = h.buf().capture();
    assert!(h.buf().get(Point::new(19, 5)).unwrap().continuation);
    let (holder, frame, body) = h.canopy.with_root_context(|ctx| {
        let holder = ctx.add_child(ctx.node_id(), Container::stack())?;
        ctx.set_layout_override(holder, position(17, 5))?;
        let frame = ctx.add_child(holder, Frame::new().with_title("A B"))?;
        ctx.set_layout_override(frame, LayoutOverride::fill())?;
        let body = ctx.add_child(frame, Container::stack().with_focusable(true))?;
        Ok((holder, frame, body))
    })?;
    replay.draw(&mut h, "tab over continuation", TurnInput::Prepare)?;
    assert_ne!(h.buf().get(Point::new(18, 5)).unwrap().ch, '界');
    assert_eq!(h.locate(" A B "), Some(Rect::new(19, 5, 5, 1)));
    h.canopy.with_root_context(|ctx| {
        ctx.set_focus(body)?;
        ctx.set_layout_override(holder, position(49, 10))
    })?;
    replay.draw(&mut h, "tab over video", TurnInput::Prepare)?;
    let check = |replay: &Replay, revision, end| {
        check_tiles(replay, id, revision, |x, y| {
            x == 48
                || (mode == FrameMode::Precise && (x == 49 || y == 10 && !(51..end).contains(&x)))
        });
    };
    check(&replay, 1, 56);
    // The title and all three spaces follow the same live panel paint
    // as the empty interior. Read the emitted cells, not a resting capture.
    let ground_color = |r: &Replay| {
        r.peer.inspect_terminal(|term| {
            let expected = term.grid().display_iter().nth(11 * 80 + 51).unwrap().bg;
            for cell in term.grid().display_iter().skip(10 * 80 + 51).take(5) {
                assert_eq!(cell.bg, expected, "title cell {:?}", cell.point);
            }
            expected
        })
    };
    let first = ground_color(&replay);
    clock.advance(FADE)?;
    let change = replay.draw(&mut h, "moving tab ground", TurnInput::Wake)?;
    assert_eq!(occurrences(&change, b"\x1b_Ga=t"), 0);
    assert_ne!(first, ground_color(&replay));
    h.canopy.with_root_context(|ctx| {
        ctx.update(ground, |g: &mut Ground| g.0 = video(id, 2))?;
        ctx.update(frame, |f: &mut Frame| f.set_title("Video help"))
    })?;
    replay.draw(&mut h, "grow title and update video", TurnInput::Prepare)?;
    assert_eq!(h.locate(" Video help "), Some(Rect::new(51, 10, 12, 1)));
    check(&replay, 2, 63);
    h.canopy
        .with_root_context(|ctx| ctx.update(frame, |f: &mut Frame| f.set_title("A B")))?;
    replay.draw(&mut h, "reveal updated tiles", TurnInput::Prepare)?;
    check(&replay, 2, 56);
    h.canopy.with_root_context(|ctx| {
        ctx.set_focus(ctx.node_id())?;
        ctx.remove_subtree(holder)
    })?;
    replay.draw(&mut h, "reveal entire live frame", TurnInput::Prepare)?;
    check_video(&replay, id, 2, 48, false);
    let restored = h.buf().capture();
    assert_eq!(base.rows, restored.rows);
    assert_eq!(base.styles, restored.styles);
    assert_eq!(base.borders, restored.borders);
    Ok(())
}
