//! Optional observations taken before the compositor drops its ownership
//! data. A normal frame allocates neither a cell sample nor an audit map.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

use itty_protocol::{Arms, Direction, Junction, Pitch};

use super::{CapturedJunction, TermBuf, border};
use crate::{
    NodeId,
    core::frame_session::REFERENCE_PITCH,
    geom::{Point, Rect},
    layout::FrameMode,
    render::{EdgeRole, PLACEHOLDER_CHAR, Side},
    runtime::{FrameCaption, FrameCell, FrameContent, FrameId, FrameNeighbor, FrameSession},
};

/// The selected cell's ownership, while painters and their claims still exist.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Sample {
    /// Physical coordinate.
    pub(super) point: Point,
    /// Row-major index in this buffer.
    pub(super) index: usize,
    /// Original content, before an opaque panel or tag painted over it.
    pub(super) under: Option<FrameContent>,
    /// The widget's choice of local mode.
    pub(super) mode: Option<FrameMode>,
    /// Pane targets indexed by outline slot.
    pub(super) targets: BTreeMap<usize, NodeId>,
    /// Supplied panel or widget.
    pub(super) panel: Option<NodeId>,
    /// Bar node and role.
    pub(super) bar: Option<(NodeId, EdgeRole)>,
    /// Stem node and role.
    pub(super) stem: Option<(NodeId, EdgeRole)>,
    /// Requested inside clearance.
    pub(super) clearance: Option<u16>,
    /// Omitted rules in paint order.
    pub(super) omissions: Vec<String>,
    /// Text or padding that covers the sample.
    pub(super) caption: Option<FrameCaption>,
}

/// Glyph ownership and final native cutouts, collected only on request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameObservations {
    /// Entire screen for an audit or a small neighborhood for one request.
    region: Rect,
    /// Preserve the sparse map on the published buffer for an audit.
    pub(super) audit: bool,
    /// Only a requested cell needs ownership details.
    pub(super) sample: Option<Sample>,
    /// Visible glyph arms in protocol mask order, keyed by physical index.
    pub(crate) glyphs: BTreeMap<usize, Arms>,
    /// Content preserved through a native overlay.
    pub(crate) overlay: BTreeMap<usize, FrameContent>,
    /// Text of visible captions, excluding the clear spaces.
    pub(super) captions: BTreeSet<usize>,
}

impl FrameObservations {
    /// Drop the role of the glyph in a cell.
    fn forget(&mut self, index: usize) {
        self.glyphs.remove(&index);
        self.captions.remove(&index);
    }

    /// A later opaque write takes the cell, including a blank.
    fn cover(&mut self, index: usize) {
        self.forget(index);
        if let Some(sample) = &mut self.sample
            && sample.index == index
        {
            sample.caption = None;
            sample.bar = None;
            sample.stem = None;
        }
    }
}

impl TermBuf {
    /// Request a compact trace, a whole-scene clearance audit, or both.
    pub(crate) fn observe_frames(&mut self, point: Option<Point>, audit: bool) {
        let sample = point.and_then(|point| {
            Some(Sample {
                point,
                index: self.idx(point)?,
                ..Default::default()
            })
        });
        let region = if audit {
            self.rect()
        } else if let Some(selected) = &sample {
            let p = selected.point;
            Rect::new(p.x.saturating_sub(1), p.y.saturating_sub(1), 3, 3)
                .intersect(self.rect())
                .unwrap_or_default()
        } else {
            return;
        };
        self.observations = Some(Box::new(FrameObservations {
            region,
            audit,
            sample,
            glyphs: BTreeMap::new(),
            overlay: BTreeMap::new(),
            captions: BTreeSet::new(),
        }));
    }

    /// Sparse roles for a requested clearance audit.
    pub(crate) fn observations(&self) -> Option<&FrameObservations> {
        self.observations.as_deref()
    }

    /// Forward writes to pending rules and forget covered glyph annotations.
    pub(super) fn cover(&mut self, range: Range<usize>) {
        if let Some(obs) = self.observations.as_mut() {
            for index in range.clone() {
                obs.cover(index);
            }
        }
        self.scene.cover(range);
    }

