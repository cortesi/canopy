//! Tests of widgets that let the pointer pass through to the nodes beneath.

use std::cell::RefCell;

use super::*;
use crate::{
    Context, ViewContext,
    error::Result,
    geom::{Point, PointI32},
    input::{Event, ModalOptions, key, mouse},
    layout::{Align, Direction, Edges, Layout, ScrollAxis},
    testing::backend::TestRender,
    widget::{EventOutcome, Widget},
};

thread_local! {
    /// Each mouse event a probe received: its name and the action.
    static SEEN: RefCell<Vec<(&'static str, mouse::Action)>> = const { RefCell::new(Vec::new()) };
}

/// Takes the log.
fn seen() -> Vec<(&'static str, mouse::Action)> {
    SEEN.with(|seen| seen.take())
}

/// Takes the log without the `Leave` events that hover tracking adds.
fn routed() -> Vec<(&'static str, mouse::Action)> {
    seen()
        .into_iter()
        .filter(|(_, action)| *action != mouse::Action::Leave)
        .collect()
}

/// A widget that logs each mouse event, takes focus on a click, and can
/// capture the mouse.
struct Probe {
    /// Name in the log.
    name: &'static str,
    /// Whether a press captures the mouse.
    capture: bool,
}

impl Widget for Probe {
    fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        let Event::Mouse(m) = event else {
            return Ok(EventOutcome::Ignore);
        };
        SEEN.with(|seen| seen.borrow_mut().push((self.name, m.action)));
        if m.action == mouse::Action::Down {
            ctx.set_focus(ctx.node_id())?;
            if self.capture {
                ctx.capture_mouse()?;
            }
            return Ok(EventOutcome::Handle);
        }
        Ok(EventOutcome::Ignore)
    }

    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }
}

/// A full-size layer that places its child at the bottom right and lets the
/// pointer through everywhere else.
struct Layer;

impl Widget for Layer {
    fn on_event(&mut self, event: &Event, _ctx: &mut dyn Context) -> Result<EventOutcome> {
        if let Event::Mouse(m) = event {
            SEEN.with(|seen| seen.borrow_mut().push(("layer", m.action)));
        }
        Ok(EventOutcome::Ignore)
    }

    fn accept_pointer(&self, _ctx: &dyn ViewContext) -> bool {
        false
    }
}

/// The nodes of the fixture tree.
struct Tree {
    /// Application.
    canopy: Canopy,
    /// The node that fills the screen beneath the layer.
    app: NodeId,
    /// The pass-through layer over it.
    layer: NodeId,
    /// The layer's child: four by one cells at the bottom right, inset by one.
    badge: NodeId,
}

/// Builds a 20 by 6 screen: `app` fills it, and the pass-through `layer`
/// stacks over it with `badge` at columns 15 to 18 of row 4.
fn tree(capture: bool) -> Result<Tree> {
    SEEN.with(|seen| seen.borrow_mut().clear());
    let mut canopy = CanopyBuilder::new().build()?;
    let root = canopy.core.root;
    canopy
        .core
        .set_layout_of(root, Layout::fill().direction(Direction::Stack))?;
    let app = canopy.core.add_child_to_boxed(
        root,
        Box::new(Probe {
            name: "app",
            capture,
        }),
    )?;
    canopy.core.set_layout_of(app, Layout::fill())?;
    let layer = canopy.core.add_child_to_boxed(root, Box::new(Layer))?;
    canopy.core.set_layout_of(
        layer,
        Layout::fill()
            .direction(Direction::Stack)
            .align_horizontal(Align::End)
            .align_vertical(Align::End)
            .padding(Edges::new(0, 1, 1, 0)),
    )?;
    let badge = canopy.core.add_child_to_boxed(
        layer,
        Box::new(Probe {
            name: "badge",
            capture: false,
        }),
    )?;
    canopy
        .core
        .set_layout_of(badge, Layout::fill().fixed_width(4).fixed_height(1))?;
    canopy.set_screen_size(Size::new(20, 6))?;
    canopy.render(&mut TestRender::new())?;
    Ok(Tree {
        canopy,
        app,
        layer,
        badge,
    })
}

