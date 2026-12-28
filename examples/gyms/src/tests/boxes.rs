//! The box gym moves focus, settings and a floating box over one mounted
//! scene, in every frame mode.

use std::sync::Arc;

use canopy::{
    NodeId,
    error::Result,
    geom::{Point, PointI32, RectI32, Size},
    input::{
        key::{self, Key},
        mouse::{self, ScrollTrack},
    },
    layout::{FrameMode, ScrollAxis},
    render::{EdgeRole, GraphicsCapabilities},
    runtime::{FrameCell, FrameCellTrace, FrameContent},
    testing::harness::Harness,
};

use crate::Demo;

/// Every way to draw a frame.
const MODES: [FrameMode; 3] = [FrameMode::Glyphs, FrameMode::Gutters, FrameMode::Precise];

/// Mount the gym with the panes' dividers in columns 27 and 53.
fn gym(mode: FrameMode) -> Result<Harness> {
    let mut h = Harness::from_canopy(Demo::Box.build(false)?, Size::new(80, 24))?;
    h.canopy.set_frame_mode(mode);
    h.render()?;
    Ok(h)
}

/// Press keys, separated by spaces, with a frame after each.
fn keys(h: &mut Harness, specs: &str) -> Result<()> {
    for spec in specs.split_whitespace() {
        h.key(Key::parse_spec(spec)?)?;
        h.render()?;
    }
    Ok(())
}

/// Return the node with focus.
fn focus(h: &Harness) -> NodeId {
    h.canopy
        .with_root_view(|c| c.focused_node())
        .expect("a box has the focus")
}

/// Return the only node at a path.
fn node(h: &Harness, path: &str) -> Result<NodeId> {
    let nodes = h.find_nodes(path)?;
    assert_eq!(nodes.len(), 1, "{path}");
    Ok(nodes[0])
}

/// Read a physical rectangle without another paint.
fn geometry(h: &Harness, node: NodeId) -> RectI32 {
    h.canopy.with_root_view(|c| c.view_of(node).unwrap().outer)
}

/// Return the bodies of the resting boxes, in reading order.
fn bodies(h: &Harness) -> Result<Vec<NodeId>> {
    let mut bodies = h.find_nodes("**/boxes/**/specimen")?;
    bodies.extend(h.find_nodes("**/boxes/**/image_view")?);
    bodies.sort_by_key(|&id| {
        let rect = geometry(h, id);
        (rect.top(), rect.left())
    });
    Ok(bodies)
}

/// Trace a cell of the next frame.
fn inspect(h: &mut Harness, x: u32, y: u32) -> Result<Arc<FrameCell>> {
    let request = h.canopy.trace_frame_cell(Point::new(x, y))?;
    h.render()?;
    let FrameCellTrace::Ready(cell) = h.canopy.frame_cell(request) else {
        panic!("missing trace at {x},{y}")
    };
    Ok(cell)
}

/// Return the horizontal track of a frame around `body`.
fn track(h: &Harness, body: NodeId) -> Result<ScrollTrack> {
    Ok(h.canopy
        .scroll_tracks()?
        .into_iter()
        .find(|t| t.axis == ScrollAxis::Horizontal && t.target == body)
        .expect("the box scrolls sideways"))
}

/// Send a left-button event at a cell of the screen.
fn pointer(h: &mut Harness, action: mouse::Action, x: i32, y: i32) -> Result<()> {
    h.mouse(mouse::MouseEvent {
        action,
        button: mouse::Button::Left,
        location: PointI32::new(x, y),
        offset: None,
        modifiers: key::Empty,
    })
}

