use std::mem;

use foldhash::HashMap;

use self::anchor::anchored;
use super::*;
use crate::{
    core::{
        context::CoreViewContext,
        view::{View, clamp_scroll},
        widget_access::WidgetReadGuard,
    },
    geom::{Point, Rect, RectI32, Size},
    layout::{
        Align, CanvasChild, CanvasContext, Constraint, Direction as LayoutDirection, Edges,
        FrameLayout, Layout, MeasureConstraints, MeasureOverflow, Measurement, Sizing,
    },
};

/// The place of content by its anchor.
mod anchor;

impl Core {
    /// Run layout computation and synchronize views.
    pub fn update_layout(&mut self, screen_size: Size) -> Result<()> {
        self.layout_views(screen_size, true)
    }

    /// A pointer needs up-to-date geometry before dispatch. Leave pending
    /// reveals for frame preparation so a wheel or drag can supersede them.
    pub(crate) fn layout_views(&mut self, screen_size: Size, apply_reveals: bool) -> Result<()> {
        refresh_layouts(self)?;
        let anchored_scrolls = self.anchored_scrolls();
        self.layout_pass(screen_size)?;
        self.settle_insets(screen_size, anchored_scrolls)?;

        // Focus recovery reads the published views. Reveals then run against
        // the settled geometry, including the reveal of a recovered focus, and
        // the views they move are published again.
        self.ensure_focus_valid()?;
        if apply_reveals && self.apply_reveals()? {
            let root = self.root;
            LayoutPass::new(self).update_views(root, screen_view(screen_size))?;
            // The views they move can hold a floor or an anchor.
            let anchored_scrolls = self.anchored_scrolls();
            self.settle_insets(screen_size, anchored_scrolls)?;
        }
        self.layout_unobserved = true;
        // The full check walks every node's ancestors, so release builds
        // leave it to the tests.
        if cfg!(debug_assertions) {
            self.validate_invariants()?;
        }

        Ok(())
    }

    /// Lay out the tree on a screen of `screen_size` and publish its views.
    fn layout_pass(&mut self, screen_size: Size) -> Result<()> {
        let root = self.root;
        let mut pass = LayoutPass::new(self);
        pass.layout_node(root, screen_size, Overflow::none(), Some(screen_size.w))?;
        pass.update_views(root, screen_view(screen_size))
    }

    /// Set the floor and anchor insets from the published views, with one more
    /// pass for each kind that changed.
    ///
    /// `anchored_scrolls` is the scroll of the anchored content before a pass
    /// clamped it.
    fn settle_insets(
        &mut self,
        screen_size: Size,
        anchored_scrolls: Vec<(NodeId, Point)>,
    ) -> Result<()> {
        // A node with a floor reads the floor's published view. A changed
        // inset moves only the node's own content, so one more pass settles.
        if self.settle_floors()? {
            self.layout_pass(screen_size)?;
        }

        // An anchor can stand above a floor, so the anchors settle last. The
        // inset of an anchor moves only the content of its own node too.
        if self.settle_anchors(screen_size)? {
            // The passes before this one clamped the content's scroll to the
            // old inset, which can give a view that never shows.
            for (node_id, scroll) in anchored_scrolls {
                self.nodes[node_id].set_scroll(scroll);
            }
            self.layout_pass(screen_size)?;
        }
        Ok(())
    }

    /// Set the floor inset of each node with a floor from the published
    /// views: the rows from the top of the floor to the bottom of the node,
    /// or none while the floor is detached, hidden, or empty. Returns whether
    /// an inset changed.
    fn settle_floors(&mut self) -> Result<bool> {
        let floors = self
            .nodes
            .iter()
            .filter_map(|(node_id, node)| node.floor.map(|floor| (node_id, floor)))
            .collect::<Vec<_>>();
        let mut changed = false;
        for (node_id, floor) in floors {
            let shown = self
                .nodes
                .get(floor)
                .filter(|_| self.is_attached_to_root(floor))
                .map(|floor| floor.view.outer)
                .filter(|outer| outer.w > 0 && outer.h > 0);
            let node = &self.nodes[node_id];
            let inset = shown.map_or(0, |floor| {
                let bottom = i64::from(node.view.outer.tl.y) + i64::from(node.view.outer.h);
                let rows = bottom - i64::from(floor.tl.y);
                u32::try_from(rows.clamp(0, i64::from(node.view.outer.h))).unwrap_or(0)
            });
            if inset != node.floor_inset {
                let node = &mut self.nodes[node_id];
                node.floor_inset = inset;
                node.layout = node.effective_layout(node.base_layout)?;
                changed = true;
            }
        }
        Ok(changed)
    }

    /// Return each attached node that has an anchor, with its anchor.
    fn anchored_nodes(&self) -> Vec<(NodeId, NodeId)> {
        self.nodes
            .iter()
            .filter_map(|(node_id, node)| node.anchor.map(|anchor| (node_id, anchor)))
            .filter(|(node_id, _)| self.is_attached_to_root(*node_id))
            .collect()
    }

    /// Return the scroll of each node that an anchor places, and that is
    /// scrolled.
    fn anchored_scrolls(&self) -> Vec<(NodeId, Point)> {
        self.anchored_nodes()
            .into_iter()
            .flat_map(|(node_id, _)| self.subtree_pre_order(node_id))
            .map(|node_id| (node_id, self.nodes[node_id].scroll))
            .filter(|(_, scroll)| *scroll != Point::ZERO)
            .collect()
    }

