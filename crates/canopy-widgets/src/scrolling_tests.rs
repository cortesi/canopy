//! Scroll target resolution and frame scrollbar tests.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

use canopy::{
    Context, EventOutcome, NodeId, ViewContext, Widget,
    error::Result,
    geom::{Point, PointI32, Rect, Size},
    input::{Event, ModalOptions, key, mouse},
    layout::{
        CanvasContext, Direction, Edges, FrameMode, Layout, LayoutOverride, MeasureConstraints,
        Measurement, ScrollAxis, ScrollMark, ScrollOp,
    },
    style::Color,
    testing::harness::Harness,
    text::Truncate,
};
use itty_protocol::{Color as Ink, Junction, Style};

use crate::{
    BoxGlyphs, Columns, Container, Editor, Frame, FrameSpec, List, Scroll, Selectable, Sides,
    TableView, Tabs, Text, Track,
    editor::EditorConfig,
    scrollbar::{ScrollTarget, ScrollbarGlyphs, scroll_target},
    table::{TableColumn, TableData, TableLayoutOptions, TableRow, prepare},
};

/// Builds a subtree under the scene root and returns the nodes a test uses.
type Build = Box<dyn FnOnce(&mut dyn Context) -> Result<Vec<NodeId>>>;

/// Root that builds a test subtree when mounted.
struct Scene {
    /// Subtree builder, consumed on mount.
    build: Option<Build>,
    /// Nodes the builder returned.
    nodes: Rc<RefCell<Vec<NodeId>>>,
}

impl Widget for Scene {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn on_mount(&mut self, c: &mut dyn Context) -> Result<()> {
        if let Some(build) = self.build.take() {
            *self.nodes.borrow_mut() = build(c)?;
        }
        Ok(())
    }
}

/// A leaf with a fixed canvas.
struct Surface {
    /// Canvas size in content cells.
    canvas: Size,
}

impl Widget for Surface {
    fn canvas(&self, _view: Size, _ctx: &CanvasContext) -> Size {
        self.canvas
    }
}

/// A leaf with a fixed canvas and fixed scrollbar marks.
struct MarkedSurface {
    /// Canvas size in content cells.
    canvas: Size,
    /// Marks reported on the vertical axis.
    marks: Vec<ScrollMark>,
}

impl Widget for MarkedSurface {
    fn canvas(&self, _view: Size, _ctx: &CanvasContext) -> Size {
        self.canvas
    }

    fn scroll_marks(&self, axis: ScrollAxis, _content: Size) -> Vec<ScrollMark> {
        if axis == ScrollAxis::Vertical {
            self.marks.clone()
        } else {
            Default::default()
        }
    }
}

/// A container that supplies only a layout.
struct Boxed(Layout);

impl Widget for Boxed {
    fn layout(&self) -> Layout {
        self.0
    }
}

/// A container that takes the focus, as a modal needs of one of its nodes.
struct Focusable;

impl Widget for Focusable {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }
}

/// Render a scene of the given size and return the nodes its builder chose.
fn scene(
    width: u32,
    height: u32,
    build: impl FnOnce(&mut dyn Context) -> Result<Vec<NodeId>> + 'static,
) -> Result<(Harness, Vec<NodeId>)> {
    let nodes = Rc::new(RefCell::new(Vec::new()));
    let root = Scene {
        build: Some(Box::new(build)),
        nodes: Rc::clone(&nodes),
    };
    let mut harness = Harness::builder(root)
        .size(width, height)
        .frame_mode(FrameMode::Glyphs)
        .build()?;
    harness
        .canopy
        .style_mut()
        .rules()
        .fg("frame/thumb", Color::Red)
        .fg("frame/thumb/active", Color::Green)
        .apply();
    harness.render()?;
    let nodes = nodes.borrow().clone();
    Ok((harness, nodes))
}

/// Add a fill-sized surface with `canvas` under `parent`.
fn surface(c: &mut dyn Context, parent: NodeId, canvas: Size) -> Result<NodeId> {
    let node = c.add_child(parent, Surface { canvas })?;
    c.set_layout_override(node, LayoutOverride::fill())?;
    Ok(node.into())
}

/// Add a layout-only container under `parent`.
fn boxed(c: &mut dyn Context, parent: NodeId, layout: Layout) -> Result<NodeId> {
    Ok(c.add_child(parent, Boxed(layout))?.into())
}

/// Add a frame holding a fill-sized surface, returning both nodes.
fn framed_surface(c: &mut dyn Context, canvas: Size) -> Result<Vec<NodeId>> {
    let root = c.node_id();
    let frame: NodeId = c.add_child(root, Frame::new())?.into();
    let body = surface(c, frame, canvas)?;
    Ok(vec![frame, body])
}

/// Resolve the target beneath `owner`.
fn target(harness: &Harness, owner: NodeId, axis: ScrollAxis) -> Option<ScrollTarget> {
    harness
        .canopy
        .with_root_view(|ctx| scroll_target(ctx, owner, axis))
        .expect("targets resolve")
}

/// Return a node's scroll offset.
fn scroll(harness: &Harness, node: NodeId) -> Point {
    harness
        .canopy
        .with_root_view(|ctx| ctx.view_of(node).expect("live node").scroll)
}

/// Return whether `node` holds mouse capture.
fn captured(harness: &mut Harness, node: NodeId) -> Result<bool> {
    harness
        .canopy
        .with_context(node, |c| Ok(c.has_mouse_capture()))
}

/// Return the rows of column `x`, below `height`, that show `glyph`.
fn rows_with(harness: &Harness, x: u32, height: u32, glyph: char) -> Vec<u32> {
    (0..height)
        .filter(|&y| {
            harness
                .buf()
                .get(Point { x, y })
                .is_some_and(|cell| cell.ch == glyph)
        })
        .collect()
}

/// Return the columns of row `y`, below `width`, that show `glyph`.
fn columns_with(harness: &Harness, y: u32, width: u32, glyph: char) -> Vec<u32> {
    (0..width)
        .filter(|&x| {
            harness
                .buf()
                .get(Point { x, y })
                .is_some_and(|cell| cell.ch == glyph)
        })
        .collect()
}

/// Return the foreground color drawn at a cell.
fn color_at(harness: &Harness, x: u32, y: u32) -> Option<Color> {
    harness.buf().get(Point { x, y }).map(|cell| cell.style.fg)
}

/// Build a mouse event at a screen location.
fn pointer(action: mouse::Action, x: i32, y: i32) -> mouse::MouseEvent {
    let button = match action {
        mouse::Action::Down | mouse::Action::Up | mouse::Action::Drag => mouse::Button::Left,
        _ => mouse::Button::None,
    };
    mouse::MouseEvent {
        offset: None,
        action,
        button,
        modifiers: key::Empty,
        location: PointI32 { x, y },
    }
}

#[test]
fn the_target_is_the_one_overflowing_node_beneath_wrappers() -> Result<()> {
    let (harness, nodes) = scene(20, 10, |c| {
        let root = c.node_id();
        let owner = boxed(c, root, Layout::fill())?;
        let wrapper = boxed(c, owner, Layout::fill())?;
        let inner = surface(c, wrapper, Size::new(5, 50))?;
        Ok(vec![owner, inner])
    })?;
    let (owner, inner) = (nodes[0], nodes[1]);
    assert_eq!(
        target(&harness, owner, ScrollAxis::Vertical),
        Some(ScrollTarget {
            node: inner,
            viewport: Rect::new(0, 0, 20, 10),
        })
    );
    assert_eq!(target(&harness, owner, ScrollAxis::Horizontal), None);
    Ok(())
}

#[test]
fn sibling_targets_are_ambiguous_at_every_enclosing_level() -> Result<()> {
    let (mut harness, nodes) = scene(20, 10, |c| {
        let root = c.node_id();
        let owner = boxed(c, root, Layout::fill())?;
        let pair = boxed(c, owner, Layout::fill())?;
        let first = surface(c, pair, Size::new(1, 50))?;
        let second = surface(c, pair, Size::new(1, 50))?;
        surface(c, owner, Size::new(1, 1))?;
        Ok(vec![owner, first, second])
    })?;
    let (owner, first, second) = (nodes[0], nodes[1], nodes[2]);
    assert_eq!(target(&harness, owner, ScrollAxis::Vertical), None);

    harness
        .canopy
        .with_root_context(|c| c.set_hidden(second, true).map(|_| ()))?;
    harness.render()?;
    assert_eq!(
        target(&harness, owner, ScrollAxis::Vertical).map(|found| found.node),
        Some(first)
    );
    Ok(())
}

#[test]
fn only_the_visible_tab_page_is_a_target() -> Result<()> {
    let (mut harness, nodes) = scene(20, 10, |c| {
        let root = c.node_id();
        let owner = boxed(c, root, Layout::fill())?;
        let tabs = c.add_child(owner, Tabs::new())?;
        let pages = c.with_widget_mut(tabs, |tabs: &mut Tabs, c| {
            let canvas = Size::new(1, 50);
            let first = tabs.add_tab(c, "One", Surface { canvas })?;
            let second = tabs.add_tab(c, "Two", Surface { canvas })?;
            Ok([NodeId::from(first), NodeId::from(second)])
        })?;
        Ok(vec![owner, tabs.into(), pages[0], pages[1]])
    })?;
    let (owner, tabs, first, second) = (nodes[0], nodes[1], nodes[2], nodes[3]);
    let found = target(&harness, owner, ScrollAxis::Vertical).expect("the first page");
    assert_eq!(found.node, first);
    assert_eq!(
        found.viewport.tl.y, 1,
        "the tab bar is outside the viewport"
    );

    harness
        .canopy
        .with_root_context(|c| c.with_widget_mut(tabs, |tabs: &mut Tabs, c| tabs.select(c, 1)))?;
    harness.render()?;
    assert_eq!(
        target(&harness, owner, ScrollAxis::Vertical).map(|found| found.node),
        Some(second)
    );
    Ok(())
}