/// Sends one mouse event at a screen cell.
fn mouse_at(canopy: &mut Canopy, action: mouse::Action, x: i32, y: i32) -> Result<()> {
    let button = match action {
        mouse::Action::Down | mouse::Action::Up | mouse::Action::Drag => mouse::Button::Left,
        _ => mouse::Button::None,
    };
    canopy.event(&Event::Mouse(mouse::MouseEvent {
        offset: None,
        action,
        button,
        modifiers: key::Empty,
        location: PointI32 { x, y },
    }))
}

#[test]
fn locate_node_passes_over_the_layer_but_not_its_child() -> Result<()> {
    let Tree {
        canopy,
        app,
        layer,
        badge,
    } = tree(false)?;
    let at = |x, y| canopy.core.locate_node(canopy.core.root, Point { x, y });
    assert_eq!(at(2, 1)?, Some(app), "the layer's empty area is the app's");
    assert_eq!(at(16, 4)?, Some(badge), "the layer's child is a target");
    assert_eq!(at(16, 5)?, Some(app), "the padding passes through too");
    assert_ne!(at(19, 0)?, Some(layer));
    Ok(())
}

#[test]
fn a_click_and_a_wheel_over_the_layer_reach_the_app() -> Result<()> {
    let Tree {
        mut canopy, app, ..
    } = tree(false)?;
    mouse_at(&mut canopy, mouse::Action::Down, 2, 1)?;
    mouse_at(&mut canopy, mouse::Action::ScrollDown, 3, 2)?;
    assert_eq!(
        seen(),
        [
            ("app", mouse::Action::Down),
            ("app", mouse::Action::ScrollDown)
        ],
        "the layer sees nothing"
    );
    assert_eq!(canopy.core.focus, Some(app), "the click focused the app");
    Ok(())
}

#[test]
fn a_click_on_the_layer_child_reaches_the_child() -> Result<()> {
    let Tree {
        mut canopy, badge, ..
    } = tree(false)?;
    mouse_at(&mut canopy, mouse::Action::Down, 15, 4)?;
    assert_eq!(seen(), [("badge", mouse::Action::Down)]);
    assert_eq!(canopy.core.focus, Some(badge));
    Ok(())
}

#[test]
fn hover_leaves_the_app_for_the_child_and_back() -> Result<()> {
    let Tree { mut canopy, .. } = tree(false)?;
    mouse_at(&mut canopy, mouse::Action::Moved, 2, 1)?;
    mouse_at(&mut canopy, mouse::Action::Moved, 16, 4)?;
    mouse_at(&mut canopy, mouse::Action::Moved, 2, 1)?;
    let leaves = seen()
        .into_iter()
        .filter(|(_, action)| *action == mouse::Action::Leave)
        .map(|(name, _)| name)
        .collect::<Vec<_>>();
    assert_eq!(
        leaves,
        ["app", "badge", "layer"],
        "the pointer leaves the app for the child, then the child and the layer \
         that holds it for the app"
    );
    Ok(())
}

#[test]
fn a_capture_holds_the_pointer_over_the_layer_child() -> Result<()> {
    let Tree { mut canopy, .. } = tree(true)?;
    mouse_at(&mut canopy, mouse::Action::Down, 2, 1)?;
    mouse_at(&mut canopy, mouse::Action::Drag, 16, 4)?;
    assert_eq!(
        routed(),
        [("app", mouse::Action::Down), ("app", mouse::Action::Drag)],
        "the capture takes the drag over the child"
    );
    Ok(())
}

#[test]
fn a_drag_that_starts_in_a_modal_goes_on_outside_it() -> Result<()> {
    // Regression: the modal took the drag and the release outside it, so the
    // widget inside held a drag that had ended.
    let Tree {
        mut canopy, app, ..
    } = tree(true)?;
    let root = canopy.core.root;
    canopy.core.open_modal(ModalOptions::new(root, app, app))?;
    mouse_at(&mut canopy, mouse::Action::Down, 2, 1)?;
    // The child stands outside the modal, and the last place is off the screen.
    for (action, x, y) in [
        (mouse::Action::Drag, 16, 4),
        (mouse::Action::Moved, 16, 4),
        (mouse::Action::Down, 16, 4),
        (mouse::Action::ScrollDown, 16, 4),
        (mouse::Action::Up, 50, 50),
    ] {
        mouse_at(&mut canopy, action, x, y)?;
    }
    assert_eq!(
        routed(),
        [
            ("app", mouse::Action::Down),
            ("app", mouse::Action::Drag),
            ("app", mouse::Action::Moved),
            ("app", mouse::Action::Up)
        ],
        "the capture takes the motion and the release, and no press or wheel step"
    );

    canopy.core.clear_mouse_capture()?;
    mouse_at(&mut canopy, mouse::Action::Drag, 16, 4)?;
    mouse_at(&mut canopy, mouse::Action::Up, 16, 4)?;
    assert_eq!(routed(), [], "without a capture, the modal takes them");
    Ok(())
}

