//! Replay a mounted frame through pronk, checking every incremental write
//! against a fresh full draw. Time the Canopy turn and encoding only.

use std::{sync::Arc, time::Instant};

use canopy::{
    TypedId,
    error::Result,
    geom::{Point, PointI32, Size},
    input::{Event, ModalOptions, key, mouse},
    layout::{Edges, FrameMode, LayoutOverride, ScrollOp},
    runtime::TurnInput,
    style::{Color, GradientSpec, GradientStop, effects::MODAL_FADE},
    testing::{ManualClock, backend::TerminalOutput, harness::Harness},
};
use itty_core::{Session, StreamInputReceiver, palette::builtin};

use crate::{BoxGlyphs, Columns, Container, Dialog, Frame, FrameSpec, Text};

/// Begin in the alternate screen just as a terminal app does.
fn receiver(size: Size) -> (Session, StreamInputReceiver) {
    let (session, input) =
        Session::new_stream(size.w as usize, size.h as usize, builtin::one_dark()).unwrap();
    session.feed_stream_output(b"\x1b[?1049h").unwrap();
    (session, input)
}

/// Keep the writer, parser, and receiving grid in place across turns.
struct Replay {
    /// Primary incremental writer.
    output: TerminalOutput,
    /// Session without a child process or an actual PTY.
    peer: Session,
    /// Keep the resize channel open.
    _input: StreamInputReceiver,
}

impl Replay {
    /// Start with a blank grid.
    fn new(size: Size) -> Self {
        let (peer, input) = receiver(size);
        Self {
            output: TerminalOutput::default(),
            peer,
            _input: input,
        }
    }

    /// Compare the resolved values of the cells. Border IDs are local to each
    /// grid.
    fn check(&self, h: &Harness, label: &str) -> Result<()> {
        let size = h.buf().size();
        let (clean, _) = receiver(size);
        clean
            .feed_stream_output(&TerminalOutput::repaint(&h.canopy)?)
            .unwrap();
        self.peer.inspect_terminal(|a| {
            clean.inspect_terminal(|b| {
                let mut cells = 0;
                let mut decorated = 0;
                for (left, right) in a.grid().display_iter().zip(b.grid().display_iter()) {
                    assert_eq!(
                        (
                            left.point,
                            left.c,
                            left.fg,
                            left.bg,
                            left.flags,
                            &left.extra,
                            a.border(left.cell)
                        ),
                        (
                            right.point,
                            right.c,
                            right.fg,
                            right.bg,
                            right.flags,
                            &right.extra,
                            b.border(right.cell)
                        ),
                        "{label}"
                    );
                    cells += 1;
                    if let Some(set) = a.border(left.cell) {
                        let rule = set.junction.expect("native frames use only junctions");
                        assert!(rule.overlay_fills, "{label}");
                        decorated += 1;
                    }
                }
                assert_eq!(cells, size.w * size.h);
                assert_eq!(decorated == 0, h.canopy.frame_mode() == FrameMode::Glyphs);
            });
        });
        Ok(())
    }

    /// Include synchronized output in the wire count, even on an idle turn.
    fn draw(&mut self, h: &mut Harness, label: &str, input: TurnInput) -> Result<Vec<u8>> {
        let start = Instant::now();
        let turn = h.canopy.turn(input)?;
        let bytes = self.output.emit(&mut h.canopy)?;
        let elapsed = start.elapsed();
        let repairs = occurrences(&bytes, b"\x1bP1+bcell-border;");
        let sets = occurrences(&bytes, b"cell-border;junction;");
        let clears = occurrences(&bytes, b"cell-border;clear;4095;");
        assert_eq!(repairs, sets + clears, "{label}");
        eprintln!(
            "{:?} {label} {} bytes, {repairs} repairs, {elapsed:?}",
            h.canopy.frame_mode(),
            bytes.len()
        );
        if !turn.motion && turn.frame.is_none() {
            assert!(bytes.is_empty(), "an idle turn sent output");
        }
        self.peer.feed_stream_output(&bytes).unwrap();
        self.check(h, label)?;
        Ok(bytes)
    }
}

/// Count terminal controls without depending on SGR formatting.
fn occurrences(bytes: &[u8], pattern: &[u8]) -> usize {
    bytes
        .windows(pattern.len())
        .filter(|w| *w == pattern)
        .count()
}

