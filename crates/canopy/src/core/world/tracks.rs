//! Scrollbar hit testing against settled views. This traversal runs before
//! dispatch and for inspection. It never needs a previously painted frame.

use std::cmp::Ordering;

use super::{Core, WidgetOperation};
use crate::{
    NodeId,
    core::context::CoreViewContext,
    error::Result,
    geom::{Point, Rect},
    input::mouse::{self, MouseEvent, ScrollTrack, TrackHit},
    layout::ScrollAxis,
};

/// Perpendicular distance in half pixels divided by the cell pitch.
#[derive(Clone, Copy)]
struct Distance(i64, i64);

impl Distance {
    /// Compare in cell units so the taller dimension has no advantage.
    fn compare(self, other: Self) -> Ordering {
        (self.0 * other.1).cmp(&(other.0 * self.1))
    }
}

impl ScrollTrack {
    /// Half-open range of half cells supported by this rectangle. A gutter
    /// takes its whole cell. A precise control sits on its far edge.
    fn overlap(&self, rect: Rect) -> Option<(u32, u32)> {
        let (low, high, start, end) = match self.axis {
            ScrollAxis::Vertical => (rect.tl.x, rect.right(), rect.tl.y, rect.bottom()),
            ScrollAxis::Horizontal => (rect.tl.y, rect.bottom(), rect.tl.x, rect.right()),
        };
        if !(low < self.edge && self.edge <= high) {
            return None;
        }
        let start = self.exposed_start.max(start.saturating_mul(2));
        let end = self.exposed_end.min(end.saturating_mul(2));
        (start < end).then_some((start, end))
    }

    /// Clip the exposed interval without moving the logical thumb.
    fn clipped(mut self, clip: Rect) -> Option<Self> {
        (self.exposed_start, self.exposed_end) = self.overlap(clip)?;
        Some(self)
    }

    /// The thumb moves during a drag. The geometry and the target must stay.
    fn continues(self, held: Self) -> bool {
        self == Self {
            thumb_start: self.thumb_start,
            ..held
        }
    }

    /// Return the distance and cell along a track under a press or wheel.
    fn at(self, event: MouseEvent) -> Option<(Distance, TrackHit)> {
        let p = Point::try_from(event.location).ok()?;
        let (x, y, w, h) = match event.offset {
            Some(o) if o.x < o.width && o.y < o.height => (o.x, o.y, o.width, o.height),
            Some(_) => return None,
            // A single pixel per cell puts synthetic reports at its center.
            None => (0, 0, 1, 1),
        };
        let (across, along, sub, pitch, second) = match self.axis {
            ScrollAxis::Vertical => (p.x, p.y, x, w, u32::from(y) * 2 + 1 >= h.into()),
            ScrollAxis::Horizontal => (p.y, p.x, y, h, u32::from(x) * 2 + 1 >= w.into()),
        };
        let half = along.checked_mul(2)?.checked_add(second.into())?;
        if !(self.exposed_start..self.exposed_end).contains(&half) {
            return None;
        }
        let position = along.checked_sub(self.start)?;
        if position >= self.len
            || (self.thumb_only
                && event.action == mouse::Action::Down
                && !(self.thumb_start..self.thumb_start.saturating_add(self.thumb_len))
                    .contains(&along))
        {
            return None;
        }
        let distance = if let Some(gutter) = self.gutter {
            if !gutter.contains_point(p) {
                return None;
            }
            Distance(0, 1)
        } else {
            let pitch = i64::from(pitch);
            let pixels = (i64::from(across) - i64::from(self.edge)) * pitch + i64::from(sub);
            let half_pixels = (2 * pixels + 1).abs();
            if 2 * half_pixels > pitch {
                return None;
            }
            Distance(half_pixels, pitch)
        };
        Some((
            distance,
            TrackHit {
                track: self,
                position,
            },
        ))
    }
}