#[test]
fn the_movement_keys_reach_every_box_and_move_nothing() -> Result<()> {
    for [left, down, up, right] in [["h", "j", "k", "l"], ["Left", "Down", "Up", "Right"]] {
        let mut h = gym(FrameMode::Precise)?;
        let boxes = bodies(&h)?;
        assert_eq!(boxes.len(), 12);
        let places = |h: &Harness| boxes.iter().map(|&id| geometry(h, id)).collect::<Vec<_>>();
        let (start, resting) = (h.buf().capture(), places(&h));
        assert_eq!(focus(&h), boxes[0]);
        for (row, back) in [(0..3, down), (3..7, down), (7..12, "")] {
            let first = row.start;
            for id in &boxes[row.start + 1..row.end] {
                keys(&mut h, right)?;
                assert_eq!(focus(&h), *id);
                assert_ne!(h.buf().capture(), start);
            }
            for id in boxes[row].iter().rev().skip(1) {
                keys(&mut h, left)?;
                assert_eq!(focus(&h), *id);
            }
            assert_eq!(focus(&h), boxes[first]);
            keys(&mut h, back)?;
        }
        keys(&mut h, &format!("{up} {up}"))?;
        assert_eq!(focus(&h), boxes[0]);
        assert_eq!(places(&h), resting);
        assert_eq!(h.buf().capture(), start);
    }
    Ok(())
}

#[test]
fn settings_apply_to_every_box_in_place_and_reset() -> Result<()> {
    for mode in MODES {
        let mut h = gym(mode)?;
        let boxes = bodies(&h)?;
        let start = h.buf().capture();
        keys(&mut h, "j l l")?;
        let dashed = focus(&h);
        for (key, presses) in [
            ("w", 4),
            ("c", 5),
            ("r", 4),
            ("p", 3),
            ("f", 2),
            ("s", 2),
            ("t", 3),
        ] {
            let before = h.buf().capture();
            keys(&mut h, key)?;
            // Glyphs have no clearance or radius, and thick glyphs start
            // above the second width.
            if mode == FrameMode::Precise || matches!(key, "p" | "f" | "s" | "t") {
                assert_ne!(h.buf().capture(), before, "{key} in {mode:?}");
            }
            for _ in 1..presses {
                keys(&mut h, key)?;
            }
            assert_eq!(h.buf().capture(), before, "{key} in {mode:?}");
            assert_eq!(focus(&h), dashed);
        }
        keys(&mut h, "w c r p f s t J L Enter l 0")?;
        assert_eq!(bodies(&h)?, boxes);
        assert_eq!(h.buf().capture(), start, "{mode:?}");
    }
    Ok(())
}

#[test]
fn a_floating_box_follows_the_keys_and_the_pointer() -> Result<()> {
    use mouse::Action::{Down, Drag, Up};
    let mut h = gym(FrameMode::Precise)?;
    let boxes = bodies(&h)?;
    let start = h.buf().capture();
    keys(&mut h, "Enter")?;
    let (frame, body) = (
        node(&h, "**/floating/frame")?,
        node(&h, "**/floating/**/specimen")?,
    );
    assert_eq!(focus(&h), body);
    assert_eq!(geometry(&h, frame), RectI32::new(20, 3, 40, 7));
    // The keys that move focus move the box, which stops at the edges.
    keys(&mut h, "h j")?;
    assert_eq!(geometry(&h, frame), RectI32::new(19, 4, 40, 7));
    keys(&mut h, &"k ".repeat(9))?;
    keys(&mut h, "j l")?;
    assert_eq!(geometry(&h, frame), RectI32::new(20, 1, 40, 7));
    keys(&mut h, "j j")?;
    for mode in MODES {
        h.canopy.set_frame_mode(mode);
        h.render()?;
        pointer(&mut h, Down, 24, 5)?;
        pointer(&mut h, Drag, 26, 6)?;
        pointer(&mut h, Up, 26, 6)?;
        assert_eq!(geometry(&h, frame), RectI32::new(22, 4, 40, 7));
        assert_eq!(inspect(&mut h, 26, 6)?.hit, Some(body));
        for (x, y) in [(22, 4), (61, 4), (22, 10), (61, 10)] {
            let cell = inspect(&mut h, x, y)?;
            if mode == FrameMode::Glyphs {
                assert_eq!(cell.content, FrameContent::Glyph);
            } else {
                assert!(cell.rule.is_some_and(|r| r.radius > 0), "{x},{y}: {cell:?}");
            }
        }
        keys(&mut h, "h h k")?;
    }
    // A click behind the box takes the focus and leaves the box there. The
    // movement keys then act on the focus again.
    pointer(&mut h, Down, 5, 5)?;
    assert_eq!(focus(&h), boxes[0]);
    keys(&mut h, "j")?;
    assert_eq!(focus(&h), boxes[3]);
    assert_eq!(geometry(&h, frame), RectI32::new(20, 3, 40, 7));
    keys(&mut h, "k Esc")?;
    assert_eq!(h.buf().capture(), start);
    // The box goes back to the one that it copied.
    keys(&mut h, "j j Enter")?;
    assert!(h.tbuf().contains_text("Mixed"));
    assert_eq!(focus(&h), body);
    keys(&mut h, "Enter")?;
    assert_eq!(focus(&h), boxes[7]);
    Ok(())
}

