//! Resolve perimeters first, then commit whole backdrop graphemes.

use std::{collections::BTreeMap, iter, ptr};

use itty_protocol::{
    Color, Direction, Junction, JunctionSpan, Layer, Outside, Pitch, Quadrant, SnappedBand, Style,
    band_thickness,
};

use super::{
    super::observations::Sample, Channel, EdgeRole, Frame, FrameFeatures, Ground, Ink, NodeId,
    Pane, Pending, Rim, Scene, Side, TermBuf,
};
use crate::{
    core::frame_session::REFERENCE_PITCH, render::PLACEHOLDER_CHAR, runtime::FrameContent,
};

/// Measured cell dimensions. Use the reference pitch for headless rendering.
struct Geometry {
    /// Attach an independently sized stem to a pattern or a moving thumb.
    stems: bool,
    /// Widest thumb the receiver accepts.
    thumb_width: u8,
    /// Measured pitch or the headless reference.
    pitch: Pitch,
    /// Can the terminal display colored fills?
    color: bool,
}

/// A band with safe travel in its supporting cells.
#[derive(Clone, Copy)]
struct Band<'a> {
    /// Source of the center and arm color.
    ink: &'a Ink,
    /// Possibly clamped track width.
    width: u8,
    /// Monochrome tracks may use a different pattern.
    style: Style,
    /// Thickness in device pixels.
    thickness: i32,
    /// Distance over which the band can move.
    travel: i32,
    /// Offset over the band's own travel, before centering shared dividers.
    position: u16,
}

impl Geometry {
    /// Keep one pixel inside the frame. Round clearance ties down.
    fn position(&self, frame: &Frame, side: Side, travel: i32) -> u16 {
        if side == Side::Top && frame.center_top {
            return 128;
        }
        let desired = (i64::from(self.pitch.column) * i64::from(frame.clearance) + 127) / 256;
        let gap = (desired as i32).clamp(1, travel - 1);
        let near = ((256 * (travel - gap) + travel / 2) / travel).clamp(1, 255) as u16;
        if matches!(side, Side::Top | Side::Left) {
            near
        } else {
            256 - near
        }
    }

    /// The rail masks one stroke width of backdrop text. Keep a pixel
    /// between that text and the end of a wider decoration, even when
    /// the cut falls inside a cell. Use the same limit along the whole
    /// edge so passing over a space or a picture cannot move the thumb.
    /// A frame with nothing behind it keeps the thumb that its clearance asks
    /// for.
    fn text_clearance(&self, frame: &Frame, side: Side) -> Option<i32> {
        let floats = frame.covers || frame.owner.surface != 0;
        if !self.color || !floats || !matches!(side, Side::Top | Side::Bottom) {
            return None;
        }
        let (width, style) = frame.sides[side as usize]?;
        let rail = band_thickness(self.pitch.column, width, style);
        let travel = self.pitch.row - rail;
        let pos = self.position(frame, side, travel);
        let start = self.pitch.horizontal(rail, pos)?.start;
        let outside = if side == Side::Top {
            start
        } else {
            travel - start
        };
        (outside > rail).then_some(outside - rail + 1)
    }

