//! Rendering pipeline for the canopy facade.

use std::{any::type_name, ptr, sync::Arc};

use ruau::vm::Scope;

use super::{Canopy, FrameId, motion::PrimaryCursor, scripting::Startup};
use crate::{
    NodeId,
    core::{
        context::CoreViewContext,
        cursor::{CursorMotion, CursorSnapshot},
        node::Node,
        notice::NoticeSource,
        render::{DeclaredCursor, RenderFrame},
        snapshot,
        termbuf::TermBuf,
        view::View,
        world::{CoreOwner, WidgetOperation},
    },
    error::Result,
    geom::{Point, Rect, Size},
    icon::IconProvider,
    input::{key, mouse},
    render::{Render, RenderBackend},
    runtime::NodeWakeHandle,
    style::{AttrSet, Color, MotionClocks, Paint, Style, StyleManager, effects::Effect},
};

/// Rendering traversal scratch state shared across recursion.
struct RenderTraversal<'a> {
    /// Destination buffer for draw operations.
    dest_buf: &'a mut TermBuf,
    /// Style manager stack.
    styl: &'a mut StyleManager,
    /// Accumulated style effects for the current subtree.
    effect_stack: &'a mut Vec<Effect>,
    /// Cursors declared so far.
    cursors: &'a mut Vec<DeclaredCursor>,
    /// Clocks of the frame.
    clocks: MotionClocks,
    /// Optional native image icon provider borrowed for this frame.
    icon_provider: Option<&'a mut (dyn IconProvider + 'static)>,
}

/// Apply a node's style effects to a cursor color, at rest.
fn effect_color(effects: &[Effect], color: Color) -> Color {
    let style = Style {
        fg: Paint::Solid(color),
        bg: Paint::Solid(color),
        attrs: AttrSet::default(),
    };
    effects
        .iter()
        .fold(style, |style, effect| effect.apply(style))
        .fg
        .resolve(Rect::new(0, 0, 1, 1), Point::ZERO)
}

impl Canopy {
    /// Poll one node and schedule its next callback.
    pub(crate) fn poll_node(&mut self, node_id: NodeId) -> Result<()> {
        let lifetime = self.core.nodes.require(node_id)?.poll_lifetime;
        let Some(stamp) = self.core.work_stamp(node_id, lifetime)? else {
            return Ok(());
        };
        // An explicit wake can arrive before the existing timer. Consume that
        // timer too, so the callback's return value decides all future polling.
        self.poller.cancel_owner(stamp.widget);
        self.core.motion_read.set(false);
        let result = self
            .enter_notice(NoticeSource::Poll)
            .with_dispatch_boundary(|canopy| {
                canopy
                    .core
                    .with_widget_ctx(node_id, |widget, ctx| widget.poll(ctx))?
            });
        let waits = self.core.motion_read.get() && !self.core.motion_active;
        // The poll can remove its own node.
        if let Some(node) = self.core.nodes.get_mut(node_id) {
            node.awaits_motion = waits;
        }
        let next = match result {
            Ok(next) => {
                self.poller.set_interval(stamp, next);
                next
            }
            // A failed poll keeps its cadence, so work it retries runs again.
            Err(error) => {
                self.notice_or_fail(error, NoticeSource::Poll, Some(node_id))?;
                self.poller.interval(stamp)
            }
        };
        if self.core.work_stamp_valid(stamp)
            && let Some(next) = next
        {
            self.poller.schedule(stamp, next);
        }
        Ok(())
    }