/// Mount dense stock text under a rounded frame. The unframed root takes
/// the initial focus so focusing the body changes only the frame.
fn scene(
    mode: FrameMode,
    size: Size,
    clock: Arc<ManualClock>,
) -> Result<(Harness, TypedId<Frame>, TypedId<Text>)> {
    let mut h = Harness::builder(Container::stack().with_focusable(true))
        .size(size.w, size.h)
        .motion(true)
        .clock(clock)
        .build()?;
    h.canopy.set_frame_mode(mode);
    h.canopy
        .style_mut()
        .rules()
        .fg("frame", Color::Grey)
        .fg("frame/focused", Color::Blue)
        .fg("frame/thumb", Color::Red)
        .fg("frame/thumb/active", Color::Green)
        .bg("text", Color::DarkBlue)
        .apply();
    let fill = "abcdef".repeat((size.w.saturating_sub(16) / 6) as usize);
    let rows = (0..3 * size.h)
        .map(|row| format!("界e\u{301} row {row:03} {fill}"))
        .collect::<Vec<_>>()
        .join("\n");
    let (frame, body) = h.canopy.with_root_context(|ctx| {
        let root = ctx.node_id();
        let frame = ctx.add_child(root, Frame::new())?;
        let text = ctx.add_child(frame, Text::new(rows).with_focusable(true))?;
        ctx.set_layout_override(text, LayoutOverride::fill())?;
        ctx.set_focus(root)?;
        Ok((frame, text))
    })?;
    Ok((h, frame, body))
}

#[test]
fn frame_cost_and_scroll_replay() -> Result<()> {
    let size = Size::new(200, 60);
    for mode in [FrameMode::Glyphs, FrameMode::Gutters, FrameMode::Precise] {
        let (mut h, _, body) = scene(mode, size, Arc::default())?;
        let mut replay = Replay::new(size);
        let pointer = |action, y| {
            TurnInput::Events(vec![Event::Mouse(mouse::MouseEvent {
                action,
                location: PointI32 { x: 199, y },
                offset: (mode == FrameMode::Precise).then_some(mouse::CellOffset {
                    x: 8,
                    y: 8,
                    width: 9,
                    height: 18,
                }),
                button: mouse::Button::Left,
                modifiers: key::Empty,
            })])
        };
        let first = replay.draw(&mut h, "first", TurnInput::Prepare)?;
        assert_eq!(
            occurrences(&first, b"cell-border") == 0,
            mode == FrameMode::Glyphs
        );
        let visible = h
            .canopy
            .with_root_view(|ctx| ctx.view_of(body).unwrap().content);
        assert_eq!((visible.w, visible.h), (198, 58));
        h.canopy.with_root_context(|ctx| ctx.set_focus(body))?;
        let focus = replay.draw(&mut h, "focus", TurnInput::Prepare)?;
        assert!(!focus.is_empty());
        for (y, shift) in [(1, b"\x1b[1S"), (0, b"\x1b[1T")] {
            h.canopy
                .with_root_context(|ctx| ctx.scroll_node(body, ScrollOp::To(Point::new(0, y))))?;
            let bytes = replay.draw(&mut h, "scroll", TurnInput::Prepare)?;
            assert_eq!(occurrences(&bytes, shift), 1);
            // One exposed row, the opposite edge, both sets of corners,
            // and a moved thumb. No body-sized rewrite or per-cell DCS.
            assert!(bytes.len() < 2048);
            assert!(occurrences(&bytes, b"cell-border") <= 16);
        }
        replay.draw(&mut h, "press", pointer(mouse::Action::Down, 3))?;
        replay.draw(&mut h, "drag", pointer(mouse::Action::Drag, 4))?;
        assert!(
            h.canopy
                .with_root_view(|ctx| ctx.view_of(body).unwrap().scroll.y)
                > 0
        );
        replay.draw(&mut h, "release", pointer(mouse::Action::Up, 4))?;
        assert!(h.canopy.next_deadline_for_testing().is_none());
        let before = h.canopy.snapshot().unwrap().frame_id;
        let idle = replay.draw(&mut h, "idle", TurnInput::Wake)?;
        assert!(idle.is_empty());
        assert_eq!(h.canopy.snapshot().unwrap().frame_id, before);
    }
    Ok(())
}