    /// Fit the largest safe track decoration. Ordinary frame sides have a
    /// fixed width, so omit the entire side when it cannot fit.
    fn fit<'a>(&self, ink: &'a Ink, frame: &Frame, side: Side, track: bool) -> Option<Band<'a>> {
        let span = if matches!(side, Side::Left | Side::Right) {
            self.pitch.column
        } else {
            self.pitch.row
        };
        let (min, outside) = if ink.role >= EdgeRole::Mark {
            (1, self.text_clearance(frame, side))
        } else {
            (ink.width, None)
        };
        let mut band = (min..=ink.width).rev().find_map(|width| {
            let thickness = band_thickness(self.pitch.column, width, ink.style);
            let travel = span - thickness;
            (travel > outside.unwrap_or(1) && thickness <= self.pitch.column.min(self.pitch.row))
                .then_some(Band {
                    ink,
                    width,
                    style: ink.style,
                    thickness,
                    travel,
                    position: 0,
                })
        })?;
        if !self.color {
            let thumb =
                band_thickness(self.pitch.column, self.thumb_width, Style::Solid).min(span - 2);
            if ink.role == EdgeRole::Mark
                || (track && ink.role <= EdgeRole::Track && band.thickness == thumb)
            {
                band.style = Style::Dashed;
                band.thickness = band_thickness(self.pitch.column, band.width, band.style);
                band.travel = span - band.thickness;
            }
        }
        band.position = self.position(frame, side, band.travel);
        if let Some(pixels) = outside {
            // Invert band_start. Ties snap toward the top of the cell.
            let top = side == Side::Top;
            let limit =
                (256 * pixels - if top { 127 } else { 128 } + band.travel - 1) / band.travel;
            band.position = if top {
                band.position.max(limit as u16)
            } else {
                band.position.min(256 - limit as u16)
            };
        }
        Some(band)
    }
}

/// Two columns can reveal the same letter only along the same horizontal
/// perimeter. Panes of a connected row share their owner's visit.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Perimeter {
    /// The visit that declared the outline.
    order: usize,
    /// Separate unrelated outlines on the same widget.
    frame: Option<usize>,
    /// Top or bottom.
    side: Side,
}