    /// Forget the roles of an erased glyph. Its writer owns only the columns
    /// that it paints, so a sample outside them keeps its owners.
    pub(super) fn invalidate(&mut self, range: Range<usize>) {
        if let Some(obs) = self.observations.as_mut() {
            for index in range.clone() {
                obs.forget(index);
            }
        }
        self.scene.invalidate(range);
    }

    /// Identify a single cell without guessing from a box-drawing codepoint.
    pub(crate) fn frame_content(&self, point: Point) -> Option<FrameContent> {
        let index = self.idx(point)?;
        let cell = &self.cells[index];
        if let Some(obs) = &self.observations {
            if obs.glyphs.contains_key(&index) {
                return Some(FrameContent::Glyph);
            }
            if obs.captions.contains(&index) {
                return Some(FrameContent::Caption);
            }
        }
        Some(if cell.continuation {
            FrameContent::Continuation
        } else if cell.ch == PLACEHOLDER_CHAR {
            if self.inline_icon_at(index) {
                FrameContent::Icon
            } else {
                FrameContent::Picture
            }
        } else if cell.is_empty() || (cell.ch == ' ' && cell.suffix.is_empty()) {
            FrameContent::Blank
        } else {
            FrameContent::Text
        })
    }

    /// All placeholders of an inline icon need text clearance.
    pub(super) fn inline_icon_at(&self, index: usize) -> bool {
        self.icon_text
            .range(..=index)
            .next_back()
            .is_some_and(|(&start, (cols, _))| index - start < *cols)
    }

    /// Save the backdrop at the instant a visible panel was declared.
    pub(crate) fn observe_panel(&mut self, bounds: Rect, mode: FrameMode) {
        let Some(point) = self
            .observations
            .as_ref()
            .and_then(|o| o.sample.as_ref())
            .map(|s| s.point)
            .filter(|p| bounds.contains_point(*p))
        else {
            return;
        };
        let under = self.frame_content(point);
        if let Some(sample) = self.observations.as_mut().and_then(|o| o.sample.as_mut()) {
            sample.panel = self.scene.node();
            sample.mode = Some(mode);
            sample.under = under;
        }
    }

    /// Associate a native frame with the pane that supplies its styles.
    pub(crate) fn observe_target(&mut self, slot: usize, bounds: Rect, target: NodeId) {
        if let Some(sample) = self.observations.as_mut().and_then(|o| o.sample.as_mut())
            && bounds.contains_point(sample.point)
        {
            sample.targets.insert(slot, target);
        }
    }

    /// A requested side may extend beyond the visible part of its canvas.
    pub(crate) fn observe_clip(&mut self, side: Side, clipped: impl FnOnce(Point) -> bool) {
        if let Some(sample) = self.observations.as_mut().and_then(|o| o.sample.as_mut())
            && clipped(sample.point)
        {
            let reason = match side {
                Side::Top => "clipped_top",
                Side::Right => "clipped_right",
                Side::Bottom => "clipped_bottom",
                Side::Left => "clipped_left",
            };
            sample.omissions.push(reason.into());
        }
    }

    /// Label glyphs only after a widget actually painted them.
    pub(crate) fn observe_glyphs(&mut self, rect: Rect, arms: Arms, role: EdgeRole) {
        let Some(obs) = &mut self.observations else {
            return;
        };
        let Some(visible) = obs.region.intersect(rect) else {
            return;
        };
        for y in visible.tl.y..visible.bottom() {
            for x in visible.tl.x..visible.right() {
                let index = y as usize * self.size.w as usize + x as usize;
                obs.glyphs.insert(index, arms);
            }
        }
        if let Some(sample) = &mut obs.sample
            && visible.contains_point(sample.point)
        {
            sample.mode = Some(FrameMode::Glyphs);
            let node = self.scene.node();
            sample.panel = node;
            sample.bar = node
                .filter(|_| arms.contains(Direction::Left) || arms.contains(Direction::Right))
                .map(|id| (id, role));
            sample.stem = node
                .filter(|_| arms.contains(Direction::Up) || arms.contains(Direction::Down))
                .map(|id| (id, role));
        }
    }