#[test]
fn a_nested_owner_hides_its_subtree_from_enclosing_owners() -> Result<()> {
    let (harness, nodes) = scene(20, 10, |c| {
        let root = c.node_id();
        let owner = boxed(c, root, Layout::fill())?;
        let frame: NodeId = c.add_child(owner, Frame::new())?.into();
        let inner = surface(c, frame, Size::new(1, 50))?;
        let other = surface(c, owner, Size::new(1, 50))?;
        Ok(vec![owner, frame, inner, other])
    })?;
    let (owner, frame, inner, other) = (nodes[0], nodes[1], nodes[2], nodes[3]);
    assert_eq!(
        target(&harness, owner, ScrollAxis::Vertical).map(|found| found.node),
        Some(other)
    );
    assert_eq!(
        target(&harness, frame, ScrollAxis::Vertical).map(|found| found.node),
        Some(inner)
    );
    Ok(())
}

#[test]
fn a_detached_owner_resolves_no_target_from_cached_views() -> Result<()> {
    let (mut harness, nodes) = scene(20, 10, |c| {
        let root = c.node_id();
        let owner = boxed(c, root, Layout::fill())?;
        surface(c, owner, Size::new(1, 50))?;
        Ok(vec![owner])
    })?;
    let owner = nodes[0];
    assert!(target(&harness, owner, ScrollAxis::Vertical).is_some());

    harness.canopy.with_root_context(|c| c.detach(owner))?;
    let cached = harness
        .canopy
        .with_root_view(|ctx| ctx.view_of(owner).expect("detached node"));
    assert!(
        !cached.is_empty(),
        "the detached view keeps its last layout"
    );
    assert_eq!(target(&harness, owner, ScrollAxis::Vertical), None);
    Ok(())
}

/// Add a 30 by 30 cell surface with a 60 by 60 cell canvas under `parent`.
fn oversized_surface(c: &mut dyn Context, parent: NodeId) -> Result<NodeId> {
    let node = c.add_child(
        parent,
        Surface {
            canvas: Size::new(60, 60),
        },
    )?;
    c.set_layout_override(node, LayoutOverride::new().fixed_width(30).fixed_height(30))?;
    Ok(node.into())
}

#[test]
fn viewports_are_clipped_by_every_ancestor_and_the_screen() -> Result<()> {
    let (harness, nodes) = scene(20, 10, |c| {
        let root = c.node_id();
        let owner = boxed(c, root, Layout::fill())?;
        let clip = boxed(
            c,
            owner,
            Layout::column()
                .fixed_width(12)
                .fixed_height(5)
                .padding(Edges::all(1)),
        )?;
        oversized_surface(c, clip)?;
        Ok(vec![clip])
    })?;
    assert_eq!(
        target(&harness, nodes[0], ScrollAxis::Vertical).map(|found| found.viewport),
        Some(Rect::new(1, 1, 10, 3)),
        "the clip box's content bounds its child"
    );

    let (harness, nodes) = scene(20, 10, |c| {
        let root = c.node_id();
        let owner = boxed(c, root, Layout::fill())?;
        oversized_surface(c, owner)?;
        Ok(vec![owner])
    })?;
    assert_eq!(
        target(&harness, nodes[0], ScrollAxis::Horizontal).map(|found| found.viewport),
        Some(Rect::new(0, 0, 20, 10)),
        "the screen bounds a surface larger than itself"
    );
    Ok(())
}

#[test]
fn a_frame_track_covers_only_the_rows_beside_its_target() -> Result<()> {
    let (mut harness, nodes) = scene(20, 10, |c| {
        let root = c.node_id();
        let frame: NodeId = c.add_child(root, Frame::new())?.into();
        let column = boxed(c, frame, Layout::fill())?;
        let bar = Layout::column().flex_horizontal(1).fixed_height(1);
        boxed(c, column, bar)?;
        let body = surface(c, column, Size::new(1, 100))?;
        boxed(c, column, bar)?;
        Ok(vec![body])
    })?;
    let body = nodes[0];
    // The header takes row 1, the body rows 2 through 7, and the footer row 8.
    assert_eq!(rows_with(&harness, 19, 10, '█'), [2]);

    harness.canopy.with_root_context(|c| {
        c.scroll_node(body, ScrollOp::To(Point { x: 0, y: u32::MAX }))
            .map(|_| ())
    })?;
    harness.render()?;
    assert_eq!(rows_with(&harness, 19, 10, '█'), [7]);
    Ok(())
}

#[test]
fn marks_keep_their_color_as_the_thumb_slides_over_them() -> Result<()> {
    let marks = vec![
        ScrollMark {
            start: 0,
            end: 1,
            style: "test/mark",
            glyph: '─',
        },
        ScrollMark {
            start: 50,
            end: 52,
            style: "test/mark",
            glyph: '─',
        },
    ];
    let (mut harness, nodes) = scene(20, 10, |c| {
        let root = c.node_id();
        let frame: NodeId = c.add_child(root, Frame::new())?.into();
        let body = c.add_child(
            frame,
            MarkedSurface {
                canvas: Size::new(1, 100),
                marks,
            },
        )?;
        c.set_layout_override(body, LayoutOverride::fill())?;
        Ok(vec![frame, body.into()])
    })?;
    harness
        .canopy
        .style_mut()
        .rules()
        .fg("test/mark", Color::Blue)
        .apply();
    harness.render()?;
    let body = nodes[1];
    // A hundred canvas rows on an eight-row track: offset 0 sits on row 1
    // under the thumb, and offsets 50-51 share row 5 in the open track.
    assert_eq!(
        harness.buf().get(Point { x: 19, y: 1 }).unwrap().ch,
        '█',
        "the thumb keeps its glyph over a mark"
    );
    assert_eq!(color_at(&harness, 19, 1), Some(Color::Blue));
    assert_eq!(harness.buf().get(Point { x: 19, y: 5 }).unwrap().ch, '─');
    assert_eq!(color_at(&harness, 19, 5), Some(Color::Blue));

    // Scroll the thumb onto the second mark: its cell keeps the mark color
    // and takes the thumb glyph, while the first mark shows its own glyph.
    harness.canopy.with_root_context(|c| {
        c.scroll_node(body, ScrollOp::To(Point { x: 0, y: 50 }))
            .map(|_| ())
    })?;
    harness.render()?;
    assert_eq!(harness.buf().get(Point { x: 19, y: 5 }).unwrap().ch, '█');
    assert_eq!(color_at(&harness, 19, 5), Some(Color::Blue));
    assert_eq!(harness.buf().get(Point { x: 19, y: 1 }).unwrap().ch, '─');
    assert_eq!(color_at(&harness, 19, 1), Some(Color::Blue));
    Ok(())
}

#[test]
fn a_sidebar_beside_the_target_removes_only_the_vertical_track() -> Result<()> {
    let (harness, _) = scene(20, 10, |c| {
        let root = c.node_id();
        let frame: NodeId = c.add_child(root, Frame::new())?.into();
        let row = boxed(c, frame, Layout::fill().direction(Direction::Row))?;
        surface(c, row, Size::new(100, 100))?;
        boxed(c, row, Layout::column().fixed_width(3).flex_vertical(1))?;
        Ok(Vec::new())
    })?;
    assert_eq!(rows_with(&harness, 19, 10, '█'), Vec::<u32>::new());
    let thumb = columns_with(&harness, 9, 20, '▄');
    assert!(
        !thumb.is_empty(),
        "the body still reaches the bottom border"
    );
    assert!(
        thumb.iter().all(|x| (1..=15).contains(x)),
        "the bottom track stays beside the body, got {thumb:?}"
    );
    Ok(())
}

#[test]
fn wheel_input_scrolls_the_target_only_from_its_track() -> Result<()> {
    let (mut harness, nodes) = scene(20, 10, |c| framed_surface(c, Size::new(1, 100)))?;
    let body = nodes[1];

    harness.mouse(pointer(mouse::Action::ScrollDown, 19, 4))?;
    assert_eq!(scroll(&harness, body), Point { x: 0, y: 3 });
    for (x, y) in [(10, 0), (19, 0), (19, 9)] {
        harness.mouse(pointer(mouse::Action::ScrollDown, x, y))?;
        assert_eq!(
            scroll(&harness, body),
            Point { x: 0, y: 3 },
            "the title row and corners are not track cells: ({x}, {y})"
        );
    }
    harness.mouse(pointer(mouse::Action::ScrollUp, 19, 4))?;
    assert_eq!(scroll(&harness, body), Point::ZERO);
    Ok(())
}