    /// Resolve a copy of the requested layout, preserving the widget's
    /// original padding and gap for the next measurement or resize.
    fn resolve_frame(
        &self,
        node_id: NodeId,
        mut layout: Layout,
        outer: Size,
        anchor: Edges,
    ) -> Result<(Layout, Option<FrameLayout>)> {
        let Some(spec) = layout.frame else {
            return Ok((layout, None));
        };
        let node = &self.nodes[node_id];
        let panes = if spec.columns {
            let visible = node
                .children
                .iter()
                .filter(|id| self.nodes[**id].takes_room())
                .count();
            u32::try_from(visible).unwrap_or(u32::MAX)
        } else {
            1
        };
        // The effective layout includes the anchor. Give only deliberate
        // padding to the pressure policy, then place the body exactly once.
        let padding = if anchor == Edges::default() {
            layout.padding
        } else {
            node.unanchored_layout(node.base_layout)?.padding
        };
        let mut frame = spec.resolve_row(outer.rect(), padding, self.frame_mode, panes, layout.gap);
        if anchor != Edges::default() {
            frame.apply_anchor(anchor);
        }
        layout.padding = frame.padding;
        layout.gap = frame.gap;
        Ok((layout, Some(frame)))
    }

    /// Set the anchor inset of each node with an anchor that shows on a screen
    /// of `screen_size`: what keeps its content at the place that [`anchored`]
    /// gives. Returns whether an inset changed.
    ///
    /// The place depends on the views of the anchor and the node, and on the
    /// size that the content measures. None of them depends on the inset, so a
    /// place that stays costs one measurement and no pass.
    fn settle_anchors(&mut self, screen_size: Size) -> Result<bool> {
        let mut changed = false;
        for (node_id, anchor) in self.anchored_nodes() {
            let node = &self.nodes[node_id];
            let layout = node.unanchored_layout(node.base_layout)?;
            let outer = node.view.outer;
            let (layout, _) =
                self.resolve_frame(node_id, layout, outer.size(), Edges::default())?;
            let content_box = RectI32 {
                tl: outer
                    .tl
                    .translate(layout.padding.left.into(), layout.padding.top.into()),
                w: outer.w.saturating_sub(layout.padding.horizontal()),
                h: outer.h.saturating_sub(layout.padding.vertical()),
            };
            // A hidden node has an empty view.
            let Some(area) = content_box.intersect_rect(screen_size.rect()) else {
                continue;
            };
            let constraints = MeasureConstraints {
                width: Constraint::AtMost(area.w),
                height: Constraint::AtMost(area.h),
                glyphs: self.glyphs,
                frame_mode: self.frame_mode,
            };
            let content =
                LayoutPass::new(self).measure_content(node_id, layout, constraints, area.size())?;
            let place = anchored(area, self.shown_part(anchor, screen_size), content);
            let gap = |from: i64, to: i64| u32::try_from(to - from).unwrap_or(0);
            let inset = Edges::new(
                gap(content_box.top(), place.tl.y.into()),
                gap(place.right().into(), content_box.right()),
                gap(place.bottom().into(), content_box.bottom()),
                gap(content_box.left(), place.tl.x.into()),
            );
            let node = &mut self.nodes[node_id];
            if inset != node.anchor_inset {
                node.anchor_inset = inset;
                node.layout = node.effective_layout(node.base_layout)?;
                changed = true;
            }
        }
        Ok(changed)
    }

    /// Return the part of `node` that shows on a screen of `screen_size`: its
    /// outer box, cut by the content box of each ancestor. Returns `None` when
    /// the node is removed, detached, or hidden, or has no part in view.
    fn shown_part(&self, node: NodeId, screen_size: Size) -> Option<Rect> {
        if !self.is_attached_to_root(node) {
            return None;
        }
        // The layout clears the view of a hidden node.
        let mut current = &self.nodes[node];
        let mut shown = current.view.outer.intersect_rect(screen_size.rect())?;
        while let Some(parent) = current.parent {
            current = &self.nodes[parent];
            shown = current.view.content.intersect_rect(shown)?;
        }
        Some(shown)
    }

    /// Return the part of the content box of `node` that shows on a screen of
    /// `screen_size`, with the cuts that [`Self::shown_part`] makes.
    pub(crate) fn shown_content(&self, node: NodeId, screen_size: Size) -> Option<Rect> {
        let shown = self.shown_part(node, screen_size)?;
        self.nodes[node].view.content.intersect_rect(shown)
    }

    /// Locate the deepest node under a screen-space point.
    pub fn locate_node(&self, root: impl Into<NodeId>, point: Point) -> Result<Option<NodeId>> {
        let root = root.into();
        let root_view = self.nodes.require(root)?.view;
        let clip = root_view
            .outer
            .intersect_rect(Rect::new(0, 0, root_view.outer.w, root_view.outer.h))
            .unwrap_or(Rect::ZERO);
        locate_recursive(self, root, point, clip)
    }
}

/// Return the view that holds the root on a screen of `size`.
fn screen_view(size: Size) -> View {
    let screen = RectI32::new(0, 0, size.w, size.h);
    View::new(screen, screen, Point::ZERO, size)
}

/// Refresh cached layout configurations for nodes marked dirty.
pub(super) fn refresh_layouts(core: &mut Core) -> Result<()> {
    let dirty = core
        .nodes
        .iter()
        .filter_map(|(node_id, node)| node.layout_dirty.then_some(node_id))
        .collect::<Vec<_>>();
    for node_id in dirty {
        let layout = core.with_widget(
            node_id,
            WidgetOperation::layout("layout refresh"),
            |widget, _core| widget.layout(),
        )?;
        layout.validate()?;
        if let Some(node) = core.nodes.get_mut(node_id) {
            let effective = node.effective_layout(layout)?;
            node.base_layout = layout;
            node.layout = effective;
            node.layout_dirty = false;
        }
    }
    Ok(())
}

