//! Resolve perimeters first, then commit whole backdrop graphemes.

use std::{array, collections::BTreeMap, iter};

use itty_protocol::{Color, Junction, Layer, Outside, Style, band_start, band_thickness};

use super::{
    Channel, EdgeRole, Frame, FrameFeatures, Ground, Ink, NodeId, Pane, Pending, Rim, Scene, Side,
    TermBuf,
};
use crate::render::PLACEHOLDER_CHAR;

/// Measured cell dimensions. Use the reference pitch for headless rendering.
struct Pitch {
    /// Cell width in device pixels.
    column: i32,
    /// Cell height in device pixels.
    row: i32,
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
}

impl Pitch {
    /// Fit the largest safe track decoration. Ordinary frame sides have a
    /// fixed width, so omit the entire side when it cannot fit.
    fn fit<'a>(&self, ink: &'a Ink, vertical: bool, track: bool) -> Option<Band<'a>> {
        let span = if vertical { self.column } else { self.row };
        let min = if ink.role >= EdgeRole::Mark {
            1
        } else {
            ink.width
        };
        let mut band = (min..=ink.width).rev().find_map(|width| {
            let thickness = band_thickness(self.column, width, ink.style);
            let travel = span - thickness;
            (travel >= 2).then_some(Band {
                ink,
                width,
                style: ink.style,
                thickness,
                travel,
            })
        })?;
        if !self.color {
            let thumb = band_thickness(self.column, 64, Style::Solid).min(span - 2);
            if ink.role == EdgeRole::Mark
                || (track && ink.role <= EdgeRole::Track && band.thickness == thumb)
            {
                band.style = Style::Dashed;
                band.thickness = band_thickness(self.column, band.width, band.style);
                band.travel = span - band.thickness;
            }
        }
        Some(band)
    }
}

