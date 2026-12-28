//! Frame grounds and rules. Sampling and clipping happen in canvas
//! coordinates, before the compositor sees any physical cells.

use std::ops::Range;

use itty_protocol::Arms;

use super::Render;
use crate::{
    NodeId,
    core::{termbuf::MotionStyle, text},
    error::Result,
    geom::{Line, Point, Rect},
    layout::FrameMode,
    style::{AttrSet, Color, Paint, ResolvedStyle},
};

/// A side of an outline. Segment order follows the border protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    /// Upper edge.
    Top,
    /// Right edge.
    Right,
    /// Lower edge.
    Bottom,
    /// Left edge.
    Left,
}

/// Line texture for an outline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Pattern {
    /// Continuous stroke.
    Solid,
    /// Two parallel lines.
    Double,
    /// A dash in each half cell.
    Dashed,
    /// A dot in each half cell.
    Dotted,
}

/// The role of a stroke on a frame or a scroll track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, crate::ScriptEnum)]
pub enum EdgeRole {
    /// Ordinary side of a box.
    Frame,
    /// Active track, including tracks on an ordinary side.
    Track,
    /// Marker along the track.
    Mark,
    /// Scroll thumb.
    Thumb,
    /// Thumb held by a pointer.
    HeldThumb,
}

/// Ink for a canvas edge. Colors come from the foreground of the style
/// resolved at each supporting cell, independently of text rendition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EdgeStroke<'a> {
    /// Theme path.
    pub style: &'a str,
    /// Thickness in 1/256 of the cell width, clamped to 1–128, or 1–64 without
    /// wide junctions.
    pub width: u8,
    /// Line texture.
    pub pattern: Pattern,
    /// Ownership and interaction state of this stroke.
    pub role: EdgeRole,
}

/// A declaration in the current render pass. Keep the same token for the
/// sides and controls of a box, so its free corner joints can be identified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outline {
    /// Unclipped bounds in the enclosing canvas.
    rect: Rect,
    /// Slot in the current pass's frame table.
    slot: usize,
}

impl Side {
    /// Intersection of the original edge with the visible rectangle. A cut
    /// through the box never creates a new side at the clip boundary.
    fn cells(self, rect: Rect, clip: Rect, span: Range<u32>) -> impl Iterator<Item = Point> {
        let vertical = matches!(self, Self::Left | Self::Right);
        let (along, end, across) = if vertical {
            (
                rect.tl.y.max(clip.tl.y),
                rect.bottom().min(clip.bottom()),
                rect.tl.x,
            )
        } else {
            (
                rect.tl.x.max(clip.tl.x),
                rect.right().min(clip.right()),
                rect.tl.y,
            )
        };
        let fixed = match self {
            Self::Right => rect.tl.x.checked_add(rect.w.saturating_sub(1)),
            Self::Bottom => rect.tl.y.checked_add(rect.h.saturating_sub(1)),
            _ => Some(across),
        };
        let interval = span.start.max(along)..span.end.min(end);
        interval.filter_map(move |at| {
            let fixed = fixed?;
            let p = if vertical {
                Point::new(fixed, at)
            } else {
                Point::new(at, fixed)
            };
            (!rect.is_empty() && clip.contains_point(p)).then_some(p)
        })
    }
}