#[test]
fn connected_panes_keep_their_layout_and_fills_through_focus_and_fallback() -> Result<()> {
    let size = Size::new(80, 24);
    for mode in [FrameMode::Gutters, FrameMode::Precise] {
        // The focused pane owns its shared dividers. Only the ink and fills
        // move.
        let mut normal = FrameSpec::pane(BoxGlyphs::ROUND, false);
        normal.set_outline("resting", 24)?;
        let mut marked = FrameSpec::pane(BoxGlyphs::ROUND, true);
        marked.set_outline("marked", 24)?;
        let row = Columns::new().with_frames(normal, marked)?;
        let mut h = Harness::builder(row)
            .size(size.w, size.h)
            .frame_mode(mode)
            .build()?;
        let mut features = h.canopy.frame_features();
        features.pitch = Some((17, 37));
        h.canopy.set_frame_features(features);
        h.canopy
            .style_mut()
            .rules()
            .bg("pane/background", Color::DarkBlue)
            .bg("pane/focused/background", Color::Green)
            .fg("resting", Color::Grey)
            .fg("marked", Color::Red)
            .apply();
        let panes = h.canopy.with_root_context(|ctx| {
            let mut panes = Vec::new();
            for _ in 0..3 {
                panes.push(ctx.add_child(ctx.node_id(), Container::column().with_focusable(true))?);
            }
            Ok(panes)
        })?;
        let mut replay = Replay::new(size);
        let mut inks = None;
        for (i, &pane) in panes.iter().enumerate() {
            h.canopy.with_root_context(|ctx| ctx.set_focus(pane))?;
            let wire = replay.draw(&mut h, "pane focus", TurnInput::Prepare)?;
            assert!(occurrences(&wire, b"cell-border;junction;") > 0);
            // Sample the first two top bars once. The first pane starts
            // focused, so these identify the two inks for every subsequent
            // turn.
            let (marked, resting) = *inks.get_or_insert_with(|| {
                let borders = h.buf().borders();
                let bar = |x| {
                    borders
                        .iter()
                        .find(|run| (run.x, run.y) == (x, 0))
                        .unwrap()
                        .junction
                        .color
                };
                (bar(1), bar(28))
            });
            assert_ne!(marked, resting);
            let ink = |pane| if pane == i { marked } else { resting };
            // Eight pixels of inner clearance on a 17 × 37 pitch,
            // two pixels of ink and a centered shared divider.
            let position = |x, y| {
                let column = match x {
                    0 => 119,
                    79 => 137,
                    _ => 128,
                };
                let row = match y {
                    0 => 197,
                    23 => 59,
                    _ => 128,
                };
                (column, row, 24)
            };
            replay.peer.inspect_terminal(|term| {
                let mut strips = 0;
                let mut distinct = 0;
                for cell in term.grid().display_iter() {
                    let x = cell.point.column.0;
                    let y = cell.point.line.0;
                    let rule = term.border(cell.cell).and_then(|set| set.junction);
                    if !matches!(x, 0 | 27 | 53 | 79) && !matches!(y, 0 | 23) {
                        assert!(rule.is_none(), "unexpected rule at {x}, {y}");
                        continue;
                    }
                    let node = rule.unwrap();
                    assert_eq!((node.x, node.y, node.width), position(x, y));
                    if !matches!(x, 27 | 53) {
                        let pane = usize::from(x > 27) + usize::from(x > 53);
                        assert_eq!(node.color, ink(pane));
                        continue;
                    }
                    let west = usize::from(x == 53);
                    let focused = i == west || i == west + 1;
                    assert_eq!(node.color, if focused { marked } else { resting });
                    assert_eq!(node.arm_colors[2..], [None; 2]);
                    if y == 0 || y == 23 {
                        assert_eq!(node.arms, if y == 0 { 2816 } else { 1792 });
                        for (side, arm) in node.arm_colors[..2].iter().enumerate() {
                            let expected = ink(west + side);
                            assert_eq!(arm.unwrap_or(node.color), expected);
                            assert_eq!(arm.is_some(), expected != node.color);
                        }
                    } else {
                        assert_eq!(node.arms, 3072);
                        let [nw, ne, se, sw] = node.fills;
                        assert_eq!((nw, ne), (sw, se));
                        assert_eq!(nw != ne, focused);
                        distinct += usize::from(nw != ne);
                        strips += 1;
                    }
                }
                assert_eq!(strips, 44);
                assert_eq!(distinct, if i == 1 { 44 } else { 22 });
            });
        }
        h.canopy.set_frame_mode(FrameMode::Glyphs);
        replay.draw(&mut h, "glyph fallback", TurnInput::Prepare)?;
        assert!(h.buf().borders().is_empty());
        for x in [27, 53] {
            let divider = h.buf().get(Point::new(x, 1)).unwrap();
            assert_eq!(divider.ch, BoxGlyphs::ROUND.vertical);
        }
        h.canopy.with_root_view(|ctx| {
            let total: u32 = panes.iter().map(|&p| ctx.view_of(p).unwrap().outer.w).sum();
            assert_eq!(total, 76);
        });
    }
    Ok(())
}