/// Pass one keeps paint sources, including independent animations, until
/// we know which exterior regions will hold images or text.
struct Rule<'a> {
    /// Independent stem on a decorated bar, if negotiated.
    stem_width: Option<u8>,
    /// Track visible beyond the thumb's cut, with its independent color source.
    partial: Option<(JunctionSpan, Option<&'a Ink>)>,
    /// Geometry and default ink.
    band: Band<'a>,
    /// Arm paint sources in wire order, left, right, up, down.
    arms: [Option<&'a Ink>; 4],
    /// Displacements over the available travel.
    x: u16,
    /// Vertical displacement of the horizontal band.
    y: u16,
    /// Curvature for a single-color elbow.
    radius: u16,
    /// Clockwise from northwest. None exposes the backdrop.
    fills: [Option<&'a Ground>; 4],
    /// Direction facing the outside for a free side or corner.
    face: Option<Side>,
    /// Eligibility for retaining a horizontal slice of text.
    text: Option<Perimeter>,
}

impl Rim {
    /// Select the pane that owns the shared line, independently of controls.
    pub(super) fn owner(&self, frames: &[Frame]) -> &Pane {
        let rank = |pane: &Pane| (frames[pane.frame].focused, pane.east);
        if let Some(peer) = &self.peer
            && rank(peer) > rank(&self.first)
        {
            return peer;
        }
        &self.first
    }

    /// Locate a declaration without giving stale outlines a new cell.
    pub(super) fn pane(&mut self, frame: usize) -> Option<&mut Pane> {
        if self.first.frame == frame {
            return Some(&mut self.first);
        }
        self.peer.as_deref_mut().filter(|peer| peer.frame == frame)
    }

    /// Get the pane on a particular side of a divider.
    fn pane_at(&self, east: bool) -> Option<&Pane> {
        self.panes().find(|pane| pane.east == Some(east))
    }

    /// The only contributors to one level are a frame and its shared peer.
    fn panes(&self) -> impl Iterator<Item = &Pane> {
        iter::once(&self.first).chain(self.peer.as_deref())
    }

    /// Select one band along this axis. A marker or thumb can come from
    /// the unfocused pane without changing the panel backgrounds.
    fn band(
        &self,
        frames: &[Frame],
        geometry: &Geometry,
        vertical: bool,
    ) -> Option<(Side, Band<'_>)> {
        let sides = if vertical {
            [Side::Left, Side::Right]
        } else {
            [Side::Top, Side::Bottom]
        };
        if vertical && self.first.east.is_some() && sides.iter().any(|s| self.masked[*s as usize]) {
            return None;
        }
        let span = if vertical {
            geometry.pitch.column
        } else {
            geometry.pitch.row
        };
        let mut track = false;
        let (side, ink, _) = self
            .panes()
            .flat_map(|pane| {
                sides.into_iter().filter_map(move |side| {
                    if self.masked[side as usize] {
                        return None;
                    }
                    let ink = pane.sides[side as usize].as_ref()?;
                    let frame = &frames[pane.frame];
                    // Never leave a floating thumb on an omitted side.
                    if ink.role >= EdgeRole::Mark
                        && let Some((width, style)) = frame.sides[side as usize]
                        && span - band_thickness(geometry.pitch.column, width, style) < 2
                    {
                        return None;
                    }
                    let rank = (ink.role.max(EdgeRole::Track), frame.focused, pane.east);
                    Some((side, ink, rank))
                })
            })
            .inspect(|(_, ink, _)| track |= ink.role == EdgeRole::Track)
            .max_by_key(|(_, _, rank)| *rank)?;
        let frame = &frames[self.owner(frames).frame];
        Some((side, geometry.fit(ink, frame, side, track)?))
    }

    /// Build a straight, an elbow or a divider end from the two axes.
    fn resolve(&self, frames: &[Frame], geometry: &Geometry) -> Option<Rule<'_>> {
        let owner = self.owner(frames);
        let frame = &frames[owner.frame];
        let shared = owner.east.is_some();
        let horizontal = self.band(frames, geometry, false);
        let vertical = self.band(frames, geometry, true);
        let (side, band) = horizontal.or(vertical)?;
        let partial = band
            .ink
            .partial
            .as_ref()
            .filter(|_| horizontal.is_none() || vertical.is_none())
            .map(|part| {
                let rest = part
                    .track
                    .as_ref()
                    .and_then(|ink| geometry.fit(ink, frame, side, true));
                let position = rest.filter(|_| !shared).map_or(128, |r| r.position);
                let span = JunctionSpan {
                    start: part.portion.start,
                    end: part.portion.end,
                    width: rest.map_or(0, |r| r.width),
                    position,
                    style: rest.map_or(Style::Solid, |r| r.style),
                    color: Color::Foreground,
                };
                (span, rest.map(|r| r.ink))
            });
        let x = vertical
            .filter(|_| !shared)
            .map_or(128, |(_, v)| v.position);
        let y = horizontal.map_or(128, |(_, band)| band.position);
        let text = horizontal.and_then(|(side, h)| {
            let start = geometry.pitch.horizontal(h.thickness, y)?.start;
            let outside = if side == Side::Top {
                start
            } else {
                h.travel - start
            };
            (outside > h.thickness).then_some(Perimeter {
                order: frame.owner.order,
                frame: (!frame.shared.contains(&true)).then_some(owner.frame),
                side,
            })
        });
        let mut rule = Rule {
            stem_width: None,
            partial,
            band,
            arms: [None; 4],
            x,
            y,
            radius: 0,
            fills: [None; 4],
            face: vertical.filter(|_| !shared).or(horizontal).map(|(s, _)| s),
            text,
        };
        let panel = Some(&owner.ground);
        // A bare thumb has no gap beyond its cut. Keep the same panel
        // ground as the empty cells along this strip on both sides.
        let exterior = (!shared && frame.sides[side as usize].is_none()).then_some(&owner.ground);
        if let Some((side, h)) = horizontal {
            for (arm, east) in [(Direction::Left, false), (Direction::Right, true)] {
                rule.arms[arm.index()] = self
                    .pane_at(east)
                    .and_then(|pane| pane.sides[side as usize].as_ref())
                    .or(Some(h.ink));
            }
            if side == Side::Top {
                rule.fills = [exterior, exterior, panel, panel];
            } else {
                rule.fills = [panel, panel, exterior, exterior];
            }
        }
        let Some((side, v)) = vertical else {
            return Some(rule);
        };
        if shared {
            rule.divider(self, horizontal, v);
        } else if let Some((bar, h)) = horizontal {
            let corner = match (bar == Side::Top, side == Side::Left) {
                (true, true) => Quadrant::NorthWest,
                (true, false) => Quadrant::NorthEast,
                (false, false) => Quadrant::SouthEast,
                (false, true) => Quadrant::SouthWest,
            };
            let outside = if side == Side::Right {
                Direction::Right
            } else {
                Direction::Left
            };
            rule.arms[outside.index()] = None;
            let stem = if bar == Side::Top {
                Direction::Down
            } else {
                Direction::Up
            };
            rule.arms[stem.index()] = Some(v.ink);
            rule.fills = [None; 4];
            rule.fills[corner.opposite().index()] = panel;
            if h.style == Style::Solid && h.ink.paint == v.ink.paint {
                rule.radius = frame.radii[corner.index()].unwrap_or_default().min(256);
            }
        } else {
            rule.arms[Direction::Up.index()] = Some(v.ink);
            rule.arms[Direction::Down.index()] = Some(v.ink);
            rule.fills = if side == Side::Left {
                [exterior, panel, panel, exterior]
            } else {
                [panel, exterior, exterior, panel]
            };
        }
        Some(rule)
    }
}

impl<'a> Rule<'a> {
    /// The pane facing an arm supplies its color. The divider owns the
    /// center and stem, while a horizontal bar sets the width of the T.
    fn divider(&mut self, rim: &'a Rim, bar: Option<(Side, Band<'a>)>, stem: Band<'a>) {
        let west = rim.pane_at(false);
        let east = rim.pane_at(true);
        let w = west.map(|p| &p.ground);
        let e = east.map(|p| &p.ground);
        if let Some((side, _)) = bar {
            self.band.ink = stem.ink;
            self.band.style = Style::Solid;
            for (arm, pane) in [(Direction::Left, west), (Direction::Right, east)] {
                self.arms[arm.index()] = pane.and_then(|p| p.sides[side as usize].as_ref());
            }
            // If only one pane supplies a bar, it turns into an elbow.
            // A missing arm joins its panel region to the exterior.
            let west_fill = self.arms[Direction::Left.index()].and(w);
            let east_fill = self.arms[Direction::Right.index()].and(e);
            let top = side == Side::Top;
            let inward = if top { Direction::Down } else { Direction::Up };
            self.arms[inward.index()] = Some(stem.ink);
            self.fills = if top {
                [None, None, east_fill, west_fill]
            } else {
                [west_fill, east_fill, None, None]
            };
        } else {
            self.arms[Direction::Up.index()] = Some(stem.ink);
            self.arms[Direction::Down.index()] = Some(stem.ink);
            self.fills = [w, e, e, w];
        }
    }

    /// Combine two straight perpendicular lines. A modal keeps its own
    /// ink and width. Only the exterior arm survives from the lower band.
    fn join(&mut self, lower: &Self, geometry: &Geometry) -> bool {
        // With no continuous rail there is nothing to attach to. Older
        // receivers can only form a solid T of uniform width.
        let decorated = self.band.style != Style::Solid || self.band.ink.role >= EdgeRole::Mark;
        if decorated
            && (!geometry.stems
                || !self.fills.contains(&None)
                || self.partial.is_some_and(|(s, _)| s.width == 0)
                || self
                    .arms
                    .iter()
                    .flatten()
                    .any(|a| a.paint != self.band.ink.paint))
        {
            return false;
        }
        let horizontal =
            |rule: &Self| rule.arms.map(|arm| arm.is_some()) == [true, true, false, false];
        let vertical =
            |rule: &Self| rule.arms.map(|arm| arm.is_some()) == [false, false, true, true];
        let stem = match self.face {
            Some(Side::Top) if horizontal(self) && vertical(lower) => Direction::Up,
            Some(Side::Bottom) if horizontal(self) && vertical(lower) => Direction::Down,
            Some(Side::Left) if vertical(self) && horizontal(lower) => Direction::Left,
            Some(Side::Right) if vertical(self) && horizontal(lower) => Direction::Right,
            _ => return false,
        };
        let span = lower.band.travel + lower.band.thickness;
        let vertical_stem = matches!(stem, Direction::Up | Direction::Down);
        let mut position = if vertical_stem { lower.x } else { lower.y };
        let mut source = lower.arms[stem.index()];
        let mut width = lower.band.width;
        let mut style = lower.band.style;
        // The exposed end of a clipped stem can still be thin track.
        if let Some((slice, track)) = lower.partial
            && if matches!(stem, Direction::Up | Direction::Left) {
                slice.start > 0
            } else {
                slice.end < 256
            }
        {
            if track.is_none() {
                return false;
            }
            position = slice.position;
            source = track;
            width = slice.width;
            style = slice.style;
        }
        // A decorated T preserves the exposed segment's width. A plain
        // T takes its width from the upper rule as before.
        let thickness = if decorated {
            if style != Style::Solid {
                return false;
            }
            band_thickness(geometry.pitch.column, width, style)
        } else {
            self.band.thickness
        };
        if !SnappedBand::new(span, thickness, position)
            .is_some_and(|band| band.start > 0 && band.start + band.thickness < span)
        {
            return false;
        }
        if vertical_stem {
            self.x = position;
        } else {
            self.y = position;
        }
        self.arms[stem.index()] = source;
        self.stem_width = decorated.then_some(width);
        for (fill, below) in self.fills.iter_mut().zip(lower.fills) {
            if fill.is_none() {
                *fill = below;
            }
        }
        true
    }

    /// If the two rules cannot join, use the panel facing the exterior.
    fn over(&mut self, lower: Option<&Self>, rim: &'a Rim, frames: &[Frame], geometry: &Geometry) {
        self.text = None;
        if lower.is_some_and(|line| self.join(line, geometry)) {
            return;
        }
        let pane = match self.face {
            Some(Side::Left) => rim.pane_at(false),
            Some(Side::Right) => rim.pane_at(true),
            _ => None,
        }
        .unwrap_or_else(|| rim.owner(frames));
        for fill in &mut self.fills {
            fill.get_or_insert(&pane.ground);
        }
    }

    /// When a title is directly beside a pane T, the bar still joins the
    /// two panes. Remove just the stem. Its two regions now form a single
    /// face, so both take the divider owner's ground, including motion.
    fn clear_title_stem(&mut self, scene: &Scene, index: usize, width: usize, ground: &'a Ground) {
        use Quadrant::{NorthEast, NorthWest, SouthEast, SouthWest};
        let (stem, neighbor, face) = match self.arms.map(|arm| arm.is_some()) {
            [true, true, true, false] => (
                Direction::Up,
                index.checked_sub(width),
                [NorthWest, NorthEast],
            ),
            [true, true, false, true] => (
                Direction::Down,
                index.checked_add(width),
                [SouthWest, SouthEast],
            ),
            _ => return,
        };
        if neighbor.is_some_and(|i| scene.title_at(i)) {
            self.arms[stem.index()] = None;
            self.stem_width = None;
            for region in face {
                self.fills[region.index()] = Some(ground);
            }
        }
    }

    /// An arm runs all the way to its cell boundary. Drop only the open
    /// end that would touch foreground text, before revealing any letters.
    fn touches_text(&self, buf: &TermBuf, scene: &Scene, index: usize) -> bool {
        let width = buf.size.w as usize;
        let next = [
            (!index.is_multiple_of(width)).then(|| index - 1),
            (index % width + 1 < width).then_some(index + 1),
            index.checked_sub(width),
            (index + width < buf.cells.len()).then_some(index + width),
        ];
        Direction::ALL
            .into_iter()
            .zip(next)
            .any(|(direction, neighbor)| {
                self.arms[direction.index()].is_some()
                    && neighbor.is_some_and(|i| {
                        foreground(buf, scene, i)
                            || matches!(direction, Direction::Up | Direction::Down)
                                && scene.title_at(i)
                    })
            })
    }

    /// Set all independently animated wire channels. Do not collapse two
    /// different sources that merely happen to match on this tick.
    fn publish(
        &self,
        buf: &mut TermBuf,
        index: usize,
        outside: &Ground,
        backdrop: Backdrop,
        color: bool,
    ) {
        let mut paint = |channel, source: &Ground| {
            if color && let Some(motion) = &source.motion {
                buf.border_motion.insert((index, channel), motion.clone());
            }
        };
        let center = &self.band.ink.paint;
        paint(Channel::Junction, center);
        let mut arms = 0;
        let arm_colors = Direction::ALL.map(|dir| {
            let i = dir.index();
            let arm = self.arms[i]?;
            arms |= dir.bit();
            if !color || arm.paint == *center {
                return None;
            }
            paint(Channel::Arm(i), &arm.paint);
            Some(arm.paint.color.border_color())
        });
        let fills = Quadrant::ALL.map(|quadrant| {
            let i = quadrant.index();
            if !color {
                return Some(Outside::Default);
            }
            let source =
                self.fills[i].or_else(|| (backdrop == Backdrop::Blank).then_some(outside))?;
            paint(Channel::Fill(i), source);
            Some(source.color.outside())
        });
        let gap = (backdrop == Backdrop::Text).then(|| {
            paint(Channel::Gap, outside);
            outside.color.outside()
        });
        let rule = Junction {
            stem_width: self.stem_width,
            span: self.partial.map(|(mut span, track)| {
                if color && let Some(ink) = track {
                    paint(Channel::Track, &ink.paint);
                    span.color = ink.paint.color.border_color();
                }
                span
            }),
            arms,
            x: self.x,
            y: self.y,
            width: self.band.width,
            color: if color {
                center.color.border_color()
            } else {
                Color::Foreground
            },
            style: self.band.style,
            arm_colors,
            layer: Layer::Above,
            radius: self.radius,
            overlay_fills: true,
            gap,
            fills,
        };
        debug_assert!(rule.is_valid());
        buf.borders.insert(index, rule);
    }
}

