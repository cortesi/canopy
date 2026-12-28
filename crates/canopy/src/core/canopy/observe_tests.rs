//! Scroll and layout observation: which changes poll an observer, when the
//! poll runs, and when the observation ends.

use std::{any::Any, cell::Cell, rc::Rc, sync::Arc, time::Duration};

use super::*;
use crate::{
    Context, ViewContext,
    error::{Error, Result},
    geom::{Point, PointI32, Rect, Size},
    input::{Event, key, mouse},
    layout::{
        CanvasContext, Edges, FrameMode, Layout, LayoutOverride, MeasureConstraints, Measurement,
        RevealAlign, ScrollDirection, ScrollOp,
    },
    render::Render,
    testing::ManualClock,
    widget::Widget,
};

/// A one-row widget that counts its polls.
struct Observer {
    /// Polls so far.
    polls: Rc<Cell<usize>>,
}

impl Widget for Observer {
    fn layout(&self) -> Layout {
        Layout::column().fixed_height(1)
    }

    fn poll(&mut self, _ctx: &mut dyn Context) -> Result<Option<Duration>> {
        self.polls.set(self.polls.get() + 1);
        Ok(None)
    }
}

/// A focusable surface that fills its space and scrolls a 100 by 100 canvas.
struct Surface;

impl Widget for Surface {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }

    fn canvas(&self, _view: Size, _ctx: &CanvasContext) -> Size {
        Size::new(100, 100)
    }
}

/// A fill-sized column that stacks its children.
struct Column;

impl Widget for Column {
    fn layout(&self) -> Layout {
        Layout::fill()
    }
}

/// An application with an observer row above a surface it observes.
struct Fixture {
    canopy: Canopy,
    observer: NodeId,
    surface: NodeId,
    polls: Rc<Cell<usize>>,
}

impl Fixture {
    fn new() -> Result<Self> {
        let polls = Rc::new(Cell::new(0));
        let mut canopy = CanopyBuilder::new().build()?;
        canopy.set_clock_for_testing(Arc::new(ManualClock::new()))?;
        let root: NodeId = canopy.replace_root(Column)?.into();
        let observer = canopy.core.create_detached(Observer {
            polls: Rc::clone(&polls),
        })?;
        canopy.core.attach(root, observer)?;
        let surface = canopy.core.create_detached(Surface)?;
        canopy.core.attach(root, surface)?;
        canopy.core.set_focus(surface)?;
        canopy.set_screen_size(Size::new(10, 4))?;
        canopy.turn(TurnInput::Prepare)?;
        canopy.with_context(observer, |ctx| ctx.observe_scroll(surface))?;
        polls.set(0);
        Ok(Self {
            canopy,
            observer,
            surface,
            polls,
        })
    }

    /// Run one turn and return the polls it made.
    fn turn(&mut self, input: TurnInput) -> Result<usize> {
        self.polls.set(0);
        self.canopy.turn(input)?;
        Ok(self.polls.get())
    }

    /// Return the surface's scroll offset as its view reports it.
    fn offset(&self) -> Point {
        self.canopy.core.nodes[self.surface].view.scroll
    }

    /// Return a wheel event over the surface.
    fn wheel(action: mouse::Action) -> Event {
        Event::Mouse(mouse::MouseEvent {
            offset: None,
            action,
            button: mouse::Button::None,
            modifiers: key::Empty,
            location: PointI32 { x: 0, y: 2 },
        })
    }
}

#[test]
fn a_wheel_default_scroll_polls_the_observer_in_the_same_turn() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let polls = fixture.turn(TurnInput::Events(vec![Fixture::wheel(
        mouse::Action::ScrollDown,
    )]))?;
    assert_eq!(polls, 1);
    assert!(fixture.offset().y > 0, "the wheel scrolled the surface");
    Ok(())
}

#[test]
fn a_key_that_scrolls_through_navigation_polls_the_observer() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.canopy.eval_script(
        r#"canopy.bind({ key = "down", description = "Down", action = "canopy.nav.down" })"#,
    )?;
    let down = key::Key::parse_spec("down")?;
    assert_eq!(fixture.turn(TurnInput::Events(vec![Event::Key(down)]))?, 1);
    assert_eq!(fixture.offset().y, 1);
    Ok(())
}

