//! Replay a mounted frame through pronk, checking every incremental write
//! against a fresh full draw. Time the Canopy turn and encoding only.

use std::{sync::Arc, time::Instant};

use canopy::{
    TypedId,
    error::Result,
    geom::{Point, PointI32, Size},
    input::{Event, ModalOptions, key, mouse},
    layout::{FrameMode, LayoutOverride, ScrollOp},
    runtime::TurnInput,
    style::{Color, effects::MODAL_FADE},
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
                    decorated += usize::from(a.border(left.cell).is_some());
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
        // Priority must let the focused ink win even when it is thinner.
        // Both widths round to two pixels on the reference grid.
        let mut normal = FrameSpec::pane(BoxGlyphs::ROUND, false);
        normal.set_outline("resting", 30, 0)?;
        let mut marked = FrameSpec::pane(BoxGlyphs::ROUND, true);
        marked.set_outline("marked", 24, 8)?;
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
        for (i, &pane) in panes.iter().enumerate() {
            h.canopy.with_root_context(|ctx| ctx.set_focus(pane))?;
            let wire = replay.draw(&mut h, "pane focus", TurnInput::Prepare)?;
            assert!(occurrences(&wire, b"cell-border;junction;") > 0);
            if i == 0 {
                assert!(occurrences(&wire, b"offset=119") > 0);
                assert!(occurrences(&wire, b"offset=197") > 0);
            }
            let borders = h.buf().borders();
            let color = |priority| {
                borders
                    .iter()
                    .find(|run| run.junction.is_none() && run.stroke.priority == priority)
                    .unwrap()
                    .stroke
                    .color
            };
            let (resting, marked) = (color(0), color(8));
            assert_ne!(resting, marked);
            replay.peer.inspect_terminal(|term| {
                let mut arms = [0; 3];
                let mut distinct = 0;
                for cell in term.grid().display_iter() {
                    let Some(node) = term.border(cell.cell).and_then(|b| b.junction) else {
                        continue;
                    };
                    assert_eq!(node.x, 128);
                    let focused = match cell.point.column.0 {
                        27 => i != 2,
                        53 => i != 0,
                        x => panic!("unexpected divider at {x}"),
                    };
                    assert_eq!(
                        (node.width, node.color),
                        if focused { (24, marked) } else { (30, resting) }
                    );
                    if node.arms != 3072 {
                        let west = usize::from(cell.point.column.0 == 53);
                        for side in 0..2 {
                            let expected = if west + side == i { marked } else { resting };
                            assert_eq!(node.arm_colors[side].unwrap_or(node.color), expected);
                            assert_eq!(node.arm_colors[side].is_some(), expected != node.color);
                        }
                    }
                    assert_eq!(node.arm_colors[2..], [None; 2]);
                    match (node.arms, node.y) {
                        (2816, 197) => arms[0] += 1,
                        (3072, 128) => {
                            arms[1] += 1;
                            let [nw, ne, se, sw] = node.fills;
                            assert_eq!((nw, ne), (sw, se));
                            distinct += usize::from(nw != ne);
                        }
                        (1792, 59) => arms[2] += 1,
                        _ => panic!("unexpected pane junction {node:?}"),
                    }
                }
                assert_eq!(arms, [2, 44, 2]);
                assert_eq!(distinct, if i == 1 { 44 } else { 22 });
            });
        }
        features.arm_colors = false;
        h.canopy.set_frame_features(features);
        let wire = replay.draw(&mut h, "single-color junction peer", TurnInput::Prepare)?;
        assert_eq!(occurrences(&wire, b"cell-border;junction;"), 0);
        assert_eq!(occurrences(&wire, b"offset="), 0);
        assert!(h.buf().borders().iter().any(|run| run.mask == 3072));
        features.junction = false;
        h.canopy.set_frame_features(features);
        let wire = replay.draw(&mut h, "base divider", TurnInput::Prepare)?;
        assert_eq!(occurrences(&wire, b"cell-border;junction;"), 0);
        assert_eq!(occurrences(&wire, b"offset="), 0);
        assert!(h.buf().borders().iter().any(|run| run.mask == 3072));
        h.canopy.with_root_view(|ctx| {
            let total: u32 = panes.iter().map(|&p| ctx.view_of(p).unwrap().outer.w).sum();
            assert_eq!(total, 76);
        });
    }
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
    h.canopy.turn(TurnInput::Prepare)?;
    let partial = replay.output.interrupt(&mut h.canopy, 36)?;
    assert_eq!(occurrences(&partial[..36], b"\x1bP1+bcell-border;"), 1);
    assert_eq!(partial[36], 0x18, "cancel the interrupted DCS");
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