#[test]
fn a_modal_admits_a_click_that_passes_through_the_layer() -> Result<()> {
    let Tree {
        mut canopy, app, ..
    } = tree(false)?;
    let root = canopy.core.root;
    canopy.core.open_modal(ModalOptions::new(root, app, app))?;
    mouse_at(&mut canopy, mouse::Action::Down, 2, 1)?;
    mouse_at(&mut canopy, mouse::Action::Down, 16, 4)?;
    assert_eq!(
        routed(),
        [("app", mouse::Action::Down)],
        "the modal admits the app beneath the layer, and not the child outside it"
    );
    Ok(())
}

#[test]
fn the_overlay_modal_opened_last_is_on_top() -> Result<()> {
    let Tree {
        mut canopy, app, ..
    } = tree(false)?;
    let root = canopy.core.root;
    // Mounted in this order, the second would cover the first.
    let mut overlay = |name| -> Result<NodeId> {
        let node = canopy.core.add_child_to_boxed(
            root,
            Box::new(Probe {
                name,
                capture: false,
            }),
        )?;
        canopy.core.set_layout_of(node, Layout::fill())?;
        canopy.core.set_hidden(node, true)?;
        Ok(node)
    };
    let first = overlay("first")?;
    let second = overlay("second")?;
    let open = |canopy: &mut Canopy, owner, modal| {
        canopy
            .core
            .open_modal(ModalOptions::new(owner, modal, modal))
    };
    open(&mut canopy, app, second)?;
    open(&mut canopy, second, first)?;
    canopy.render(&mut TestRender::new())?;
    let order = canopy.core.paint_order(root).into_owned();
    let position = |node| order.iter().position(|child| *child == node);
    assert!(position(first) > position(second), "{order:?}");
    assert_eq!(
        canopy.core.locate_node(root, Point { x: 2, y: 1 })?,
        Some(first)
    );
    mouse_at(&mut canopy, mouse::Action::Down, 2, 1)?;
    assert_eq!(routed(), [("first", mouse::Action::Down)]);
    Ok(())
}

/// A frame whose divider follows the middle of its current view.
struct FrameProbe;

impl Widget for FrameProbe {
    fn owns_scrollbars(&self) -> bool {
        true
    }

    fn scroll_tracks(&self, ctx: &dyn ViewContext) -> Result<Vec<mouse::ScrollTrack>> {
        let Some(&target) = ctx.children_of(ctx.node_id()).first() else {
            return Ok(Vec::new());
        };
        if ctx.view_of(target).is_none_or(|view| view.outer.w == 0) {
            return Ok(Vec::new());
        }
        let outer = ctx.view().outer;
        Ok(vec![mouse::ScrollTrack {
            owner: ctx.node_id(),
            target,
            axis: ScrollAxis::Vertical,
            edge: outer.w / 2,
            gutter: None,
            start: 0,
            len: outer.h,
            exposed_start: 1,
            exposed_end: outer.h * 2 - 1,
            thumb_start: 1,
            thumb_len: 2,
            thumb_pitch: 1,
            thumb_lead: 0,
            thumb_trail: 0,
            thumb_only: false,
        }])
    }

    fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        if let Event::Mouse(m) = event
            && let Some(hit) = ctx.track_hit()
        {
            assert_eq!(hit.position, m.location.y as u32);
            assert!(m.offset.is_some());
            SEEN.with(|seen| seen.borrow_mut().push(("track", m.action)));
            if m.action == mouse::Action::Down {
                ctx.capture_mouse()?;
            }
            return Ok(EventOutcome::Handle);
        }
        Ok(EventOutcome::Ignore)
    }
}

