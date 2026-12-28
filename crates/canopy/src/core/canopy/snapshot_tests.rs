//! Publication ownership, geometry flags, and phase boundaries.

use std::{cell::Cell, rc::Rc, sync::Arc};

use super::{Canopy, CanopyBuilder};
use crate::{
    Invalidation, ViewContext, Widget,
    core::{snapshot, world::CoreOwner},
    error::{Error, Result},
    geom::{RectI32, Size},
    runtime::{FrameId, WidgetSemantics},
};

struct Observed {
    /// Exposed value independent of live node lifetime.
    value: String,
    /// Counts actual semantic hooks, not snapshot reads.
    calls: Rc<Cell<u32>>,
    /// Injects a fallible observation after rendering.
    fail: Rc<Cell<bool>>,
}

impl Widget for Observed {
    fn semantics(&self, _view: &dyn ViewContext) -> Result<WidgetSemantics> {
        self.calls.set(self.calls.get() + 1);
        if self.fail.get() {
            return Err(Error::Invalid("semantic capture failed".into()));
        }
        Ok(WidgetSemantics {
            value: Some(self.value.clone()),
            ..WidgetSemantics::default()
        })
    }
}

struct Leaf;
impl Widget for Leaf {}

/// Make an application with explicit initial preparation still pending.
fn app() -> Result<Canopy> {
    let mut app = CanopyBuilder::new().build()?;
    app.set_screen_size(Size::new(8, 4))?;
    Ok(app)
}

#[test]
fn immutable_reads_keep_old_nodes_values_and_frame_ids() -> Result<()> {
    let mut app = app()?;
    assert!(app.snapshot().is_none());
    let calls = Rc::new(Cell::new(0));
    let fail = Rc::new(Cell::new(false));
    let node = app.core.create_detached(Observed {
        value: "old".into(),
        calls: calls.clone(),
        fail,
    })?;
    app.prepare(None)?;
    let old = app.snapshot().unwrap();
    let count = calls.get();
    for _ in 0..3 {
        assert!(Arc::ptr_eq(&old, &app.snapshot().unwrap()));
    }
    app.prepare(None)?;
    assert!(Arc::ptr_eq(&old, &app.snapshot().unwrap()));
    assert_eq!(calls.get(), count);
    app.core.remove_subtree(node)?;
    app.prepare(None)?;
    let new = app.snapshot().unwrap();
    assert!(new.frame_id.0 > old.frame_id.0);
    assert!(!new.nodes.iter().any(|entry| entry.id == node));
    assert_eq!(
        old.nodes
            .iter()
            .find(|entry| entry.id == node)
            .unwrap()
            .semantics
            .value
            .as_deref(),
        Some("old")
    );
    assert_eq!(old.buffer.cells().len(), 32);
    Ok(())
}

#[test]
fn failed_capture_preserves_publication_and_pending_changes() -> Result<()> {
    let mut app = app()?;
    let fail = Rc::new(Cell::new(false));
    app.core.create_detached(Observed {
        value: "value".into(),
        calls: Rc::new(Cell::new(0)),
        fail: fail.clone(),
    })?;
    app.prepare(None)?;
    let old = app.snapshot().unwrap();
    let text = app.published_buf().unwrap().screen_text();
    fail.set(true);
    app.core.invalidate(Invalidation::Semantics);
    assert!(app.prepare(None).is_err());
    assert!(Arc::ptr_eq(&old, &app.snapshot().unwrap()));
    assert_eq!(app.published_buf().unwrap().screen_text(), text);
    assert_eq!(FrameId(app.driver.publication.generation()), old.frame_id);
    assert!(app.core.changes.is_pending());
    fail.set(false);
    app.prepare(None)?;
    assert_eq!(app.snapshot().unwrap().frame_id.0, old.frame_id.0 + 1);
    Ok(())
}

