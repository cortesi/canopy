//! Proportional scrollbars and the nodes they display.
//!
//! A scrollbar owner, such as [`crate::Frame`], draws the scroll position of a
//! node beneath it. [`scroll_target`] finds that node for one axis. A
//! [`Scrollbar`] draws the node's thumb into a track in the owner's outer
//! coordinates and turns pointer input on the track into scrolling. Wheel
//! input on a track scrolls the node. A press on the track centers the thumb on
//! the pointer, and a drag keeps the thumb under the pointer.

use std::mem;

use canopy::{
    Context, EventOutcome, NodeId, ViewContext,
    error::Result,
    geom::{Point, PointI32, Rect, RectI32, Size},
    input::mouse::{self, ScrollTrack},
    layout::{FrameLayout, FrameMode, ScrollAxis, ScrollMark, ScrollOp, View},
    render::{Arms, EdgeRole, EdgeStroke, Outline, Pattern, Render, Side},
};

use crate::{FrameSpec, Track};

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

/// A native track announces where the frame doubles as a scrollbar.
/// A standalone rule also supplies a glyph when the frame has no side.
struct TrackRule {
    /// Style of the supporting side or the standalone rule.
    style: String,
    /// Width in 1/256 of a column.
    width: u8,
    /// The supporting outline's line texture.
    pattern: Pattern,
    /// Glyph to draw only when the frame has not drawn its own.
    glyph: Option<char>,
}

/// One dedicated strip for painting and pointer routing. The layout
/// excludes corners and captions, so the whole interval is available.
pub(crate) struct Projection {
    /// The interval for routing, expressed in screen coordinates.
    pub region: ScrollTrack,
    /// Paint token of the frame that supports this track.
    pub outline: Option<Outline>,
    /// Full interval in the owner's outer coordinates.
    local: Rect,
    /// No rule for an isolated thumb without an underlying side.
    rule: Option<TrackRule>,
    /// Side of a marked column whose outline colors the idle thumb.
    focused_thumb: Option<(Side, String)>,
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
                spec.sides.right.as_ref().filter(|_| layout.right),
                spec.fallback.vertical,
            ),
            ScrollAxis::Horizontal => (
                rect.bottom(),
                rect.tl.x,
                rect.w,
                view.hactive(rect),
                spec.sides
                    .bottom
                    .as_ref()
                    .filter(|_| layout.bottom && !inset),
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
        let mut region = ScrollTrack {
            owner,
            target: target.node,
            axis,
            edge,
            start,
            len,
            thumb_start,
            thumb_len,
            thumb_pitch: 1,
            thumb_lead: 0,
            thumb_trail: 0,
            thumb_only: policy == Track::Thumb,
            gutter: Some(rect),
            exposed_start: start.saturating_mul(2),
            exposed_end: start.saturating_add(len).saturating_mul(2),
        };
        let session = ctx.frame_session();
        if layout.mode != FrameMode::Glyphs
            && session.features.is_some_and(|f| f.junction_span)
            && let Some((w, h)) = session.pitch
        {
            let (pitch, canvas, visible, offset) = match axis {
                ScrollAxis::Vertical => (h, view.canvas.h, view.content.h, view.scroll.y),
                ScrollAxis::Horizontal => (w, view.canvas.w, view.content.w, view.scroll.x),
            };
            refine_thumb(&mut region, pitch, canvas, visible, offset);
        }
        let rule = match side {
            Some(style) => Some(TrackRule {
                style: style.clone(),
                width: spec.width.get(),
                pattern: spec.pattern,
                glyph: None,
            }),
            None if policy == Track::RuleAndThumb => Some(TrackRule {
                style: if pane.is_some() {
                    "columns/divider"
                } else {
                    "frame"
                }
                .into(),
                width: 24,
                pattern: Pattern::Solid,
                glyph: Some(glyph),
            }),
            None => None,
        };
        Ok(Some(Self {
            local,
            region,
            outline: None,
            rule,
            focused_thumb: None,
        }))
    }

    /// Paint against the marked pane's edge without changing the scroll target.
    pub(crate) fn focus_side(&mut self, outline: Option<Outline>, side: Side, style: Option<&str>) {
        if let Some(style) = style {
            self.outline = outline;
            self.focused_thumb = Some((side, format!("{style}/thumb")));
        }
    }

    /// Keep the marked border continuous through the wider thumb.
    fn thumb_style(&self) -> Option<&str> {
        self.focused_thumb.as_ref().map(|(_, style)| style.as_str())
    }
}

/// Round a proportional distance to the nearest step, including both ends.
fn scale(at: u32, from: u32, to: u32) -> u32 {
    if from == 0 {
        return 0;
    }
    ((u64::from(at.min(from)) * u64::from(to) + u64::from(from / 2)) / u64::from(from)) as u32
}