/// Measurements of one layout pass.
pub(super) type MeasureCache = HashMap<MeasureKey, Measurement>;

#[derive(Hash, PartialEq, Eq)]
/// Cache key for per-pass measurements.
pub(super) struct MeasureKey {
    /// Node being measured.
    node: NodeId,
    /// Constraints used for the measurement.
    constraints: MeasureConstraints,
}

/// Layout traversal with per-pass measurement caching.
struct LayoutPass<'a> {
    /// Core state being updated.
    core: &'a mut Core,
    /// Cached measurements for this pass.
    measure_cache: MeasureCache,
}

impl Drop for LayoutPass<'_> {
    fn drop(&mut self) {
        self.measure_cache.clear();
        self.core.measure_cache = mem::take(&mut self.measure_cache);
    }
}

#[derive(Clone, Copy)]
/// Overflow flags propagated from parent layouts.
struct Overflow {
    /// Allow horizontal overflow during measurement.
    x: MeasureOverflow,
    /// Allow vertical overflow during measurement.
    y: MeasureOverflow,
}

impl Overflow {
    /// Return a zero-overflow configuration.
    fn none() -> Self {
        Self {
            x: MeasureOverflow::Bounded,
            y: MeasureOverflow::Bounded,
        }
    }

    /// Build overflow flags from a layout.
    fn from_layout(layout: Layout) -> Self {
        Self {
            x: layout.overflow_x,
            y: layout.overflow_y,
        }
    }
}

impl<'a> LayoutPass<'a> {
    /// Create a new layout pass with an empty measurement cache.
    fn new(core: &'a mut Core) -> Self {
        let measure_cache = mem::take(&mut core.measure_cache);
        Self {
            core,
            measure_cache,
        }
    }

    /// Lay out a node subtree and return its outer size.
    ///
    /// `width_budget` is the width the parent resolved width fractions
    /// against, or `None` when no finite width exists.
    fn layout_node(
        &mut self,
        node_id: NodeId,
        available_outer: Size,
        parent_overflow: Overflow,
        width_budget: Option<u32>,
    ) -> Result<Size> {
        let node = self.core.nodes.require(node_id)?;
        if !node.takes_room() {
            self.clear_layout(node_id)?;
            return Ok(Size::ZERO);
        }
        let layout = node.layout;

        let mut effective_layout = bound_width(layout, width_budget);
        effective_layout.inherit_overflow(parent_overflow.x, parent_overflow.y);

        let outer =
            self.resolve_outer_size_with_layout(node_id, effective_layout, available_outer)?;
        let (effective_layout, frame) = self.resolved_layout(node_id, effective_layout, outer)?;
        let content_size = content_size(outer, effective_layout.padding);

        {
            let node = self.core.nodes.require_mut(node_id)?;
            node.rect = Rect::new(0, 0, outer.w, outer.h);
            node.content_size = content_size;
            node.view.frame = frame;
        }

        self.layout_children(node_id, effective_layout, content_size)?;

        let canvas = self.compute_canvas(node_id, content_size)?;
        self.update_canvas(node_id, content_size, canvas);

        Ok(outer)
    }

    /// Update view rectangles for a subtree based on parent view data.
    fn update_views(&mut self, node_id: NodeId, parent_view: View) -> Result<()> {
        let node = self.core.nodes.require_mut(node_id)?;

        if !node.takes_room() {
            return self.clear_layout(node_id);
        }

        let outer = RectI32 {
            tl: parent_view.content.tl.translate(
                i64::from(node.rect.tl.x) - i64::from(parent_view.scroll.x),
                i64::from(node.rect.tl.y) - i64::from(parent_view.scroll.y),
            ),
            w: node.rect.w,
            h: node.rect.h,
        };
        let frame = node.view.frame;
        let padding = frame.map_or(node.layout.padding, |frame| frame.padding);
        let content = RectI32 {
            tl: outer.tl.translate(padding.left.into(), padding.top.into()),
            w: node.content_size.w,
            h: node.content_size.h,
        };

        let view = View {
            frame,
            ..View::new(outer, content, node.scroll, node.canvas)
        };
        node.view = view;
        // Views change no children, so the list is read again by index.
        for index in 0..node.children.len() {
            let child = self.core.nodes[node_id].children[index];
            self.update_views(child, view)?;
        }

        Ok(())
    }

    /// Resolve the node's current frame, including any settled anchor.
    fn resolved_layout(
        &self,
        node_id: NodeId,
        layout: Layout,
        outer: Size,
    ) -> Result<(Layout, Option<FrameLayout>)> {
        self.core.resolve_frame(
            node_id,
            layout,
            outer,
            self.core.nodes[node_id].anchor_inset,
        )
    }