#[test]
fn prepare_rejects_an_active_empty_widget_cell_before_preparation() -> Result<()> {
    let mut app = app()?;
    let root = app.core.root;
    let slot = app.core.nodes[root].widget.clone();
    let widget = slot.borrow_mut().take();
    let result = app.enter_callback().prepare(None);
    *slot.borrow_mut() = widget;
    assert!(matches!(
        result,
        Err(Error::InvalidPhase {
            operation: "prepare"
        })
    ));
    assert!(app.snapshot().is_none());
    app.prepare(None)?;
    Ok(())
}

#[test]
fn capture_distinguishes_attachment_visibility_and_accumulated_clipping() -> Result<()> {
    let mut app = app()?;
    let root = app.core.root;
    let parent = app.core.create_detached(Leaf)?;
    let child = app.core.create_detached(Leaf)?;
    let detached = app.core.create_detached(Leaf)?;
    app.core.attach(root, parent)?;
    app.core.attach(parent, child)?;
    app.prepare(None)?;
    // Explicit cached geometry isolates the observation contract from layout.
    app.core.nodes[parent].view.outer = RectI32::new(0, 0, 2, 2);
    app.core.nodes[parent].view.content = RectI32::new(0, 0, 2, 2);
    app.core.nodes[child].view.outer = RectI32::new(4, 0, 2, 2);
    let capture = |app: &Canopy| {
        snapshot::capture(
            &app.core,
            FrameId(10),
            Arc::new(app.published_buf().unwrap().clone()),
            Vec::new(),
        )
    };
    let snapshot = capture(&app)?;
    let child_entry = snapshot.nodes.iter().find(|node| node.id == child).unwrap();
    assert!(child_entry.attached && child_entry.displayed);
    assert!(!child_entry.intersects_viewport);
    assert_eq!(
        child_entry.view.map(|view| view.outer),
        Some(RectI32::new(4, 0, 2, 2))
    );
    let detached_entry = snapshot
        .nodes
        .iter()
        .find(|node| node.id == detached)
        .unwrap();
    assert!(!detached_entry.attached && !detached_entry.displayed);
    assert!(detached_entry.view.is_none());
    app.core.nodes[parent].hidden = true;
    let hidden = capture(&app)?;
    let child_entry = hidden.nodes.iter().find(|node| node.id == child).unwrap();
    assert!(child_entry.attached && !child_entry.displayed);
    assert!(child_entry.view.is_none());
    app.core.nodes[parent].hidden = false;
    app.core.nodes[child].view.outer = RectI32::new(-1, 0, 2, 2);
    assert!(
        capture(&app)?
            .nodes
            .iter()
            .find(|node| node.id == child)
            .unwrap()
            .intersects_viewport
    );
    app.core.nodes[child].view.outer = RectI32::new(-3, 0, 2, 2);
    assert!(
        !capture(&app)?
            .nodes
            .iter()
            .find(|node| node.id == child)
            .unwrap()
            .intersects_viewport
    );
    Ok(())
}

#[test]
fn one_trace_paints_an_idle_frame_and_reads_never_refresh_it() -> Result<()> {
    use crate::{
        geom::Point,
        runtime::{FrameCellTrace, FrameContent},
    };

    let mut app = app()?;
    app.prepare(None)?;
    let first = app.snapshot().unwrap();
    assert!(first.buffer.observations().is_none());
    let a = app.trace_frame_cell(Point::ZERO)?;
    let b = app.trace_frame_cell(Point::new(7, 3))?;
    assert!(app.trace_frame_cell(Point::new(8, 0)).is_err());
    assert!(matches!(app.frame_cell(a), FrameCellTrace::Stale));
    assert!(matches!(app.frame_cell(b), FrameCellTrace::Pending));
    assert_eq!(first.frame_id, app.snapshot().unwrap().frame_id);
    app.prepare(None)?;
    let FrameCellTrace::Ready(cell) = app.frame_cell(b) else {
        panic!("missing published trace")
    };
    assert_eq!(cell.point, Point::new(7, 3));
    assert_eq!(cell.frame_id.0, first.frame_id.0 + 1);
    assert_eq!(cell.frame_id, app.snapshot().unwrap().frame_id);
    assert_eq!(cell.content, FrameContent::Blank);
    assert!(cell.rule.is_none());
    assert_eq!(cell.neighbors.len(), 3);
    assert_eq!(first.buffer, app.snapshot().unwrap().buffer);
    app.prepare(None)?;
    assert_eq!(cell.frame_id, app.snapshot().unwrap().frame_id);
    app.core.invalidate(Invalidation::Paint);
    assert!(matches!(app.frame_cell(b), FrameCellTrace::Stale));
    app.prepare(None)?;
    assert!(matches!(app.frame_cell(b), FrameCellTrace::Stale));
    let request = app.trace_frame_cell(Point::new(7, 3))?;
    app.set_screen_size(Size::new(6, 2))?;
    assert!(matches!(app.frame_cell(request), FrameCellTrace::Stale));
    Ok(())
}

