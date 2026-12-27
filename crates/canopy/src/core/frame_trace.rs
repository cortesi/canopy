//! One requested sample of the intended frame. Terminal reception is a
//! separate observation made by a client such as the PTY test harness.

use std::sync::Arc;

use super::{canopy::FrameId, termbuf::CapturedJunction, wake::WakeSender};
use crate::{
    NodeId,
    error::{Error, Result},
    geom::{Point, Rect, Size},
    layout::FrameMode,
    render::{EdgeRole, SnappedBand},
    runtime::FrameSession,
};

/// Content of the ordinary cell, independent of any overlaid rule.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, crate::ScriptEnum)]
pub enum FrameContent {
    /// Empty cell or a single space.
    #[default]
    Blank,
    /// Base of a visible grapheme.
    Text,
    /// Second column of a wide grapheme.
    Continuation,
    /// Part of an inline icon.
    Icon,
    /// Live image or video tile.
    Picture,
    /// A widget explicitly painted this glyph as a frame or track.
    Glyph,
    /// The text of a fitted caption. Its clear ends remain blank.
    Caption,
}

/// The caption covering the sampled cell, in screen coordinates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameCaption {
    /// Requested placement, inline or separate.
    pub requested: String,
    /// Placement after fitting.
    pub effective: String,
    /// Fitted text without padding.
    pub text: Rect,
    /// Opaque tab including its clear ends, if it interrupts a rule.
    pub tab: Option<Rect>,
}

/// One adjacent sample for a magnified view of the same publication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameNeighbor {
    /// Zero-based physical cell.
    pub point: Point,
    /// Final ordinary cell contents.
    pub content: FrameContent,
    /// Text of the physical cell, empty for a continuation or a picture.
    pub text: String,
    /// Intended upper rule at rest, if any.
    pub rule: Option<CapturedJunction>,
}

/// Canopy's intent at one physical cell, frozen with its frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameCell {
    /// Number of the published snapshot.
    pub frame_id: FrameId,
    /// Physical cell, measured from the top left of the screen.
    pub point: Point,
    /// Session used to paint this frame.
    pub session: FrameSession,
    /// Effective local mode, including a widget's glyph fallback.
    pub mode: FrameMode,
    /// True when this widget uses glyphs in a native session.
    pub local_fallback: bool,
    /// Final native rule with connected fills and the text gap color.
    pub rule: Option<CapturedJunction>,
    /// Snapped band for the left and right arms.
    pub horizontal: Option<SnappedBand>,
    /// Snapped band for the up and down arms.
    pub vertical: Option<SnappedBand>,
    /// Requested inner clearance in 1/256 of a column.
    pub clearance: Option<u16>,
    /// Width of the exterior text gap in pixels, zero for no gap.
    pub gap: u16,
    /// Content present when the frame reserved its perimeter.
    pub under: FrameContent,
    /// Published ordinary cell content.
    pub content: FrameContent,
    /// Text of the physical cell.
    pub text: String,
    /// Owner of the panel at this position.
    pub panel: Option<NodeId>,
    /// Owner of the bar, including a straight horizontal stroke.
    pub bar: Option<NodeId>,
    /// Ink source on the bar.
    pub bar_role: Option<EdgeRole>,
    /// Owner of the stem, including a straight vertical stroke.
    pub stem: Option<NodeId>,
    /// A thumb or mark can supply the stem ink at a modal T.
    pub stem_role: Option<EdgeRole>,
    /// Target of a left press at the center of the cell.
    pub hit: Option<NodeId>,
    /// Reasons an edge was suppressed or cut.
    pub omissions: Vec<String>,
    /// Fitted title or label covering this position.
    pub caption: Option<FrameCaption>,
    /// Surrounding cells in row order, excluding the center and offscreen
    /// cells.
    pub neighbors: Vec<FrameNeighbor>,
}

/// A request belongs to a single publication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrameCellTrace {
    /// The requested paint has yet to publish successfully.
    Pending,
    /// The sample belongs to the current publication.
    Ready(Arc<FrameCell>),
    /// Replaced, invalidated or unknown request.
    Stale,
}

/// Only one request or completed publication is retained per runtime.
#[derive(Default)]
pub(crate) struct TraceState {
    /// Changes only when a new request is accepted.
    serial: u64,
    /// Point for the next successful paint.
    pending: Option<Point>,
    /// Optional detached copy for an inspector before its next update.
    recipient: Option<WakeSender<Arc<FrameCell>>>,
    /// Last published trace. Dropped on the next publication.
    ready: Option<Arc<FrameCell>>,
}

impl TraceState {
    /// Validate before replacing any earlier request.
    pub(crate) fn request(
        &mut self,
        point: Point,
        size: Size,
        recipient: Option<WakeSender<Arc<FrameCell>>>,
    ) -> Result<u64> {
        if !size.rect().contains_point(point) {
            return Err(Error::Invalid(format!(
                "frame cell ({}, {}) outside {} × {} screen",
                point.x, point.y, size.w, size.h
            )));
        }
        self.serial = self.serial.wrapping_add(1);
        self.pending = Some(point);
        self.ready = None;
        self.recipient = recipient;
        Ok(self.serial)
    }

    /// Invalidate an old result or a request addressed to a previous grid.
    pub(crate) fn resize(&mut self) {
        self.pending = None;
        self.ready = None;
        self.recipient = None;
    }

    /// Select the single cell to observe in the next normal paint.
    pub(crate) fn pending(&self) -> Option<Point> {
        self.pending
    }

    /// Commit after all fallible snapshot work has succeeded.
    pub(crate) fn publish(&mut self, sample: Option<FrameCell>) {
        self.pending = None;
        self.ready = sample.map(Arc::new);
        if let (Some(recipient), Some(sample)) = (self.recipient.take(), &self.ready) {
            // A detached inspector may have closed while painting.
            let _closed = recipient.try_send(Arc::clone(sample));
        }
    }

    /// Read without polling, laying out or painting.
    pub(crate) fn read(&self, request: u64, dirty: bool) -> FrameCellTrace {
        if request == self.serial {
            if self.pending.is_some() {
                return FrameCellTrace::Pending;
            }
            if !dirty && let Some(cell) = &self.ready {
                return FrameCellTrace::Ready(Arc::clone(cell));
            }
        }
        FrameCellTrace::Stale
    }
}
