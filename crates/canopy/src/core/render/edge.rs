//! Declarative half-cell strokes. Sampling and clipping happen in canvas
//! coordinates, before the compositor sees any physical cells.

use std::{array, ops::Range};

use itty_protocol::{Layer, Placement, Stroke, Style as LineStyle};

use super::Render;
use crate::{
    core::termbuf::MotionStyle,
    error::Result,
    geom::{Point, Rect},
    style::{AttrSet, Color, Paint},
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

/// Ink for a canvas edge. Colors come from the foreground of the style
/// resolved at each supporting cell, independently of text rendition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EdgeStroke<'a> {
    /// Theme path.
    pub style: &'a str,
    /// Thickness in 1/256 of the cell width, clamped to 1 through 64.
    pub width: u8,
    /// Line texture.
    pub pattern: Pattern,
    /// Shared-edge priority, clamped to 15.
    pub priority: u8,
    /// Place the stroke inside its gutter, even on a shared divider.
    pub gutter: bool,
}

/// A declaration in the current render pass. Keep the same token for the
/// sides and controls of a box, so its free corner joints can be identified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outline {
    /// Unclipped bounds in the enclosing canvas.
    rect: Rect,
    /// Slot in this pass's table of corner samples.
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
    /// Start an outline before filling the box. The four optional radii in
    /// 1/256 of a cell width run clockwise from top left. Each corner samples
    /// its own background now, while even a wide continuation is still present.
    pub fn outline(&mut self, rect: Rect, radii: [Option<u16>; 4]) -> Outline {
        let corners = array::from_fn(|i| {
            let radius = radii[i]?.clamp(1, 256);
            if rect.is_empty() {
                return None;
            }
            let mut p = rect.tl;
            if matches!(i, 1 | 2) {
                p.x = p.x.checked_add(rect.w - 1)?;
            }
            if matches!(i, 2 | 3) {
                p.y = p.y.checked_add(rect.h - 1)?;
            }
            self.clip
                .contains_point(p)
                .then(|| (p.translate(self.origin.x, self.origin.y), radius))
        });
        Outline {
            rect,
            slot: self.buf.sample_outline(corners),
        }
    }

    /// Start a frame whose rules have dedicated cells. Sample the visible
    /// perimeter before painting its background. `clearance` measures the
    /// gap to the inner edge of the stroke in 1/256 of a column on both axes.
    /// Set the left and right flags in `shared` where two pane rectangles
    /// overlap by one divider column. Sample all panes before filling any.
    pub fn frame_outline(
        &mut self,
        rect: Rect,
        radii: [Option<u16>; 4],
        clearance: u16,
        shared: [bool; 2],
    ) -> Outline {
        let outline = self.outline(rect, radii);
        let (clip, origin) = (self.clip, self.origin);
        let sides = [Side::Top, Side::Right, Side::Bottom, Side::Left];
        let points = sides.into_iter().flat_map(|side| {
            side.cells(rect, clip, 0..u32::MAX).map(move |point| {
                let east = if shared[0] && point.x == rect.tl.x {
                    Some(true)
                } else if shared[1] && point.x == rect.right() - 1 {
                    Some(false)
                } else {
                    None
                };
                (point.translate(origin.x, origin.y), east)
            })
        });
        self.buf
            .reserve_frame(outline.slot, clearance, shared.contains(&true), points);
        outline
    }

    /// Claim the edge over a half-open interval of canvas columns (top or
    /// bottom) or rows (left or right). Spans use the same origin as the box.
    pub fn edge(&mut self, outline: Outline, side: Side, span: Range<u32>, stroke: EdgeStroke<'_>) {
        self.paint_edge(outline, side, span, None, stroke);
    }

    /// Claim only the leading or trailing half of one supporting cell.
    /// The second half is on the right or bottom.
    pub fn edge_half(
        &mut self,
        outline: Outline,
        side: Side,
        cell: u32,
        second: bool,
        stroke: EdgeStroke<'_>,
    ) {
        self.paint_edge(
            outline,
            side,
            cell..cell.saturating_add(1),
            Some(second),
            stroke,
        );
    }

    /// Leave a gap in a shared divider, even if the opposite side has ink.
    /// This permits monochrome controls to vary a line without pattern support.
    pub fn mask_edge_half(&mut self, outline: Outline, side: Side, cell: u32, second: bool) {
        for p in side.cells(outline.rect, self.clip, cell..cell.saturating_add(1)) {
            self.buf.mask_edge(
                outline.slot,
                p.translate(self.origin.x, self.origin.y),
                2 * side as usize + usize::from(second),
            );
        }
    }

    /// Resolve the foreground at each visible cell of the original outline.
    fn paint_edge(
        &mut self,
        outline: Outline,
        side: Side,
        span: Range<u32>,
        second: Option<bool>,
        ink: EdgeStroke<'_>,
    ) {
        let fg = self.resolve_style(ink.style).fg;
        let moves = self
            .frame
            .as_ref()
            .map_or_else(|| fg.moves(), |frame| fg.show(&frame.clocks));
        let style = match ink.pattern {
            Pattern::Solid => LineStyle::Solid,
            Pattern::Double => LineStyle::Double,
            Pattern::Dashed => LineStyle::Dashed,
            Pattern::Dotted => LineStyle::Dotted,
        };
        for point in side.cells(outline.rect, self.clip, span) {
            let stroke = Stroke {
                width: ink.width.clamp(1, 64),
                color: fg.resolve(outline.rect, point).border_color(),
                placement: Placement::Centered,
                layer: Layer::Below,
                style,
                priority: ink.priority.min(15),
                offset: 0,
            };
            let location = point.translate(self.origin.x, self.origin.y);
            for half in [false, true] {
                if second.is_some_and(|only| only != half) {
                    continue;
                }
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
                    location,
                    2 * side as usize + usize::from(half),
                    stroke,
                    ink.gutter,
                    motion,
                );
            }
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