    /// A caption can be clipped, including through either of its clear cells.
    pub(crate) fn observe_caption(
        &mut self,
        text: Rect,
        tab: Option<Rect>,
        requested: &str,
        effective: &str,
    ) {
        let Some(obs) = &mut self.observations else {
            return;
        };
        if let Some(region) = obs.region.intersect(text) {
            for y in region.tl.y..region.bottom() {
                for x in region.tl.x..region.right() {
                    obs.captions
                        .insert(y as usize * self.size.w as usize + x as usize);
                }
            }
        }
        if let Some(sample) = &mut obs.sample
            && tab.unwrap_or(text).contains_point(sample.point)
        {
            sample.caption = Some(FrameCaption {
                requested: requested.into(),
                effective: effective.into(),
                text,
                tab,
            });
            sample.panel = self.scene.node();
            if tab.is_some() {
                sample.omissions.push("caption_tab".into());
            }
        }
    }

    /// Resolve the same canonical rule that the capture presents.
    fn neighbor(&self, point: Point) -> Option<FrameNeighbor> {
        let index = self.idx(point)?;
        let content = self.frame_content(point)?;
        let text = if self.cells[index].ch == PLACEHOLDER_CHAR {
            String::new()
        } else {
            self.cells[index].rendered_text()
        };
        let rule = self
            .borders
            .get(&index)
            .copied()
            .map(border::canonical)
            .map(CapturedJunction::from_rule);
        Some(FrameNeighbor {
            point,
            content,
            text,
            rule,
        })
    }

    /// Copy the cell and its eight immediate neighbors, discarding trace
    /// metadata before publishing the buffer to the backend.
    pub(crate) fn finish_trace(
        &mut self,
        frame_id: FrameId,
        session: FrameSession,
        hit: Option<NodeId>,
    ) -> Option<FrameCell> {
        let observations = self.observations.as_mut()?;
        let audit = observations.audit;
        let sample = observations.sample.take()?;
        let point = sample.point;
        let center = self.neighbor(point)?;
        let mut neighbors = Vec::with_capacity(8);
        for y in point.y.saturating_sub(1)..=point.y.saturating_add(1) {
            for x in point.x.saturating_sub(1)..=point.x.saturating_add(1) {
                let other = Point::new(x, y);
                if other != point
                    && let Some(cell) = self.neighbor(other)
                {
                    neighbors.push(cell);
                }
            }
        }
        if !audit {
            self.observations = None;
        }
        let mode = sample.mode.unwrap_or(session.mode);
        let local_fallback = mode == FrameMode::Glyphs && mode != session.mode;
        let (column, row) = session.pitch.unwrap_or(REFERENCE_PITCH);
        let pitch = Pitch {
            column: i32::from(column),
            row: i32::from(row),
        };
        let (horizontal, vertical) = center
            .rule
            .and_then(|rule| {
                let arms = rule.directions()?;
                let [width, height] = Junction::from(rule).band_thicknesses(pitch.column);
                let horizontal =
                    if arms.contains(Direction::Left) || arms.contains(Direction::Right) {
                        pitch.horizontal(height, rule.y)
                    } else {
                        None
                    };
                let vertical = if arms.contains(Direction::Up) || arms.contains(Direction::Down) {
                    pitch.vertical(width, rule.x)
                } else {
                    None
                };
                Some((horizontal, vertical))
            })
            .unwrap_or_default();
        let gap = if center.rule.is_some_and(|r| r.gap.is_some()) {
            horizontal.or(vertical).map_or(0, |b| b.thickness as u16)
        } else {
            0
        };
        Some(FrameCell {
            frame_id,
            point,
            session,
            mode,
            local_fallback,
            rule: center.rule,
            horizontal,
            vertical,
            clearance: sample.clearance,
            gap,
            under: sample.under.unwrap_or(center.content),
            content: center.content,
            text: center.text,
            panel: sample.panel,
            bar: sample.bar.map(|v| v.0),
            bar_role: sample.bar.map(|v| v.1),
            stem: sample.stem.map(|v| v.0),
            stem_role: sample.stem.map(|v| v.1),
            hit,
            omissions: sample.omissions,
            caption: sample.caption,
            neighbors,
        })
    }
}