#[test]
fn a_double_box_meets_both_dividers_on_both_sides() -> Result<()> {
    let mut h = gym(FrameMode::Precise)?;
    // A separate title leaves the top rule whole.
    keys(&mut h, "t j l Enter h h h L L L")?;
    for x in [27, 53] {
        for (y, arms) in [(3, 1792), (9, 2816)] {
            let cell = inspect(&mut h, x, y)?;
            assert_eq!(cell.rule.unwrap().arms, arms, "missing divider at {x},{y}");
            assert!(cell.stem.is_some() && cell.bar != cell.stem);
            // The thumb of the box covers the first divider below, and the
            // thumb of the left pane reaches the rule above.
            let thumb = |on| if on { 9 } else { 3 };
            assert_eq!(cell.horizontal.unwrap().thickness, thumb(x == 27 && y == 9));
            let behind = x == 27 && y == 3;
            assert_eq!(cell.vertical.unwrap().thickness, if behind { 9 } else { 2 });
            assert_eq!(cell.stem_role == Some(EdgeRole::Thumb), behind);
        }
    }
    Ok(())
}

#[test]
fn a_thumb_crosses_a_divider_in_quarter_cells() -> Result<()> {
    let mut h = gym(FrameMode::Precise)?;
    keys(&mut h, "j Enter h h h")?;
    let body = focus(&h);
    for (start, end) in [(0, 9), (4, 13), (8, 17), (13, 17)] {
        assert_eq!(track(&h, body)?.thumb_steps(), start..start + 162);
        let rule = inspect(&mut h, 27, 9)?.rule.unwrap();
        assert_eq!((rule.width, rule.arms), (128, 2816));
        assert_eq!(
            rule.span.map(|s| s.cuts(17)),
            (end < 17).then_some([0, end])
        );
        keys(&mut h, "L")?;
    }
    keys(&mut h, "H H")?;
    assert_eq!(track(&h, body)?.thumb_steps().start, 8);
    // A box starts at the first column each time that it floats.
    keys(&mut h, "Enter Enter")?;
    assert_eq!(track(&h, body)?.thumb_steps().start, 0);
    Ok(())
}

#[test]
fn the_open_look_draws_thumbs_without_rules() -> Result<()> {
    let mut h = gym(FrameMode::Precise)?;
    let bare = h.canopy.scroll_tracks()?;
    let bare = bare.iter().filter(|t| t.thumb_only);
    assert_eq!(bare.count(), 2, "one look leaves two sides open");
    // Two steps leave both thumbs with an end inside a cell.
    keys(&mut h, "j j l l l Enter L L")?;
    let body = focus(&h);
    let mut tracks = h.canopy.scroll_tracks()?;
    tracks.retain(|t| t.target == body);
    assert_eq!(tracks.len(), 2);
    for t in tracks {
        assert!(t.thumb_only);
        let (x, y) = match t.axis {
            ScrollAxis::Horizontal => (t.thumb_start, t.edge - 1),
            ScrollAxis::Vertical => (t.edge - 1, t.thumb_start + t.thumb_len - 1),
        };
        let cell = inspect(&mut h, x, y)?;
        assert_eq!(cell.content, FrameContent::Blank);
        let rule = cell.rule.unwrap();
        assert_eq!(rule.span.unwrap().width, 0);
        assert_eq!([rule.ne, rule.sw, rule.se], [rule.nw; 3]);
    }
    Ok(())
}

