//! The box gym exercises incremental focus independently of geometry changes.

use std::{sync::Arc, time::Duration};

use canopy::{
    NodeId,
    error::Result,
    geom::{Point, PointI32, RectI32, Size},
    input::{key, key::Key, mouse},
    layout::{FrameMode, ScrollAxis},
    render::{EdgeRole, GraphicsCapabilities},
    runtime::{FrameCell, FrameCellTrace, FrameContent},
    testing::harness::Harness,
};

use crate::Demo;

#[test]
fn box_controls_preserve_focus_and_reset_the_layout() -> Result<()> {
    for mode in [FrameMode::Glyphs, FrameMode::Gutters, FrameMode::Precise] {
        let mut h = Harness::from_canopy(Demo::Box.build(false)?, Size::new(80, 24))?;
        h.canopy.set_frame_mode(mode);
        h.render()?;
        let focus = h.canopy.with_root_view(|c| c.focused_node()).unwrap();
        let start = h.buf().capture();
        assert!(h.tbuf().contains_text("Middle"));
        assert!(h.tbuf().contains_text("Double"));
        h.key(Key::parse_spec("Right")?)?;
        h.render()?;
        assert_ne!(h.canopy.with_root_view(|c| c.focused_node()), Some(focus));
        assert_ne!(start, h.buf().capture());
        for key in ["g", "w", "r", "f", "p", "l", "0"] {
            h.key(Key::parse_spec(key)?)?;
            h.render()?;
            let pane = h.find_nodes("**/columns/specimen")?;
            assert_eq!(pane.len(), 3);
            let selected = if key == "0" { 1 } else { 2 };
            assert_eq!(
                h.canopy.with_root_view(|c| c.focused_node()),
                Some(pane[selected])
            );
        }
        assert_eq!(start, h.buf().capture());
    }
    Ok(())
}

/// All coordinates are physical cells, including the status line.
fn pointer(action: mouse::Action, button: mouse::Button, x: i32, y: i32) -> mouse::MouseEvent {
    mouse::MouseEvent {
        action,
        button,
        location: PointI32::new(x, y),
        offset: None,
        modifiers: key::Empty,
    }
}

/// Read each physical rectangle without performing another paint.
fn geometry(h: &Harness, node: NodeId) -> RectI32 {
    h.canopy.with_root_view(|c| c.view_of(node).unwrap().outer)
}

/// A trace must describe exactly the next publication.
fn inspect(h: &mut Harness, x: u32, y: u32) -> Result<Arc<FrameCell>> {
    let request = h.canopy.trace_frame_cell(Point::new(x, y))?;
    h.render()?;
    let FrameCellTrace::Ready(cell) = h.canopy.frame_cell(request) else {
        panic!("missing trace at {x},{y}")
    };
    Ok(cell)
}