#[test]
fn scroll_node_and_a_reveal_poll_the_observer() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let (observer, surface) = (fixture.observer, fixture.surface);
    fixture.canopy.with_context(observer, |ctx| {
        ctx.scroll_node(surface, ScrollOp::Lines(ScrollDirection::Down, 5))
    })?;
    assert_eq!(fixture.turn(TurnInput::Wake)?, 1);
    assert_eq!(fixture.offset().y, 5);

    // A reveal moves the offset while the frame lays out, so the poll runs on
    // the next turn.
    fixture.canopy.with_context(surface, |ctx| {
        ctx.reveal_area(Rect::new(0, 50, 1, 1), RevealAlign::Nearest);
        Ok(())
    })?;
    assert_eq!(fixture.turn(TurnInput::Wake)?, 0);
    assert_eq!(fixture.turn(TurnInput::Wake)?, 1);
    assert_eq!(fixture.offset().y, 48);
    Ok(())
}

#[test]
fn a_scroll_that_moves_nothing_does_not_poll() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let wheel_up = Fixture::wheel(mouse::Action::ScrollUp);
    assert_eq!(fixture.turn(TurnInput::Events(vec![wheel_up]))?, 0);
    let (observer, surface) = (fixture.observer, fixture.surface);
    let outcome = fixture.canopy.with_context(observer, |ctx| {
        ctx.scroll_node(surface, ScrollOp::To(Point::ZERO))
    })?;
    assert!(!outcome.changed());
    assert_eq!(fixture.turn(TurnInput::Wake)?, 0);
    Ok(())
}

#[test]
fn observing_twice_polls_once() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let (observer, surface) = (fixture.observer, fixture.surface);
    fixture
        .canopy
        .with_context(observer, |ctx| ctx.observe_scroll(surface))?;
    assert_eq!(fixture.canopy.core.nodes[surface].scroll_observers.len(), 1);
    let wheel = Fixture::wheel(mouse::Action::ScrollDown);
    assert_eq!(fixture.turn(TurnInput::Events(vec![wheel]))?, 1);
    Ok(())
}

#[test]
fn removing_the_observer_ends_the_observation() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.canopy.core.remove_subtree(fixture.observer)?;
    let wheel = Fixture::wheel(mouse::Action::ScrollDown);
    fixture.canopy.turn(TurnInput::Events(vec![wheel]))?;
    assert!(fixture.offset().y > 0, "the surface still scrolls");
    assert_eq!(fixture.polls.get(), 0);
    assert!(
        fixture.canopy.core.nodes[fixture.surface]
            .scroll_observers
            .is_empty(),
        "the scroll dropped the expired observer"
    );
    Ok(())
}

#[test]
fn removing_the_observed_node_ends_the_observation() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let (observer, surface) = (fixture.observer, fixture.surface);
    fixture.canopy.core.remove_subtree(surface)?;
    assert_eq!(fixture.turn(TurnInput::Prepare)?, 0);
    assert!(matches!(
        fixture
            .canopy
            .with_context(observer, |ctx| ctx.observe_scroll(surface)),
        Err(Error::NodeNotFound(id)) if id == surface
    ));
    Ok(())
}

/// A one-row widget that shows the width of the nodes it observes, as its
/// last poll read it.
struct Meter {
    /// Polls so far.
    polls: Rc<Cell<usize>>,
    /// Nodes to read.
    observed: Vec<NodeId>,
    /// Text of the last poll.
    text: String,
    /// What each poll does after it read the sizes.
    after: Option<AfterPoll>,
}

/// Work of a poll that has read the sizes.
type AfterPoll = Box<dyn FnMut(&mut dyn Context) -> Result<()>>;

impl Widget for Meter {
    fn layout(&self) -> Layout {
        Layout::column().flex_horizontal(1).fixed_height(1)
    }

    fn poll(&mut self, ctx: &mut dyn Context) -> Result<Option<Duration>> {
        self.polls.set(self.polls.get() + 1);
        self.text = self
            .observed
            .iter()
            .map(|node| ctx.view_of(*node).map_or(0, |view| view.outer.w))
            .map(|width| format!("[{width}]"))
            .collect();
        if let Some(after) = &mut self.after {
            after(ctx)?;
        }
        Ok(None)
    }

    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        render.text("", ctx.view().outer_rect_local().line(0), &self.text)
    }
}