    /// Resolve a node's outer size using an explicit layout snapshot.
    fn resolve_outer_size_with_layout(
        &mut self,
        node_id: NodeId,
        requested: Layout,
        available: Size,
    ) -> Result<Size> {
        let bounds = clamp_outer(available, requested);
        let (layout, frame) = self.resolved_layout(node_id, requested, bounds)?;
        let pad_x = layout.padding.horizontal();
        let pad_y = layout.padding.vertical();
        let available_content_w = available.w.saturating_sub(pad_x);
        let available_content_h = available.h.saturating_sub(pad_y);

        let c0 = MeasureConstraints {
            width: constraint_for_axis(
                layout.width,
                available_content_w,
                layout.min_width,
                layout.max_width,
                pad_x,
                layout.overflow_x == MeasureOverflow::Unbounded,
            ),
            height: constraint_for_axis(
                layout.height,
                available_content_h,
                layout.min_height,
                layout.max_height,
                pad_y,
                layout.overflow_y == MeasureOverflow::Unbounded,
            ),
            glyphs: self.core.glyphs,
            frame_mode: self.core.frame_mode,
        };

        let did_measure =
            matches!(layout.width, Sizing::Measure) || matches!(layout.height, Sizing::Measure);

        let mut measured_content = Size::ZERO;
        if did_measure {
            measured_content = self.measure_content(
                node_id,
                layout,
                c0,
                Size::new(available_content_w, available_content_h),
            )?;
        }

        let outer_w0 = match layout.width {
            Sizing::Flex(_) => available.w,
            Sizing::Measure => {
                // A title spans the body's deliberate padding. Count only
                // the side strips beyond it and respect the offered width.
                let mut width = measured_content.w.saturating_add(pad_x);
                if let (Some(spec), Some(frame)) = (layout.frame, frame)
                    && !frame.header.is_empty()
                {
                    let sides = bounds.w - frame.header.w;
                    width = width.max(sides + spec.header_width.min(frame.header.w));
                }
                width
            }
        };
        let outer_h0 = match layout.height {
            Sizing::Flex(_) => available.h,
            Sizing::Measure => measured_content.h.saturating_add(pad_y),
        };

        let mut outer = Size::new(outer_w0, outer_h0);
        outer = clamp_outer(outer, layout);

        if did_measure {
            let (placed, _) = self.resolved_layout(node_id, requested, outer)?;
            let mut content = content_size(outer, placed.padding);
            let width_seen = match c0.width {
                Constraint::Exact(n) => n,
                Constraint::AtMost(_) | Constraint::Unbounded => measured_content.w,
            };

            if content.w != width_seen || layout.gap != placed.gap {
                let c1 = MeasureConstraints {
                    width: Constraint::Exact(content.w),
                    ..c0
                };
                let content1 = self.measure_content(
                    node_id,
                    placed,
                    c1,
                    Size::new(content.w, available_content_h),
                )?;

                if matches!(layout.height, Sizing::Measure) {
                    let outer_h1 = content1.h.saturating_add(pad_y);
                    outer.h = outer_h1;
                    outer = clamp_outer(outer, layout);
                    let (placed, _) = self.resolved_layout(node_id, requested, outer)?;
                    content = content_size(outer, placed.padding);
                }
            }

            let c_final = MeasureConstraints {
                width: Constraint::Exact(content.w),
                height: Constraint::Exact(content.h),
                ..c0
            };
            self.measure_cached(node_id, c_final)?;
        }

        Ok(outer)
    }

    /// Measure a node's content size under one constraint, wrapping children
    /// when the widget defers, then clamp the result to the constraint.
    fn measure_content(
        &mut self,
        node_id: NodeId,
        layout: Layout,
        constraints: MeasureConstraints,
        available: Size,
    ) -> Result<Size> {
        let raw = match self.measure_cached(node_id, constraints)? {
            Measurement::Fixed(content) => content,
            Measurement::Wrap => {
                self.measure_wrap_content(node_id, layout, constraints, available)?
            }
        };
        Ok(constraints.clamp_size(raw))
    }

    /// Measure content size by wrapping children when requested.
    fn measure_wrap_content(
        &mut self,
        node_id: NodeId,
        layout: Layout,
        constraints: MeasureConstraints,
        available: Size,
    ) -> Result<Size> {
        let children = self.visible_children(node_id)?;
        if children.is_empty() {
            return Ok(Size::ZERO);
        }

        // For Stack direction, content size is the max of all children
        if layout.direction == LayoutDirection::Stack {
            return self.measure_wrap_content_stack(layout, constraints, &children, available);
        }

        let main_fixed = constraints.main(layout.direction).is_exact();
        // Retain the viewport bound so an explicitly bounded descendant can
        // stop inherited overflow. Unbounded descendants ignore this bound.
        let bounded = constraints.clamp_size(available);
        let avail_main = layout.direction.main_size(bounded);
        let avail_cross = layout.direction.cross_size(bounded);

        let budget = measured_width_budget(layout, constraints, children.len());
        let mut fixed_main_total = 0u32;
        let mut flex_children: Vec<(usize, FlexItem, Layout)> = Vec::new();
        let mut child_sizes = vec![Size::ZERO; children.len()];

        for (i, child) in children.iter().enumerate() {
            let child_layout = self.layout_of(*child)?;
            let effective = measured_child_layout(child_layout, layout, constraints, budget);

            if let Some(item) = FlexItem::of(effective, layout.direction) {
                flex_children.push((i, item, effective));
                continue;
            }

            let size = self.resolve_outer_size_with_layout(*child, effective, bounded)?;
            child_sizes[i] = size;
            fixed_main_total = fixed_main_total.saturating_add(layout.direction.main_size(size));
        }

        let gap_total = gap_total(layout, children.len());
        let remaining = avail_main.saturating_sub(fixed_main_total.saturating_add(gap_total));

        if main_fixed && !flex_children.is_empty() {
            let items: Vec<FlexItem> = flex_children.iter().map(|(_, item, _)| *item).collect();
            let shares = allocate_flex(remaining, &items);
            for (idx, (child_index, _, effective)) in flex_children.iter().enumerate() {
                let child_available = layout
                    .direction
                    .size_from_main_cross(shares[idx], avail_cross);
                let size = self.resolve_outer_size_with_layout(
                    children[*child_index],
                    *effective,
                    child_available,
                )?;
                child_sizes[*child_index] = size;
            }
        }

        let mut main_total = 0u32;
        let mut cross_max = 0u32;
        for size in &child_sizes {
            main_total = main_total.saturating_add(layout.direction.main_size(*size));
            cross_max = cross_max.max(layout.direction.cross_size(*size));
        }
        main_total = main_total.saturating_add(gap_total);

        let content = layout.direction.size_from_main_cross(main_total, cross_max);
        Ok(constraints.clamp_size(content))
    }