#[test]
fn letters_show_through_the_rim_of_a_floating_box_as_it_moves() -> Result<()> {
    // Return the letters that the bottom rule cuts, and their columns.
    fn cut(h: &mut Harness) -> Result<Vec<(u32, char)>> {
        let frame = geometry(h, node(h, "**/floating/frame")?);
        let y = frame.bottom() as u32 - 1;
        let mut letters = Vec::new();
        for x in frame.left() as u32..27 {
            let cell = inspect(h, x, y)?;
            if cell.content == FrameContent::Text {
                assert!(cell.rule.is_some_and(|rule| rule.gap.is_some()));
                letters.push((x, h.buf().get(Point::new(x, y)).unwrap().ch));
            }
        }
        Ok(letters)
    }
    for mode in [FrameMode::Gutters, FrameMode::Precise] {
        for look in ["j", "j l", "j l l", "j l l l", "j j", "j j l"] {
            let mut h = gym(mode)?;
            keys(&mut h, &format!("{look} Enter"))?;
            // "across the" passes under the rim, from the corner to the
            // divider.
            let text = cut(&mut h)?.into_iter().map(|(_, ch)| ch);
            assert_eq!(text.collect::<String>(), "ossthe");
            keys(&mut h, "h")?;
            assert_eq!(cut(&mut h)?[0], (19, 'r'));
            keys(&mut h, "k")?;
            assert_eq!(cut(&mut h)?[0], (19, 'e'));
            // The sides hide whole letters.
            assert_eq!(inspect(&mut h, 19, 5)?.content, FrameContent::Blank);
        }
    }
    Ok(())
}

#[test]
fn a_title_covers_text_a_divider_and_a_picture() -> Result<()> {
    for mode in MODES {
        let mut h = gym(mode)?;
        h.canopy.set_graphics(GraphicsCapabilities {
            kitty_placeholders: true,
            cell_pixels: Some((17, 37)),
        });
        assert_eq!(inspect(&mut h, 18, 3)?.content, FrameContent::Text);
        assert_eq!(inspect(&mut h, 30, 3)?.content, FrameContent::Picture);
        let ground = |h: &Harness, at| h.buf().get(at).unwrap().style.bg;
        let tab = h.locate("Bands").unwrap().tl;
        let amber = ground(&h, tab);
        keys(&mut h, &format!("j j l Enter {}", "h ".repeat(9)))?;
        for step in 0..=16 {
            let title = h.locate("Bands").unwrap().tl;
            assert_eq!(title, Point::new(14 + step, 3));
            let cell = inspect(&mut h, title.x, title.y)?;
            assert_eq!(cell.content, FrameContent::Caption);
            assert!(cell.rule.is_none());
            let caption = cell.caption.as_ref().unwrap();
            assert_eq!(caption.effective, "inline");
            let tab = caption.tab.unwrap();
            assert_eq!((tab.tl.x, tab.w), (title.x - 1, 7));
            for x in tab.tl.x..tab.right() {
                assert_eq!(ground(&h, Point::new(x, title.y)), amber);
            }
            keys(&mut h, "l")?;
        }
        keys(&mut h, "t")?;
        let title = h.locate("Bands").unwrap().tl;
        let cell = inspect(&mut h, title.x, title.y)?;
        let caption = cell.caption.as_ref().unwrap();
        assert_eq!(caption.effective, "separate");
        assert!(caption.tab.is_none());
        keys(&mut h, "Esc")?;
        assert_eq!(inspect(&mut h, 30, 3)?.content, FrameContent::Picture);
    }
    Ok(())
}