#[test]
fn dragging_a_thumb_scrolls_its_target_and_releases_capture() -> Result<()> {
    let (mut harness, nodes) = scene(20, 10, |c| framed_surface(c, Size::new(1, 64)))?;
    let (frame, body) = (nodes[0], nodes[1]);
    assert_eq!(color_at(&harness, 19, 1), Some(Color::Red));

    // A press below the thumb moves the thumb under the pointer.
    harness.mouse(pointer(mouse::Action::Down, 19, 8))?;
    assert_eq!(scroll(&harness, body), Point { x: 0, y: 56 });
    assert!(captured(&mut harness, frame)?);
    assert_eq!(color_at(&harness, 19, 8), Some(Color::Green));

    harness.mouse(pointer(mouse::Action::Drag, 19, 1))?;
    assert_eq!(scroll(&harness, body), Point::ZERO);
    harness.mouse(pointer(mouse::Action::Drag, 30, 50))?;
    assert_eq!(scroll(&harness, body), Point { x: 0, y: 56 });

    harness.mouse(pointer(mouse::Action::Up, 30, 50))?;
    assert!(!captured(&mut harness, frame)?);
    assert_eq!(color_at(&harness, 19, 8), Some(Color::Red));
    Ok(())
}

#[test]
fn a_held_thumb_scrolls_only_when_the_pointer_moves_along_its_track() -> Result<()> {
    // Regression: a sideways drag went to the first offset of the thumb's cell.
    let (mut harness, nodes) = scene(20, 10, |c| framed_surface(c, Size::new(1, 640)))?;
    let (frame, body) = (nodes[0], nodes[1]);
    let place = Point { x: 0, y: 300 };
    harness
        .canopy
        .with_root_context(|c| c.scroll_node(body, ScrollOp::To(place)))?;
    harness.render()?;
    let thumb = rows_with(&harness, 19, 10, '█');
    let [row] = thumb[..] else {
        panic!("the thumb takes one cell: {thumb:?}");
    };
    let row = i32::try_from(row).expect("a row of the screen");
    harness.mouse(pointer(mouse::Action::Down, 19, row))?;
    assert!(captured(&mut harness, frame)?);
    for x in [18, 5, 19] {
        harness.mouse(pointer(mouse::Action::Drag, x, row))?;
        assert_eq!(scroll(&harness, body), place, "the pointer at column {x}");
    }
    harness.mouse(pointer(mouse::Action::Drag, 19, row + 1))?;
    assert!(scroll(&harness, body).y > place.y);
    harness.mouse(pointer(mouse::Action::Up, 19, row + 1))?;

    // A thumb that starts in the first cell still goes back to the top.
    harness
        .canopy
        .with_root_context(|c| c.scroll_node(body, ScrollOp::To(Point { x: 0, y: 20 })))?;
    harness.render()?;
    assert_eq!(rows_with(&harness, 19, 10, '█'), [1]);
    harness.mouse(pointer(mouse::Action::Down, 19, 1))?;
    harness.mouse(pointer(mouse::Action::Drag, 19, 0))?;
    assert_eq!(scroll(&harness, body), Point::ZERO);
    Ok(())
}

#[test]
fn a_native_thumb_in_its_first_pixel_goes_back_to_the_top() -> Result<()> {
    // Regression: the first offsets share that pixel, so a drag that went
    // before the track left the view a few rows down.
    let (mut harness, nodes) = scene(20, 10, |c| framed_surface(c, Size::new(1, 10_000)))?;
    let (frame, body) = (nodes[0], nodes[1]);
    let place = Point { x: 0, y: 5 };
    harness.canopy.set_frame_mode(FrameMode::Precise);
    harness
        .canopy
        .with_root_context(|c| c.scroll_node(body, ScrollOp::To(place)))?;
    harness.render()?;
    assert_eq!(harness.canopy.scroll_tracks()?[0].thumb_steps().start, 0);
    let at = |action, x, row| mouse::MouseEvent {
        offset: Some(mouse::CellOffset {
            x: 8,
            y: 3,
            width: 17,
            height: 37,
        }),
        ..pointer(action, x, row)
    };
    harness.mouse(at(mouse::Action::Down, 19, 1))?;
    assert!(captured(&mut harness, frame)?);
    harness.mouse(at(mouse::Action::Drag, 5, 1))?;
    assert_eq!(scroll(&harness, body), place, "the pointer moved sideways");
    harness.mouse(at(mouse::Action::Drag, 19, 0))?;
    assert_eq!(scroll(&harness, body), Point::ZERO);
    Ok(())
}

#[test]
fn a_thumb_in_a_modal_follows_the_pointer_out_of_it_until_the_release() -> Result<()> {
    // Regression: the thumb stayed held when the button went up outside.
    let (mut harness, nodes) = scene(20, 12, |c| {
        let root = c.node_id();
        let column = boxed(c, root, Layout::fill())?;
        let modal = boxed(c, column, Layout::fill().fixed_height(10))?;
        let focus: NodeId = c.add_child(modal, Focusable)?.into();
        let frame: NodeId = c.add_child(focus, Frame::new())?.into();
        let body = surface(c, frame, Size::new(1, 64))?;
        Ok(vec![modal, frame, body])
    })?;
    let (modal, frame, body) = (nodes[0], nodes[1], nodes[2]);
    harness.canopy.with_root_context(|c| {
        c.open_modal(ModalOptions::new(c.node_id(), modal, modal))
            .map(drop)
    })?;
    harness.render()?;
    harness.mouse(pointer(mouse::Action::Down, 19, 1))?;
    assert!(captured(&mut harness, frame)?);
    harness.mouse(pointer(mouse::Action::Drag, 10, 11))?;
    assert_eq!(scroll(&harness, body), Point { x: 0, y: 56 });
    harness.mouse(pointer(mouse::Action::Up, 10, 11))?;
    assert!(!captured(&mut harness, frame)?, "the release ends the drag");
    harness.mouse(pointer(mouse::Action::Drag, 19, 1))?;
    assert_eq!(scroll(&harness, body), Point { x: 0, y: 56 });
    Ok(())
}

#[test]
fn a_thumb_without_travel_is_drawn_but_never_dragged() -> Result<()> {
    // Two extra rows over a one-row track leave the thumb nowhere to go.
    let (mut harness, nodes) = scene(20, 3, |c| framed_surface(c, Size::new(1, 3)))?;
    let (frame, body) = (nodes[0], nodes[1]);
    assert_eq!(rows_with(&harness, 19, 3, '█'), [1]);
    harness.mouse(pointer(mouse::Action::Down, 19, 1))?;
    assert!(!captured(&mut harness, frame)?);
    assert_eq!(scroll(&harness, body), Point::ZERO);
    harness.mouse(pointer(mouse::Action::ScrollDown, 19, 1))?;
    assert_eq!(
        scroll(&harness, body),
        Point { x: 0, y: 2 },
        "the wheel still reaches the end"
    );
    Ok(())
}

#[test]
fn another_capture_owner_ends_a_drag_and_keeps_its_capture() -> Result<()> {
    let (mut harness, nodes) = scene(20, 10, |c| framed_surface(c, Size::new(1, 64)))?;
    let (frame, body) = (nodes[0], nodes[1]);
    harness.mouse(pointer(mouse::Action::Down, 19, 8))?;
    assert!(captured(&mut harness, frame)?);

    harness
        .canopy
        .with_context(body, |c| c.capture_mouse().map(|_| ()))?;
    let outcome = harness.canopy.with_context(frame, |c| {
        c.with_widget_mut(frame, |frame: &mut Frame, c| {
            frame.on_event(&Event::Mouse(pointer(mouse::Action::Drag, 19, 1)), c)
        })
    })?;
    assert_eq!(outcome, EventOutcome::Ignore);
    assert!(captured(&mut harness, body)?, "the new owner keeps capture");
    assert_eq!(scroll(&harness, body), Point { x: 0, y: 56 });

    harness.render()?;
    assert_eq!(color_at(&harness, 19, 8), Some(Color::Red));
    Ok(())
}

#[test]
fn a_drag_follows_range_changes_and_ends_when_its_target_leaves() -> Result<()> {
    let (mut harness, nodes) = scene(20, 10, |c| framed_surface(c, Size::new(1, 64)))?;
    let (frame, body) = (nodes[0], nodes[1]);
    harness.mouse(pointer(mouse::Action::Down, 19, 8))?;

    harness.with_widget(body, |surface: &mut Surface| {
        surface.canvas = Size::new(1, 128);
    });
    harness.render()?;
    harness.mouse(pointer(mouse::Action::Drag, 19, 8))?;
    assert_eq!(scroll(&harness, body), Point { x: 0, y: 120 });
    assert!(captured(&mut harness, frame)?);

    harness
        .canopy
        .with_root_context(|c| c.remove_subtree(body))?;
    harness.render()?;
    harness.mouse(pointer(mouse::Action::Drag, 19, 4))?;
    assert!(!captured(&mut harness, frame)?);
    Ok(())
}