impl Render<'_> {
    /// Mark the local frame choice before painting a panel. The trace
    /// keeps the uncovered content separately from the published cell.
    pub fn frame_panel(&mut self, bounds: Rect, mode: FrameMode) {
        if self.buf.observations().is_some()
            && let Some(visible) = bounds.intersect(self.clip)
        {
            self.buf
                .observe_panel(visible.translate(self.origin.x, self.origin.y), mode);
        }
    }

    /// Associate a pane with its native outline for ownership diagnostics.
    pub fn frame_target(&mut self, outline: Outline, target: NodeId) {
        if self.buf.observations().is_some()
            && let Some(visible) = outline.rect.intersect(self.clip)
        {
            self.buf.observe_target(
                outline.slot,
                visible.translate(self.origin.x, self.origin.y),
                target,
            );
        }
    }

    /// Identify a painted glyph strip with its directions. This keeps box
    /// drawing separate from ordinary text.
    pub fn frame_glyphs(&mut self, rect: Rect, arms: Arms, role: EdgeRole) {
        if let Some(visible) = rect.intersect(self.clip) {
            self.buf
                .frame_glyphs(visible.translate(self.origin.x, self.origin.y), arms, role);
        }
    }

    /// Identify a painted T junction with a horizontal bar. Pass the
    /// frame's straight glyph so an adjacent title can remove only the
    /// stem, preserving the bar's original ink.
    pub fn frame_tee(&mut self, at: Point, arms: Arms, horizontal: char) -> Result<()> {
        if self.clip.contains_point(at) {
            self.buf
                .frame_tee(at.translate(self.origin.x, self.origin.y), arms, horizontal)?;
        }
        Ok(())
    }

    /// Record a fitted title and the tab that interrupts its rule, if any.
    pub fn frame_caption(
        &mut self,
        text: Rect,
        tab: Option<Rect>,
        requested: &str,
        effective: &str,
    ) {
        if self.buf.observations().is_none() {
            return;
        }
        let clip = |r: Rect| {
            r.intersect(self.clip)
                .map(|v| v.translate(self.origin.x, self.origin.y))
        };
        self.buf.observe_caption(
            clip(text).unwrap_or_default(),
            tab.and_then(clip),
            requested,
            effective,
        );
    }

    /// Start a frame in dedicated cells. Radii run clockwise from top left.
    /// Radii and inner clearance use 1/256 of a column on both axes. Indicate
    /// which of the left and right edges share a divider column with a peer.
    pub fn frame_outline(
        &mut self,
        rect: Rect,
        radii: [Option<u16>; 4],
        clearance: u16,
        shared: [bool; 2],
    ) -> Outline {
        let slot = self.buf.start_frame(radii, clearance, shared);
        Outline { rect, slot }
    }

    /// Center this outline's top band in its supporting row. Apply to
    /// every pane of a row with an inline title, including untitled panes.
    pub fn center_top(&mut self, outline: Outline) {
        self.buf.center_top(outline.slot);
    }

    /// Write one opaque inline caption, including both spaces, and keep
    /// perpendicular stems clear of its entire fitted span. A background
    /// from a non-root title rule takes precedence over the panel's fill.
    /// Without either, preserve the ground at each underlying column.
    pub fn frame_title(
        &mut self,
        style: &str,
        line: Line,
        text: &str,
        outer: Rect,
        fill: Option<&str>,
    ) -> Result<()> {
        let rect = line.rect();
        let Some(visible) = rect.intersect(self.clip) else {
            return Ok(());
        };
        let origin = self.origin;
        let Some(area) = self
            .buf
            .rect()
            .intersect(visible.translate(origin.x, origin.y))
        else {
            return Ok(());
        };
        let span = Line {
            tl: area.tl,
            w: area.w,
        };
        let skip = visible.tl.x.saturating_sub(line.tl.x);
        let (shown, _) = text::slice_by_columns(text, skip as usize, span.w as usize);
        let (base, explicit) = self.style.get_with_background_source(self.stylemap, style);
        let ink = self.apply_effects(base);
        let fill = if explicit {
            Some((ink.bg, rect))
        } else {
            fill.map(|path| (self.resolve_style(path).bg, outer))
        };

        // Capture only unfilled tabs. Writing one column of an old wide
        // grapheme would otherwise destroy its partner's ground.
        let inherited = if fill.is_none() {
            self.buf.title_grounds(span)
        } else {
            Vec::new()
        };
        let ground_at = |p: Point| {
            if let Some((bg, canvas)) = &fill {
                (bg.resolve(*canvas, p.translate(-origin.x, -origin.y)), None)
            } else {
                let (bg, motion) = &inherited[(p.x - area.tl.x) as usize];
                (*bg, motion.as_ref())
            }
        };
        self.buf.text_with(span, &shown, |p| {
            let point = p.translate(-origin.x, -origin.y);
            ResolvedStyle::new(ink.fg.resolve(rect, point), ground_at(p).0, ink.attrs)
        })?;
        let moving_fg = self.paint_moves(&ink.fg);
        let moving_fill = fill.as_ref().filter(|(bg, _)| self.paint_moves(bg));
        if moving_fg || moving_fill.is_some() || !inherited.is_empty() {
            for x in area.tl.x..area.right() {
                let at = Point::new(x, area.tl.y);
                let point = at.translate(-origin.x, -origin.y);
                let (bg, inherited_motion) = ground_at(at);
                if !moving_fg && moving_fill.is_none() && inherited_motion.is_none() {
                    continue;
                }
                self.buf.set_motion(Rect::new(x, at.y, 1, 1), |_| {
                    let ground = moving_fill
                        .map(|(paint, canvas)| MotionStyle::Paint {
                            fg: Paint::Solid(Color::Black),
                            bg: paint.clone(),
                            attrs: AttrSet::default(),
                            rect: *canvas,
                            point,
                            coverage: None,
                        })
                        .or_else(|| inherited_motion.cloned());
                    if let Some(ground) = ground {
                        MotionStyle::Title {
                            fg: ink.fg.clone(),
                            attrs: ink.attrs,
                            rect,
                            point,
                            ground: Box::new(ground),
                        }
                    } else {
                        MotionStyle::Paint {
                            fg: ink.fg.clone(),
                            bg: Paint::Solid(bg),
                            attrs: ink.attrs,
                            rect,
                            point,
                            coverage: None,
                        }
                    }
                });
            }
        }
        self.buf.title_span(span.rect());
        Ok(())
    }

    /// Declare the top, right, bottom and left strips that layout reserved,
    /// including tracks. An absent fill inherits the underlying ground.
    /// Declare all panes before painting their interiors. Only the interior
    /// receives ordinary writes. The rim remains pending until composition.
    pub fn frame_ground(
        &mut self,
        outline: Outline,
        sides: [bool; 4],
        fill: Option<&str>,
        focused: bool,
    ) {
        let rect = outline.rect;
        let paint = fill.map(|path| self.resolve_style(path));
        let moves = paint
            .as_ref()
            .is_some_and(|style| self.paint_moves(&style.bg));
        let shared = self.buf.focus_frame(outline.slot, focused);
        for side in [Side::Top, Side::Right, Side::Bottom, Side::Left] {
            if !sides[side as usize] {
                continue;
            }
            for point in side.cells(rect, self.clip, 0..u32::MAX) {
                let east = if shared[0] && point.x == rect.tl.x {
                    Some(true)
                } else if shared[1] && point.x == rect.right() - 1 {
                    Some(false)
                } else {
                    None
                };
                let ground = paint.as_ref().map(|style| {
                    let motion = moves.then(|| {
                        Box::new(MotionStyle::Paint {
                            fg: style.fg.clone(),
                            bg: style.bg.clone(),
                            attrs: AttrSet::default(),
                            rect,
                            point,
                            coverage: None,
                        })
                    });
                    (style.resolve_at(rect, point), motion)
                });
                let at = point.translate(self.origin.x, self.origin.y);
                self.buf.reserve_cell(outline.slot, at, east, ground);
            }
        }
    }

    /// Bind the paint's clock when it becomes visible.
    fn paint_moves(&self, paint: &Paint) -> bool {
        self.frame
            .as_ref()
            .map_or_else(|| paint.moves(), |frame| paint.show(&frame.clocks))
    }

    /// Declare the stroke over an interval of columns (top or bottom) or
    /// rows (left or right). Clip in the original frame's coordinates.
    pub fn edge(&mut self, outline: Outline, side: Side, span: Range<u32>, stroke: EdgeStroke<'_>) {
        self.edge_span(outline, side, span, stroke, 0..256);
    }

    /// Cover part of each supporting cell with a thumb. The interval runs
    /// from the top or left in 256ths of a cell. Keep the track elsewhere.
    pub fn edge_span(
        &mut self,
        outline: Outline,
        side: Side,
        span: Range<u32>,
        stroke: EdgeStroke<'_>,
        portion: Range<u16>,
    ) {
        if portion.is_empty() || portion.end > 256 {
            return;
        }
        self.buf.observe_clip(side, |screen| {
            let p = screen.translate(-self.origin.x, -self.origin.y);
            !self.clip.contains_point(p)
                && p.translate(self.origin.x, self.origin.y) == screen
                && side
                    .cells(outline.rect, Rect::new(p.x, p.y, 1, 1), span.clone())
                    .next()
                    .is_some()
        });
        let fg = self.resolve_style(stroke.style).fg;
        let moves = self.paint_moves(&fg);
        for point in side.cells(outline.rect, self.clip, span) {
            let at = point.translate(self.origin.x, self.origin.y);
            let motion = moves.then(|| {
                Box::new(MotionStyle::Paint {
                    fg: fg.clone(),
                    bg: Paint::Solid(Color::Black),
                    attrs: AttrSet::default(),
                    rect: outline.rect,
                    point,
                    coverage: None,
                })
            });
            self.buf.claim_edge(
                outline.slot,
                at,
                side,
                stroke,
                (fg.resolve(outline.rect, point), motion),
                portion.clone(),
            );
        }
    }

    /// Omit an edge at one cell, including its peer on a shared divider.
    pub fn mask_edge(&mut self, outline: Outline, side: Side, cell: u32) {
        for point in side.cells(outline.rect, self.clip, cell..cell.saturating_add(1)) {
            let at = point.translate(self.origin.x, self.origin.y);
            self.buf.mask_edge(outline.slot, at, side);
        }
    }

    /// Clear text and image placeholders while retaining each cell's
    /// inherited background. Suitable for empty captions and gutters.
    pub fn blank(&mut self, rect: Rect) -> Result<()> {
        if let Some(visible) = self.clip.intersect(rect) {
            self.buf
                .blank(visible.translate(self.origin.x, self.origin.y))?;
        }
        Ok(())
    }
}