/// A native thumb occupies at least one cell. Map the scroll range onto
/// its remaining travel so the minimum length never hides the last offsets.
fn refine_thumb(track: &mut ScrollTrack, pitch: u16, canvas: u32, visible: u32, offset: u32) {
    let pitch = u32::from(pitch.min(256));
    let Some(total) = track.len.checked_mul(pitch) else {
        return;
    };
    if pitch < 2 || total == 0 || canvas <= visible {
        return;
    }
    let length = scale(visible, canvas, total)
        .max(pitch)
        .min((total - 1).max(pitch));
    let first = scale(offset, canvas - visible, total - length);
    let end = first + length;
    track.thumb_pitch = pitch;
    track.thumb_start = track.start + first / pitch;
    track.thumb_len = end.div_ceil(pitch) - first / pitch;
    track.thumb_lead = first % pitch;
    track.thumb_trail = (pitch - end % pitch) % pitch;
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
    /// Steps per cell along the axis.
    pitch: u32,
    /// Length of the held thumb in steps.
    length: u32,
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

    /// Direction of a text-mode track for frame inspection.
    fn glyph_arms(&self) -> Arms {
        match self.axis {
            ScrollAxis::Horizontal => Arms::LEFT_RIGHT,
            ScrollAxis::Vertical => Arms::UP_DOWN,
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
        for p in projections.iter().filter(|p| p.region.axis == self.axis) {
            if let Some(outline) = p.outline {
                self.paint_edge(render, ctx, p, outline)?;
            } else {
                if let Some(rule) = &p.rule
                    && let Some(glyph) = rule.glyph
                {
                    render.fill(&rule.style, p.local, glyph)?;
                    render.frame_glyphs(p.local, self.glyph_arms(), EdgeRole::Track);
                }
                self.paint_glyphs(render, ctx, p.region.target, p.local, p.thumb_style())?;
            }
        }
        Ok(())
    }

    /// A held thumb keeps its drag feedback even on a marked edge.
    fn thumb_ink<'a>(
        &self,
        target: NodeId,
        track: Rect,
        style: Option<&'a str>,
    ) -> (&'a str, EdgeRole) {
        let held = matches!(self.drag, DragState::Held(drag)
            if drag.target == target && drag.track == track);
        if held {
            (self.active.unwrap_or(self.thumb.0), EdgeRole::HeldThumb)
        } else {
            (style.unwrap_or(self.thumb.0), EdgeRole::Thumb)
        }
    }

    /// Keep the thumb solid even when its foreground comes from the last
    /// overlapping mark. Work is bounded by the visible interval.
    fn paint_edge(
        &self,
        render: &mut Render,
        ctx: &dyn ViewContext,
        p: &Projection,
        outline: Outline,
    ) -> Result<()> {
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
        let side = p.focused_thumb.as_ref().map_or(side, |(side, _)| *side);
        if let Some(rule) = &p.rule {
            render.edge(
                outline,
                side,
                start..start.saturating_add(region.len),
                EdgeStroke {
                    style: &rule.style,
                    width: rule.width,
                    pattern: rule.pattern,
                    role: EdgeRole::Track,
                },
            );
        }
        let (thumb_style, thumb_role) = self.thumb_ink(region.target, p.local, p.thumb_style());
        let steps = region.thumb_steps();
        let pitch = region.thumb_pitch;
        for cell in 0..region.len {
            let at = start.saturating_add(cell);
            let from = steps.start.saturating_sub(cell * pitch).min(pitch);
            let to = steps.end.saturating_sub(cell * pitch).min(pitch);
            let mark = marks[cell as usize];
            if let Some(style) = mark
                && (from != 0 || to != pitch)
            {
                render.edge(
                    outline,
                    side,
                    at..at + 1,
                    EdgeStroke {
                        style,
                        width: 40,
                        role: EdgeRole::Mark,
                        pattern: Pattern::Solid,
                    },
                );
            }
            if from < to {
                let ink = EdgeStroke {
                    style: mark.unwrap_or(thumb_style),
                    width: 128,
                    role: thumb_role,
                    pattern: Pattern::Solid,
                };
                let cut = |pos| scale(pos, pitch, 256) as u16;
                render.edge_span(outline, side, at..at + 1, ink, cut(from)..cut(to));
            }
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
            self.paint_glyphs(render, ctx, target, track, None)?;
        }
        Ok(())
    }

    /// Draw one glyph track with the same thumb colors as a native edge.
    fn paint_glyphs(
        &self,
        render: &mut Render,
        ctx: &dyn ViewContext,
        target: NodeId,
        track: Rect,
        style: Option<&str>,
    ) -> Result<()> {
        let Some(view) = ctx.view_of(target) else {
            return Ok(());
        };
        let Some((before, thumb, after)) = self.parts(&view, track) else {
            return Ok(());
        };
        if let Some((style, glyph)) = self.track {
            render.fill(style, before, glyph)?;
            render.fill(style, after, glyph)?;
            render.frame_glyphs(before, self.glyph_arms(), EdgeRole::Track);
            render.frame_glyphs(after, self.glyph_arms(), EdgeRole::Track);
        }
        let (style, role) = self.thumb_ink(target, track, style);
        render.fill(style, thumb, self.thumb.1)?;
        self.render_marks(render, ctx, target, &view, track, thumb)?;
        render.frame_glyphs(thumb, self.glyph_arms(), role);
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
                render.frame_glyphs(cell, self.glyph_arms(), EdgeRole::Mark);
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

    /// Accept only the track selected by routing.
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
                let pos = hit.position * hit.track.thumb_pitch
                    + event.track_step(self.axis, hit.track.thumb_pitch);
                return self.press_target(ctx, hit.track.target, track, pos, Some(hit.track));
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
                let pointer = view.viewport_to_outer(event.location);
                self.drag_to(ctx, drag, pointer, event)?;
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
        self.press_target(ctx, target, track, position, None)
    }

    /// Start a drag at the routed position without repeating the hit test.
    fn press_target(
        &mut self,
        ctx: &mut dyn Context,
        target: NodeId,
        track: Rect,
        position: u32,
        region: Option<ScrollTrack>,
    ) -> Result<EventOutcome> {
        let Some(view) = ctx.view_of(target) else {
            return Ok(EventOutcome::Ignore);
        };
        let Some((_, thumb, _)) = self.parts(&view, track) else {
            return Ok(EventOutcome::Ignore);
        };
        let (pitch, thumb_start, thumb_len) = if let Some(region) = region {
            let steps = region.thumb_steps();
            (region.thumb_pitch, steps.start, steps.end - steps.start)
        } else {
            let (_, start, len) = self.along(track.tl, track, thumb);
            (1, start, len)
        };
        // A thumb that fills its track cannot travel, and a node that already
        // holds capture is running another drag.
        if thumb_len >= self.length(track) * pitch || ctx.has_mouse_capture() {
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
        let drag = Drag {
            target,
            track,
            grip,
            pitch,
            length: thumb_len,
        };
        self.drag = DragState::Held(drag);
        if !on_thumb {
            let start = i64::from(position) - i64::from(grip);
            self.scroll(ctx, drag, &view, thumb, start)?;
        }
        Ok(EventOutcome::Handle)
    }

    /// Move a held thumb under the pointer, against the node's current range.
    fn drag_to(
        &self,
        ctx: &mut dyn Context,
        drag: Drag,
        pointer: PointI32,
        event: &mouse::MouseEvent,
    ) -> Result<()> {
        let Some(view) = ctx.view_of(drag.target) else {
            return Ok(());
        };
        let Some((_, thumb, _)) = self.parts(&view, drag.track) else {
            return Ok(());
        };
        let (at, start) = match self.axis {
            ScrollAxis::Vertical => (pointer.y, drag.track.tl.y),
            ScrollAxis::Horizontal => (pointer.x, drag.track.tl.x),
        };
        // A pixel just before the track belongs to the previous cell, even at
        // the screen edge.
        let position = (i64::from(at) - i64::from(start)) * i64::from(drag.pitch)
            + i64::from(event.track_step(self.axis, drag.pitch));
        self.scroll(ctx, drag, &view, thumb, position - i64::from(drag.grip))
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

    /// Scroll so that the thumb, now at `thumb`, starts at `thumb_start` steps
    /// from the start of its track, which can be before it.
    ///
    /// Invert the same travel used for painting. A motionless pointer
    /// preserves the exact offset even when several offsets share a step.
    fn scroll(
        &self,
        ctx: &mut dyn Context,
        drag: Drag,
        view: &View,
        thumb: Rect,
        thumb_start: i64,
    ) -> Result<()> {
        let mut offset = view.scroll;
        let (at, canvas, visible) = match self.axis {
            ScrollAxis::Vertical => (&mut offset.y, view.canvas.h, view.content.h),
            ScrollAxis::Horizontal => (&mut offset.x, view.canvas.w, view.content.w),
        };
        let len = self.length(drag.track);
        let travel = len * drag.pitch - drag.length;
        let range = canvas.saturating_sub(visible);
        let (_, cell, thumb_len) = self.along(thumb.tl, drag.track, thumb);
        let painted = if drag.pitch == 1 {
            cell
        } else {
            scale(*at, range, travel)
        };
        if thumb_start == i64::from(painted) {
            return Ok(());
        }
        let thumb_start = u32::try_from(thumb_start.max(0)).unwrap_or(u32::MAX);
        *at = if drag.pitch == 1 {
            offset_for_thumb_start(thumb_start, len, thumb_len, canvas, visible)
        } else {
            scale(thumb_start, travel, range)
        };
        ctx.scroll_node(drag.target, ScrollOp::To(offset))?;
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