    /// Pre-render sweep of the tree.
    fn mount_pending(&mut self) -> Result<bool> {
        let root = self.core.root;
        let mut focus_seen = false;
        let mut layout_dirty = false;
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            // A mount's posted calls and a first poll can remove nodes the
            // sweep has already stacked.
            if !self.core.nodes.contains_key(id) {
                continue;
            }
            let hidden = self.core.nodes.get(id).map(|n| n.hidden).unwrap_or(false);
            if hidden {
                continue;
            }

            if self.core.is_focused(id) {
                focus_seen = true;
            }

            let mounted = self.core.nodes.get(id).is_some_and(Node::is_mounted);
            if !mounted {
                layout_dirty = true;
                // The mount is its own boundary, so the calls its hook posts
                // run now, and may remove the node before the sweep polls it.
                self.with_notice_boundary(NoticeSource::Widget, Some(id), |canopy| {
                    canopy.core.mount_node(id)
                })?;
                if !self.core.nodes.contains_key(id) {
                    continue;
                }
            }

            // Only a mounted node starts polling; a node the mount left
            // unmounted waits for its next mount.
            let unpolled = self
                .core
                .nodes
                .get(id)
                .is_some_and(|node| node.is_mounted() && !node.is_polled());
            if unpolled {
                layout_dirty = true;
                self.poll_node(id)?;
                if let Some(node) = self.core.nodes.get_mut(id) {
                    node.mark_polled();
                }
            }

            let Some(node) = self.core.nodes.get(id) else {
                continue;
            };
            stack.extend(node.children.iter().rev());
        }

        if !focus_seen {
            self.core.focus_first(root)?;
        }