    /// Measure content size for Stack direction - max of all children sizes.
    fn measure_wrap_content_stack(
        &mut self,
        layout: Layout,
        constraints: MeasureConstraints,
        children: &[NodeId],
        available: Size,
    ) -> Result<Size> {
        let avail = constraints.clamp_size(available);
        let budget = measured_width_budget(layout, constraints, children.len());

        let mut max_w = 0u32;
        let mut max_h = 0u32;

        for child in children {
            let child_layout = self.layout_of(*child)?;
            let effective = measured_child_layout(child_layout, layout, constraints, budget);

            let size = self.resolve_outer_size_with_layout(*child, effective, avail)?;
            max_w = max_w.max(size.w);
            max_h = max_h.max(size.h);
        }

        let content = Size::new(max_w, max_h);
        Ok(constraints.clamp_size(content))
    }

    /// Lay out visible children inside the provided content box.
    fn layout_children(&mut self, node_id: NodeId, layout: Layout, content: Size) -> Result<()> {
        let children = self.visible_children(node_id)?;
        if children.is_empty() {
            return Ok(());
        }

        let parent_overflow = Overflow::from_layout(layout);
        match layout.direction {
            LayoutDirection::Stack => {
                // Stack: all children get full content area, positioned
                // according to alignment
                for child in &children {
                    // A child that centers its natural width starts at its
                    // offset and takes the rest of the width.
                    let natural = if layout.center_natural {
                        Some(self.natural_offset(*child, content)?)
                    } else {
                        None
                    };
                    let available = Size::new(content.w - natural.unwrap_or(0), content.h);
                    // First, layout the child to determine its size
                    let child_size =
                        self.layout_node(*child, available, parent_overflow, Some(content.w))?;

                    // Then apply alignment to position the child within content
                    // area
                    let offset_x = natural
                        .unwrap_or_else(|| layout.align_horizontal.offset(child_size.w, content.w));
                    let offset_y = layout.align_vertical.offset(child_size.h, content.h);
                    self.set_node_position(
                        *child,
                        Point {
                            x: offset_x,
                            y: offset_y,
                        },
                    )?;
                }
            }
            LayoutDirection::Row | LayoutDirection::Column => {
                self.layout_children_sequential(layout, content, &children, parent_overflow)?;
            }
        }
        Ok(())
    }

    /// Layout children sequentially (Row or Column direction).
    fn layout_children_sequential(
        &mut self,
        layout: Layout,
        content: Size,
        children: &[NodeId],
        parent_overflow: Overflow,
    ) -> Result<()> {
        // Every measurement and the final allocation share one width budget,
        // so a child's reduced share never shrinks its fraction bound again.
        let budget = Some(width_budget(layout, content.w, children.len()));
        let mut fixed_main_total = 0u32;
        let mut flex_items: Vec<FlexItem> = Vec::new();
        // The main size of each measured child, or `None` for a flex child.
        let mut measured_main = vec![None; children.len()];

        for (i, child) in children.iter().enumerate() {
            let child_layout = self.layout_of(*child)?;
            let mut effective = bound_width(child_layout, budget);
            if let Some(item) = FlexItem::of(effective, layout.direction) {
                flex_items.push(item);
                continue;
            }
            effective.inherit_overflow(parent_overflow.x, parent_overflow.y);

            let size = self.resolve_outer_size_with_layout(*child, effective, content)?;
            let main = layout.direction.main_size(size);
            measured_main[i] = Some(main);
            fixed_main_total = fixed_main_total.saturating_add(main);
        }

        let gap_total = gap_total(layout, children.len());
        let remaining = layout
            .direction
            .main_size(content)
            .saturating_sub(fixed_main_total.saturating_add(gap_total));

        let mut shares = allocate_flex(remaining, &flex_items).into_iter();
        let mut actual_sizes = Vec::with_capacity(children.len());
        let mut natural_offsets = Vec::with_capacity(children.len());
        for (child, measured) in children.iter().zip(measured_main) {
            let main = measured.or_else(|| shares.next()).unwrap_or_default();
            let mut child_available = layout
                .direction
                .size_from_main_cross(main, layout.direction.cross_size(content));
            // Only a column centers natural widths, across its cross axis.
            let natural = if layout.center_natural {
                let offset = self.natural_offset(*child, child_available)?;
                child_available.w -= offset;
                Some(offset)
            } else {
                None
            };
            let actual = self.layout_node(*child, child_available, parent_overflow, budget)?;
            actual_sizes.push(actual);
            natural_offsets.push(natural);
        }

        let children_main = actual_sizes.iter().fold(0u32, |total, size| {
            total.saturating_add(layout.direction.main_size(*size))
        });
        let group_main = children_main.saturating_add(gap_total);
        let available_main = layout.direction.main_size(content);
        let available_cross = layout.direction.cross_size(content);
        let mut pos_main = main_alignment(layout).offset(group_main, available_main);

        for ((child, actual), natural) in children.iter().zip(actual_sizes).zip(natural_offsets) {
            let cross = natural.unwrap_or_else(|| {
                cross_alignment(layout).offset(layout.direction.cross_size(actual), available_cross)
            });
            let position = match layout.direction {
                LayoutDirection::Row => Point {
                    x: pos_main,
                    y: cross,
                },
                LayoutDirection::Column => Point {
                    x: cross,
                    y: pos_main,
                },
                LayoutDirection::Stack => unreachable!(),
            };
            self.set_node_position(*child, position)?;
            pos_main = pos_main
                .saturating_add(layout.direction.main_size(actual))
                .saturating_add(layout.gap);
        }
        Ok(())
    }