/// A continuation is occupied even though its base is in another column.
pub(super) fn occupied(buf: &TermBuf, index: usize) -> bool {
    let cell = &buf.cells[index];
    !cell.is_empty() && (cell.ch != ' ' || !cell.suffix.is_empty())
}

/// Only visible glyphs and icons count. Pending cells hold backdrop text,
/// and a wide letter cut by such a cell will disappear in its entirety.
fn foreground(buf: &TermBuf, scene: &Scene, index: usize) -> bool {
    if !occupied(buf, index) || scene.cells.get(&index).is_some_and(|p| p.writer.is_none()) {
        return false;
    }
    if buf.cells[index].ch == PLACEHOLDER_CHAR {
        return buf.inline_icon_at(index);
    }
    !buf.grapheme_span(index).is_some_and(|span| {
        span.len() > 1 && scene.cells.range(span).any(|(_, p)| p.writer.is_none())
    })
}

/// The immutable result of the first pass, including suppressed rules.
struct Decision<'a> {
    /// Current stack at this physical column.
    pending: &'a Pending,
    /// Background if the ordinary glyph needs to be blanked.
    panel: &'a Pane,
    /// None for a mask, unsafe geometry or an open end beside text.
    rule: Option<Rule<'a>>,
}

/// A later write can win unconditionally, including an opaque blank.
/// A descendant on the same surface may blank its parent's strip.
fn choose<'a>(
    buf: &TermBuf,
    scene: &'a Scene,
    index: usize,
    pending: &'a Pending,
    geometry: &Geometry,
    ancestor: &impl Fn(NodeId, NodeId) -> bool,
) -> Option<Decision<'a>> {
    let frames = &scene.frames;
    let pane = pending.levels.last()?.owner(frames);
    if let Some(writer) = pending.writer {
        let owner = frames[pane.frame].owner;
        if occupied(buf, index)
            || writer.surface != owner.surface
            || !owner
                .node
                .zip(writer.node)
                .is_some_and(|(a, b)| a != b && ancestor(a, b))
        {
            return None;
        }
    }
    let mut rule = None;
    let mut previous = None;
    for rim in &pending.levels {
        let mut upper = rim.resolve(frames, geometry);
        if let (Some(line), Some(below)) = (&mut upper, previous) {
            line.over(rule.as_ref(), below, frames, geometry);
        }
        rule = upper;
        previous = Some(rim);
    }
    if let Some(line) = &mut rule {
        line.clear_title_stem(scene, index, buf.size.w as usize, &pane.ground);
    }
    let rule = rule.filter(|r| !r.touches_text(buf, scene, index));
    Some(Decision {
        pending,
        panel: pane,
        rule,
    })
}