fn frame_tree() -> Result<(Canopy, NodeId, NodeId)> {
    seen();
    let mut canopy = CanopyBuilder::new().build()?;
    let root = canopy.core.root;
    let owner = canopy.core.add_child_to_boxed(root, Box::new(FrameProbe))?;
    let target = canopy.core.add_child_to_boxed(
        owner,
        Box::new(Probe {
            name: "text",
            capture: false,
        }),
    )?;
    canopy.core.set_layout_of(owner, Layout::fill())?;
    canopy.core.set_layout_of(target, Layout::fill())?;
    canopy.set_screen_size(Size::new(40, 6))?;
    canopy.render(&mut TestRender::new())?;
    Ok((canopy, owner, target))
}

fn pixel(x: i32, y: i32, action: mouse::Action) -> Event {
    Event::Mouse(mouse::MouseEvent {
        action,
        button: mouse::Button::Left,
        modifiers: key::Empty,
        location: PointI32 {
            x: x.div_euclid(9),
            y: y.div_euclid(18),
        },
        offset: Some(mouse::CellOffset {
            x: x.rem_euclid(9) as u16,
            y: y.rem_euclid(18) as u16,
            width: 9,
            height: 18,
        }),
    })
}

#[test]
fn track_routes_both_halves_before_text_and_keeps_cell_centers() -> Result<()> {
    let (mut canopy, owner, _) = frame_tree()?;
    for (x, y, destination) in [
        (179, 36, "track"),
        (180, 36, "track"),
        (175, 36, "text"),
        (184, 36, "text"),
        (179, 8, "text"),
        (180, 9, "track"),
    ] {
        canopy.event(&pixel(x, y, mouse::Action::Down))?;
        assert_eq!(routed(), [(destination, mouse::Action::Down)], "at {x},{y}");
        if destination == "track" {
            assert_eq!(canopy.core.mouse_capture, Some(owner));
            canopy.event(&Event::FocusLost)?;
            assert_eq!(canopy.core.mouse_capture, None);
        }
    }
    canopy.event(&pixel(180, 20, mouse::Action::ScrollUp))?;
    mouse_at(&mut canopy, mouse::Action::Down, 20, 2)?;
    assert_eq!(
        routed(),
        [
            ("track", mouse::Action::ScrollUp),
            ("text", mouse::Action::Down)
        ]
    );
    Ok(())
}

#[test]
fn track_uses_settled_geometry_before_paint_and_drops_a_stale_drag() -> Result<()> {
    let (mut canopy, owner, target) = frame_tree()?;
    let down = mouse::Action::Down;
    canopy.event(&pixel(180, 18, down))?;
    assert_eq!(canopy.core.mouse_capture, Some(owner));
    canopy.turn(TurnInput::Events(vec![
        Event::Resize(Size::new(50, 6)),
        pixel(180, 18, down),
        pixel(224, 18, down),
    ]))?;
    assert_eq!(routed(), [("track", down), ("text", down), ("track", down)]);
    assert_eq!(canopy.core.mouse_capture, Some(owner));
    canopy.core.set_hidden(target, true)?;
    canopy.turn(TurnInput::Events(vec![pixel(-9, 15, mouse::Action::Drag)]))?;
    assert_eq!(canopy.core.mouse_capture, None);
    Ok(())
}

#[test]
fn track_splits_at_an_overlay_but_survives_a_transparent_layer() -> Result<()> {
    let (mut canopy, _, _) = frame_tree()?;
    let root = canopy.core.root;
    canopy
        .core
        .set_layout_of(root, Layout::fill().direction(Direction::Stack))?;
    let layer = canopy.core.add_child_to_boxed(root, Box::new(Layer))?;
    canopy
        .core
        .set_layout_of(layer, Layout::fill().padding(Edges::new(2, 0, 2, 0)))?;
    let badge = canopy.core.add_child_to_boxed(
        layer,
        Box::new(Probe {
            name: "badge",
            capture: false,
        }),
    )?;
    canopy.core.set_layout_of(badge, Layout::fill())?;
    canopy.render(&mut TestRender::new())?;
    let spans: Vec<_> = canopy
        .scroll_tracks()?
        .into_iter()
        .map(|t| (t.exposed_start, t.exposed_end))
        .collect();
    assert_eq!(spans, [(1, 4), (8, 11)]);
    canopy.event(&pixel(179, 36, mouse::Action::Down))?;
    assert_eq!(routed(), [("badge", mouse::Action::Down)]);
    Ok(())
}