    /// Return the offset that centers `child`'s natural width in `available`.
    ///
    /// The natural width is the child's outer width under an unbounded width
    /// and the available height, kept within the child's width bounds. The
    /// available width is also the parent's width budget, because a row centers
    /// no natural width. A child that measures zero, or whose natural width is
    /// at least the available width, takes no offset.
    fn natural_offset(&mut self, child: NodeId, available: Size) -> Result<u32> {
        let layout = bound_width(self.layout_of(child)?, Some(available.w));
        let (layout, _) = self.resolved_layout(child, layout, clamp_outer(available, layout))?;
        let constraints = MeasureConstraints {
            width: Constraint::Unbounded,
            height: Constraint::Exact(available.h.saturating_sub(layout.padding.vertical())),
            glyphs: self.core.glyphs,
            frame_mode: self.core.frame_mode,
        };
        let content = self.measure_content(
            child,
            layout,
            constraints,
            content_size(available, layout.padding),
        )?;
        if content.w == 0 {
            return Ok(0);
        }
        let measured = content.w.saturating_add(layout.padding.horizontal());
        let natural = clamp_axis(measured, layout.min_width, layout.max_width);
        Ok(Align::Center.offset(natural, available.w))
    }

    /// Set a node's position within its parent's content area.
    fn set_node_position(&mut self, node_id: NodeId, position: Point) -> Result<()> {
        let node = self.core.nodes.require_mut(node_id)?;
        node.rect.tl = position;
        Ok(())
    }

    /// Compute the scrollable canvas size for a node.
    fn compute_canvas(&self, node_id: NodeId, view_size: Size) -> Result<Size> {
        let children = self.visible_children(node_id).map_err(|error| {
            self.core
                .widget_operation_error(WidgetOperation::layout("canvas"), node_id, error)
        })?;
        let mut canvas_children = Vec::with_capacity(children.len());
        for child in children {
            let node = self.core.nodes.require(child).map_err(|error| {
                self.core
                    .widget_operation_error(WidgetOperation::layout("canvas"), node_id, error)
            })?;
            let child_canvas: Size = node.canvas;
            canvas_children.push(CanvasChild::new(node.rect, child_canvas));
        }
        let ctx = CanvasContext::new(&canvas_children, self.core.glyphs)
            .with_graphics(self.core.graphics);
        let canvas = self.core.with_widget(
            node_id,
            WidgetOperation::layout("canvas"),
            |widget, _core| widget.canvas(view_size, &ctx),
        )?;
        Ok(Size::new(
            canvas.w.max(view_size.w),
            canvas.h.max(view_size.h),
        ))
    }

    /// Store the canvas size compute_canvas returned and clamp the scroll
    /// offset.
    fn update_canvas(&mut self, node_id: NodeId, view_size: Size, canvas: Size) {
        if let Some(node) = self.core.nodes.get_mut(node_id) {
            node.set_scroll(clamp_scroll(node.scroll, view_size, canvas));
            node.canvas = canvas;
        }
    }

    /// Return the layout of a node, with its override applied.
    fn layout_of(&self, node_id: NodeId) -> Result<Layout> {
        Ok(self.core.nodes.require(node_id)?.layout)
    }

    /// Collect the children that take room in the layout, in tree order.
    fn visible_children(&self, node_id: NodeId) -> Result<Vec<NodeId>> {
        let node = self.core.nodes.require(node_id)?;
        let mut visible = Vec::new();
        for child in &node.children {
            let child_node = self.core.nodes.require(*child)?;
            if child_node.takes_room() {
                visible.push(*child);
            }
        }
        Ok(visible)
    }

    /// Get a cached measurement or compute and store it for this pass.
    fn measure_cached(
        &mut self,
        node_id: NodeId,
        constraints: MeasureConstraints,
    ) -> Result<Measurement> {
        let key = MeasureKey {
            node: node_id,
            constraints,
        };
        if let Some(m) = self.measure_cache.get(&key) {
            return Ok(*m);
        }
        let measured = self.core.with_widget(
            node_id,
            WidgetOperation::layout("measure"),
            |widget, _core| widget.measure(constraints),
        )?;
        self.measure_cache.insert(key, measured);
        Ok(measured)
    }

    /// Reset layout data for a subtree that takes no room. The scroll stays,
    /// because it is the place of the user and not a result of layout, and the
    /// layout that shows the node again clamps it.
    fn clear_layout(&mut self, node_id: NodeId) -> Result<()> {
        let node = self.core.nodes.require_mut(node_id)?;
        node.rect = Rect::ZERO;
        node.content_size = Size::default();
        node.canvas = Size::default();
        node.view = View {
            scroll: node.scroll,
            ..View::default()
        };
        let children = node.children.clone();
        for child in children {
            self.clear_layout(child)?;
        }
        Ok(())
    }
}