/// What to leave in the ordinary terminal cell.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Backdrop {
    /// A plain blank with the panel's background.
    Blank,
    /// A live Kitty placeholder with its original coordinates.
    Picture,
    /// A complete grapheme clipped by a horizontal rim.
    Text,
}

impl Decision<'_> {
    /// The lower glyph must still be present at this position.
    fn exposed(&self) -> Option<&Rule<'_>> {
        let rule = self.rule.as_ref()?;
        (self.pending.writer.is_none() && !self.pending.invalidated && rule.fills.contains(&None))
            .then_some(rule)
    }

    /// Each column of one letter must lie on the same surviving perimeter.
    fn backdrop(
        &self,
        buf: &TermBuf,
        index: usize,
        decisions: &BTreeMap<usize, Decision<'_>>,
    ) -> Backdrop {
        let Some(rule) = self.exposed() else {
            return Backdrop::Blank;
        };
        if buf.cells[index].ch == PLACEHOLDER_CHAR && !buf.inline_icon_at(index) {
            return Backdrop::Picture;
        }
        if buf.cells[index].ch != PLACEHOLDER_CHAR
            && occupied(buf, index)
            && let Some(perimeter) = rule.text
            && let Some(mut span) = buf.grapheme_span(index)
            && span.all(|i| {
                decisions
                    .get(&i)
                    .and_then(|cell| cell.exposed())
                    .and_then(|r| r.text)
                    == Some(perimeter)
            })
        {
            return Backdrop::Text;
        }
        Backdrop::Blank
    }

    /// Leave qualifying glyphs and pictures untouched. Split rejected
    /// graphemes once, keeping every column's own background and motion.
    fn commit(&self, buf: &mut TermBuf, index: usize, backdrop: Backdrop, color: bool) {
        if backdrop == Backdrop::Blank && self.pending.writer.is_none() {
            buf.clear_icon_text_at(index);
            if let Some(span) = buf.grapheme_span(index)
                && span.len() > 1
            {
                buf.blank_backdrop(span);
            }
            self.panel.ground.blank(buf, index, self.panel.foreground);
        }
        if let Some(rule) = &self.rule {
            rule.publish(buf, index, &self.pending.outside, backdrop, color);
        }
    }
}