        Ok(layout_dirty)
    }

    /// Run the due state hooks and mount what shows, before a layout of the
    /// frame. Return whether a node mounted or had its first poll.
    fn sync_tree(&mut self) -> Result<bool> {
        self.run_state_hooks()?;
        let mut mounted = self.mount_pending()?;
        // A first poll during the sweep can record a notice, which its hooks
        // show in this frame.
        if self.state_hooks_pending() {
            self.run_state_hooks()?;
            mounted |= self.mount_pending()?;
        }
        Ok(mounted)
    }

    /// Render a single node (without children).
    fn render_node(
        &self,
        traversal: &mut RenderTraversal<'_>,
        node_id: NodeId,
        view: View,
        screen_clip: Rect,
        active_start: usize,
        current_len: usize,
    ) -> Result<()> {
        let local = screen_clip
            .tl
            .translate(-view.outer.left(), -view.outer.top());
        let local_clip = Rect::new(local.x, local.y, screen_clip.w, screen_clip.h);
        let screen_origin = screen_clip.tl;
        let effect_slice = &traversal.effect_stack[active_start..active_start + current_len];
        let frame = RenderFrame {
            node: node_id,
            clocks: traversal.clocks,
            cursors: traversal.cursors,
        };

        let mut rndr = Render::new(
            &self.style,
            traversal.styl,
            traversal.dest_buf,
            local_clip,
            screen_origin,
        )
        .with_effects(effect_slice)
        .with_glyphs(self.core.glyphs)
        .with_frame_mode(self.core.frame_mode)
        .with_graphics(self.core.graphics)
        .with_icons(
            self.core.icon_style,
            self.core.icons_enabled,
            traversal.icon_provider.as_deref_mut(),
        )
        .with_frame(frame);

        let result = self.core.with_widget_render(node_id, |widget, core| {
            let ctx = CoreViewContext::new(core, node_id);
            widget.render(&mut rndr, &ctx)
        })?;
        result.map_err(|error| {
            self.core
                .widget_operation_error(WidgetOperation::render("render"), node_id, error)
        })
    }

    /// Recursively render a node subtree.
    fn render_recursive(
        &self,
        traversal: &mut RenderTraversal<'_>,
        node_id: NodeId,
        parent_clip: Rect,
        active_start: usize,
        active_len: usize,
    ) -> Result<()> {
        let node = &self.core.nodes[node_id];

        if node.hidden {
            return Ok(());
        }

        let view = node.view;
        let Some(screen_clip) = view.outer.intersect_rect(parent_clip) else {
            return Ok(());
        };

        let saved_len = traversal.effect_stack.len();

        traversal
            .effect_stack
            .extend(node.effects.iter().map(|(_, effect)| Arc::clone(effect)));
        traversal
            .effect_stack
            .extend(self.core.modal_effects_for(node_id));

        let current_len = active_len + traversal.effect_stack.len() - saved_len;

        traversal.styl.push();
        if let Some(layer) = node.layer {
            traversal.styl.push_layer(layer);
        }

        let surface = traversal.dest_buf.begin_node(
            node_id,
            node.overlay_owner.is_some() || self.core.is_modal_root(node_id),
        );
        self.render_node(
            traversal,
            node_id,
            view,
            screen_clip,
            active_start,
            current_len,
        )?;

        if let Some(children_clip) = view.content.intersect_rect(parent_clip) {
            for child in self.core.paint_order(node_id).iter() {
                self.render_recursive(traversal, *child, children_clip, active_start, current_len)?;
            }
        }

        traversal.dest_buf.end_node(surface);
        traversal.styl.pop();
        traversal.effect_stack.truncate(saved_len);

        Ok(())
    }

    /// Render the tree into an offscreen buffer, with its cursors painted.
    fn render_pass(
        &self,
        screen_size: Size,
        clocks: MotionClocks,
        spare: Option<TermBuf>,
        icon_provider: Option<&mut (dyn IconProvider + 'static)>,
    ) -> Result<(TermBuf, Vec<CursorSnapshot>)> {
        let mut styl = StyleManager::default();

        let screen_clip = Rect::new(0, 0, screen_size.w, screen_size.h);
        // The root rule may hold a gradient or an animation, so the blank
        // screen takes its color at the top left cell.
        let def_style = styl
            .get(&self.style, "")
            .resolve_at(screen_clip, Point::ZERO);
        let mut next = TermBuf::reuse_with_limits(
            spare,
            screen_size,
            ' ',
            def_style,
            self.frame.render_limits,
        )?;

        next.set_border_features(self.frame_session().features);
        next.observe_frames(self.core.trace.pending(), self.core.frame_audit);
        let mut effect_stack: Vec<Effect> = Vec::new();
        let mut cursors = Vec::new();
        let mut traversal = RenderTraversal {
            dest_buf: &mut next,
            styl: &mut styl,
            effect_stack: &mut effect_stack,
            cursors: &mut cursors,
            clocks,
            icon_provider,
        };
        self.render_recursive(&mut traversal, self.core.root, screen_clip, 0, 0)?;
        next.compose_borders(self.core.frame_features, |parent, child| {
            self.core.is_ancestor_or_self(parent, child)
        });
        let cursors = self.paint_cursors(&mut next, cursors);

        Ok((next, cursors))
    }

    /// Paint the declared cursors over the frame, secondary cursors first.
    ///
    /// The primary cursor is the declaration of the deepest node on the focus
    /// path. It takes the motion of its look. Every other cursor is steady.
    fn paint_cursors(
        &self,
        buf: &mut TermBuf,
        declared: Vec<DeclaredCursor>,
    ) -> Vec<CursorSnapshot> {
        let mut primary = None;
        let mut current = self.core.focus;
        while let Some(id) = current {
            if declared.iter().any(|cursor| cursor.node == id) {
                primary = Some(id);
                break;
            }
            current = self.core.nodes.get(id).and_then(|node| node.parent);
        }
        let (first, secondary): (Vec<_>, Vec<_>) = declared
            .into_iter()
            .partition(|cursor| Some(cursor.node) == primary);
        let mut snapshots = Vec::new();
        for cursor in secondary.into_iter().chain(first) {
            let is_primary = Some(cursor.node) == primary;
            let mut look = cursor
                .request
                .apply(self.cursor_looks.resolve(&cursor.request.role));
            look.color = effect_color(&cursor.effects, look.color);
            if !is_primary {
                look.motion = CursorMotion::Steady;
            }
            let Some(paint) = buf.paint_cursor(cursor.location, look.shape, look.color) else {
                continue;
            };
            if is_primary {
                buf.move_cursor(paint, look.motion);
            }
            snapshots.push(CursorSnapshot {
                node: cursor.node,
                location: cursor.location,
                role: cursor.request.role.into_owned(),
                look,
                primary: is_primary,
            });
        }
        // The primary cursor leads, then the rest in render order.
        if let Some(last) = snapshots.pop_if(|cursor| cursor.primary) {
            snapshots.insert(0, last);
        }
        snapshots
    }

    /// Bring geometry up to date without painting, so the input routed next
    /// hit-tests the current tree.
    pub(super) fn settle_layout(&mut self, apply_reveals: bool) -> Result<()> {
        let Some(screen_size) = self.frame.screen_size else {
            return Ok(());
        };
        if !self.core.changes.layout_pending() {
            return Ok(());
        }
        self.mount_pending()?;
        self.core.layout_views(screen_size, apply_reveals)
    }

    /// Poll the observers of the nodes that layout resized since the last
    /// frame, and lay out what the polls changed.
    ///
    /// The polls run once in a frame. An observer of a node that the second
    /// layout resizes is woken, so it polls in the next frame.
    fn poll_resized(&mut self, screen_size: Size) -> Result<()> {
        let resized = self.core.take_resized();
        if resized.is_empty() {
            return Ok(());
        }
        self.poll_owners(resized.iter().map(NodeWakeHandle::owner).collect())?;
        self.sync_tree()?;
        self.core.update_layout(screen_size)?;
        self.wake_resized()
    }

    /// Wake the observers of the nodes that a layout resized after the polls
    /// of the frame, so they poll in the next frame.
    fn wake_resized(&mut self) -> Result<()> {
        for observer in self.core.take_resized() {
            observer.wake()?;
        }
        Ok(())
    }

    /// Resolve a center-cell press with the same modal, capture and track
    /// precedence as mouse routing, without dispatching a synthetic input.
    fn trace_hit(&self, point: Point) -> Result<Option<NodeId>> {
        let hit = self.core.locate_node(self.core.root, point)?;
        if self.core.modal_region().is_some()
            && !hit.is_some_and(|node| self.core.modal_admits(node))
        {
            return Ok(None);
        }
        if let Some(holder) = self.core.mouse_capture
            && self.core.validate_attached_node(holder).is_ok()
            && self.core.modal_admits(holder)
        {
            return Ok(Some(holder));
        }
        let track = self.core.track_at(mouse::MouseEvent {
            location: point.try_into()?,
            action: mouse::Action::Down,
            button: mouse::Button::Left,
            modifiers: key::Empty,
            offset: None,
        })?;
        Ok(track.map(|t| t.track.owner).or(hit))
    }

    /// Prepare and publish pending state without writing to a backend. A script
    /// that prepares the frame passes its live `scope`, in which the `on_start`
    /// functions of the frame then run.
    pub(super) fn prepare_frame(&mut self, force: bool, scope: Option<&Scope<'_>>) -> Result<()> {
        if self.driver.startup == Startup::Pending {
            self.run_startup_scripts()?;
        }
        self.apply_frame_request()?;
        if !force
            && !self.core.changes.is_pending()
            && !self.script.host.has_on_start_hooks()
            && !self.state_hooks_pending()
        {
            return Ok(());
        }
        let Some(screen_size) = self.frame.screen_size else {
            return Ok(());
        };
        let mounted = self.sync_tree()?;
        // Only a change that invalidates layout moves geometry, so a frame
        // that repaints alone keeps the views it has.
        if mounted || self.core.changes.layout_pending() {
            self.core.update_layout(screen_size)?;
        }
        // A layout moves the focus off a node that no longer shows, and the
        // hooks follow the focus in this frame.
        if self.run_on_start_hooks(scope)? || self.state_hooks_pending() {
            self.sync_tree()?;
            self.core.update_layout(screen_size)?;
        }
        self.poll_resized(screen_size)?;
        // Mount, resize and startup callbacks may have selected a different
        // geometry after the first layout.
        if self.apply_frame_request()? {
            self.core.update_layout(screen_size)?;
            self.wake_resized()?;
        }
        // After the last callback of the frame, so a theme that a mount, a
        // poll, or a hook sets colors this frame.
        if let Some(palette) = self.core.pending_theme.take() {
            self.set_theme(palette);
        }
        if let Some(provider) = self.core.pending_icon_provider.take() {
            self.icon_provider = provider;
        }
        let clocks = self.motion_clocks();
        let spare = self.frame.spare_buf.take();
        let mut icon_provider = self.icon_provider.take();
        if let Some(provider) = icon_provider.as_deref_mut() {
            provider.begin_frame();
        }
        let render_result =
            self.render_pass(screen_size, clocks, spare, icon_provider.as_deref_mut());
        self.icon_provider = icon_provider;
        let (mut next, cursors) = render_result?;
        let frame_id = FrameId(self.driver.publication.generation() + 1);
        let primary = cursors
            .first()
            .filter(|cursor| cursor.primary)
            .map(|cursor| PrimaryCursor {
                node: cursor.node,
                location: cursor.location,
                role: cursor.role.clone(),
            });
        let sample = if let Some(point) = self.core.trace.pending() {
            next.finish_trace(frame_id, self.frame_session(), self.trace_hit(point)?)
        } else {
            None
        };
        let snapshot = snapshot::capture(&self.core, frame_id, Arc::new(next), cursors)?;
        if let Some(old) = self.frame.snapshot.replace(Arc::new(snapshot))
            && let Ok(old) = Arc::try_unwrap(old)
        {
            self.frame.retire(old.buffer);
        }
        self.motion.primary(primary, clocks.now);
        self.core.changes = crate::ChangeSet::default();
        self.driver.publication.publish();
        self.core.trace.publish(sample);
        Ok(())
    }

    /// Emit published cells. After a backend failure, repaint the next frame
    /// in full because some output may already have reached the terminal.
    ///
    /// Emission writes the current colors of moving cells over the published
    /// buffer, which stays at rest. The composed buffer becomes the last
    /// emitted buffer, so the next emission diffs against the screen.
    pub(crate) fn emit_frame<R: RenderBackend>(&mut self, be: &mut R) -> Result<()> {
        let Some(snapshot) = self.frame.snapshot.clone() else {
            return Ok(());
        };
        let now = self.now();
        let next = if self.motion.active() && snapshot.buffer.has_motion() {
            let clocks = self.motion.clocks(now);
            let mut composed = (*snapshot.buffer).clone();
            composed.apply_motion(&clocks);
            Arc::new(composed)
        } else {
            Arc::clone(&snapshot.buffer)
        };
        // Only canonical writes build a frame, and the termbuf tests check
        // them, so release builds skip the check of every cell.
        if cfg!(debug_assertions) {
            next.validate_canonical()?;
        }
        let target = (type_name::<R>(), ptr::from_ref(be).addr());
        if self.frame.emitted_to != Some(target) {
            self.invalidate_output();
        }
        let previous = self.frame.emitted_buf.take();
        let mut emit = || {
            be.reset()?;
            be.sync_graphics(next.graphics())?;
            if let Some(previous) = &previous {
                next.write_diff(previous, be)?;
            } else {
                next.write(be)?;
            }
            let parked = snapshot
                .cursors
                .iter()
                .find(|cursor| cursor.primary)
                .map(|cursor| cursor.location);
            be.park_cursor(parked)?;
            be.flush()
        };
        if let Err(error) = emit() {
            // The underlying error takes precedence if recovery also fails.
            drop(be.recover());
            return Err(error);
        }
        self.frame.emitted_to = Some(target);
        self.frame.emitted_buf = Some(next);
        if let Some(previous) = previous {
            self.frame.retire(previous);
        }
        self.schedule_motion(now);
        Ok(())
    }

    /// Forget the terminal baseline on a backend switch or session resume.
    pub(crate) fn invalidate_output(&mut self) {
        self.frame.emitted_to = None;
        if let Some(previous) = self.frame.emitted_buf.take() {
            self.frame.retire(previous);
        }
    }

    /// Prepare and render the widget tree explicitly.
    pub fn render<R: RenderBackend>(&mut self, be: &mut R) -> Result<()> {
        self.prepare_frame(true, None)?;
        self.emit_frame(be)
    }
}