#[test]
fn hiding_a_scroll_target_releases_capture_before_paint() -> Result<()> {
    for paint_while_hidden in [false, true] {
        let (mut harness, nodes) = scene(20, 10, |c| framed_surface(c, Size::new(1, 64)))?;
        let (frame, body) = (nodes[0], nodes[1]);
        harness.mouse(pointer(mouse::Action::Down, 19, 8))?;
        assert!(captured(&mut harness, frame)?);
        let dragged = scroll(&harness, body);
        assert_ne!(dragged, Point::ZERO);

        harness
            .canopy
            .with_root_context(|c| c.set_hidden(body, true))?;
        assert!(!captured(&mut harness, frame)?);
        if paint_while_hidden {
            harness.render()?;
            assert!(rows_with(&harness, 19, 10, '█').is_empty());
            assert!(!captured(&mut harness, frame)?);
        }
        harness
            .canopy
            .with_root_context(|c| c.set_hidden(body, false))?;
        harness.mouse(pointer(mouse::Action::Drag, 19, 5))?;
        assert!(!captured(&mut harness, frame)?);
        assert_eq!(scroll(&harness, body), dragged);
        assert_eq!(color_at(&harness, 19, 8), Some(Color::Red));
    }
    Ok(())
}

#[test]
fn rendering_a_stale_drag_keeps_capture_until_the_next_event() -> Result<()> {
    let (mut harness, nodes) = scene(20, 10, |c| framed_surface(c, Size::new(1, 64)))?;
    let (frame, body) = (nodes[0], nodes[1]);
    harness.mouse(pointer(mouse::Action::Down, 19, 8))?;
    let dragged = scroll(&harness, body);
    assert_ne!(dragged, Point::ZERO, "the press on the track scrolls");

    // Move only the track. Hiding its target would already revoke capture
    // during the tree edit, before rendering can discover a stale drag.
    harness.canopy.with_root_context(|c| {
        c.set_layout_override(
            c.node_id(),
            LayoutOverride::fill().padding(Edges::new(0, 1, 0, 0)),
        )
    })?;
    harness.render()?;
    assert!(rows_with(&harness, 19, 10, '█').is_empty());
    assert_eq!(rows_with(&harness, 18, 10, '█'), [8]);
    assert!(
        captured(&mut harness, frame)?,
        "rendering cannot release capture"
    );

    // Put the track back before dispatching the next event.
    harness
        .canopy
        .with_root_context(|c| c.set_layout_override(c.node_id(), LayoutOverride::fill()))?;
    harness.render()?;
    let place = scroll(&harness, body);
    assert_eq!(place, dragged);
    let thumb = rows_with(&harness, 19, 10, '█');
    assert_eq!(
        color_at(&harness, 19, thumb[0]),
        Some(Color::Red),
        "a cancelled drag never returns to its thumb"
    );
    harness.mouse(pointer(mouse::Action::Drag, 19, 5))?;
    assert!(!captured(&mut harness, frame)?);
    assert_eq!(
        scroll(&harness, body),
        place,
        "the event that ends a drag does not scroll"
    );
    Ok(())
}

/// A focusable list row whose height the test shares and changes.
struct Tall(Rc<Cell<u32>>);

impl Selectable for Tall {
    fn set_selected(&mut self, _selected: bool) {}
}

impl Widget for Tall {
    fn measure(&self, c: MeasureConstraints) -> Measurement {
        c.clamp(Size::new(1, self.0.get()))
    }

    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }
}

/// Add a list of `rows` rows under `parent`, each as tall as `height`.
fn tall_list(
    c: &mut dyn Context,
    parent: NodeId,
    rows: usize,
    height: &Rc<Cell<u32>>,
) -> Result<NodeId> {
    let list = c.add_child(parent, List::<Tall>::new())?;
    c.with_widget_mut(list, |list: &mut List<Tall>, c| {
        for _ in 0..rows {
            list.append(c, Tall(Rc::clone(height)))?;
        }
        Ok(())
    })?;
    Ok(list.into())
}

/// Select a list's last row.
fn select_last(harness: &mut Harness, list: NodeId) -> Result<()> {
    harness.canopy.with_root_context(|c| {
        c.with_widget_mut(list, |list: &mut List<Tall>, c| list.select_last(c))
    })
}

/// Page a list, and return the index of the row it then selects.
fn page_list(harness: &mut Harness, list: NodeId, delta: i32) -> Result<Option<usize>> {
    let selected = harness.canopy.with_root_context(|c| {
        c.with_widget_mut(list, |list: &mut List<Tall>, c| {
            list.page(c, delta)?;
            Ok(list.selected_index())
        })
    })?;
    harness.render()?;
    Ok(selected)
}

#[test]
fn a_page_passes_a_list_row_taller_than_the_view() -> Result<()> {
    let (mut harness, nodes) = scene(20, 4, |c| {
        let root = c.node_id();
        let list = tall_list(c, root, 3, &Rc::new(Cell::new(1)))?;
        for row in c.children_of(list) {
            c.set_layout_override(row, LayoutOverride::new().fixed_height(10))?;
        }
        Ok(vec![list])
    })?;
    for (delta, row) in [(1, 1), (1, 2), (1, 2), (-1, 1), (-1, 0), (-1, 0)] {
        assert_eq!(page_list(&mut harness, nodes[0], delta)?, Some(row));
    }
    Ok(())
}

#[test]
fn a_list_pages_by_as_many_views_as_the_delta_counts() -> Result<()> {
    let (mut harness, nodes) = scene(20, 5, |c| {
        let root = c.node_id();
        Ok(vec![tall_list(c, root, 40, &Rc::new(Cell::new(1)))?])
    })?;
    for (delta, row) in [
        (1, 5),
        (3, 20),
        (0, 20),
        (-2, 10),
        (i32::MAX, 39),
        (i32::MIN, 0),
    ] {
        assert_eq!(page_list(&mut harness, nodes[0], delta)?, Some(row));
    }
    Ok(())
}

/// Return a table of 40 rows and one column.
fn long_table() -> TableView {
    let rows = (0..40)
        .map(|row| TableRow::new(format!("r{row}"), vec![format!("cell {row}").into()]))
        .collect();
    let data = TableData::new("table", 1, vec![TableColumn::new("a", "Alpha")], rows)
        .expect("the rows fit the column");
    let options = TableLayoutOptions {
        widths: vec![8],
        ..Default::default()
    };
    let table = prepare(Arc::new(data), options).expect("a table that fits");
    TableView::new(Arc::new(table), Default::default())
}

/// Return the first node, at or below `page`, that has more lines than its view
/// shows.
fn overflowing(ctx: &dyn ViewContext, page: NodeId) -> Option<NodeId> {
    let view = ctx.view_of(page)?;
    if view.canvas.h > view.content.h {
        return Some(page);
    }
    ctx.children_of(page)
        .into_iter()
        .find_map(|child| overflowing(ctx, child))
}

#[test]
fn a_page_of_tabs_comes_back_where_it_was_left() -> Result<()> {
    // Regression: hiding a page put its view back at the top.
    let lines: Vec<_> = (0..40).map(|line| format!("line {line}")).collect();
    let text = lines.join("\n");
    // The view holds the whole bar, which would else scroll to the active tab.
    let (mut harness, nodes) = scene(40, 6, move |c| {
        let root = c.node_id();
        let tabs = c.add_child(root, Tabs::new())?;
        c.set_layout_override(tabs, LayoutOverride::fill())?;
        c.with_widget_mut(tabs, |tabs: &mut Tabs, c| {
            let list = tabs.add_tab(c, "list", Boxed(Layout::fill()))?;
            let rows = tall_list(c, list.into(), 40, &Rc::new(Cell::new(1)))?;
            // The focus comes back to a row that is in view, and a focus that
            // moves reveals its node.
            let row = c.with_widget_mut(rows, |list: &mut List<Tall>, c| {
                list.select(c, 9)?;
                Ok(list.selected_item())
            })?;
            c.set_focus(row.expect("the selected row"))?;
            let editor = tabs.add_tab(c, "editor", Editor::new(&*text, EditorConfig::new()))?;
            let table = tabs.add_tab(c, "table", long_table())?;
            let page = tabs.add_tab(c, "text", Scroll::vertical())?;
            c.add_child(page, Text::new(&*text))?;
            let other = tabs.add_tab(c, "other", Boxed(Layout::fill()))?;
            Ok(vec![
                c.node_id(),
                list.into(),
                editor.into(),
                table.into(),
                page.into(),
                other.into(),
            ])
        })
    })?;
    let (tabs, pages) = (nodes[0], &nodes[1..5]);
    let select = |harness: &mut Harness, index| -> Result<()> {
        harness.canopy.with_root_context(|c| {
            c.with_widget_mut(tabs, |tabs: &mut Tabs, c| tabs.select(c, index))
        })?;
        harness.render()
    };
    let focused = |harness: &Harness| harness.canopy.with_root_view(|c| c.focused_node());
    let place = Point { x: 0, y: 8 };
    for (index, page) in pages.iter().enumerate() {
        select(&mut harness, index)?;
        let view = harness
            .canopy
            .with_root_view(|c| overflowing(c, *page))
            .expect("the page overflows");
        harness
            .canopy
            .with_root_context(|c| c.scroll_node(view, ScrollOp::To(place)))?;
        harness.render()?;
        let (left, focus) = (harness.screen(), focused(&harness));
        assert_eq!(scroll(&harness, view), place, "page {index}");
        // Nothing on the page between can take the focus.
        select(&mut harness, pages.len())?;
        select(&mut harness, index)?;
        assert_eq!(focused(&harness), focus, "page {index}");
        assert_eq!(scroll(&harness, view), place, "page {index}");
        assert_eq!(harness.screen(), left, "page {index}");
    }
    Ok(())
}