#[test]
fn box_dialog_hit_targets_and_corners_follow_each_drag_and_mode_change() -> Result<()> {
    use mouse::{
        Action::{Down, Drag, Up},
        Button::{Left, Right},
    };
    for size in [Size::new(80, 24), Size::new(110, 36)] {
        let mut h = Harness::from_canopy(Demo::Box.build(false)?, size)?;
        let panes = h.find_nodes("**/columns/specimen")?;
        h.key(Key::parse_spec("b")?)?;
        let positions = panes.iter().map(|&id| geometry(&h, id)).collect::<Vec<_>>();
        h.key(Key::parse_spec("Left")?)?;
        assert_eq!(
            panes.iter().map(|&id| geometry(&h, id)).collect::<Vec<_>>(),
            positions
        );
        let focus = h.canopy.with_root_view(|c| c.focused_node());
        assert_eq!(focus, Some(panes[0]));
        h.click_text("1 Help")?;
        let frame = h
            .find_nodes("**/holder/dialog/frame")?
            .into_iter()
            .find(|&id| !geometry(&h, id).is_empty())
            .expect("Help has a visible frame");
        let body = inspect(&mut h, 20, 9)?
            .hit
            .expect("Help body catches the drag");
        assert_eq!(
            geometry(&h, frame),
            RectI32::new(17, 5, 40, 13),
            "{}",
            h.screen()
        );
        assert!(h.find_nodes("**/dialog/frame/body")?.contains(&body));
        for mode in [FrameMode::Glyphs, FrameMode::Gutters, FrameMode::Precise] {
            h.mouse(pointer(Down, Left, 20, 9))?;
            h.key(Key::parse_spec("m")?)?;
            assert_eq!(h.canopy.frame_mode(), mode);
            h.mouse(pointer(Drag, Left, 21, 10))?;
            h.mouse(pointer(Up, Left, 21, 10))?;
            assert_eq!(
                geometry(&h, frame),
                RectI32::new(17, 5, 40, 13),
                "mode switch cancels the old drag"
            );
            assert_eq!(inspect(&mut h, 20, 9)?.hit, Some(body));
            h.mouse(pointer(Down, Left, 20, 9))?;
            h.mouse(pointer(Drag, Left, 21, 10))?;
            h.mouse(pointer(Up, Left, 21, 10))?;
            assert_eq!(geometry(&h, frame), RectI32::new(18, 6, 40, 13));
            h.mouse(pointer(Down, Right, 21, 10))?;
            h.mouse(pointer(Drag, Right, 22, 11))?;
            h.mouse(pointer(Up, Right, 22, 11))?;
            assert_eq!(geometry(&h, frame), RectI32::new(18, 6, 41, 14));
            for (x, y) in [(18, 6), (58, 6), (18, 19), (58, 19)] {
                let cell = inspect(&mut h, x, y)?;
                if mode == FrameMode::Glyphs {
                    assert_eq!(cell.content, FrameContent::Glyph);
                } else {
                    assert!(cell.rule.is_some_and(|r| r.radius > 0), "{x},{y}: {cell:?}");
                }
            }
            for key in ["a", "Up", "shift-Left", "shift-Up"] {
                h.key(Key::parse_spec(key)?)?;
            }
            assert_eq!(geometry(&h, frame), RectI32::new(17, 5, 40, 13));
        }
        h.key(Key::parse_spec("2")?)?;
        let nested = inspect(&mut h, 35, 12)?.hit;
        assert!(nested.is_some() && nested != Some(body));
        h.key(Key::parse_spec("x")?)?;
        assert_eq!(inspect(&mut h, 35, 12)?.hit, Some(body));
        h.key(Key::parse_spec("x")?)?;
        assert_eq!(h.canopy.with_root_view(|c| c.focused_node()), focus);
        assert_ne!(inspect(&mut h, 20, 9)?.hit, Some(body));
        assert_eq!(panes, h.find_nodes("**/columns/specimen")?);
    }
    Ok(())
}

#[test]
fn box_double_track_meets_both_dividers_on_both_sides() -> Result<()> {
    let mut h = Harness::from_canopy(Demo::Box.build(false)?, Size::new(80, 24))?;
    h.canopy.set_frame_mode(FrameMode::Precise);
    for key in ["h", "c", ".", ".", ".", "r", "r", "r", "s"] {
        h.key(Key::parse_spec(key)?)?;
    }
    for x in [27, 53] {
        for (y, arms) in [(5, 1792), (17, 2816)] {
            let cell = inspect(&mut h, x, y)?;
            let j = cell.rule.unwrap();
            assert_eq!(j.arms, arms, "missing divider at {x},{y}");
            assert!(cell.stem.is_some());
            let thumb = x == 27 && y == 17;
            assert_eq!(
                cell.horizontal.unwrap().thickness,
                if thumb { 9 } else { 3 }
            );
            // The right divider carries the pane's thumb into the top rail.
            let pane_thumb = x == 53 && y == 5;
            assert_eq!(
                cell.vertical.unwrap().thickness,
                if pane_thumb { 9 } else { 2 }
            );
        }
    }
    Ok(())
}

