//! Proportional scrollbars and the nodes they display.
//!
//! A scrollbar owner, such as [`crate::Frame`], draws the scroll position of a
//! node beneath it. [`scroll_target`] finds that node for one axis. A
//! [`Scrollbar`] draws the node's thumb into a track in the owner's outer
//! coordinates and turns pointer input on the track into scrolling. Wheel
//! input on a track scrolls the node. A press on the track centers the thumb on
//! the pointer, and a drag keeps the thumb under the pointer.

use std::{mem, ops::Range};

use canopy::{
    Context, EventOutcome, NodeId, ViewContext,
    error::Result,
    geom::{Point, PointI32, Rect, RectI32, Size},
    input::mouse::{self, FrameFeatures, ScrollTrack},
    layout::{FrameLayout, FrameMode, ScrollAxis, ScrollMark, ScrollOp, View},
    render::{EdgeStroke, Outline, Pattern, Render, Side},
};

use crate::{FrameSpec, Track, frame_paint::radius};

/// The glyphs drawn on scrollbar tracks, following the
/// [`BoxGlyphs`](crate::BoxGlyphs) pattern.
///
/// Owners draw thumbs with the `thumb_*` glyphs, and vertical track
/// backgrounds with `track_vertical`. No widget draws a horizontal track
/// glyph: a horizontal thumb rides a border, which draws its own line. Marks
/// that blend into a vertical track reuse its glyph and read through color
/// alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollbarGlyphs {
    /// Thumb on a vertical track.
    pub thumb_vertical: char,
    /// Thumb on a horizontal track.
    pub thumb_horizontal: char,
    /// Background line of a vertical track around the thumb.
    pub track_vertical: char,
}

impl ScrollbarGlyphs {
    /// Thin-line scrollbar glyphs over thin-line chrome.
    pub const THIN: Self = Self {
        thumb_vertical: '█',
        thumb_horizontal: '▄',
        track_vertical: '│',
    };
}

/// A node whose canvas overflows its content along one axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollTarget {
    /// Node whose view scrolls.
    pub node: NodeId,
    /// The node's content viewport in screen coordinates, clipped by the
    /// content of every ancestor and by the screen.
    pub viewport: Rect,
}

/// The nodes a subtree offers for one axis.
enum Resolution {
    /// No node overflows.
    Absent,
    /// Exactly one node overflows.
    Unique(ScrollTarget),
    /// More than one node overflows.
    Ambiguous,
}

impl Resolution {
    /// Merge the results of two sibling subtrees.
    fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::Absent, found) | (found, Self::Absent) => found,
            _ => Self::Ambiguous,
        }
    }

    /// Return the node of a unique resolution.
    fn target(self) -> Option<ScrollTarget> {
        match self {
            Self::Unique(target) => Some(target),
            Self::Absent | Self::Ambiguous => None,
        }
    }
}

/// Return the one node beneath `owner` whose canvas overflows along `axis`.
///
/// The search skips nodes with no visible content, which includes hidden
/// nodes. It does not descend into a node that overflows or into a widget that
/// owns scrollbars. It returns `None` when no node qualifies, when more than
/// one does, or when `owner` is detached. The owner's own widget is never
/// read, so an owner can call this while it renders or handles an event.
pub fn scroll_target(
    ctx: &dyn ViewContext,
    owner: impl Into<NodeId>,
    axis: ScrollAxis,
) -> Result<Option<ScrollTarget>> {
    let owner = owner.into();
    let Some(clip) = ancestor_clip(ctx, owner) else {
        return Ok(None);
    };
    Ok(resolve_children(ctx, owner, axis, clip)?.target())
}

/// Return the one node in `pane`, a child of `owner`, whose canvas overflows
/// along `axis`.
///
/// Unlike [`scroll_target`], the pane itself can be the target.
pub(crate) fn pane_target(
    ctx: &dyn ViewContext,
    owner: NodeId,
    pane: NodeId,
    axis: ScrollAxis,
) -> Result<Option<ScrollTarget>> {
    let Some(clip) = ancestor_clip(ctx, owner) else {
        return Ok(None);
    };
    Ok(resolve(ctx, pane, axis, clip)?.target())
}

/// Return the screen area visible through `node` and each of its ancestors,
/// or `None` for a detached node.
fn ancestor_clip(ctx: &dyn ViewContext, node: NodeId) -> Option<Rect> {
    if !ctx.is_attached(node) {
        return None;
    }
    let screen = ctx.view_of(ctx.root_id())?.outer;
    let mut clip = visible(screen, Rect::new(0, 0, screen.w, screen.h))?;
    let mut current = Some(node);
    while let Some(id) = current {
        clip = visible(ctx.view_of(id)?.content, clip)?;
        current = ctx.parent_of(id);
    }
    Some(clip)
}

/// Return the nonempty part of `rect` inside `clip`.
fn visible(rect: RectI32, clip: Rect) -> Option<Rect> {
    rect.intersect_rect(clip).filter(|area| !area.is_empty())
}