#[test]
fn failed_capture_does_not_publish_a_trace_or_wake_a_widget() -> Result<()> {
    use crate::{geom::Point, runtime::FrameCellTrace};

    let mut app = app()?;
    let fail = Rc::new(Cell::new(false));
    app.core.create_detached(Observed {
        value: "observed".into(),
        calls: Rc::new(Cell::new(0)),
        fail: fail.clone(),
    })?;
    app.prepare(None)?;
    let old = app.snapshot().unwrap();
    fail.set(true);
    let request = app.trace_frame_cell(Point::ZERO)?;
    assert!(app.prepare(None).is_err());
    assert!(matches!(app.frame_cell(request), FrameCellTrace::Pending));
    assert_eq!(app.snapshot().unwrap().frame_id, old.frame_id);
    let receiver = app.with_root_context(|ctx| ctx.watch_frame_cell(Point::new(1, 1)))?;
    assert!(app.prepare(None).is_err());
    assert!(receiver.try_recv().is_err());
    fail.set(false);
    app.prepare(None)?;
    let copy = receiver.try_recv().unwrap();
    assert_eq!(copy.frame_id, app.snapshot().unwrap().frame_id);
    assert_eq!(copy.neighbors.len(), 8);
    assert!(matches!(app.frame_cell(request), FrameCellTrace::Stale));
    app.core.invalidate(Invalidation::Layout);
    app.prepare(None)?;
    assert_ne!(copy.frame_id, app.snapshot().unwrap().frame_id);
    Ok(())
}

#[test]
fn luau_traces_report_the_published_cell_and_synthetic_session() -> Result<()> {
    let mut app = app()?;
    app.prepare(None)?;
    app.eval_script(
        r#"
        local session = canopy.frame_session()
        assert(session.headless and session.pitch_source == "reference")
        assert(session.preference == "auto" and session.mouse == "synthetic")
        local features = assert(session.features)
        assert(features.junction_style and features.overlay_gap)
        assert(session.complete == nil and session.fallback == nil)
        local pitch = assert(session.pitch)
        assert(pitch.width == 17 and pitch.height == 37)
        local a = canopy.trace_frame_cell(0, 0)
        local b = canopy.trace_frame_cell(1, 1)
        assert(canopy.frame_cell(a).status == "stale")
        assert(canopy.frame_cell(b).status == "pending")
        canopy.prepare()
        local cell = canopy.frame_cell(b)
        assert(cell.status == "ready")
        assert(cell.frame_id == assert(canopy.snapshot()).frame_id)
        assert(cell.content == "blank" and cell.rule == nil)
        assert(cell.mode == session.mode and cell.session.mode == session.mode)
        assert(not cell.local_fallback and cell.gap == 0 and #cell.omissions == 0)
        assert(cell.point.x == 1 and cell.point.y == 1 and #cell.neighbors == 8)
    "#,
    )?;
    assert!(
        app.eval_script("return canopy.trace_frame_cell(0, 4)")
            .is_err()
    );
    assert!(
        app.eval_script("return canopy.trace_frame_cell(-1, 0)")
            .is_err()
    );
    Ok(())
}