#[test]
fn box_scroll_steps_cross_the_divider_and_reset() -> Result<()> {
    for (size, dx) in [(Size::new(80, 24), 0), (Size::new(110, 36), 10)] {
        let mut h = Harness::from_canopy(Demo::Box.build(false)?, size)?;
        h.canopy.set_frame_mode(FrameMode::Precise);
        let track = |h: &Harness| -> Result<mouse::ScrollTrack> {
            Ok(h.canopy
                .scroll_tracks()?
                .into_iter()
                .find(|t| t.axis == ScrollAxis::Horizontal)
                .expect("scrolling dialog"))
        };
        for key in ["h", "c"] {
            h.key(Key::parse_spec(key)?)?;
        }
        for _ in 0..dx {
            h.key(Key::parse_spec("d")?)?;
        }
        let middle = h.find_nodes("**/columns/specimen")?[1];
        let seam = (geometry(&h, middle).left() - 1) as u32;
        assert_eq!(seam, 27 + dx);
        assert!(inspect(&mut h, seam, 5)?.stem.is_some());
        for (start, end) in [(0, 9), (4, 13), (8, 17), (13, 17)] {
            if start > 0 {
                h.key(Key::parse_spec(".")?)?;
            }
            let t = track(&h)?;
            assert_eq!(t.thumb_steps(), start..start + 162);
            let rule = inspect(&mut h, seam, 17)?.rule.unwrap();
            assert_eq!(rule.width, 128);
            assert_eq!(rule.arms, 2816);
            assert_eq!(
                rule.span.map(|s| s.cuts(17)),
                (end < 17).then_some([0, end])
            );
        }
        h.key(Key::parse_spec(",")?)?;
        assert_eq!(track(&h)?.thumb_steps().start, 8);
        h.key(Key::parse_spec("h")?)?;
        assert!(track(&h)?.thumb_only);
        for t in h.canopy.scroll_tracks()?.iter().filter(|t| t.thumb_only) {
            let (x, y) = match t.axis {
                ScrollAxis::Horizontal => (t.thumb_start, t.edge - 1),
                ScrollAxis::Vertical => (t.edge - 1, t.thumb_start + t.thumb_len - 1),
            };
            let bare = inspect(&mut h, x, y)?;
            assert_eq!(bare.content, FrameContent::Blank);
            let rule = bare.rule.unwrap();
            assert_eq!(rule.span.unwrap().width, 0);
            assert_eq!([rule.ne, rule.sw, rule.se], [rule.nw; 3]);
        }
        for key in ["0", "h"] {
            h.key(Key::parse_spec(key)?)?;
        }
        assert_eq!(track(&h)?.thumb_steps().start, 0);
    }
    Ok(())
}

#[test]
fn box_help_replay_and_lens_use_the_composed_seam() -> Result<()> {
    let mut h = Harness::from_canopy(Demo::Box.build(false)?, Size::new(80, 24))?;
    let action = |h: &mut Harness, name: &str| {
        h.script(&format!(
        "canopy.run(command.box_gym.action('{name}'), assert(canopy.find_node('**/box_gym')))\ncanopy.prepare()"))
    };
    action(&mut h, "base")?;
    let before = h.buf().capture();
    let pane = h.find_nodes("**/columns/specimen")?[1];
    assert_eq!(geometry(&h, pane).right(), 53, "{}", h.screen());
    action(&mut h, "help")?;
    action(&mut h, "thumb")?;
    let cell = inspect(&mut h, 53, 5)?;
    assert_eq!(cell.stem_role, Some(EdgeRole::Thumb), "{cell:?}");
    assert!(cell.bar.is_some() && cell.bar != cell.stem);
    action(&mut h, "blank")?;
    assert!(inspect(&mut h, 27, 4)?.rule.is_none());
    action(&mut h, "move")?;
    assert!(inspect(&mut h, 27, 4)?.rule.is_some());
    h.key(Key::parse_spec("i")?)?;
    h.wait_until(Duration::from_secs(1), |h| {
        Ok(h.locate("Simulated pixels").is_some())
    })?;
    h.key(Key::parse_spec("d")?)?;
    h.wait_until(Duration::from_secs(1), |h| {
        Ok(h.locate("(28, 5)").is_some())
    })?;
    h.key(Key::parse_spec("i")?)?;
    action(&mut h, "dismiss")?;
    action(&mut h, "idle")?;
    assert!(
        before == h.buf().capture(),
        "dismissing Help must restore the original frame"
    );
    Ok(())
}