impl Band<'_> {
    /// Keep at least one pixel on either side. Round clearance ties down.
    fn position(&self, pitch: &Pitch, frame: &Frame, side: Side) -> u16 {
        let desired = (i64::from(pitch.column) * i64::from(frame.clearance) + 127) / 256;
        let gap = (desired as i32).clamp(1, self.travel - 1);
        let near =
            ((256 * (self.travel - gap) + self.travel / 2) / self.travel).clamp(1, 255) as u16;
        if matches!(side, Side::Top | Side::Left) {
            near
        } else {
            256 - near
        }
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
    fn band(&self, frames: &[Frame], pitch: &Pitch, vertical: bool) -> Option<(Side, Band<'_>)> {
        let sides = if vertical {
            [Side::Left, Side::Right]
        } else {
            [Side::Top, Side::Bottom]
        };
        if vertical && self.first.east.is_some() && sides.iter().any(|s| self.masked[*s as usize]) {
            return None;
        }
        let span = if vertical { pitch.column } else { pitch.row };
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
                        && span - band_thickness(pitch.column, width, style) < 2
                    {
                        return None;
                    }
                    let rank = (ink.role.max(EdgeRole::Track), frame.focused, pane.east);
                    Some((side, ink, rank))
                })
            })
            .inspect(|(_, ink, _)| track |= ink.role == EdgeRole::Track)
            .max_by_key(|(_, _, rank)| *rank)?;
        Some((side, pitch.fit(ink, vertical, track)?))
    }

    /// Build a straight, an elbow or a divider end from the two axes.
    fn resolve(&self, frames: &[Frame], pitch: &Pitch) -> Option<Rule<'_>> {
        let owner = self.owner(frames);
        let frame = &frames[owner.frame];
        let shared = owner.east.is_some();
        let horizontal = self.band(frames, pitch, false);
        let vertical = self.band(frames, pitch, true);
        let (_, band) = horizontal.or(vertical)?;
        let x = vertical
            .filter(|_| !shared)
            .map_or(128, |(s, v)| v.position(pitch, frame, s));
        let y = horizontal.map_or(128, |(s, h)| h.position(pitch, frame, s));
        let text = horizontal.and_then(|(side, h)| {
            let start = band_start(pitch.row, h.thickness, y)?;
            let outside = if side == Side::Top {
                start
            } else {
                h.travel - start
            };
            (frame.owner.surface != 0 && outside > h.thickness).then_some(Perimeter {
                order: frame.owner.order,
                frame: (!frame.shared.contains(&true)).then_some(owner.frame),
                side,
            })
        });
        let mut rule = Rule {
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
        if let Some((side, h)) = horizontal {
            for (arm, east) in [false, true].into_iter().enumerate() {
                rule.arms[arm] = self
                    .pane_at(east)
                    .and_then(|pane| pane.sides[side as usize].as_ref())
                    .or(Some(h.ink));
            }
            if side == Side::Top {
                rule.fills = [None, None, panel, panel];
            } else {
                rule.fills = [panel, panel, None, None];
            }
        }
        let Some((side, v)) = vertical else {
            return Some(rule);
        };
        if shared {
            rule.divider(self, horizontal, v);
        } else if let Some((bar, h)) = horizontal {
            let corner = match (bar == Side::Top, side == Side::Left) {
                (true, true) => 0,
                (true, false) => 1,
                (false, false) => 2,
                (false, true) => 3,
            };
            rule.arms[usize::from(side == Side::Right)] = None;
            rule.arms[2 + usize::from(bar == Side::Top)] = Some(v.ink);
            rule.fills = [None; 4];
            rule.fills[(corner + 2) % 4] = panel;
            if h.style == Style::Solid && h.ink.paint == v.ink.paint {
                rule.radius = frame.radii[corner].unwrap_or_default().min(256);
            }
        } else {
            rule.arms[2] = Some(v.ink);
            rule.arms[3] = Some(v.ink);
            rule.fills = if side == Side::Left {
                [None, panel, panel, None]
            } else {
                [panel, None, None, panel]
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
            for (arm, pane) in [west, east].into_iter().enumerate() {
                self.arms[arm] = pane.and_then(|p| p.sides[side as usize].as_ref());
            }
            // If only one pane supplies a bar, it turns into an elbow.
            // A missing arm joins its panel region to the exterior.
            let west_fill = self.arms[0].and(w);
            let east_fill = self.arms[1].and(e);
            let top = side == Side::Top;
            self.arms[2 + usize::from(top)] = Some(stem.ink);
            self.fills = if top {
                [None, None, east_fill, west_fill]
            } else {
                [west_fill, east_fill, None, None]
            };
        } else {
            self.arms[2] = Some(stem.ink);
            self.arms[3] = Some(stem.ink);
            self.fills = [w, e, e, w];
        }
    }

    /// Combine two straight perpendicular lines. A modal keeps its own
    /// ink and width. Only the exterior arm survives from the lower band.
    fn join(&mut self, lower: &Self) -> bool {
        if self.band.style != Style::Solid {
            return false;
        }
        let horizontal =
            |rule: &Self| rule.arms.map(|arm| arm.is_some()) == [true, true, false, false];
        let vertical =
            |rule: &Self| rule.arms.map(|arm| arm.is_some()) == [false, false, true, true];
        let stem = match self.face {
            Some(Side::Top) if horizontal(self) && vertical(lower) => 2,
            Some(Side::Bottom) if horizontal(self) && vertical(lower) => 3,
            Some(Side::Left) if vertical(self) && horizontal(lower) => 0,
            Some(Side::Right) if vertical(self) && horizontal(lower) => 1,
            _ => return false,
        };
        // A thicker upper bar may consume all clearance on the other
        // axis at a very small pitch. In that case a T cannot fit.
        let span = lower.band.travel + lower.band.thickness;
        let position = if stem >= 2 { lower.x } else { lower.y };
        let thickness = self.band.thickness;
        if !band_start(span, thickness, position)
            .is_some_and(|start| start > 0 && start + thickness < span)
        {
            return false;
        }
        if stem >= 2 {
            self.x = position;
        } else {
            self.y = position;
        }
        self.arms[stem] = lower.arms[stem];
        for (fill, below) in self.fills.iter_mut().zip(lower.fills) {
            if fill.is_none() {
                *fill = below;
            }
        }
        true
    }

    /// A corner, parallel line or patterned bar cannot share its cell
    /// with a lower frame. Use the panel facing the exterior instead.
    fn over(&mut self, lower: Option<&Self>, rim: &'a Rim, frames: &[Frame]) {
        self.text = None;
        if lower.is_some_and(|line| self.join(line)) {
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
        self.arms.iter().zip(next).any(|(arm, neighbor)| {
            arm.is_some() && neighbor.is_some_and(|i| foreground(buf, scene, i))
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
        let arm_colors = array::from_fn(|i| {
            let arm = self.arms[i]?;
            arms |= 256 << i;
            if !color || arm.paint == *center {
                return None;
            }
            paint(Channel::Arm(i), &arm.paint);
            Some(arm.paint.color.border_color())
        });
        let fills = array::from_fn(|i| {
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

/// A placeholder can represent a picture tile or a column of an inline icon.
fn icon(buf: &TermBuf, index: usize) -> bool {
    buf.icon_text
        .range(..=index)
        .next_back()
        .is_some_and(|(&start, (cols, _))| index - start < *cols)
}

/// A continuation is occupied even though its base is in another column.
fn occupied(buf: &TermBuf, index: usize) -> bool {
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
        return icon(buf, index);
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
    pitch: &Pitch,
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
        let mut upper = rim.resolve(frames, pitch);
        if let (Some(line), Some(below)) = (&mut upper, previous) {
            line.over(rule.as_ref(), below, frames);
        }
        rule = upper;
        previous = Some(rim);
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
        if buf.cells[index].ch == PLACEHOLDER_CHAR && !icon(buf, index) {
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

/// Freeze visible rules and check whole spans before replacing a single
/// letter. Temporary storage is proportional to the reserved perimeters.
pub(super) fn compose(
    buf: &mut TermBuf,
    scene: &Scene,
    features: FrameFeatures,
    ancestor: impl Fn(NodeId, NodeId) -> bool,
) {
    let (w, h) = features.pitch.unwrap_or((17, 37));
    let pitch = Pitch {
        column: i32::from(w),
        row: i32::from(h),
        color: features.color,
    };
    let decisions: BTreeMap<_, _> = scene
        .cells
        .iter()
        .filter_map(|(&i, p)| {
            choose(buf, scene, i, p, &pitch, &ancestor).map(|decision| (i, decision))
        })
        .collect();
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
        cell.commit(buf, index, backdrop, features.color);
    }
}