#[test]
fn help_keeps_both_joins_when_a_wider_thumb_scrolls_behind_it() -> Result<()> {
    let size = Size::new(80, 24);
    let mut h = Harness::builder(Container::stack())
        .size(size.w, size.h)
        .frame_mode(FrameMode::Precise)
        .build()?;
    let mut features = h.canopy.frame_features();
    features.pitch = Some((17, 37));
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
    // The middle pane's thumb crosses the upper bar, disappears behind
    // Help, and then emerges through the lower bar.
    for (scroll, upper, lower) in [(9, 64, 24), (23, 24, 24), (34, 24, 64)] {
        h.canopy
            .with_root_context(|ctx| ctx.scroll_node(body, ScrollOp::To(Point::new(0, scroll))))?;
        replay.draw(&mut h, "scroll behind Help", TurnInput::Prepare)?;
        replay.peer.inspect_terminal(|term| {
            let at = |x, y| {
                let cell = term
                    .grid()
                    .display_iter()
                    .find(|c| c.point.column.0 == x && c.point.line.0 == y)
                    .unwrap();
                term.border(cell.cell)
                    .and_then(|set| set.junction)
                    .unwrap_or_else(|| panic!("missing rule at {x}, {y} after scroll to {scroll}"))
            };
            for (y, exterior, width) in [(5, 4, upper), (17, 18, lower)] {
                let top = y == 5;
                let join = at(53, y);
                let stem = at(53, exterior);
                let bar = at(52, y);
                assert_eq!((stem.arms, stem.x, stem.width), (3072, 128, width));
                assert_eq!(
                    (join.arms, join.x, join.width),
                    (if top { 1792 } else { 2816 }, 128, 24)
                );
                // The two-pixel bar travels 35 pixels. The arm reaches
                // the outer edge through all 27 pixels beyond that bar.
                let above = (35 * join.y + 128) / 256;
                assert_eq!(if top { above } else { 35 - above }, 27);
                assert_eq!((join.y, join.color), (bar.y, bar.color));
                assert_eq!(join.color, at(54, y).color);
                assert_eq!(join.arm_colors[if top { 2 } else { 3 }], Some(stem.color));
                assert_eq!(join.gap, None);
                let [west, east, _, _] = stem.fills;
                assert_ne!(west, east);
                let inside = bar.fills[if top { 2 } else { 0 }];
                assert!(inside.is_some());
                let expected = if top {
                    [west, east, inside, inside]
                } else {
                    [inside, inside, east, west]
                };
                assert_eq!(join.fills, expected);
            }
        });
    }
    h.canopy.with_root_context(|ctx| {
        ctx.close_modal(token)?;
        ctx.remove_subtree(dialog)
    })?;
    replay.draw(&mut h, "dismiss Help", TurnInput::Prepare)?;
    Ok(())
}

#[test]
fn unframed_columns_reserve_a_centered_divider_and_keep_the_trailing_strip_clear() -> Result<()> {
    let size = Size::new(21, 6);
    let mut h = Harness::builder(Columns::new())
        .size(size.w, size.h)
        .frame_mode(FrameMode::Precise)
        .build()?;
    let mut features = h.canopy.frame_features();
    features.pitch = Some((17, 37));
    h.canopy.set_frame_features(features);
    h.canopy.with_root_context(|ctx| {
        let root = ctx.node_id();
        for _ in 0..2 {
            ctx.add_child(root, Container::column())?;
        }
        Ok(())
    })?;
    let mut replay = Replay::new(size);
    let wire = replay.draw(&mut h, "plain divider", TurnInput::Prepare)?;
    assert!(occurrences(&wire, b"cell-border;junction;3072;128;128;") > 0);
    let runs = h.buf().borders();
    assert_eq!(runs.len(), 1);
    let divider = &runs[0];
    assert_eq!((divider.x, divider.y, divider.len), (10, 0, 6));
    assert!(divider.vertical);
    let rule = &divider.junction;
    assert_eq!((rule.arms, rule.x, rule.y), (3072, 128, 128));
    Ok(())
}