/// Resolve the children of `node`, visible through `clip`.
fn resolve_children(
    ctx: &dyn ViewContext,
    node: NodeId,
    axis: ScrollAxis,
    clip: Rect,
) -> Result<Resolution> {
    let mut found = Resolution::Absent;
    for child in ctx.children_of(node) {
        found = found.combine(resolve(ctx, child, axis, clip)?);
        if matches!(found, Resolution::Ambiguous) {
            break;
        }
    }
    Ok(found)
}

/// Resolve the subtree at `node`, visible through `clip`.
fn resolve(
    ctx: &dyn ViewContext,
    node: NodeId,
    axis: ScrollAxis,
    clip: Rect,
) -> Result<Resolution> {
    let Some(view) = ctx.view_of(node) else {
        return Ok(Resolution::Absent);
    };
    let Some(viewport) = visible(view.content, clip) else {
        return Ok(Resolution::Absent);
    };
    if ctx.with_widget_dyn(node, |widget| Ok(widget.owns_scrollbars()))? {
        return Ok(Resolution::Absent);
    }
    let overflows = match axis {
        ScrollAxis::Vertical => view.canvas.h > view.content.h,
        ScrollAxis::Horizontal => view.canvas.w > view.content.w,
    };
    if overflows {
        return Ok(Resolution::Unique(ScrollTarget { node, viewport }));
    }
    resolve_children(ctx, node, axis, viewport)
}

/// Return the cells of `edge` beside a target's viewport, in the outer
/// coordinates of the context's node.
///
/// A vertical target projects its rows onto a right edge, and a horizontal
/// target projects its columns onto a bottom edge. The track exists only when
/// the target reaches that side: every node from the target up to, but not
/// including, `boundary` must end at its parent's content edge. Padding between
/// a node and its parent's outer edge does not break the chain.
pub(crate) fn edge_track(
    ctx: &dyn ViewContext,
    target: &ScrollTarget,
    boundary: NodeId,
    axis: ScrollAxis,
    edge: Rect,
) -> Option<Rect> {
    let mut node = target.node;
    while node != boundary {
        let parent = ctx.parent_of(node)?;
        let (outer, content) = (ctx.view_of(node)?.outer, ctx.view_of(parent)?.content);
        let flush = match axis {
            ScrollAxis::Vertical => outer.right() == content.right(),
            ScrollAxis::Horizontal => outer.bottom() == content.bottom(),
        };
        if !flush {
            return None;
        }
        node = parent;
    }

    let owner = ctx.view().outer;
    let viewport = target.viewport;
    let (start, length, edge_start, edge_length) = match axis {
        ScrollAxis::Vertical => (
            i64::from(viewport.tl.y) - i64::from(owner.tl.y),
            viewport.h,
            edge.tl.y,
            edge.h,
        ),
        ScrollAxis::Horizontal => (
            i64::from(viewport.tl.x) - i64::from(owner.tl.x),
            viewport.w,
            edge.tl.x,
            edge.w,
        ),
    };
    let from = start.max(i64::from(edge_start));
    let to = (start + i64::from(length)).min(i64::from(edge_start) + i64::from(edge_length));
    if from >= to {
        return None;
    }
    let (from, length) = (u32::try_from(from).ok()?, u32::try_from(to - from).ok()?);
    Some(match axis {
        ScrollAxis::Vertical => Rect::new(edge.tl.x, from, edge.w, length),
        ScrollAxis::Horizontal => Rect::new(from, edge.tl.y, length, edge.h),
    })
}