/// Remove resolved insets to obtain a node's content bounds.
fn content_size(outer: Size, padding: Edges) -> Size {
    Size::new(
        outer.w.saturating_sub(padding.horizontal()),
        outer.h.saturating_sub(padding.vertical()),
    )
}

/// Return the width a parent offers width fractions: its content width less the
/// gaps between displayed children in a row.
fn width_budget(layout: Layout, content_width: u32, children: usize) -> u32 {
    if layout.direction != LayoutDirection::Row {
        return content_width;
    }
    content_width.saturating_sub(gap_total(layout, children))
}

/// Return the room that the gaps between `children` displayed children take.
fn gap_total(layout: Layout, children: usize) -> u32 {
    let gaps = u32::try_from(children.saturating_sub(1)).unwrap_or(u32::MAX);
    layout.gap.saturating_mul(gaps)
}

/// Return the width budget for children measured under `constraints`, or
/// `None` when the measurement has no width bound.
fn measured_width_budget(
    layout: Layout,
    constraints: MeasureConstraints,
    children: usize,
) -> Option<u32> {
    constraints
        .width
        .limit()
        .map(|width| width_budget(layout, width, children))
}

/// Resolve a width fraction against a parent's width budget into `max_width`.
///
/// The bound rounds down, joins an absolute maximum by taking the smaller,
/// and yields to a minimum. Without a budget the fraction waits for a parent
/// with a finite allocation.
fn bound_width(mut layout: Layout, budget: Option<u32>) -> Layout {
    if let (Some(fraction), Some(budget)) = (layout.max_width_fraction, budget) {
        let mut bound = fraction.of(budget);
        if let Some(max) = layout.max_width {
            bound = bound.min(max);
        }
        if let Some(min) = layout.min_width {
            bound = bound.max(min);
        }
        layout.max_width = Some(bound);
    }
    layout.max_width_fraction = None;
    layout
}

/// Clamp an outer size against min/max constraints.
fn clamp_outer(size: Size, layout: Layout) -> Size {
    Size::new(
        clamp_axis(size.w, layout.min_width, layout.max_width),
        clamp_axis(size.h, layout.min_height, layout.max_height),
    )
}

/// Clamp a single axis against optional min/max bounds.
fn clamp_axis(value: u32, min: Option<u32>, max: Option<u32>) -> u32 {
    debug_assert!(
        !matches!((min, max), (Some(min), Some(max)) if min > max),
        "Layout::validate rejects min above max before layout runs"
    );
    let mut value = value;
    if let Some(max) = max {
        value = value.min(max);
    }
    if let Some(min) = min {
        value = value.max(min);
    }
    value
}

/// Build a content-box constraint for a single axis.
fn constraint_for_axis(
    sizing: Sizing,
    available_content: u32,
    min_outer: Option<u32>,
    max_outer: Option<u32>,
    pad_axis: u32,
    overflow: bool,
) -> Constraint {
    match sizing {
        // A flex axis takes the space available within its bounds, so a
        // measure sees the size the node gets.
        Sizing::Flex(_) => Constraint::Exact(
            clamp_axis(
                available_content.saturating_add(pad_axis),
                min_outer,
                max_outer,
            )
            .saturating_sub(pad_axis),
        ),
        Sizing::Measure => {
            if overflow && max_outer.is_none() {
                return Constraint::Unbounded;
            }
            let effective_max_outer = match max_outer {
                Some(m) => m.min(available_content.saturating_add(pad_axis)),
                None => available_content.saturating_add(pad_axis),
            };
            let effective_max_content = effective_max_outer.saturating_sub(pad_axis);

            if let (Some(min_o), Some(max_o)) = (min_outer, max_outer)
                && min_o == max_o
            {
                return Constraint::Exact(max_o.saturating_sub(pad_axis));
            }

            Constraint::AtMost(effective_max_content)
        }
    }
}

/// One flex child of a row or column: its weight, and the bounds of its
/// effective layout on the main axis.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct FlexItem {
    /// Flex weight.
    weight: u32,
    /// Minimum outer size on the main axis.
    min: Option<u32>,
    /// Maximum outer size on the main axis.
    max: Option<u32>,
}

impl FlexItem {
    /// Return the flex item of `layout` along `direction`, or `None` when that
    /// axis is measured.
    fn of(layout: Layout, direction: LayoutDirection) -> Option<Self> {
        let Sizing::Flex(weight) = main_sizing(layout, direction) else {
            return None;
        };
        let (min, max) = match direction {
            LayoutDirection::Row => (layout.min_width, layout.max_width),
            LayoutDirection::Column | LayoutDirection::Stack => {
                (layout.min_height, layout.max_height)
            }
        };
        Some(Self { weight, min, max })
    }

    /// Clamp `share` to the bounds of this item.
    fn clamp(self, share: u32) -> u32 {
        clamp_axis(share, self.min, self.max)
    }
}