#[test]
fn frame_replay_through_text_resize_and_modal_fade() -> Result<()> {
    let size = Size::new(32, 10);
    let clock = Arc::new(ManualClock::new());
    let (mut h, frame, body) = scene(FrameMode::Precise, size, Arc::clone(&clock))?;
    let mut replay = Replay::new(size);
    replay.draw(&mut h, "first", TurnInput::Prepare)?;
    for text in ["e\u{301}界yz", "", "界一\n界二\n界三"] {
        h.canopy
            .with_root_context(|ctx| ctx.update(body, |t: &mut Text| t.set_text(text)))?;
        replay.draw(&mut h, "text", TurnInput::Prepare)?;
    }
    for next in [Size::new(24, 8), size] {
        replay
            .peer
            .resize_grid_and_pty(next.w as usize, next.h as usize, 1.0)
            .unwrap();
        h.canopy.set_screen_size(next)?;
        replay.draw(&mut h, "resize", TurnInput::Prepare)?;
    }
    let (dialog, token) = h.canopy.with_root_context(|ctx| {
        let root = ctx.node_id();
        let (dialog, text) = Dialog::new().with_title("Open").with_max_width(18).add(
            ctx,
            root,
            Text::new("body\nmore").with_focusable(true),
        )?;
        let token = ctx.open_modal(ModalOptions::new(root, dialog, text).with_dim_target(frame))?;
        Ok((dialog, token))
    })?;
    replay.draw(&mut h, "modal", TurnInput::Prepare)?;
    for _ in 0..2 {
        clock.advance(MODAL_FADE / 2)?;
        let change = replay.draw(&mut h, "fade", TurnInput::Wake)?;
        assert!(!change.is_empty());
    }
    h.canopy.with_root_context(|ctx| {
        ctx.close_modal(token)?;
        ctx.remove_subtree(dialog)
    })?;
    replay.draw(&mut h, "dismiss", TurnInput::Prepare)?;
    Ok(())
}

#[test]
fn frame_replay_recovers_from_interrupted_border_and_screen_switch() -> Result<()> {
    let size = Size::new(32, 10);
    let (mut h, _, body) = scene(FrameMode::Precise, size, Arc::default())?;
    let mut replay = Replay::new(size);
    replay.draw(&mut h, "first", TurnInput::Prepare)?;
    h.canopy.with_root_context(|ctx| ctx.set_focus(body))?;
    // Repeat the focus change and interrupt its first junction. The
    // synchronized output and cursor controls before the DCS can vary.
    let focus = replay.draw(&mut h, "focus", TurnInput::Prepare)?;
    let prefix = b"\x1bP1+bcell-border;junction;";
    let cut = focus
        .windows(prefix.len())
        .position(|w| w == prefix)
        .unwrap()
        + prefix.len();
    h.canopy
        .with_root_context(|ctx| ctx.set_focus(ctx.node_id()))?;
    replay.draw(&mut h, "blur", TurnInput::Prepare)?;
    h.canopy.with_root_context(|ctx| ctx.set_focus(body))?;
    h.canopy.turn(TurnInput::Prepare)?;
    let partial = replay.output.interrupt(&mut h.canopy, cut)?;
    assert!(partial[..cut].ends_with(prefix));
    assert_eq!(partial[cut], 0x18, "cancel the interrupted DCS");
    replay.peer.feed_stream_output(&partial).unwrap();
    replay
        .peer
        .feed_stream_output(&replay.output.emit(&mut h.canopy)?)
        .unwrap();
    replay.check(&h, "retry")?;

    replay
        .peer
        .feed_stream_output(b"\x1b[?1049lshell\x1b[?1049h")
        .unwrap();
    let mut resumed = TerminalOutput::default();
    replay
        .peer
        .feed_stream_output(&resumed.emit(&mut h.canopy)?)
        .unwrap();
    replay.check(&h, "screen switch")
}