/// A logical track with a projection for each use. The scrollbar always
/// measures and drags on the complete local interval. Only painting and
/// precise hit testing omit the halves reserved for rounded corners.
pub(crate) struct Projection {
    /// The interval for routing, expressed in screen coordinates.
    pub region: ScrollTrack,
    /// Paint token of the frame that supports this track.
    pub outline: Option<Outline>,
    /// Full interval in the owner's outer coordinates.
    local: Rect,
    /// The layout selected for the container.
    mode: FrameMode,
    /// Exposed half cells relative to the track start.
    exposed: Range<u32>,
    /// A track needing its own rule, with the glyph to use on the text path.
    rule: Option<(&'static str, char)>,
    /// Width of the winning focused side, for monochrome rendering.
    focused: Option<u8>,
    /// A footer moves a horizontal track away from the perimeter.
    inset: bool,
}

impl Projection {
    /// Resolve a target only on a configured, surviving track.
    pub(crate) fn resolve(
        ctx: &dyn ViewContext,
        spec: &FrameSpec,
        layout: FrameLayout,
        pane: Option<NodeId>,
        axis: ScrollAxis,
    ) -> Result<Option<Self>> {
        let (policy, slot) = match axis {
            ScrollAxis::Vertical => (spec.vertical, layout.vertical),
            ScrollAxis::Horizontal => (spec.horizontal, layout.horizontal),
        };
        if policy == Track::Off || slot.is_empty() {
            return Ok(None);
        }
        let owner = ctx.node_id();
        let target = match pane {
            Some(pane) => pane_target(ctx, owner, pane, axis)?,
            None => scroll_target(ctx, owner, axis)?,
        };
        let Some(target) = target else {
            return Ok(None);
        };
        let Some(local) = edge_track(ctx, &target, pane.unwrap_or(owner), axis, slot) else {
            return Ok(None);
        };
        let Some(view) = ctx.view_of(target.node) else {
            return Ok(None);
        };
        let outer = ctx.view().outer;
        let rect = local.translate(outer.left(), outer.top());
        let inset = axis == ScrollAxis::Horizontal && local.bottom() != layout.outer.bottom();
        let (edge, start, len, parts, side, glyph) = match axis {
            ScrollAxis::Vertical => (
                rect.right(),
                rect.tl.y,
                rect.h,
                view.vactive(rect),
                spec.sides.right.as_ref(),
                spec.fallback.vertical,
            ),
            ScrollAxis::Horizontal => (
                rect.bottom(),
                rect.tl.x,
                rect.w,
                view.hactive(rect),
                spec.sides.bottom.as_ref().filter(|_| !inset),
                spec.fallback.horizontal,
            ),
        };
        let Some((_, thumb, _)) = parts else {
            return Ok(None);
        };
        let (thumb_start, thumb_len) = match axis {
            ScrollAxis::Vertical => (thumb.tl.y, thumb.h),
            ScrollAxis::Horizontal => (thumb.tl.x, thumb.w),
        };
        let full = 0..len.saturating_mul(2);
        let exposed = if layout.mode == FrameMode::Glyphs || inset || side.is_none() {
            full.clone()
        } else {
            exposed_halves(spec, layout.outer, local, axis, ctx.frame_features())
        };
        if exposed.is_empty() {
            return Ok(None);
        }
        let cells = layout.mode != FrameMode::Precise;
        let hits = if cells { &full } else { &exposed };
        let first = start.saturating_mul(2);
        let region = ScrollTrack {
            owner,
            target: target.node,
            axis,
            edge,
            start,
            len,
            thumb_start,
            thumb_len,
            thumb_only: policy == Track::Thumb,
            gutter: cells.then_some(rect),
            exposed_start: first.saturating_add(hits.start),
            exposed_end: first.saturating_add(hits.end),
        };
        let style = if pane.is_some() {
            "columns/divider"
        } else {
            "frame"
        };
        let rule = (policy == Track::RuleAndThumb && side.is_none()).then_some((style, glyph));
        let focused = side
            .filter(|s| s.priority.get() == 8)
            .map(|s| s.width.get());
        Ok(Some(Self {
            local,
            region,
            outline: None,
            mode: layout.mode,
            rule,
            exposed,
            focused,
            inset,
        }))
    }