/// Identify the selected inks from the winning decision, while their
/// pane and level are still available. Only a traced cell pays this cost.
fn explain(
    sample: &mut Sample,
    scene: &Scene,
    geometry: &Geometry,
    decision: Option<&Decision<'_>>,
) {
    let Some(pending) = scene.cells.get(&sample.index) else {
        return;
    };
    let Some(top) = pending.levels.last() else {
        return;
    };
    let owner = top.owner(&scene.frames);
    let frame = scene.frames[owner.frame];
    sample.clearance = Some(frame.clearance);
    for (side, masked) in ["top", "right", "bottom", "left"]
        .into_iter()
        .zip(top.masked)
    {
        if masked {
            sample.omissions.push(format!("masked_{side}"));
        }
    }
    let Some(decision) = decision else {
        sample.omissions.push("opaque_write".into());
        sample.panel = pending.writer.and_then(|p| p.node).or(frame.owner.node);
        return;
    };
    let owner_of = |pane: &Pane| {
        sample
            .targets
            .get(&pane.frame)
            .copied()
            .or(scene.frames[pane.frame].owner.node)
    };
    let mut available = false;
    let mut claimed = false;
    sample.panel = owner_of(owner);
    for (vertical, sides, reason) in [
        (false, [Side::Top, Side::Bottom], "unsafe_horizontal_pitch"),
        (true, [Side::Left, Side::Right], "unsafe_vertical_pitch"),
    ] {
        let present = top
            .panes()
            .any(|pane| sides.iter().any(|s| pane.sides[*s as usize].is_some()));
        claimed |= present;
        if top.band(&scene.frames, geometry, vertical).is_some() {
            available = true;
        } else if present && !sides.iter().any(|s| top.masked[*s as usize]) {
            sample.omissions.push(reason.into());
        }
    }
    let Some(rule) = &decision.rule else {
        if available {
            sample.omissions.push("open_end_beside_text".into());
        }
        if !claimed {
            sample.omissions.push("no_stroke".into());
        }
        return;
    };
    let source = |ink: &Ink| {
        pending
            .levels
            .iter()
            .rev()
            .flat_map(Rim::panes)
            .find(|pane| {
                pane.sides
                    .iter()
                    .flatten()
                    .any(|source| ptr::eq(source, ink))
            })
            .and_then(owner_of)
            .map(|node| (node, ink.role))
    };
    let [left, right, up, down] = rule.arms;
    let horizontal = left.or(right).and_then(source);
    let vertical = up.or(down).and_then(source);
    if up.is_some() && down.is_some() && horizontal.is_some() {
        sample.bar = vertical;
        sample.stem = horizontal;
    } else {
        sample.bar = horizontal;
        sample.stem = vertical;
    }
    if pending.levels.len() > 1 && rule.arms.iter().flatten().count() != 3 {
        sample.omissions.push("higher_frame".into());
    }
}