/// An application with a meter over a header of one row and a surface that
/// scrolls. The meter observes the surface.
struct Resized {
    canopy: Canopy,
    root: NodeId,
    meter: NodeId,
    header: NodeId,
    surface: NodeId,
    polls: Rc<Cell<usize>>,
}

impl Resized {
    /// Build the application, 10 cells wide and 8 high, and run its first
    /// frame.
    fn new() -> Result<Self> {
        let mut resized = Self::unprepared()?;
        assert_eq!(resized.turn(TurnInput::Prepare)?, 2, "mount, then size");
        Ok(resized)
    }

    /// Build the application without a frame.
    fn unprepared() -> Result<Self> {
        let polls = Rc::new(Cell::new(0));
        let mut canopy = CanopyBuilder::new().build()?;
        canopy.set_clock_for_testing(Arc::new(ManualClock::new()))?;
        let root: NodeId = canopy.replace_root(Column)?.into();
        let surface = canopy.core.create_detached(Surface)?;
        let meter = canopy.core.create_detached(Meter {
            polls: Rc::clone(&polls),
            observed: vec![surface],
            text: String::new(),
            after: None,
        })?;
        let header = canopy.core.create_detached(Column)?;
        canopy
            .core
            .set_children(root, vec![meter, header, surface])?;
        canopy.core.set_layout_override(
            header,
            LayoutOverride::new().flex_horizontal(1).fixed_height(1),
        )?;
        canopy.core.set_layout_override(
            surface,
            LayoutOverride::new().flex_horizontal(1).fixed_height(3),
        )?;
        canopy.core.set_focus(surface)?;
        canopy.set_screen_size(Size::new(10, 8))?;
        canopy.with_context(meter, |ctx| ctx.observe_layout(surface))?;
        Ok(Self {
            canopy,
            root,
            meter,
            header,
            surface,
            polls,
        })
    }

    /// Run one turn and return the polls of the meter in it.
    fn turn(&mut self, input: TurnInput) -> Result<usize> {
        self.polls.set(0);
        self.canopy.turn(input)?;
        Ok(self.polls.get())
    }

    /// Give `node` the fixed height `height` and a width that fills.
    fn set_height(&mut self, node: NodeId, height: u32) -> Result<()> {
        self.canopy.core.set_layout_override(
            node,
            LayoutOverride::new()
                .flex_horizontal(1)
                .fixed_height(height),
        )
    }

    /// Have each poll of the meter run `after`.
    fn after_poll(
        &mut self,
        after: impl FnMut(&mut dyn Context) -> Result<()> + 'static,
    ) -> Result<()> {
        self.canopy
            .core
            .with_widget_dyn_mut(self.meter, |widget, _| {
                (widget as &mut dyn Any)
                    .downcast_mut::<Meter>()
                    .expect("the meter")
                    .after = Some(Box::new(after));
            })
    }

    /// Return the row of the meter in the published frame.
    fn shown(&self) -> String {
        let snapshot = self.canopy.snapshot().expect("a frame");
        let text = snapshot.buffer.screen_text();
        text.lines()
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_string()
    }
}

#[test]
fn the_first_layout_polls_once_before_the_frame_paints() -> Result<()> {
    let mut resized = Resized::unprepared()?;
    // The mount polls the meter before the layout, and the size after it.
    assert_eq!(resized.turn(TurnInput::Prepare)?, 2);
    assert_eq!(resized.shown(), "[10]");
    assert_eq!(resized.turn(TurnInput::Wake)?, 0, "the size has settled");
    Ok(())
}

#[test]
fn a_resize_polls_once_and_its_frame_shows_the_poll() -> Result<()> {
    let mut resized = Resized::new()?;
    let resize = Event::Resize(Size::new(20, 8));
    assert_eq!(resized.turn(TurnInput::Events(vec![resize]))?, 1);
    assert_eq!(resized.shown(), "[20]");
    // A change of the height alone counts too.
    let surface = resized.surface;
    resized.set_height(surface, 2)?;
    assert_eq!(resized.turn(TurnInput::Prepare)?, 1);
    assert_eq!(resized.turn(TurnInput::Wake)?, 0);
    Ok(())
}

#[test]
fn a_change_of_the_content_alone_polls() -> Result<()> {
    let mut resized = Resized::new()?;
    let surface = resized.surface;
    resized.canopy.core.set_layout_override(
        surface,
        LayoutOverride::new()
            .flex_horizontal(1)
            .fixed_height(3)
            .padding(Edges::all(1)),
    )?;
    assert_eq!(resized.turn(TurnInput::Prepare)?, 1);
    Ok(())
}