impl Core {
    /// Visible scrollbar fragments in paint order. A sibling may hide a
    /// stretch of the track. Descendants preserve their ancestor's frame.
    pub(crate) fn scroll_tracks(&self) -> Result<Vec<ScrollTrack>> {
        let mut tracks = Vec::new();
        let outer = self.nodes[self.root].view.outer;
        self.collect_tracks(self.root, Rect::new(0, 0, outer.w, outer.h), &mut tracks)?;
        Ok(tracks)
    }

    /// Visit a subtree with the same clips and sibling order as painting.
    fn collect_tracks(&self, id: NodeId, clip: Rect, tracks: &mut Vec<ScrollTrack>) -> Result<()> {
        let node = self.nodes.require(id)?;
        if node.hidden {
            return Ok(());
        }
        let Some(outer) = node
            .view
            .outer
            .intersect_rect(clip)
            .filter(|r| !r.is_empty())
        else {
            return Ok(());
        };
        let ctx = CoreViewContext::new(self, id);
        self.with_widget(
            id,
            WidgetOperation::access("scroll tracks"),
            |widget, core| -> Result<()> {
                if !tracks.is_empty() && widget.accept_pointer(&ctx) {
                    for i in (0..tracks.len()).rev() {
                        let track = tracks[i];
                        let Some((start, end)) = track.overlap(outer) else {
                            continue;
                        };
                        if core.is_ancestor_or_self(track.owner, id) {
                            continue;
                        }
                        if start > track.exposed_start {
                            tracks[i].exposed_end = start;
                            if end < track.exposed_end {
                                tracks.insert(
                                    i + 1,
                                    ScrollTrack {
                                        exposed_start: end,
                                        ..track
                                    },
                                );
                            }
                        } else if end < track.exposed_end {
                            tracks[i].exposed_start = end;
                        } else {
                            tracks.remove(i);
                        }
                    }
                }
                if widget.owns_scrollbars() {
                    for track in widget.scroll_tracks(&ctx)? {
                        if track.owner == id
                            && super::focus::is_shown(self, track.target)
                            && self.is_ancestor_or_self(id, track.target)
                            && let Some(track) = track.clipped(outer)
                        {
                            tracks.push(track);
                        }
                    }
                }
                Ok(())
            },
        )??;
        if let Some(content) = node.view.content.intersect_rect(outer) {
            for &child in self.paint_order(id).iter() {
                self.collect_tracks(child, content, tracks)?;
            }
        }
        Ok(())
    }

    /// Resolve in topmost-first order, breaking ties at intersections by
    /// distance in cell units and then in favor of the vertical track.
    pub(crate) fn track_at(&self, event: MouseEvent) -> Result<Option<TrackHit>> {
        if !(event.action == mouse::Action::Down && event.button == mouse::Button::Left
            || event.action.scroll_delta().is_some())
        {
            return Ok(None);
        }
        Ok(self
            .scroll_tracks()?
            .into_iter()
            .rev()
            .filter(|track| self.modal_admits(track.owner))
            .filter_map(|track| track.at(event))
            .min_by(|(a, left), (b, right)| {
                a.compare(*b).then_with(|| {
                    (left.track.axis == ScrollAxis::Horizontal)
                        .cmp(&(right.track.axis == ScrollAxis::Horizontal))
                })
            })
            .map(|(_, hit)| hit))
    }

    /// Revoke only capture held by a scrollbar. This target-free transition
    /// cannot fail admission, including while the tree is being edited.
    pub(crate) fn cancel_track_capture(&mut self) {
        if let Some(track) = self.captured_track.take()
            && self.mouse_capture == Some(track.owner)
        {
            self.mouse_capture = None;
            self.invalidate(crate::Invalidation::Semantics);
        }
    }

    /// Stop a scrollbar gesture if layout changed or its target disappeared.
    pub(crate) fn validate_track_capture(&mut self) -> Result<()> {
        if let Some(held) = self.captured_track
            && self.mouse_capture == Some(held.owner)
            && !self
                .scroll_tracks()?
                .into_iter()
                .any(|track| track.continues(held))
        {
            self.clear_mouse_capture()?;
        }
        Ok(())
    }
}