    /// A shared divider can carry the adjacent pane's focused ink. A tee
    /// cancels the arc at each joined end.
    pub(crate) fn join(&mut self, other: &FrameSpec) {
        if let Some(side) = &other.sides.left
            && side.priority.get() == 8
        {
            self.focused = Some(side.width.get());
        }
        if other.sides.top.is_some() {
            self.exposed.start = 0;
        }
        if other.sides.bottom.is_some() {
            self.exposed.end = self.region.len.saturating_mul(2);
        }
        self.region.exposed_start = self
            .region
            .start
            .saturating_mul(2)
            .saturating_add(self.exposed.start);
        self.region.exposed_end = self
            .region
            .start
            .saturating_mul(2)
            .saturating_add(self.exposed.end);
    }
}

/// Split the ink of a track away from the elbow on its supporting side.
fn exposed_halves(
    spec: &FrameSpec,
    outer: Rect,
    local: Rect,
    axis: ScrollAxis,
    features: FrameFeatures,
) -> Range<u32> {
    let c = spec.corners;
    let ends = match axis {
        ScrollAxis::Vertical => [
            (
                outer.tl.y == local.tl.y && spec.sides.top.is_some(),
                c.top_right,
            ),
            (
                outer.bottom() == local.bottom() && spec.sides.bottom.is_some(),
                c.bottom_right,
            ),
        ],
        ScrollAxis::Horizontal => [
            (
                outer.tl.x == local.tl.x && spec.sides.left.is_some(),
                c.bottom_left,
            ),
            (
                outer.right() == local.right() && spec.sides.right.is_some(),
                c.bottom_right,
            ),
        ],
    };
    let [first, last] =
        ends.map(|(present, corner)| match radius(corner) {
            Some(r) if present && features.round && features.outside => {
                if !features.radius || r > 128 { 2 } else { 1 }
            }
            _ => 0,
        });
    let len = match axis {
        ScrollAxis::Vertical => local.h,
        ScrollAxis::Horizontal => local.w,
    };
    first..len.saturating_mul(2).saturating_sub(last)
}

/// A drag that holds a thumb.
#[derive(Clone, Copy, Debug)]
struct Drag {
    /// Node the drag scrolls.
    target: NodeId,
    /// Track the drag started on.
    track: Rect,
    /// Pointer offset within the thumb.
    grip: u32,
}

/// The drag state of a scrollbar.
#[derive(Clone, Copy, Debug)]
enum DragState {
    /// No drag holds the thumb.
    Idle,
    /// A drag holds the thumb, with the mouse captured.
    Held(Drag),
    /// Rendering found the drag's node or track changed. The capture stays
    /// until the next event releases it.
    Orphaned,
}

/// A proportional scrollbar for one axis.
///
/// The owner resolves its tracks before each render and event, and passes each
/// track with the node it scrolls. A drag stays bound to the node and track it
/// started on. It ends when either changes, or when another node takes mouse
/// capture.
#[derive(Clone, Copy, Debug)]
pub struct Scrollbar {
    /// Axis the scrollbar measures.
    axis: ScrollAxis,
    /// Style path and glyph of the thumb.
    thumb: (&'static str, char),
    /// Style path of the thumb while a drag holds it.
    active: Option<&'static str>,
    /// Style path and glyph of the track around the thumb, when drawn.
    track: Option<(&'static str, char)>,
    /// The drag in progress.
    drag: DragState,
}

impl Scrollbar {
    /// Construct a vertical scrollbar whose thumb uses `style` and `glyph`.
    pub const fn vertical(style: &'static str, glyph: char) -> Self {
        Self::new(ScrollAxis::Vertical, style, glyph)
    }

    /// Construct a horizontal scrollbar whose thumb uses `style` and `glyph`.
    pub const fn horizontal(style: &'static str, glyph: char) -> Self {
        Self::new(ScrollAxis::Horizontal, style, glyph)
    }

    /// Construct a scrollbar for `axis`.
    const fn new(axis: ScrollAxis, style: &'static str, glyph: char) -> Self {
        Self {
            axis,
            thumb: (style, glyph),
            active: None,
            track: None,
            drag: DragState::Idle,
        }
    }

    /// Return whether a drag holds the thumb.
    pub fn is_dragging(&self) -> bool {
        matches!(self.drag, DragState::Held(_))
    }

    /// End a drag at once, without releasing mouse capture. Return whether a
    /// drag ended: one that holds the thumb, or one that rendering found
    /// orphaned, whose capture is still held.
    ///
    /// An owner that ends its pointer gesture, as on Esc, calls this and
    /// releases its capture itself when a drag ended, so that the scrollbar
    /// is idle before the next render or event.
    pub fn cancel_drag(&mut self) -> bool {
        !matches!(
            mem::replace(&mut self.drag, DragState::Idle),
            DragState::Idle
        )
    }

    /// Draw the thumb with `style` while a drag holds it.
    #[must_use]
    pub const fn with_active(mut self, style: &'static str) -> Self {
        self.active = Some(style);
        self
    }

    /// Also draw the track around the thumb with `style` and `glyph`.
    #[must_use]
    pub const fn with_track(mut self, style: &'static str, glyph: char) -> Self {
        self.track = Some((style, glyph));
        self
    }

    /// Return the parts of `track` before, under, and after the thumb, or
    /// `None` when `view` shows its whole canvas along this axis.
    fn parts(&self, view: &View, track: Rect) -> Option<(Rect, Rect, Rect)> {
        match self.axis {
            ScrollAxis::Vertical => view.vactive(track),
            ScrollAxis::Horizontal => view.hactive(track),
        }
    }

    /// Return the length of `track` along this axis.
    fn length(&self, track: Rect) -> u32 {
        match self.axis {
            ScrollAxis::Vertical => track.h,
            ScrollAxis::Horizontal => track.w,
        }
    }

    /// A capture may disappear between frames. If the geometry changes,
    /// stop painting the held state until an event can release capture.
    fn validate_drag(&mut self, ctx: &dyn ViewContext, tracks: &[(NodeId, Rect)]) {
        if !ctx.has_mouse_capture() {
            self.drag = DragState::Idle;
        }
        if let DragState::Held(drag) = self.drag
            && !tracks.contains(&(drag.target, drag.track))
        {
            self.drag = DragState::Orphaned;
        }
    }

    /// Paint this axis of the frame, preserving the legacy glyph path.
    pub(crate) fn paint_tracks(
        &mut self,
        render: &mut Render,
        ctx: &dyn ViewContext,
        projections: &[Projection],
    ) -> Result<()> {
        let tracks: Vec<_> = projections
            .iter()
            .filter(|p| p.region.axis == self.axis)
            .map(|p| (p.region.target, p.local))
            .collect();
        self.validate_drag(ctx, &tracks);
        let mut glyphs = false;
        for p in projections.iter().filter(|p| p.region.axis == self.axis) {
            if p.mode == FrameMode::Glyphs {
                glyphs = true;
                if let Some((style, glyph)) = p.rule {
                    render.fill(style, p.local, glyph)?;
                }
            } else {
                self.paint_edge(render, ctx, p)?;
            }
        }
        if glyphs {
            self.render(render, ctx, &tracks)?;
        }
        Ok(())
    }

    /// Keep the thumb solid even when its foreground comes from the last
    /// overlapping mark. Work is bounded by the visible interval.
    fn paint_edge(&self, render: &mut Render, ctx: &dyn ViewContext, p: &Projection) -> Result<()> {
        let region = p.region;
        let Some(view) = ctx.view_of(region.target) else {
            return Ok(());
        };
        let mut marks = vec![None; region.len as usize];
        self.visit_marks(ctx, region.target, &view, p.local, |pos, mark| {
            marks[pos as usize] = Some(mark.style);
            Ok(())
        })?;
        let (side, start) = match self.axis {
            ScrollAxis::Vertical => (Side::Right, p.local.tl.y),
            ScrollAxis::Horizontal => (Side::Bottom, p.local.tl.x),
        };
        let outline = match p.outline {
            Some(outline) if !p.inset => outline,
            _ => render.outline(p.local, [None; 4]),
        };
        let gutter = p.mode == FrameMode::Gutters;
        if let Some((style, _)) = p.rule {
            render.edge(
                outline,
                side,
                start..start.saturating_add(region.len),
                EdgeStroke {
                    style,
                    width: 24,
                    priority: 0,
                    pattern: Pattern::Solid,
                    gutter,
                },
            );
        }
        let held = matches!(self.drag, DragState::Held(drag)
            if drag.target == region.target && drag.track == p.local);
        let thumb_style = self.active.filter(|_| held).unwrap_or(self.thumb.0);
        let features = ctx.frame_features();
        let dash = !features.color
            && p.focused.is_some_and(|width| {
                let pixels = |width: u8| {
                    let pitch = u32::from(features.pitch.map_or(1, |(w, _)| w));
                    ((u32::from(width) * pitch + 128) / 256).max(1)
                };
                pixels(width) == pixels(64)
            });
        for half in p.exposed.clone() {
            let cell = half / 2;
            let at = start.saturating_add(cell);
            let second = half % 2 == 1;
            let thumb = region
                .start
                .saturating_add(cell)
                .checked_sub(region.thumb_start)
                .is_some_and(|pos| pos < region.thumb_len);
            let mark = marks[cell as usize];
            let (style, width, priority, pattern) = if thumb {
                (
                    mark.unwrap_or(thumb_style),
                    64,
                    if held { 14 } else { 13 },
                    Pattern::Solid,
                )
            } else if let Some(style) = mark {
                if !features.color && !features.style && second {
                    render.mask_edge_half(outline, side, at, second);
                    continue;
                }
                let pattern = if features.color || !features.style {
                    Pattern::Solid
                } else {
                    Pattern::Dashed
                };
                (style, 40, 12, pattern)
            } else if dash {
                if !features.style {
                    if second {
                        render.mask_edge_half(outline, side, at, second);
                    }
                    continue;
                }
                (self.thumb.0, p.focused.unwrap_or(48), 11, Pattern::Dashed)
            } else {
                continue;
            };
            render.edge_half(
                outline,
                side,
                at,
                second,
                EdgeStroke {
                    style,
                    width,
                    priority,
                    pattern,
                    gutter,
                },
            );
        }
        Ok(())
    }

    /// Draw the thumb of each track's node.
    ///
    /// `tracks` pairs each node with its track, in the outer coordinates of
    /// the context's node. A node that shows its whole canvas draws nothing.
    /// Rendering cannot release mouse capture, so a drag whose node or track
    /// has changed draws no active thumb and ends at the next event. After
    /// the thumb, each target's [`ScrollMark`](canopy::layout::ScrollMark)s
    /// draw over the track, so scrolling the thumb across a mark keeps the
    /// mark's color under the thumb's glyph.
    pub fn render(
        &mut self,
        render: &mut Render,
        ctx: &dyn ViewContext,
        tracks: &[(NodeId, Rect)],
    ) -> Result<()> {
        self.validate_drag(ctx, tracks);
        for &(target, track) in tracks {
            let Some(view) = ctx.view_of(target) else {
                continue;
            };
            let Some((before, thumb, after)) = self.parts(&view, track) else {
                continue;
            };
            if let Some((style, glyph)) = self.track {
                render.fill(style, before, glyph)?;
                render.fill(style, after, glyph)?;
            }
            let held = matches!(
                self.drag,
                DragState::Held(drag) if drag.target == target && drag.track == track
            );
            let style = match self.active {
                Some(active) if held => active,
                _ => self.thumb.0,
            };
            render.fill(style, thumb, self.thumb.1)?;
            self.render_marks(render, ctx, target, &view, track, thumb)?;
        }
        Ok(())
    }

    /// Draw the scroll marks a target reports onto its track.
    ///
    /// A marked region covers every track cell from its first to its last
    /// mapped cell. A covered cell outside the thumb draws with the mark's
    /// style and glyph; a covered cell under the thumb draws with the mark's
    /// style and the thumb's glyph, so the thumb reads solid while the
    /// mark's color shows through.
    fn render_marks(
        &self,
        render: &mut Render,
        ctx: &dyn ViewContext,
        target: NodeId,
        view: &View,
        track: Rect,
        thumb: Rect,
    ) -> Result<()> {
        self.visit_marks(ctx, target, view, track, |pos, mark| {
            let cell = match self.axis {
                ScrollAxis::Vertical => Rect::new(track.tl.x, track.tl.y + pos, track.w, 1),
                ScrollAxis::Horizontal => Rect::new(track.tl.x + pos, track.tl.y, 1, track.h),
            };
            if thumb.contains_point(cell.tl) {
                render.fill(mark.style, cell, self.thumb.1)?;
            } else {
                render.fill(mark.style, cell, mark.glyph)?;
            }
            Ok(())
        })
    }

    /// Share proportional mark mapping and declaration order across modes.
    fn visit_marks(
        &self,
        ctx: &dyn ViewContext,
        target: NodeId,
        view: &View,
        track: Rect,
        mut paint: impl FnMut(u32, ScrollMark) -> Result<()>,
    ) -> Result<()> {
        let marks = ctx.with_widget_dyn(target, |widget| {
            Ok(widget.scroll_marks(self.axis, Size::new(view.content.w, view.content.h)))
        })?;
        if marks.is_empty() {
            return Ok(());
        }
        let canvas_len = match self.axis {
            ScrollAxis::Vertical => view.canvas.h,
            ScrollAxis::Horizontal => view.canvas.w,
        };
        let track_len = self.length(track);
        for mark in marks {
            if mark.end <= mark.start {
                continue;
            }
            let (Some(first), Some(last)) = (
                Self::mark_cell(mark.start, canvas_len, track_len),
                Self::mark_cell(mark.end.saturating_sub(1), canvas_len, track_len),
            ) else {
                continue;
            };
            for pos in first..=last {
                paint(pos, mark)?;
            }
        }
        Ok(())
    }

    /// Return the track-cell index for a canvas offset.
    ///
    /// The offset maps proportionally, the way [`View::vactive`] places the
    /// thumb, and clamps to the last cell, so the final canvas row owns the
    /// end of the track.
    fn mark_cell(offset: u32, canvas_len: u32, track_len: u32) -> Option<u32> {
        if track_len == 0 || canvas_len == 0 {
            return None;
        }
        let cell = u64::from(offset) * u64::from(track_len) / u64::from(canvas_len);
        u32::try_from(cell.min(u64::from(track_len) - 1)).ok()
    }

    /// Accept only the track selected by routing. The pointing cell can be
    /// on the other side of a precise divider, even outside this owner.
    pub(crate) fn handle_tracks(
        &mut self,
        ctx: &mut dyn Context,
        event: &mouse::MouseEvent,
        projections: &[Projection],
    ) -> Result<EventOutcome> {
        let tracks: Vec<_> = projections
            .iter()
            .filter(|p| p.region.axis == self.axis)
            .map(|p| (p.region.target, p.local))
            .collect();
        if let Some(hit) = ctx.track_hit() {
            if hit.track.axis != self.axis {
                return Ok(EventOutcome::Ignore);
            }
            let Some(&(_, track)) = tracks
                .iter()
                .find(|(target, _)| *target == hit.track.target)
            else {
                return Ok(EventOutcome::Ignore);
            };
            if let Some(outcome) = self.settle_drag(ctx, event, &tracks)? {
                return Ok(outcome);
            }
            if let Some(delta) = event.action.scroll_delta() {
                return self.wheel_target(ctx, hit.track.target, delta);
            }
            if event.action == mouse::Action::Down && event.button == mouse::Button::Left {
                return self.press_target(ctx, hit.track.target, track, hit.position);
            }
        }
        if matches!(event.action, mouse::Action::Drag | mouse::Action::Up) {
            return self.handle_mouse(ctx, event, &tracks);
        }
        Ok(EventOutcome::Ignore)
    }

    /// Handle a mouse event for the scrollbars drawn in `tracks`.
    ///
    /// `tracks` holds the tracks resolved for this event, as passed to
    /// [`Scrollbar::render`]. A press on a track captures the mouse for the
    /// context's node and the release frees it. Returns
    /// [`EventOutcome::Handle`] for events the scrollbar uses.
    pub fn handle_mouse(
        &mut self,
        ctx: &mut dyn Context,
        event: &mouse::MouseEvent,
        tracks: &[(NodeId, Rect)],
    ) -> Result<EventOutcome> {
        if let Some(outcome) = self.settle_drag(ctx, event, tracks)? {
            return Ok(outcome);
        }
        let view = ctx.view();
        if let Some(delta) = event.action.scroll_delta() {
            let pointer = view.outer_point(event.location);
            return self.wheel(ctx, pointer, delta, tracks);
        }
        match event.action {
            mouse::Action::Down if event.button == mouse::Button::Left => {
                match view.outer_point(event.location) {
                    Some(pointer) => self.press(ctx, pointer, tracks),
                    None => Ok(EventOutcome::Ignore),
                }
            }
            mouse::Action::Drag => {
                let DragState::Held(drag) = self.drag else {
                    return Ok(EventOutcome::Ignore);
                };
                // A captured drag can leave the widget, so clamp it to the
                // widget's edges.
                let pointer = view.viewport_to_outer(event.location).to_point();
                self.drag_to(ctx, drag, pointer)?;
                Ok(EventOutcome::Handle)
            }
            mouse::Action::Up if event.button == mouse::Button::Left && self.is_dragging() => {
                self.drag = DragState::Idle;
                ctx.release_mouse()?;
                Ok(EventOutcome::Handle)
            }
            _ => Ok(EventOutcome::Ignore),
        }
    }

    /// Confirm a held drag before an event. Returns an outcome when the event
    /// ends with the drag.
    fn settle_drag(
        &mut self,
        ctx: &mut dyn Context,
        event: &mouse::MouseEvent,
        tracks: &[(NodeId, Rect)],
    ) -> Result<Option<EventOutcome>> {
        if matches!(self.drag, DragState::Idle) {
            return Ok(None);
        }
        if !ctx.has_mouse_capture() {
            // Another node took capture, which is not ours to release.
            self.drag = DragState::Idle;
            return Ok(None);
        }
        if let DragState::Held(drag) = self.drag
            && tracks.contains(&(drag.target, drag.track))
        {
            return Ok(None);
        }
        self.drag = DragState::Idle;
        ctx.release_mouse()?;
        let ends = matches!(event.action, mouse::Action::Drag | mouse::Action::Up);
        Ok(ends.then_some(EventOutcome::Handle))
    }

    /// Scroll the node under the pointer by one wheel step along this axis.
    fn wheel(
        &self,
        ctx: &mut dyn Context,
        pointer: Option<Point>,
        delta: PointI32,
        tracks: &[(NodeId, Rect)],
    ) -> Result<EventOutcome> {
        let Some(&(target, _)) = pointer.and_then(|pointer| {
            tracks
                .iter()
                .find(|(_, track)| track.contains_point(pointer))
        }) else {
            return Ok(EventOutcome::Ignore);
        };
        self.wheel_target(ctx, target, delta)
    }

    /// Apply a wheel step to the resolved target.
    fn wheel_target(
        &self,
        ctx: &mut dyn Context,
        target: NodeId,
        delta: PointI32,
    ) -> Result<EventOutcome> {
        let Some(view) = ctx.view_of(target) else {
            return Ok(EventOutcome::Ignore);
        };
        let (dx, dy) = match self.axis {
            ScrollAxis::Vertical => (0, delta.y),
            ScrollAxis::Horizontal => (delta.x, 0),
        };
        let offset = view.clamp_scroll(view.scroll.translate(dx.into(), dy.into()));
        if offset == view.scroll {
            return Ok(EventOutcome::Ignore);
        }
        ctx.scroll_node(target, ScrollOp::To(offset))?;
        Ok(EventOutcome::Handle)
    }

    /// Start a drag from a press on a track.
    fn press(
        &mut self,
        ctx: &mut dyn Context,
        pointer: Point,
        tracks: &[(NodeId, Rect)],
    ) -> Result<EventOutcome> {
        let Some(&(target, track)) = tracks
            .iter()
            .find(|(_, track)| track.contains_point(pointer))
        else {
            return Ok(EventOutcome::Ignore);
        };
        let (position, _, _) = self.along(pointer, track, track);
        self.press_target(ctx, target, track, position)
    }

    /// Start a drag at a logical cell without repeating a rectangular hit test.
    fn press_target(
        &mut self,
        ctx: &mut dyn Context,
        target: NodeId,
        track: Rect,
        position: u32,
    ) -> Result<EventOutcome> {
        let Some(view) = ctx.view_of(target) else {
            return Ok(EventOutcome::Ignore);
        };
        let Some((_, thumb, _)) = self.parts(&view, track) else {
            return Ok(EventOutcome::Ignore);
        };
        let (_, thumb_start, thumb_len) = self.along(track.tl, track, thumb);
        // A thumb that fills its track cannot travel, and a node that already
        // holds capture is running another drag.
        if thumb_len >= self.length(track) || ctx.has_mouse_capture() {
            return Ok(EventOutcome::Handle);
        }
        let on_thumb = position
            .checked_sub(thumb_start)
            .is_some_and(|at| at < thumb_len);
        let grip = if on_thumb {
            position.saturating_sub(thumb_start)
        } else {
            thumb_len / 2
        };
        ctx.capture_mouse()?;
        self.drag = DragState::Held(Drag {
            target,
            track,
            grip,
        });
        if !on_thumb {
            let start = position.saturating_sub(grip);
            self.scroll(ctx, target, &view, track, thumb_len, start)?;
        }
        Ok(EventOutcome::Handle)
    }

    /// Move a held thumb under the pointer, against the node's current range.
    fn drag_to(&self, ctx: &mut dyn Context, drag: Drag, pointer: Point) -> Result<()> {
        let Some(view) = ctx.view_of(drag.target) else {
            return Ok(());
        };
        let Some((_, thumb, _)) = self.parts(&view, drag.track) else {
            return Ok(());
        };
        let (position, _, thumb_len) = self.along(pointer, drag.track, thumb);
        let start = position.saturating_sub(drag.grip);
        self.scroll(ctx, drag.target, &view, drag.track, thumb_len, start)
    }

    /// Return the pointer position, thumb start, and thumb length along this
    /// axis, measured from the start of `track`.
    fn along(&self, pointer: Point, track: Rect, thumb: Rect) -> (u32, u32, u32) {
        match self.axis {
            ScrollAxis::Vertical => (
                pointer.y.saturating_sub(track.tl.y),
                thumb.tl.y.saturating_sub(track.tl.y),
                thumb.h,
            ),
            ScrollAxis::Horizontal => (
                pointer.x.saturating_sub(track.tl.x),
                thumb.tl.x.saturating_sub(track.tl.x),
                thumb.w,
            ),
        }
    }

    /// Scroll `target` so its thumb starts `thumb_start` cells into `track`.
    fn scroll(
        &self,
        ctx: &mut dyn Context,
        target: NodeId,
        view: &View,
        track: Rect,
        thumb_len: u32,
        thumb_start: u32,
    ) -> Result<()> {
        let (x, y) = match self.axis {
            ScrollAxis::Vertical => (
                view.scroll.x,
                offset_for_thumb_start(
                    thumb_start,
                    track.h,
                    thumb_len,
                    view.canvas.h,
                    view.content.h,
                ),
            ),
            ScrollAxis::Horizontal => (
                offset_for_thumb_start(
                    thumb_start,
                    track.w,
                    thumb_len,
                    view.canvas.w,
                    view.content.w,
                ),
                view.scroll.y,
            ),
        };
        ctx.scroll_node(target, ScrollOp::To(Point { x, y }))?;
        Ok(())
    }
}

/// Return the scroll offset whose thumb starts `thumb_start` cells into the
/// track.
///
/// This inverts the thumb placement of [`View::vactive`], so a dragged thumb
/// stays under the pointer. The thumb rounds to the nearest cell, so the
/// inverse finds the first offset whose rounded start reaches `thumb_start`.
/// A thumb at the end of the track reaches the last offset, which the rounded
/// thumb length could otherwise leave out.
fn offset_for_thumb_start(
    thumb_start: u32,
    track_len: u32,
    thumb_len: u32,
    canvas_len: u32,
    view_len: u32,
) -> u32 {
    let max_offset = canvas_len.saturating_sub(view_len);
    if track_len == 0 || max_offset == 0 {
        return 0;
    }
    if thumb_start >= track_len.saturating_sub(thumb_len) {
        return max_offset;
    }
    // Solve round(track * offset / canvas) >= thumb_start for the smallest
    // offset, with the rounding of [`View::vactive`].
    let shifted = thumb_start.saturating_mul(2).saturating_sub(1);
    let numerator = u64::from(shifted) * u64::from(canvas_len);
    let offset = numerator.div_ceil(2 * u64::from(track_len));
    u32::try_from(offset).unwrap_or(u32::MAX).min(max_offset)
}

#[cfg(test)]
mod tests {
    use canopy::geom::{RectI32, Size};
    use proptest::prelude::*;

    use super::*;

    /// Return the thumb of a vertical track for a view scrolled to `offset`.
    fn thumb(track_len: u32, canvas_len: u32, view_len: u32, offset: u32) -> Rect {
        let view = View::new(
            RectI32::new(0, 0, 1, view_len),
            RectI32::new(0, 0, 1, view_len),
            Point { x: 0, y: offset },
            Size::new(1, canvas_len),
        );
        Scrollbar::vertical("thumb", '#')
            .parts(&view, Rect::new(0, 0, 1, track_len))
            .expect("the canvas is taller than the view")
            .1
    }

    proptest! {
        #[test]
        fn a_dragged_thumb_stays_under_the_pointer_and_reaches_the_end(
            track_len in 1u32..40,
            view_len in 1u32..40,
            extra in 1u32..200,
            start in 0u32..40,
        ) {
            // Once the canvas is at least as long as the track, each thumb
            // start has an offset that places the thumb exactly there.
            let canvas_len = (view_len + extra).max(track_len);
            let thumb_len = thumb(track_len, canvas_len, view_len, 0).h;
            let last_start = track_len - thumb_len;
            let start = start.min(last_start);

            let offset = offset_for_thumb_start(start, track_len, thumb_len, canvas_len, view_len);
            prop_assert!(offset <= canvas_len - view_len);
            prop_assert_eq!(thumb(track_len, canvas_len, view_len, offset).tl.y, start);
            if start == last_start {
                prop_assert_eq!(offset, canvas_len - view_len);
            }
        }
    }

    #[test]
    fn marks_map_proportionally_and_clamp_to_the_track() {
        assert_eq!(Scrollbar::mark_cell(0, 100, 10), Some(0));
        assert_eq!(Scrollbar::mark_cell(50, 100, 10), Some(5));
        assert_eq!(Scrollbar::mark_cell(99, 100, 10), Some(9));
        // An offset past the canvas still lands on the last cell.
        assert_eq!(Scrollbar::mark_cell(1_000, 100, 10), Some(9));
        assert_eq!(Scrollbar::mark_cell(0, 0, 10), None);
        assert_eq!(Scrollbar::mark_cell(0, 100, 0), None);
    }

    #[test]
    fn a_view_that_fits_has_no_scrollbar_and_no_offset() {
        let view = View::new(
            RectI32::new(0, 0, 1, 5),
            RectI32::new(0, 0, 1, 5),
            Point::ZERO,
            Size::new(1, 5),
        );
        assert!(
            Scrollbar::vertical("thumb", '#')
                .parts(&view, Rect::new(0, 0, 1, 5))
                .is_none()
        );
        assert_eq!(offset_for_thumb_start(3, 5, 5, 5, 5), 0);
        assert_eq!(offset_for_thumb_start(0, 0, 0, 30, 5), 0);
    }
}