#[test]
fn a_scroll_and_a_move_do_not_poll() -> Result<()> {
    let mut resized = Resized::new()?;
    let (meter, header, surface) = (resized.meter, resized.header, resized.surface);
    resized.canopy.with_context(meter, |ctx| {
        ctx.scroll_node(surface, ScrollOp::Lines(ScrollDirection::Down, 5))
    })?;
    assert_eq!(resized.turn(TurnInput::Prepare)?, 0);
    let top = |resized: &Resized| resized.canopy.core.nodes[surface].view.outer.tl.y;
    assert_eq!(top(&resized), 2);
    resized.set_height(header, 3)?;
    assert_eq!(resized.turn(TurnInput::Prepare)?, 0);
    assert_eq!(top(&resized), 4, "the surface moved");
    Ok(())
}

#[test]
fn hiding_and_showing_each_poll_once() -> Result<()> {
    let mut resized = Resized::new()?;
    resized.canopy.core.set_hidden(resized.surface, true)?;
    assert_eq!(resized.turn(TurnInput::Prepare)?, 1);
    assert_eq!(resized.shown(), "[0]");
    assert_eq!(resized.turn(TurnInput::Prepare)?, 0);
    resized.canopy.core.set_hidden(resized.surface, false)?;
    assert_eq!(resized.turn(TurnInput::Prepare)?, 1);
    assert_eq!(resized.shown(), "[10]");
    Ok(())
}

#[test]
fn an_observer_of_two_nodes_polls_once_in_a_frame() -> Result<()> {
    let mut resized = Resized::new()?;
    let (meter, header, surface) = (resized.meter, resized.header, resized.surface);
    resized.canopy.with_context(meter, |ctx| {
        ctx.observe_layout(header)?;
        // The same observation again changes nothing.
        ctx.observe_layout(surface)
    })?;
    assert_eq!(
        resized.turn(TurnInput::Prepare)?,
        1,
        "the first of the header"
    );
    let resize = Event::Resize(Size::new(20, 8));
    assert_eq!(resized.turn(TurnInput::Events(vec![resize]))?, 1);
    Ok(())
}

#[test]
fn a_size_that_the_poll_changes_polls_in_the_next_frame() -> Result<()> {
    let mut resized = Resized::new()?;
    let surface = resized.surface;
    resized.after_poll(move |ctx| {
        ctx.set_layout_override(
            surface,
            LayoutOverride::new().fixed_width(6).fixed_height(3),
        )
    })?;
    let resize = Event::Resize(Size::new(20, 8));
    assert_eq!(resized.turn(TurnInput::Events(vec![resize]))?, 1);
    let width = |resized: &Resized| resized.canopy.core.nodes[surface].view.outer.w;
    assert_eq!(width(&resized), 6, "the frame has the layout of the poll");
    assert_eq!(resized.shown(), "[20]");
    assert_eq!(resized.turn(TurnInput::Wake)?, 1);
    assert_eq!(resized.shown(), "[6]");
    assert_eq!(resized.turn(TurnInput::Wake)?, 0, "the size has settled");
    Ok(())
}

/// A widget that is one column wide in glyphs, and two in every other mode.
struct ModeSized;

impl Widget for ModeSized {
    fn layout(&self) -> Layout {
        Layout::column()
    }

    fn measure(&self, constraints: MeasureConstraints) -> Measurement {
        let width = match constraints.frame_mode {
            FrameMode::Glyphs => 1,
            FrameMode::Gutters | FrameMode::Precise => 2,
        };
        constraints.clamp(Size::new(width, 1))
    }
}

#[test]
fn regression_a_frame_mode_that_the_poll_selects_polls_in_the_next_frame() -> Result<()> {
    let mut resized = Resized::new()?;
    let core = &mut resized.canopy.core;
    let sized = core.create_detached(ModeSized)?;
    core.attach(resized.root, sized)?;
    resized
        .canopy
        .with_context(resized.meter, |ctx| ctx.observe_layout(sized))?;
    assert_eq!(resized.turn(TurnInput::Prepare)?, 1, "the first size");
    resized.after_poll(|ctx| ctx.set_frame_preview(FrameMode::Glyphs))?;
    let resize = Event::Resize(Size::new(20, 8));
    assert_eq!(resized.turn(TurnInput::Events(vec![resize]))?, 1);
    let width = resized.canopy.core.nodes[sized].view.outer.w;
    assert_eq!(width, 1, "the frame has the selected mode");
    assert_eq!(resized.turn(TurnInput::Wake)?, 1);
    assert_eq!(resized.turn(TurnInput::Wake)?, 0, "the size has settled");
    Ok(())
}