#[test]
fn a_list_reveals_its_selection_with_row_heights_changed_in_the_same_turn() -> Result<()> {
    let height = Rc::new(Cell::new(1));
    let rows = Rc::clone(&height);
    let (mut harness, nodes) = scene(10, 4, move |c| {
        let root = c.node_id();
        Ok(vec![tall_list(c, root, 5, &rows)?])
    })?;
    let list = nodes[0];

    height.set(3);
    select_last(&mut harness, list)?;
    harness.render()?;
    // Five rows of three cells end at row 15, and the view shows four rows.
    assert_eq!(scroll(&harness, list), Point { x: 0, y: 11 });
    Ok(())
}

#[test]
fn a_list_scrolls_to_the_end_of_rows_with_padding() -> Result<()> {
    // Regression: the list counted only the content of its rows, so the last
    // ones never came into view.
    let (mut harness, nodes) = scene(10, 4, |c| {
        let root = c.node_id();
        let list = tall_list(c, root, 5, &Rc::new(Cell::new(1)))?;
        for row in c.children_of(list) {
            c.set_layout_override(row, LayoutOverride::new().padding(Edges::all(1)))?;
        }
        Ok(vec![list])
    })?;
    let list = nodes[0];

    select_last(&mut harness, list)?;
    harness.render()?;
    // Five rows of three cells end at row 15, and the view shows four rows.
    assert_eq!(scroll(&harness, list), Point { x: 0, y: 11 });
    Ok(())
}

#[test]
fn a_list_inside_a_scroll_container_reveals_through_both_views() -> Result<()> {
    let (mut harness, nodes) = scene(10, 6, |c| {
        let root = c.node_id();
        let container: NodeId = c.add_child(root, Scroll::vertical())?.into();
        boxed(
            c,
            container,
            Layout::column().flex_horizontal(1).fixed_height(10),
        )?;
        let list = tall_list(c, container, 10, &Rc::new(Cell::new(1)))?;
        c.set_layout_override(list, LayoutOverride::new().fixed_height(4))?;
        Ok(vec![container, list])
    })?;
    let (container, list) = (nodes[0], nodes[1]);
    // Startup focus reveals the first row, so return both views to the top.
    harness.canopy.with_root_context(|c| {
        c.scroll_node(list, ScrollOp::To(Point { x: 0, y: 0 }))?;
        c.scroll_node(container, ScrollOp::To(Point { x: 0, y: 0 }))
            .map(|_| ())
    })?;
    harness.render()?;
    assert_eq!(scroll(&harness, container), Point::ZERO);

    select_last(&mut harness, list)?;
    harness.render()?;
    // The list shows rows 6 through 9. The container then shows the list's
    // last visible row, which sits at row 13 of its canvas.
    assert_eq!(scroll(&harness, list), Point { x: 0, y: 6 });
    assert_eq!(scroll(&harness, container), Point { x: 0, y: 8 });
    Ok(())
}

/// Add columns under the scene root.
fn add_columns(c: &mut dyn Context) -> Result<NodeId> {
    let root = c.node_id();
    Ok(c.add_child(root, Columns::new())?.into())
}

/// Return the characters of screen column `x` over `height` rows.
fn column_text(harness: &Harness, x: u32, height: u32) -> String {
    (0..height)
        .map(|y| {
            harness
                .buf()
                .get(Point { x, y })
                .map_or(' ', |cell| cell.ch)
        })
        .collect()
}

/// Return the characters of screen column `x`, with blank cells as spaces.
fn trimmed_column_text(harness: &Harness, x: u32, height: u32) -> String {
    column_text(harness, x, height).replace('\0', " ")
}

#[test]
fn owners_draw_and_expose_their_configured_scrollbar_glyphs() -> Result<()> {
    let custom = ScrollbarGlyphs {
        thumb_vertical: 'T',
        thumb_horizontal: 't',
        track_vertical: '|',
    };
    // Twenty content columns less one gap leave panes of ten and nine.
    let (harness, _) = scene(21, 6, move |c| {
        let root = c.node_id();
        let columns: NodeId = c
            .add_child(root, Columns::new().with_scrollbar_glyphs(custom))?
            .into();
        surface(c, columns, Size::new(1, 1))?;
        surface(c, columns, Size::new(1, 60))?;
        Ok(Vec::new())
    })?;
    assert_eq!(column_text(&harness, 10, 6), "||||||");
    assert_eq!(column_text(&harness, 20, 6), "T|||||");

    let (harness, _) = scene(20, 10, move |c| {
        let root = c.node_id();
        let frame: NodeId = c
            .add_child(root, Frame::new().with_scrollbar_glyphs(custom))?
            .into();
        surface(c, frame, Size::new(100, 100))?;
        Ok(Vec::new())
    })?;
    assert_eq!(
        column_text(&harness, 19, 10).chars().nth(1),
        Some('T'),
        "the custom vertical thumb draws on the right border"
    );
    assert_eq!(
        &columns_with(&harness, 9, 20, 't')[..3],
        &[1, 2, 3],
        "the custom horizontal thumb draws on the bottom border"
    );
    Ok(())
}

#[test]
fn dividers_follow_each_pane_and_track_its_overflow() -> Result<()> {
    // Twenty content columns less one gap leave panes of ten and nine.
    let (harness, _) = scene(21, 6, |c| {
        let columns = add_columns(c)?;
        surface(c, columns, Size::new(1, 1))?;
        surface(c, columns, Size::new(1, 60))?;
        Ok(Vec::new())
    })?;
    assert_eq!(column_text(&harness, 10, 6), "││││││");
    assert_eq!(column_text(&harness, 20, 6), "█│││││");

    let (harness, _) = scene(21, 6, |c| {
        let columns = add_columns(c)?;
        surface(c, columns, Size::new(1, 60))?;
        surface(c, columns, Size::new(1, 1))?;
        Ok(Vec::new())
    })?;
    assert_eq!(column_text(&harness, 10, 6), "█│││││");
    assert_eq!(
        trimmed_column_text(&harness, 20, 6).trim(),
        "",
        "the trailing column stays blank while its pane fits"
    );
    Ok(())
}

#[test]
fn a_pane_header_keeps_a_plain_divider() -> Result<()> {
    let (harness, _) = scene(21, 6, |c| {
        let columns = add_columns(c)?;
        let pane = boxed(c, columns, Layout::fill())?;
        boxed(c, pane, Layout::column().flex_horizontal(1).fixed_height(1))?;
        surface(c, pane, Size::new(1, 50))?;
        surface(c, columns, Size::new(1, 1))?;
        Ok(Vec::new())
    })?;
    assert_eq!(column_text(&harness, 10, 6), "│█││││");
    Ok(())
}

#[test]
fn wheel_input_and_drags_on_a_divider_scroll_the_pane_on_its_left() -> Result<()> {
    let (mut harness, nodes) = scene(21, 6, |c| {
        let columns = add_columns(c)?;
        let left = surface(c, columns, Size::new(1, 60))?;
        let right = surface(c, columns, Size::new(1, 60))?;
        Ok(vec![columns, left, right])
    })?;
    let (columns, left, right) = (nodes[0], nodes[1], nodes[2]);

    harness.mouse(pointer(mouse::Action::ScrollDown, 10, 3))?;
    assert_eq!(scroll(&harness, left), Point { x: 0, y: 3 });
    assert_eq!(scroll(&harness, right), Point::ZERO);

    harness.mouse(pointer(mouse::Action::Down, 20, 5))?;
    assert!(captured(&mut harness, columns)?);
    assert_eq!(scroll(&harness, right), Point { x: 0, y: 54 });
    harness.mouse(pointer(mouse::Action::Drag, 20, 0))?;
    assert_eq!(scroll(&harness, right), Point::ZERO);
    harness.mouse(pointer(mouse::Action::Up, 20, 0))?;
    assert!(!captured(&mut harness, columns)?);
    assert_eq!(scroll(&harness, left), Point { x: 0, y: 3 });
    Ok(())
}

#[test]
fn columns_keep_their_panes_from_an_enclosing_frame() -> Result<()> {
    let (harness, _) = scene(22, 8, |c| {
        let root = c.node_id();
        let frame: NodeId = c.add_child(root, Frame::new())?.into();
        let columns = c.add_child(frame, Columns::new())?;
        surface(c, columns.into(), Size::new(1, 60))?;
        Ok(Vec::new())
    })?;
    assert!(rows_with(&harness, 21, 8, '█').is_empty());
    assert_eq!(rows_with(&harness, 20, 8, '█'), [1]);
    Ok(())
}

#[test]
fn focus_column_wraps_through_displayed_panes() -> Result<()> {
    let (mut harness, nodes) = scene(30, 4, |c| {
        let columns = add_columns(c)?;
        let mut nodes = vec![columns];
        for _ in 0..3 {
            let pane = boxed(c, columns, Layout::fill())?;
            let leaf = c.add_child(pane, Tall(Rc::new(Cell::new(1))))?;
            nodes.extend([pane, leaf.into()]);
        }
        Ok(nodes)
    })?;
    let columns = nodes[0];
    let (middle, leaves) = (nodes[3], [nodes[2], nodes[4], nodes[6]]);
    let focus_column = |harness: &mut Harness, delta| -> Result<Option<NodeId>> {
        harness.canopy.with_root_context(|c| {
            c.with_widget_mut(columns, |columns: &mut Columns, c| {
                columns.focus_column(c, delta)
            })
        })?;
        harness.render()?;
        Ok(harness.canopy.with_root_view(|ctx| ctx.focused_node()))
    };

    harness
        .canopy
        .with_root_context(|c| c.set_focus(leaves[0]).map(|_| ()))?;
    assert_eq!(focus_column(&mut harness, 1)?, Some(leaves[1]));
    assert_eq!(focus_column(&mut harness, -2)?, Some(leaves[2]));

    harness
        .canopy
        .with_root_context(|c| c.set_hidden(middle, true).map(|_| ()))?;
    harness.render()?;
    assert_eq!(
        focus_column(&mut harness, 1)?,
        Some(leaves[0]),
        "a hidden pane is skipped"
    );

    let (mut empty, nodes) = scene(10, 4, |c| Ok(vec![add_columns(c)?]))?;
    empty.canopy.with_root_context(|c| {
        c.with_widget_mut(nodes[0], |columns: &mut Columns, c| {
            columns.focus_column(c, 1)
        })
    })?;
    Ok(())
}