/// Share `remaining` among flex items by weight, within the bounds of each
/// item.
///
/// Each item takes its weighted share, clamped to its bounds. When the clamps
/// take more space than the shares, the items that a minimum raised keep their
/// minimum. When the clamps free space, the items that a maximum lowered keep
/// their maximum. The other items share what is left by weight again, until no
/// share changes. When the minimums alone exceed `remaining`, each item takes
/// its minimum and the total overflows.
fn allocate_flex(remaining: u32, items: &[FlexItem]) -> Vec<u32> {
    let mut frozen: Vec<Option<u32>> = vec![None; items.len()];
    loop {
        let open: Vec<usize> = (0..items.len()).filter(|i| frozen[*i].is_none()).collect();
        let used = frozen
            .iter()
            .flatten()
            .fold(0u32, |sum, n| sum.saturating_add(*n));
        let weights: Vec<u32> = open.iter().map(|i| items[*i].weight).collect();
        let shares = weighted_shares(remaining.saturating_sub(used), &weights);

        let clamped: Vec<u32> = open
            .iter()
            .zip(&shares)
            .map(|(index, share)| items[*index].clamp(*share))
            .collect();
        let violation: i64 = clamped
            .iter()
            .zip(&shares)
            .map(|(clamped, share)| i64::from(*clamped) - i64::from(*share))
            .sum();
        for ((index, clamped), share) in open.iter().zip(clamped).zip(shares) {
            let freeze = match violation {
                0 => true,
                1.. => clamped > share,
                _ => clamped < share,
            };
            if freeze {
                frozen[*index] = Some(clamped);
            }
        }
        if violation == 0 {
            return frozen.into_iter().map(Option::unwrap_or_default).collect();
        }
    }
}

/// Split `remaining` across `weights` in proportion, giving every cell to some
/// weight.
fn weighted_shares(remaining: u32, weights: &[u32]) -> Vec<u32> {
    if remaining == 0 || weights.is_empty() {
        return vec![0; weights.len()];
    }
    let total: u64 = weights.iter().map(|w| u64::from(*w)).sum();
    if total == 0 {
        return vec![0; weights.len()];
    }

    let mut base = Vec::with_capacity(weights.len());
    let mut rem = Vec::with_capacity(weights.len());
    for w in weights {
        let weight = u64::from(*w);
        let prod = u64::from(remaining) * weight;
        base.push(u32::try_from(prod / total).unwrap_or(u32::MAX));
        rem.push(prod % total);
    }

    let used: u32 = base.iter().sum();
    let extra = remaining.saturating_sub(used);
    if extra == 0 {
        return base;
    }

    let mut idx: Vec<usize> = (0..weights.len()).collect();
    idx.sort_by(|a, b| rem[*b].cmp(&rem[*a]).then_with(|| a.cmp(b)));
    for i in 0..extra as usize {
        if let Some(target) = idx.get(i) {
            base[*target] = base[*target].saturating_add(1);
        }
    }

    base
}

/// Extract the main-axis sizing from a layout.
fn main_sizing(layout: Layout, direction: LayoutDirection) -> Sizing {
    match direction {
        LayoutDirection::Row => layout.width,
        LayoutDirection::Column | LayoutDirection::Stack => layout.height,
    }
}

/// Return the layout that a child is measured with under `constraints`: its
/// width bound to `budget`, each flex axis measured where the parent's
/// constraint is not exact, and the parent's overflow inherited.
fn measured_child_layout(
    child: Layout,
    parent: Layout,
    constraints: MeasureConstraints,
    budget: Option<u32>,
) -> Layout {
    let mut effective = bound_width(child, budget);
    if !constraints.width.is_exact() && matches!(child.width, Sizing::Flex(_)) {
        effective.width = Sizing::Measure;
    }
    if !constraints.height.is_exact() && matches!(child.height, Sizing::Flex(_)) {
        effective.height = Sizing::Measure;
    }
    effective.inherit_overflow(parent.overflow_x, parent.overflow_y);
    effective
}

/// Return the alignment controlling a sequential layout's child group.
fn main_alignment(layout: Layout) -> Align {
    match layout.direction {
        LayoutDirection::Row => layout.align_horizontal,
        LayoutDirection::Column => layout.align_vertical,
        LayoutDirection::Stack => unreachable!(),
    }
}

/// Return the alignment controlling each sequential child's cross axis.
fn cross_alignment(layout: Layout) -> Align {
    match layout.direction {
        LayoutDirection::Row => layout.align_vertical,
        LayoutDirection::Column => layout.align_horizontal,
        LayoutDirection::Stack => unreachable!(),
    }
}

/// Depth-first search for a node at a screen-space point.
fn locate_recursive(
    core: &Core,
    node_id: NodeId,
    point: Point,
    parent_clip: Rect,
) -> Result<Option<NodeId>> {
    let node = core.nodes.require(node_id)?;

    if node.hidden {
        return Ok(None);
    }

    let Some(outer_clip) = node.view.outer.intersect_rect(parent_clip) else {
        return Ok(None);
    };
    if !outer_clip.contains_point(point) {
        return Ok(None);
    }

    let own = || pointer_acceptance(core, node_id).then_some(node_id);
    let Some(child_clip) = node.view.content.intersect_rect(parent_clip) else {
        return Ok(own());
    };
    for child in core.paint_order(node_id).iter().rev() {
        if let Some(hit) = locate_recursive(core, *child, point, child_clip)? {
            return Ok(Some(hit));
        }
    }

    Ok(own())
}

/// Ask a widget whether a pointer event stops at it. A widget whose cell a
/// callback holds counts as a target, as every widget did before the hook.
fn pointer_acceptance(core: &Core, node_id: NodeId) -> bool {
    let Some(node) = core.nodes.get(node_id) else {
        return true;
    };
    let Ok(widget) = WidgetReadGuard::borrow(node_id, node) else {
        return true;
    };
    widget
        .widget()
        .accept_pointer(&CoreViewContext::new(core, node_id))
}

/// Bounded flex allocation tests.
#[cfg(test)]
mod flex_tests;
/// Width fraction layout tests.
#[cfg(test)]
mod fraction_tests;
/// Frame reservation and placement tests.
#[cfg(test)]
mod frame_tests;
/// Tests for the layout driver.
#[cfg(test)]
mod tests;