#[test]
fn a_poll_that_shows_a_node_mounts_and_lays_it_out_in_the_frame() -> Result<()> {
    let mut resized = Resized::new()?;
    let (root, added) = (resized.root, Rc::new(Cell::new(None)));
    let slot = Rc::clone(&added);
    resized.after_poll(move |ctx| {
        if slot.get().is_none() {
            slot.set(Some(ctx.add_child(root, Surface)?.into()));
        }
        Ok(())
    })?;
    let resize = Event::Resize(Size::new(20, 8));
    assert_eq!(resized.turn(TurnInput::Events(vec![resize]))?, 1);
    let added: NodeId = added.get().expect("the poll added a node");
    let node = &resized.canopy.core.nodes[added];
    assert!(node.is_polled(), "the node has started");
    assert_eq!(node.view.outer.w, 20, "the frame has laid it out");
    Ok(())
}

#[test]
fn removing_either_node_ends_the_layout_observation() -> Result<()> {
    let resize = || TurnInput::Events(vec![Event::Resize(Size::new(20, 8))]);
    let mut resized = Resized::new()?;
    let (meter, surface) = (resized.meter, resized.surface);
    resized.canopy.core.remove_subtree(surface)?;
    assert_eq!(resized.turn(TurnInput::Prepare)?, 0);
    assert_eq!(resized.turn(resize())?, 0);
    assert!(matches!(
        resized
            .canopy
            .with_context(meter, |ctx| ctx.observe_layout(surface)),
        Err(Error::NodeNotFound(id)) if id == surface
    ));

    let mut resized = Resized::new()?;
    resized.canopy.core.remove_subtree(resized.meter)?;
    assert_eq!(resized.turn(resize())?, 0);
    assert!(
        resized.canopy.core.nodes[resized.surface]
            .layout_observers
            .is_empty(),
        "the layout dropped the expired observer"
    );
    Ok(())
}

#[test]
fn a_detached_node_polls_its_observer_once_it_is_laid_out() -> Result<()> {
    let mut resized = Resized::new()?;
    let (root, meter) = (resized.root, resized.meter);
    let detached = resized.canopy.core.create_detached(Column)?;
    resized
        .canopy
        .with_context(meter, |ctx| ctx.observe_layout(detached))?;
    assert_eq!(resized.turn(TurnInput::Prepare)?, 0);
    resized.canopy.core.attach(root, detached)?;
    assert_eq!(resized.turn(TurnInput::Prepare)?, 1);
    Ok(())
}

#[test]
fn an_abandoned_edit_drops_its_layout_observation() -> Result<()> {
    let mut resized = Resized::new()?;
    let (meter, header) = (resized.meter, resized.header);
    let abandoned = resized.canopy.with_context(meter, |ctx| {
        ctx.edit_structure(|ctx| {
            ctx.observe_layout(header)?;
            Err::<(), _>(Error::Invalid("abandoned".into()))
        })
    });
    assert!(abandoned.is_err());
    assert_eq!(resized.turn(TurnInput::Prepare)?, 0);
    Ok(())
}

#[test]
fn a_resize_between_batched_inputs_polls_in_the_frame() -> Result<()> {
    let mut resized = Resized::new()?;
    // The layout of the resize settles before the pointer event, and the frame
    // finds no other change.
    let batch = vec![
        Event::Resize(Size::new(20, 8)),
        Fixture::wheel(mouse::Action::Moved),
    ];
    assert_eq!(resized.turn(TurnInput::Events(batch))?, 1);
    assert_eq!(resized.shown(), "[20]");
    Ok(())
}