#[test]
fn focus_column_counts_from_the_marked_home_pane() -> Result<()> {
    let (mut harness, nodes) = scene(30, 4, |c| {
        let root = c.node_id();
        let holder: NodeId = c
            .add_child(root, Container::column().with_focusable(true))?
            .into();
        let columns = c.add_child(holder, Columns::new())?;
        let mut nodes = vec![holder, columns.into()];
        let mut panes = Vec::new();
        for _ in 0..3 {
            let pane = boxed(c, columns.into(), Layout::fill())?;
            let leaf = c.add_child(pane, Tall(Rc::new(Cell::new(1))))?;
            panes.push(pane);
            nodes.push(leaf.into());
        }
        c.update(columns, |columns: &mut Columns| {
            columns.set_home(vec![panes[1]]);
        })?;
        Ok(nodes)
    })?;
    let (holder, columns, leaves) = (nodes[0], nodes[1], &nodes[2..]);
    for (delta, leaf) in [(1, leaves[2]), (-1, leaves[0])] {
        let focused = harness.canopy.with_root_context(|c| {
            c.set_focus(holder)?;
            c.with_widget_mut(columns, |columns: &mut Columns, c| {
                columns.focus_column(c, delta)
            })?;
            Ok(c.focused_node())
        })?;
        assert_eq!(focused, Some(leaf), "{delta} from the middle pane");
    }
    Ok(())
}

#[test]
fn a_framed_row_boxes_its_panes_and_marks_the_focused_one() -> Result<()> {
    // Thirteen columns less the frame's two sides and two shared sides
    // leave three panes of three.
    let (mut harness, nodes) = scene(13, 4, |c| {
        let root = c.node_id();
        let holder: NodeId = c
            .add_child(root, Container::column().with_focusable(true))?
            .into();
        let columns: NodeId = c
            .add_child(
                holder,
                Columns::new().with_frame(BoxGlyphs::SINGLE, BoxGlyphs::SINGLE_THICK),
            )?
            .into();
        let mut nodes = vec![holder, columns];
        for _ in 0..3 {
            let pane = boxed(c, columns, Layout::fill())?;
            let leaf = c.add_child(pane, Tall(Rc::new(Cell::new(1))))?;
            nodes.extend([pane, leaf.into()]);
        }
        Ok(nodes)
    })?;
    let (holder, columns) = (nodes[0], nodes[1]);
    let (first, middle_leaf) = (nodes[2], nodes[5]);
    let frame = |harness: &mut Harness, focus: NodeId| -> Result<[String; 3]> {
        harness
            .canopy
            .with_root_context(|c| c.set_focus(focus).map(|_| ()))?;
        harness.render()?;
        let lines = harness.tbuf().lines();
        Ok([
            lines[0].clone(),
            column_text(harness, 4, 4),
            lines[3].clone(),
        ])
    };

    assert_eq!(
        frame(&mut harness, middle_leaf)?,
        [
            "┌───┲━━━┱───┐".to_string(),
            "┲┃┃┺".to_string(),
            "└───┺━━━┹───┘".to_string(),
        ],
        "the pane on the focus path draws heavy"
    );

    assert_eq!(
        frame(&mut harness, holder)?[0],
        "┌───┬───┬───┐",
        "focus above the row marks no pane without a home"
    );
    harness.canopy.with_root_context(|c| {
        c.update(columns, |columns: &mut Columns| {
            columns.set_home(vec![first])
        })
    })?;
    assert_eq!(
        frame(&mut harness, holder)?[0],
        "┏━━━┱───┬───┐",
        "focus above the row marks the home pane"
    );
    Ok(())
}

#[test]
fn a_framed_row_labels_a_pane_at_the_right_of_its_rule() -> Result<()> {
    // Twenty-seven columns less the frame's two sides and one shared side
    // leave two panes of twelve.
    let (mut harness, nodes) = scene(27, 4, |c| {
        let root = c.node_id();
        let columns: NodeId = c
            .add_child(
                root,
                Columns::new().with_frame(BoxGlyphs::SINGLE, BoxGlyphs::SINGLE_THICK),
            )?
            .into();
        let mut nodes = vec![columns];
        for _ in 0..2 {
            nodes.push(boxed(c, columns, Layout::fill())?);
        }
        Ok(nodes)
    })?;
    let (columns, left, right) = (nodes[0], nodes[1], nodes[2]);
    let label = |harness: &mut Harness, pane: NodeId, text: &str| -> Result<String> {
        harness.canopy.with_root_context(|c| {
            c.update(columns, |columns: &mut Columns| {
                columns.set_label(pane, "columns/divider", text)
            })
        })?;
        harness.render()?;
        Ok(harness.tbuf().lines()[0].clone())
    };

    assert_eq!(
        label(&mut harness, right, "edited")?,
        "┌────────────┬─── edited ─┐"
    );
    assert_eq!(
        label(&mut harness, left, "● edited")?,
        "┌─ ● edited ─┬─── edited ─┐",
        "each pane keeps its own label"
    );
    assert_eq!(
        label(&mut harness, right, "far too wide")?,
        "┌─ ● edited ─┬────────────┐",
        "a label too wide for its rule does not draw"
    );
    assert_eq!(
        label(&mut harness, left, "")?,
        "┌────────────┬────────────┐"
    );
    Ok(())
}

#[test]
fn a_framed_row_titles_a_pane_in_the_room_its_label_leaves() -> Result<()> {
    // Twenty columns less the frame's two sides leave one pane of eighteen.
    let (mut harness, nodes) = scene(20, 4, |c| {
        let root = c.node_id();
        let columns: NodeId = c
            .add_child(
                root,
                Columns::new().with_frame(BoxGlyphs::SINGLE, BoxGlyphs::SINGLE_THICK),
            )?
            .into();
        Ok(vec![columns, boxed(c, columns, Layout::fill())?])
    })?;
    let (columns, pane) = (nodes[0], nodes[1]);
    let rule = |harness: &mut Harness, title: &str, label: &str| -> Result<String> {
        harness.canopy.with_root_context(|c| {
            c.update(columns, |columns: &mut Columns| {
                columns.set_title(pane, "columns/divider", title, Truncate::Start);
                columns.set_label(pane, "columns/divider", label);
            })
        })?;
        harness.render()?;
        Ok(harness.tbuf().lines()[0].clone())
    };

    assert_eq!(rule(&mut harness, "a/b.txt", "")?, "┌─ a/b.txt ────────┐");
    assert_eq!(
        rule(&mut harness, "a/long/dir/to/a.txt", "")?,
        "┌─ … dir/to/a.txt ─┐",
        "a long title keeps its tail"
    );
    assert_eq!(
        rule(&mut harness, "a/long/dir/to/a.txt", "●")?,
        "┌─ … to/a.txt ─ ● ─┐",
        "a title gives way to the label"
    );
    assert_eq!(
        rule(&mut harness, "a/b.txt", "far too wide")?,
        "┌─── far too wide ─┐",
        "a title without room does not draw"
    );
    assert_eq!(rule(&mut harness, "", "")?, "┌──────────────────┐");
    Ok(())
}

#[test]
fn focus_column_skips_a_pane_that_refuses_focus() -> Result<()> {
    let (mut harness, nodes) = scene(30, 4, |c| {
        let columns = add_columns(c)?;
        let focusable = boxed(c, columns, Layout::fill())?;
        let leaf = c.add_child(focusable, Tall(Rc::new(Cell::new(1))))?;
        let refusing = boxed(c, columns, Layout::fill())?;
        let inert = boxed(c, refusing, Layout::fill())?;
        Ok(vec![columns, leaf.into(), inert])
    })?;
    let (columns, leaf, inert) = (nodes[0], nodes[1], nodes[2]);
    harness
        .canopy
        .with_root_context(|c| c.set_focus(leaf).map(|_| ()))?;

    // Read focus before the next layout, which would repair a bad target.
    let focus = harness.canopy.with_root_context(|c| {
        c.with_widget_mut(columns, |columns: &mut Columns, c| {
            columns.focus_column(c, 1)
        })?;
        Ok(c.focused_node())
    })?;
    assert_ne!(
        focus,
        Some(inert),
        "a leaf that refuses focus never takes it"
    );
    assert_eq!(
        focus,
        Some(leaf),
        "a pane with nothing to focus leaves focus"
    );
    Ok(())
}

