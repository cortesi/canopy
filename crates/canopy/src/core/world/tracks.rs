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
    fn overlap(&self, rect: Rect, opposite: bool) -> Option<(u32, u32)> {
        let (low, high, start, end) = match self.axis {
            ScrollAxis::Vertical => (rect.tl.x, rect.right(), rect.tl.y, rect.bottom()),
            ScrollAxis::Horizontal => (rect.tl.y, rect.bottom(), rect.tl.x, rect.right()),
        };
        if !(low < self.edge && self.edge <= high || opposite && low == self.edge) {
            return None;
        }
        let start = self.exposed_start.max(start.saturating_mul(2));
        let end = self.exposed_end.min(end.saturating_mul(2));
        (start < end).then_some((start, end))
    }

    /// Clip the exposed interval without moving the logical thumb.
    fn clipped(mut self, clip: Rect) -> Option<Self> {
        (self.exposed_start, self.exposed_end) = self.overlap(clip, false)?;
        Some(self)
    }

    /// The thumb moves during a drag. The geometry and the target must stay.
    fn continues(self, held: Self) -> bool {
        self.thumb_steps().len() == held.thumb_steps().len()
            && self
                == Self {
                    thumb_start: self.thumb_start,
                    thumb_len: self.thumb_len,
                    thumb_lead: self.thumb_lead,
                    thumb_trail: self.thumb_trail,
                    ..held
                }
    }

    /// Return the distance and cell along a track under a press or wheel.
    fn at(self, event: MouseEvent) -> Option<(Distance, TrackHit)> {
        let point = Point::try_from(event.location).ok()?;
        let (x, y, w, h) = match event.offset {
            Some(o) if o.x < o.width && o.y < o.height => (o.x, o.y, o.width, o.height),
            Some(_) => return None,
            // A single pixel per cell puts synthetic reports at its center.
            None => (0, 0, 1, 1),
        };
        let (across, along, sub, pitch, second) = match self.axis {
            ScrollAxis::Vertical => (point.x, point.y, x, w, u32::from(y) * 2 + 1 >= h.into()),
            ScrollAxis::Horizontal => (point.y, point.x, y, h, u32::from(x) * 2 + 1 >= w.into()),
        };
        let half = along.checked_mul(2)?.checked_add(second.into())?;
        if !(self.exposed_start..self.exposed_end).contains(&half) {
            return None;
        }
        let position = along.checked_sub(self.start)?;
        if position >= self.len
            || (self.thumb_only
                && event.action == mouse::Action::Down
                && !self.thumb_steps().contains(
                    &position
                        .checked_mul(self.thumb_pitch)?
                        .checked_add(event.track_step(self.axis, self.thumb_pitch))?,
                ))
        {
            return None;
        }
        let distance = if let Some(gutter) = self.gutter {
            if !gutter.contains_point(point) {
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
                        // A modal is a separate surface even when nested under
                        // its owner. Its opaque perimeter masks the other side
                        // of the same physical edge too.
                        let modal = core.modal_region().is_some()
                            && core.modal_admits(id)
                            && !core.modal_admits(track.owner);
                        let Some((start, end)) = track.overlap(outer, modal) else {
                            continue;
                        };
                        if !modal && core.is_ancestor_or_self(track.owner, id) {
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
        Ok(nearest_hit(
            self.scroll_tracks()?
                .into_iter()
                .rev()
                .filter(|track| self.modal_admits(track.owner)),
            event,
        ))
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

/// Resolve crossings by distance, then axis. Otherwise the first track in
/// the supplied topmost-first order retains the hit.
fn nearest_hit(tracks: impl Iterator<Item = ScrollTrack>, event: MouseEvent) -> Option<TrackHit> {
    tracks
        .filter_map(|track| track.at(event))
        .min_by(|(a, left), (b, right)| {
            a.compare(*b).then_with(|| {
                (left.track.axis == ScrollAxis::Horizontal)
                    .cmp(&(right.track.axis == ScrollAxis::Horizontal))
            })
        })
        .map(|(_, hit)| hit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        geom::PointI32,
        input::{
            key,
            mouse::{Action, Button, CellOffset},
        },
    };

    fn vertical() -> ScrollTrack {
        let owner = Core::new().root;
        ScrollTrack {
            owner,
            target: owner,
            axis: ScrollAxis::Vertical,
            edge: 20,
            gutter: None,
            start: 1,
            len: 8,
            exposed_start: 2,
            exposed_end: 18,
            thumb_start: 2,
            thumb_len: 2,
            thumb_pitch: 1,
            thumb_lead: 0,
            thumb_trail: 0,
            thumb_only: false,
        }
    }

    fn press(x: u16, y: u16) -> MouseEvent {
        MouseEvent {
            action: Action::Down,
            button: Button::Left,
            modifiers: key::Empty,
            location: PointI32 { x: 19, y: 3 },
            offset: Some(CellOffset {
                x,
                y,
                width: 9,
                height: 18,
            }),
        }
    }

    #[test]
    fn every_pixel_of_a_gutter_cell_belongs_to_its_owner() {
        let track = ScrollTrack {
            gutter: Some(Rect::new(19, 1, 1, 8)),
            thumb_only: true,
            ..vertical()
        };
        for y in 0..18 {
            for x in 0..9 {
                let (_, hit) = track.at(press(x, y)).expect("gutter hit");
                assert_eq!(hit.position, 2);
            }
        }
        let mut adjacent = press(8, 0);
        adjacent.location.x = 20;
        assert!(track.at(adjacent).is_none());
        let mut past = press(8, 0);
        past.location.y = 4;
        assert!(
            track.at(past).is_none(),
            "a bare thumb leaves the rest alone"
        );
        past.action = Action::ScrollDown;
        assert!(track.at(past).is_some(), "wheel routes to the track target");
    }

    #[test]
    fn nearest_track_uses_cell_units_and_vertical_breaks_a_tie() {
        let vertical = vertical();
        let horizontal = ScrollTrack {
            axis: ScrollAxis::Horizontal,
            edge: 4,
            start: 18,
            len: 6,
            exposed_start: 36,
            exposed_end: 48,
            thumb_start: 19,
            ..vertical
        };
        let hit = |event| {
            nearest_hit([horizontal, vertical].into_iter(), event)
                .unwrap()
                .track
                .axis
        };
        // Half a pixel is closer across the taller dimension.
        assert_eq!(hit(press(8, 17)), ScrollAxis::Horizontal);
        assert_eq!(hit(press(8, 16)), ScrollAxis::Vertical);
        let mut tie = press(8, 8);
        tie.offset.as_mut().unwrap().height = 9;
        assert_eq!(hit(tie), ScrollAxis::Vertical);
    }
}