/// Freeze visible rules and check whole spans before replacing a single
/// letter. Temporary storage is proportional to the reserved perimeters.
pub(super) fn compose(
    buf: &mut TermBuf,
    scene: &Scene,
    features: FrameFeatures,
    ancestor: impl Fn(NodeId, NodeId) -> bool,
) {
    let (w, h) = features.pitch.unwrap_or(REFERENCE_PITCH);
    let geometry = Geometry {
        stems: scene.features.junction_stem,
        thumb_width: scene.max_width(),
        pitch: Pitch {
            column: i32::from(w),
            row: i32::from(h),
        },
        color: features.color,
    };
    let decisions: BTreeMap<_, _> = scene
        .cells
        .iter()
        .filter_map(|(&i, p)| {
            choose(buf, scene, i, p, &geometry, &ancestor).map(|decision| (i, decision))
        })
        .collect();
    if let Some(sample) = buf
        .observations
        .as_mut()
        .and_then(|obs| obs.sample.as_mut())
    {
        let decision = decisions.get(&sample.index);
        explain(sample, scene, &geometry, decision);
    }
    let backdrops: Vec<_> = decisions
        .iter()
        .map(|(&index, cell)| {
            if features.color {
                cell.backdrop(buf, index, &decisions)
            } else {
                Backdrop::Blank
            }
        })
        .collect();
    for ((index, cell), backdrop) in decisions.into_iter().zip(backdrops) {
        if let Some(obs) = &mut buf.observations {
            if backdrop == Backdrop::Blank && cell.pending.writer.is_none() {
                obs.glyphs.remove(&index);
                obs.captions.remove(&index);
            } else if obs.audit && backdrop != Backdrop::Blank {
                let content = if backdrop == Backdrop::Picture {
                    FrameContent::Picture
                } else if buf.cells[index].continuation {
                    FrameContent::Continuation
                } else {
                    FrameContent::Text
                };
                obs.overlay.insert(index, content);
            }
        }
        cell.commit(buf, index, backdrop, features.color);
    }
}