#[test]
fn a_resize_during_a_drag_releases_capture_before_the_next_paint() -> Result<()> {
    let (mut harness, nodes) = scene(20, 10, |c| framed_surface(c, Size::new(1, 64)))?;
    let (frame, body) = (nodes[0], nodes[1]);
    harness.mouse(pointer(mouse::Action::Down, 19, 8))?;
    assert!(captured(&mut harness, frame)?);

    // A shorter window changes the track the drag started on.
    harness.canopy.set_screen_size(Size::new(20, 6))?;
    assert!(
        !captured(&mut harness, frame)?,
        "a resize retires the old hit geometry before a new paint"
    );
    harness.render()?;
    assert!(!captured(&mut harness, frame)?);
    let offset = scroll(&harness, body);
    harness.mouse(pointer(mouse::Action::Drag, 19, 1))?;
    assert!(!captured(&mut harness, frame)?);
    assert_eq!(
        scroll(&harness, body),
        offset,
        "the event that ends a drag does not scroll"
    );
    Ok(())
}

#[test]
fn a_sidebar_inside_a_pane_leaves_its_divider_plain() -> Result<()> {
    let (harness, _) = scene(21, 6, |c| {
        let columns = add_columns(c)?;
        let pane = boxed(c, columns, Layout::fill().direction(Direction::Row))?;
        surface(c, pane, Size::new(1, 60))?;
        boxed(c, pane, Layout::column().fixed_width(2).flex_vertical(1))?;
        surface(c, columns, Size::new(1, 1))?;
        Ok(Vec::new())
    })?;
    assert_eq!(column_text(&harness, 10, 6), "││││││");
    Ok(())
}

/// Text columns receive ordinary clicks. Both sides of the dedicated
/// divider column belong to the left pane.
#[test]
fn adaptive_divider_drag_uses_the_left_pane_even_when_the_right_is_marked() -> Result<()> {
    for marked in [BoxGlyphs::SINGLE, BoxGlyphs::SINGLE_THICK] {
        drag_divider(marked)?;
    }
    Ok(())
}

/// Return the resolved junction at one cell, even inside a coalesced run.
fn junction(harness: &Harness, x: u32, y: u32) -> Junction {
    harness
        .buf()
        .borders()
        .iter()
        .find(|run| {
            let (w, h) = if run.vertical {
                (1, run.len)
            } else {
                (run.len, 1)
            };
            Rect::new(run.x, run.y, w, h).contains_point(Point::new(x, y))
        })
        .unwrap_or_else(|| panic!("missing junction at ({x}, {y})"))
        .junction()
}

/// Both edges of the marked pane keep its ink, even where the previous
/// pane's scroll thumb crosses the shared divider.
#[test]
fn column_thumbs_follow_the_marked_outline() -> Result<()> {
    let (mut h, panes) = scene(40, 10, |ctx| {
        let mut marked = FrameSpec::panel();
        marked.set_outline("marked", 24)?;
        let row = ctx.add_child(
            ctx.node_id(),
            Columns::new().with_frames(FrameSpec::panel(), marked)?,
        )?;
        let mut panes = Vec::new();
        for _ in 0..3 {
            let pane = ctx.add_child(row, Focusable)?;
            surface(ctx, pane.into(), Size::new(10, 50))?;
            panes.push(pane.into());
        }
        Ok(panes)
    })?;
    let focus = Color::Rgb {
        r: 21,
        g: 180,
        b: 168,
    };
    let thumb = Color::Rgb {
        r: 101,
        g: 102,
        b: 103,
    };
    h.canopy
        .style_mut()
        .rules()
        .fg("marked", focus)
        .fg("columns/thumb", thumb)
        .apply();
    for mode in [FrameMode::Precise, FrameMode::Gutters, FrameMode::Glyphs] {
        h.canopy.set_frame_mode(mode);
        for index in [1, 2, 0] {
            h.canopy
                .with_root_context(|ctx| ctx.set_focus(panes[index]))?;
            h.render()?;
            let tracks = h.canopy.scroll_tracks()?;
            assert_eq!(tracks.len(), 3);
            for (i, track) in tracks.iter().enumerate() {
                let x = track.edge - 1;
                let marked = index == i || index == i + 1;
                let y = track.thumb_start;
                let end = track.start + track.len - 1;
                if mode == FrameMode::Glyphs {
                    assert_eq!(color_at(&h, x, y), Some(if marked { focus } else { thumb }));
                    assert_eq!(h.buf().get(Point::new(x, y)).unwrap().ch, '█');
                } else {
                    let head = junction(&h, x, y);
                    let tail = junction(&h, x, end);
                    assert_eq!((head.width, tail.width), (128, 24));
                    if marked {
                        assert_eq!(head.color, tail.color, "pane {index}, divider {i}");
                        assert_eq!(head.color, Ink::Rgb(21, 180, 168));
                    } else {
                        assert_eq!(head.color, Ink::Rgb(101, 102, 103));
                    }
                }
            }
        }
    }
    Ok(())
}

/// The first several offsets fall within one cell. A press above the cut
/// misses a thumb-only track. A drag within that cell still scrolls.
#[test]
fn thumb_paint_press_and_drag_agree_within_one_row() -> Result<()> {
    let (mut h, nodes) = scene(20, 10, |c| {
        let mut spec = FrameSpec::outline("frame");
        spec.vertical = Track::Thumb;
        let frame = c.add_child(c.node_id(), Frame::from_spec(spec)?)?;
        let body = surface(c, frame.into(), Size::new(10, 80))?;
        Ok(vec![frame.into(), body])
    })?;
    let (frame, body) = (nodes[0], nodes[1]);
    h.canopy.set_frame_mode(FrameMode::Precise);
    for (scroll, cut) in [(0, 0), (1, 4), (2, 7)] {
        h.canopy
            .with_root_context(|ctx| ctx.scroll_node(body, ScrollOp::To(Point::new(0, scroll))))?;
        h.render()?;
        let track = h.canopy.scroll_tracks()?[0];
        assert_eq!(track.thumb_steps(), cut..cut + 37);
        if cut > 0 {
            let head = junction(&h, 19, 1).span.unwrap();
            let tail = junction(&h, 19, 2).span.unwrap();
            assert_eq!(head.cuts(37), [cut as i32, 37]);
            assert_eq!(tail.cuts(37), [0, cut as i32]);
            assert_eq!((head.width, tail.width), (24, 24));
        }
    }
    let at = |action, y| mouse::MouseEvent {
        offset: Some(mouse::CellOffset {
            x: 8,
            y,
            width: 17,
            height: 37,
        }),
        ..pointer(action, 19, 1)
    };
    h.mouse(at(mouse::Action::Down, 6))?;
    assert!(!captured(&mut h, frame)?);
    h.mouse(at(mouse::Action::Down, 7))?;
    assert!(captured(&mut h, frame)?);
    h.mouse(at(mouse::Action::Drag, 14))?;
    assert_eq!(scroll(&h, body).y, 4);
    let mut above = at(mouse::Action::Drag, 36);
    above.location.y = 0;
    h.mouse(above)?;
    assert_eq!(scroll(&h, body).y, 0);
    assert!(captured(&mut h, frame)?);
    h.mouse(at(mouse::Action::Up, 0))?;
    assert!(!captured(&mut h, frame)?);
    Ok(())
}

/// The short axis uses the column pitch. A one-cell thumb on a long
/// document still reaches the far edge and moves back by a single pixel.
#[test]
fn horizontal_thumb_cuts_follow_the_column_pitch() -> Result<()> {
    let (mut h, nodes) = scene(20, 10, |c| framed_surface(c, Size::new(324, 1)))?;
    h.canopy.set_frame_mode(FrameMode::Precise);
    for (offset, pixel) in [(0, 0), (1, 1), (153, 145), (305, 288), (306, 289)] {
        h.canopy.with_root_context(|ctx| {
            ctx.scroll_node(nodes[1], ScrollOp::To(Point::new(offset, 0)))
        })?;
        h.render()?;
        let track = h.canopy.scroll_tracks()?[0];
        assert_eq!(track.thumb_steps(), pixel..pixel + 17);
        let rule = junction(&h, track.thumb_start, track.edge - 1);
        assert_eq!(rule.width, 128);
        if pixel % 17 != 0 {
            assert_eq!(rule.span.unwrap().cuts(17), [(pixel % 17) as i32, 17]);
        } else {
            assert!(rule.span.is_none());
        }
    }
    Ok(())
}