#[test]
fn box_title_moves_from_text_across_a_divider_to_live_video() -> Result<()> {
    for mode in [FrameMode::Glyphs, FrameMode::Gutters, FrameMode::Precise] {
        let mut h = Harness::from_canopy(Demo::Box.build(false)?, Size::new(80, 24))?;
        h.canopy.set_frame_mode(mode);
        h.canopy.set_graphics(GraphicsCapabilities {
            kitty_placeholders: true,
            cell_pixels: Some((17, 37)),
        });
        h.key(Key::parse_spec("b")?)?;
        let panes = h.find_nodes("**/columns/specimen")?;
        assert_eq!(inspect(&mut h, 20, 5)?.content, FrameContent::Text);
        assert_eq!(inspect(&mut h, 30, 5)?.content, FrameContent::Picture);
        assert_eq!(geometry(&h, panes[1]).left() - 1, 27);
        h.key(Key::parse_spec("t")?)?;
        let scroll = |h: &Harness| {
            h.canopy
                .with_root_view(|c| c.view_of(panes[1]).unwrap().scroll.y)
        };
        let offset = scroll(&h);
        assert!(offset > 0);
        h.key(Key::parse_spec("1")?)?;
        let body = inspect(&mut h, 20, 9)?.hit.unwrap();
        let initial = geometry(&h, body);
        assert_eq!(initial.h, 11, "{}", h.screen());
        h.click_text("c Inline")?;
        assert_eq!(geometry(&h, body).h, 10);
        let title = h.locate("Help").unwrap().tl;
        let separate = inspect(&mut h, title.x, title.y)?;
        assert_eq!(separate.caption.as_ref().unwrap().effective, "separate");
        assert!(separate.caption.as_ref().unwrap().tab.is_none());
        h.key(Key::parse_spec("c")?)?;
        assert_eq!(geometry(&h, body), initial);
        h.click_text("k Panel")?;
        for step in 0..=10 {
            if step > 0 {
                h.key(Key::parse_spec("d")?)?;
            }
            let title = h.locate("Help").unwrap().tl;
            assert_eq!(title, Point::new(20 + step, 5));
            let cell = inspect(&mut h, title.x, title.y)?;
            assert_eq!(cell.content, FrameContent::Caption);
            let caption = cell.caption.as_ref().unwrap();
            assert_eq!(caption.effective, "inline");
            assert_eq!(caption.text.tl, title);
            let tab = caption.tab.unwrap();
            assert_eq!((tab.tl.x, tab.w), (title.x - 1, 6));
            assert!(cell.rule.is_none());
            for x in tab.tl.x..tab.right() {
                let bg = h.buf().get(Point::new(x, title.y)).unwrap().style.bg;
                assert_eq!(bg, canopy::rgb!("ffce72"));
            }
        }
        h.key(Key::parse_spec("v")?)?;
        assert!(h.buf().graphics().iter().any(|image| image.revision > 1));
        assert_eq!(inspect(&mut h, 30, 5)?.content, FrameContent::Caption);
        h.key(Key::parse_spec("k")?)?;
        assert_eq!(
            h.buf().get(Point::new(30, 5)).unwrap().style.bg,
            canopy::rgb!("096379")
        );
        h.key(Key::parse_spec("x")?)?;
        assert_eq!(inspect(&mut h, 30, 5)?.content, FrameContent::Picture);
        assert_eq!(scroll(&h), offset);
        assert_eq!(panes, h.find_nodes("**/columns/specimen")?);
    }
    Ok(())
}