#[test]
fn a_poll_that_removes_another_observer_ends_its_poll() -> Result<()> {
    let mut resized = Resized::new()?;
    let (root, surface) = (resized.root, resized.surface);
    let polls = Rc::new(Cell::new(0));
    let other = resized.canopy.core.create_detached(Observer {
        polls: Rc::clone(&polls),
    })?;
    resized.canopy.core.attach(root, other)?;
    resized
        .canopy
        .with_context(other, |ctx| ctx.observe_layout(surface))?;
    resized.turn(TurnInput::Prepare)?;
    polls.set(0);
    // The meter is the older node, so its poll comes first.
    resized.after_poll(move |ctx| match ctx.type_id_of(other) {
        Some(_) => ctx.remove_subtree(other),
        None => Ok(()),
    })?;
    let resize = Event::Resize(Size::new(20, 8));
    assert_eq!(resized.turn(TurnInput::Events(vec![resize]))?, 1);
    assert_eq!(polls.get(), 0, "the removed observer has no poll");
    Ok(())
}

thread_local! {
    /// Runs of the counting notice hook on this test thread.
    static NOTICE_HOOK_RUNS: Cell<usize> = const { Cell::new(0) };
}

/// Count the notice hooks that `resized` runs from now on.
fn count_notice_hooks(resized: &mut Resized) {
    NOTICE_HOOK_RUNS.with(|runs| runs.set(0));
    resized.canopy.notice_hooks.insert("count", |_| {
        NOTICE_HOOK_RUNS.with(|runs| runs.set(runs.get() + 1));
        Ok(())
    });
}

#[test]
fn a_poll_for_a_size_that_fails_is_a_notice_of_its_frame_or_ends_the_turn() -> Result<()> {
    let resize = || TurnInput::Events(vec![Event::Resize(Size::new(20, 8))]);
    let mut resized = Resized::new()?;
    count_notice_hooks(&mut resized);
    resized.after_poll(|_| Err(Error::Invalid("too wide".into())))?;
    assert_eq!(resized.turn(resize())?, 1);
    assert_eq!(resized.canopy.notices()[0].message, "too wide");
    assert_eq!(NOTICE_HOOK_RUNS.with(Cell::get), 1);
    assert_eq!(resized.shown(), "[20]");

    let mut resized = Resized::new()?;
    resized.after_poll(|_| Err(Error::Internal("a rule broke".into())))?;
    assert!(resized.turn(resize()).is_err());
    assert!(resized.canopy.notices().is_empty());
    Ok(())
}

#[test]
fn a_node_that_the_poll_adds_shows_its_own_notice_in_the_frame() -> Result<()> {
    /// A widget that posts a notice from each poll.
    struct Herald;

    impl Widget for Herald {
        fn poll(&mut self, ctx: &mut dyn Context) -> Result<Option<Duration>> {
            ctx.notify(NoticePost::info("here"))?;
            Ok(None)
        }
    }

    let mut resized = Resized::new()?;
    count_notice_hooks(&mut resized);
    let root = resized.root;
    let mut added = false;
    resized.after_poll(move |ctx| {
        if !added {
            added = true;
            ctx.add_child(root, Herald)?;
        }
        Ok(())
    })?;
    let resize = Event::Resize(Size::new(20, 8));
    assert_eq!(resized.turn(TurnInput::Events(vec![resize]))?, 1);
    assert_eq!(resized.canopy.notices().len(), 1);
    assert_eq!(NOTICE_HOOK_RUNS.with(Cell::get), 1);
    Ok(())
}

#[test]
fn a_replaced_observer_ends_the_layout_observation_and_a_replaced_node_keeps_it() -> Result<()> {
    let mut resized = Resized::new()?;
    let (meter, surface) = (resized.meter, resized.surface);
    resized.canopy.core.replace_subtree(surface, Column)?;
    // The new widget lays itself out, so it needs the same height again.
    resized.set_height(surface, 3)?;
    assert_eq!(
        resized.turn(TurnInput::Prepare)?,
        0,
        "the size is as it was"
    );
    resized.set_height(surface, 2)?;
    assert_eq!(resized.turn(TurnInput::Prepare)?, 1);

    let polls = Rc::clone(&resized.polls);
    resized
        .canopy
        .core
        .replace_subtree(meter, Observer { polls })?;
    assert_eq!(resized.turn(TurnInput::Prepare)?, 1, "the first poll");
    let resize = Event::Resize(Size::new(20, 8));
    assert_eq!(resized.turn(TurnInput::Events(vec![resize]))?, 0);
    Ok(())
}