/// A different focused glyph leaves native geometry and input unchanged.
fn drag_divider(marked: BoxGlyphs) -> Result<()> {
    let (mut harness, nodes) = scene(40, 10, move |c| {
        let root = c.node_id();
        let row = c.add_child(root, Columns::new().with_frame(BoxGlyphs::SINGLE, marked))?;
        let left = surface(c, row.into(), Size::new(10, 50))?;
        let right = c.add_child(row, Focusable)?;
        let right_body = surface(c, right.into(), Size::new(10, 50))?;
        c.set_focus(right)?;
        Ok(vec![row.into(), left, right_body])
    })?;
    let (row, left, right) = (nodes[0], nodes[1], nodes[2]);
    harness
        .canopy
        .style_mut()
        .rules()
        .fg(
            "columns/thumb/active",
            Color::Rgb {
                r: 17,
                g: 85,
                b: 119,
            },
        )
        .apply();
    harness.canopy.set_frame_mode(FrameMode::Precise);
    harness.render()?;
    let tracks = harness.canopy.scroll_tracks()?;
    assert_eq!(tracks.len(), 2);
    assert_eq!(
        (tracks[0].target, tracks[0].edge, tracks[0].len),
        (left, 21, 8)
    );
    assert_eq!(tracks[0].gutter, Some(Rect::new(20, 1, 1, 8)));
    let at = |action, pixel: i32, y| mouse::MouseEvent {
        offset: Some(mouse::CellOffset {
            x: pixel.rem_euclid(9) as u16,
            y: 8,
            width: 9,
            height: 18,
        }),
        ..pointer(action, pixel.div_euclid(9), y)
    };
    for pixel in [175, 193] {
        harness.mouse(at(mouse::Action::Down, pixel, 6))?;
        assert!(!captured(&mut harness, row)?);
        assert_eq!(scroll(&harness, left), Point::ZERO);
        harness.mouse(at(mouse::Action::Up, pixel, 6))?;
    }
    for pixel in [180, 188] {
        harness.mouse(at(mouse::Action::Down, pixel, 1))?;
        assert!(captured(&mut harness, row)?);
        let held = junction(&harness, 20, 1);
        assert_eq!(
            (held.arms, held.width, held.style),
            (0b1100 << 8, 128, Style::Solid)
        );
        assert_eq!(held.color, Ink::Rgb(17, 85, 119));
        let tee = junction(&harness, 20, 0);
        assert_eq!(
            (tee.arms, tee.width, tee.style),
            (0b1011 << 8, 24, Style::Solid)
        );
        harness.mouse(at(mouse::Action::Drag, 350, 12))?;
        assert_eq!(scroll(&harness, left).y, 42);
        assert_eq!(scroll(&harness, right), Point::ZERO);
        assert_eq!(junction(&harness, 20, 8).color, held.color);
        let bottom = junction(&harness, 20, 9);
        assert_eq!(
            (bottom.arms, bottom.width, bottom.style),
            (0b0111 << 8, 24, Style::Solid)
        );
        harness.mouse(at(mouse::Action::Drag, 10, 0))?;
        assert_eq!(scroll(&harness, left), Point::ZERO);
        harness.mouse(at(mouse::Action::Up, pixel, 0))?;
        assert!(!captured(&mut harness, row)?);
    }
    harness.canopy.set_frame_mode(FrameMode::Gutters);
    harness.render()?;
    let tracks = harness.canopy.scroll_tracks()?;
    assert_eq!(tracks[0].gutter, Some(Rect::new(20, 1, 1, 8)));
    harness.mouse(pointer(mouse::Action::ScrollDown, 20, 6))?;
    assert_eq!(scroll(&harness, left).y, 3);
    assert_eq!(scroll(&harness, right), Point::ZERO);
    Ok(())
}

#[test]
fn adaptive_marks_keep_the_thumb_width_and_leave_corner_cells_alone() -> Result<()> {
    let (mut harness, nodes) = scene(20, 10, |c| {
        let root = c.node_id();
        let frame = c.add_child(root, Frame::new())?;
        let mark = |start, style| ScrollMark {
            start,
            end: start + 1,
            style,
            glyph: '─',
        };
        let body = c.add_child(
            frame,
            MarkedSurface {
                canvas: Size::new(1, 100),
                marks: vec![mark(0, "first"), mark(1, "last"), mark(99, "last")],
            },
        )?;
        c.set_layout_override(body, LayoutOverride::fill())?;
        Ok(vec![frame.into(), body.into()])
    })?;
    harness
        .canopy
        .style_mut()
        .rules()
        .fg("first", Color::Red)
        .fg("last", Color::Rgb { r: 7, g: 8, b: 9 })
        .apply();
    harness.canopy.set_frame_mode(FrameMode::Precise);
    harness.render()?;
    let track = harness.canopy.scroll_tracks()?[0];
    assert_eq!((track.exposed_start, track.exposed_end), (2, 18));
    let thumb = junction(&harness, 19, 1);
    let mark = junction(&harness, 19, 8);
    assert_eq!((thumb.arms, thumb.width), (0b1100 << 8, 128));
    assert_eq!((mark.arms, mark.width), (0b1100 << 8, 40));
    assert_eq!(thumb.color, Ink::Rgb(7, 8, 9));
    assert_eq!(thumb.color, mark.color);
    let corners = |h: &Harness| [(0, 0), (0, 9), (19, 0), (19, 9)].map(|(x, y)| junction(h, x, y));
    let first = corners(&harness);
    assert!(first.iter().all(|rule| rule.radius > 0 && rule.width == 24));
    harness.canopy.with_root_context(|c| {
        c.scroll_node(nodes[1], ScrollOp::To(Point { x: 0, y: 92 }))
            .map(drop)
    })?;
    harness.render()?;
    assert_eq!(first, corners(&harness));
    assert_eq!(junction(&harness, 19, 1).width, 40);
    assert_eq!(junction(&harness, 19, 8).width, 128);
    let track = harness.canopy.scroll_tracks()?[0];
    assert_eq!((track.exposed_start, track.exposed_end), (2, 18));
    Ok(())
}

#[test]
fn monochrome_distinguishes_tracks_marks_and_wider_thumbs() -> Result<()> {
    let (mut harness, _) = scene(20, 10, |ctx| {
        let mut spec = FrameSpec::framed();
        spec.set_outline("frame", 64)?;
        let frame = ctx.add_child(ctx.node_id(), Frame::from_spec(spec)?)?;
        let body = ctx.add_child(
            frame,
            MarkedSurface {
                canvas: Size::new(100, 100),
                marks: vec![ScrollMark {
                    start: 99,
                    end: 100,
                    style: "mark",
                    glyph: '*',
                }],
            },
        )?;
        ctx.set_layout_override(body, LayoutOverride::fill())?;
        Ok(Vec::new())
    })?;
    // Explicit glyph mode retains the mark and both thumbs.
    assert_eq!(column_text(&harness, 19, 10), "╮█││││││*╯");
    assert!(harness.tbuf().lines()[9].contains('▄'));
    for mode in [FrameMode::Gutters, FrameMode::Precise] {
        harness.canopy.set_frame_mode(mode);
        let mut features = harness.canopy.frame_features();
        features.color = false;
        harness.canopy.set_frame_features(features);
        harness.render()?;
        for (x, y, width, style) in [
            // The top side has no track. Only the active intervals change ink.
            (10, 0, 64, Style::Solid),
            (19, 1, 128, Style::Solid),
            (19, 4, 64, Style::Solid),
            (19, 8, 40, Style::Dashed),
            (1, 9, 128, Style::Solid),
            (10, 9, 64, Style::Solid),
        ] {
            let rule = junction(&harness, x, y);
            assert_eq!(
                (rule.width, rule.style, rule.color),
                (width, style, Ink::Foreground)
            );
        }
        features.color = true;
        harness.canopy.set_frame_features(features);
        harness.render()?;
        assert_eq!(junction(&harness, 19, 4).style, Style::Solid);
        assert_eq!(junction(&harness, 19, 8).style, Style::Solid);
    }
    Ok(())
}

#[test]
fn an_unframed_track_draws_a_rule_only_when_requested() -> Result<()> {
    for policy in [Track::RuleAndThumb, Track::Thumb] {
        let (mut harness, _) = scene(20, 10, move |ctx| {
            let mut spec = FrameSpec::outline("frame");
            spec.sides = Sides::default();
            spec.vertical = policy;
            let frame = ctx.add_child(ctx.node_id(), Frame::from_spec(spec)?)?;
            surface(ctx, frame.into(), Size::new(1, 100))?;
            Ok(Vec::new())
        })?;
        let rule = policy == Track::RuleAndThumb;
        assert_eq!(
            trimmed_column_text(&harness, 19, 10),
            if rule {
                "█│││││││││"
            } else {
                "█         "
            }
        );
        harness.canopy.set_frame_mode(FrameMode::Precise);
        harness.render()?;
        let runs = harness.buf().borders();
        assert_eq!(
            runs.iter().map(|run| run.len).sum::<u32>(),
            if rule { 10 } else { 1 }
        );
        assert_eq!(junction(&harness, 19, 0).width, 128);
        if rule {
            assert_eq!(junction(&harness, 19, 4).width, 24);
        }
    }
    Ok(())
}

#[test]
fn adaptive_thumb_only_ignores_a_press_on_the_bare_rule() -> Result<()> {
    let (mut harness, nodes) = scene(20, 10, |c| {
        let mut spec = FrameSpec::outline("frame");
        spec.vertical = Track::Thumb;
        let frame = c.add_child(c.node_id(), Frame::from_spec(spec)?)?;
        let body = surface(c, frame.into(), Size::new(10, 100))?;
        Ok(vec![frame.into(), body])
    })?;
    for mode in [FrameMode::Glyphs, FrameMode::Gutters] {
        harness.canopy.set_frame_mode(mode);
        harness.render()?;
        harness.mouse(pointer(mouse::Action::Down, 19, 7))?;
        assert!(!captured(&mut harness, nodes[0])?);
        assert_eq!(scroll(&harness, nodes[1]), Point::ZERO);
        let y = i32::try_from(harness.canopy.scroll_tracks()?[0].thumb_start).unwrap();
        harness.mouse(pointer(mouse::Action::Down, 19, y))?;
        assert!(captured(&mut harness, nodes[0])?);
        harness.mouse(pointer(mouse::Action::Up, 19, y))?;
    }
    Ok(())
}
