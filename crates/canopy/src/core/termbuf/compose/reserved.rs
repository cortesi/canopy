//! Strokes that own their entire supporting cell. Unlike ordinary shared
//! boundaries these cannot move into the neighboring cell. Two panes can
//! explicitly share a column, including its independently filled T ends.

use std::{
    array,
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

use itty_protocol::{BorderSet, Color, Junction, Layer, Outside, Placement, Stroke, Style};

use super::{
    super::{Cell, motion::MotionRecord},
    Channel, Claim, Frame, FrameFeatures, PLACEHOLDER_CHAR, Painter, Point, Sample, Slot, TermBuf,
};
use crate::{render::diacritic_to_index, style::ResolvedStyle};

/// Canopy emits two explicit diacritics and a 24-bit ID for each tile.
/// Keep just that cell's data, independent of any pixels in the upload.
#[derive(Clone, Debug, PartialEq)]
struct Tile {
    /// Image ID and original cell background.
    style: ResolvedStyle,
    /// Explicit row and column remain valid across a gap in the image.
    coordinates: [char; 2],
    /// Any background animation of the original placeholder.
    motion: Option<Box<MotionRecord>>,
}

impl Tile {
    /// Inline icons obey text clearance, even when made of Kitty tiles.
    fn sample(buf: &TermBuf, index: usize) -> Option<Self> {
        let cell = &buf.cells[index];
        if cell.ch != PLACEHOLDER_CHAR || needs_gap(buf, index) {
            return None;
        }
        let mut chars = cell.suffix.chars();
        let coordinates = [chars.next()?, chars.next()?];
        if chars.next().is_some() || coordinates.iter().any(|&c| diacritic_to_index(c).is_none()) {
            return None;
        }
        Some(Self {
            style: cell.style,
            coordinates,
            motion: buf.motion.get(&index).cloned().map(Box::new),
        })
    }

    /// The frame's blank is now a junction fill. Reuse its cell for the
    /// saved picture and replace the panel's motion with the tile's own.
    fn restore(&self, buf: &mut TermBuf, index: usize) {
        let cell = &mut buf.cells[index];
        cell.set(PLACEHOLDER_CHAR, self.style);
        cell.suffix.extend(self.coordinates);
        if let Some(motion) = &self.motion {
            buf.motion.insert(index, (**motion).clone());
        } else {
            buf.clear_motion(index);
        }
    }
}

/// Keep the original glyph and style only for a surface under a dialog.
/// The complete span must survive occlusion before any part is restored.
#[derive(Clone, Debug, PartialEq)]
struct Letter {
    /// Original character, combining marks and paint at this column.
    cell: Cell,
    /// All columns needed to display this character.
    span: Range<usize>,
    /// Animation of the letter or its background before the frame was filled.
    motion: Option<MotionRecord>,
}

impl Letter {
    /// Save text underneath an overlay, leaving image tiles to their own path.
    fn sample(buf: &TermBuf, index: usize) -> Option<Box<Self>> {
        let cell = &buf.cells[index];
        if buf.scene.painter.surface == 0 || cell.ch == PLACEHOLDER_CHAR || !occupied(buf, index) {
            return None;
        }
        Some(Box::new(Self {
            cell: cell.clone(),
            span: buf.grapheme_span(index)?,
            motion: buf.motion.get(&index).cloned(),
        }))
    }

    /// Restore one column of a span whose entire width survived composition.
    fn restore(&self, buf: &mut TermBuf, index: usize) {
        buf.cells[index].clone_from(&self.cell);
        if let Some(motion) = &self.motion {
            buf.motion.insert(index, motion.clone());
        } else {
            buf.clear_motion(index);
        }
    }
}

/// One physical cell of a frame, sampled before filling any of its panes.
#[derive(Clone, Debug, PartialEq)]
struct Ground {
    /// Underlying surface at this position.
    outside: Sample,
    /// Live picture behind a free edge, when present.
    tile: Option<Tile>,
    /// Backdrop text for a horizontal overlay.
    letter: Option<Box<Letter>>,
    /// Whether this frame is east of a shared column. None for free edges.
    east: Option<bool>,
    /// This pane's color just after its ground was painted.
    inside: Option<Sample>,
}

/// Supporting cells exposed to the compositor by a widget.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Rim {
    /// Desired inner gap in 1/256 of a column, along either axis.
    clearance: u16,
    /// A connected row needs junction support even on its free ends.
    shared: bool,
    /// Only visible perimeter cells have samples.
    cells: BTreeMap<usize, Ground>,
}

/// Sample the leading cell of a wide character, including animated paint.
pub(super) fn ground(buf: &TermBuf, index: usize) -> Sample {
    let index = buf.grapheme_span(index).map_or(index, |span| span.start);
    Sample {
        color: buf.cells[index].style.bg.outside(),
        motion: buf.background_motion(index).map(Box::new),
    }
}

impl Rim {
    /// Save every exterior strip before any part of the frame is cleared.
    pub(super) fn sample(
        buf: &TermBuf,
        clearance: u16,
        shared: bool,
        points: impl Iterator<Item = (Point, Option<bool>)>,
    ) -> Self {
        let mut cells = BTreeMap::new();
        for (at, east) in points {
            if let Some(index) = buf.idx(at) {
                cells.entry(index).or_insert_with(|| Ground {
                    outside: ground(buf, index),
                    tile: Tile::sample(buf, index),
                    letter: Letter::sample(buf, index),
                    east,
                    inside: None,
                });
            }
        }
        Self {
            clearance,
            shared,
            cells,
        }
    }

    /// Both panes claim the same physical cell on a shared divider.
    pub(super) fn divider(&self, index: usize) -> bool {
        self.cells
            .get(&index)
            .is_some_and(|cell| cell.east.is_some())
    }

    /// Capture the ground on the first declaration, before a peer paints
    /// over it. Later thumb and mark claims change only the ink.
    pub(super) fn needs_ground(&self, index: usize) -> bool {
        self.cells
            .get(&index)
            .is_some_and(|cell| cell.east.is_some() && cell.inside.is_none())
    }

    /// Store the background for this pane's half of the divider.
    pub(super) fn set_ground(&mut self, index: usize, sample: Sample) {
        if let Some(cell) = self.cells.get_mut(&index) {
            cell.inside = Some(sample);
        }
    }
}

/// Never replace text, a wide continuation or an image with a rule.
fn occupied(buf: &TermBuf, index: usize) -> bool {
    let cell = &buf.cells[index];
    !cell.is_empty() && (cell.ch != ' ' || !cell.suffix.is_empty())
}

/// A neighboring image can meet the edge of an overlay. Icon tiles take
/// the place of text, so keep their entire span clear like a wide glyph.
fn needs_gap(buf: &TermBuf, index: usize) -> bool {
    if buf.cells[index].ch != PLACEHOLDER_CHAR {
        return occupied(buf, index);
    }
    buf.icon_text
        .range(..=index)
        .next_back()
        .is_some_and(|(&start, (cols, _))| index - start < *cols)
}

/// Addendum A measures stroke thickness against the same column on both axes.
fn thickness(column: u16, width: u8) -> u32 {
    ((u32::from(column) * u32::from(width) + 128) / 256).max(1)
}

/// Device pixels available to either side of a snapped inside stroke.
fn travel(pitch: (u16, u16), width: u8, vertical: bool) -> u32 {
    let span = if vertical { pitch.0 } else { pitch.1 };
    u32::from(span).saturating_sub(thickness(pitch.0, width))
}

/// Displace a band to leave the requested gap on its inner side. Clamp both
/// gaps to at least one pixel. The clearance rounds down on exact ties,
/// matching the reference dialog's eight pixels on a 17-pixel-wide grid.
fn offset(pitch: (u16, u16), width: u8, vertical: bool, clearance: u16) -> Option<u16> {
    let column = u32::from(pitch.0);
    let travel = travel(pitch, width, vertical);
    if travel < 2 {
        return None;
    }
    let gap = ((column * u32::from(clearance) + 127) / 256).clamp(1, travel - 1);
    Some(((256 * (travel - gap) + travel / 2) / travel).clamp(1, 255) as u16)
}

/// Standalone outlines in a single widget may require different fallbacks.
/// All panes of the same row, however, must agree at their junctions.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Contour {
    /// Order of the node that owns the outline.
    order: usize,
    /// Individual frame unless connected to the other panes in this row.
    frame: Option<usize>,
}

/// Visible half-strokes in a single dedicated cell.
#[derive(Default)]
struct SupportingCell {
    /// Which outlines must share a rendering profile.
    contour: Contour,
    /// Presence of a pane seam through the body of this cell.
    shared: bool,
    /// One winner per perimeter half, before converting shared columns.
    halves: [Option<Claim>; 8],
}

/// One pass over the visible supporting cells, in row-major order.
#[derive(Default)]
pub(super) struct Rims(BTreeMap<usize, SupportingCell>);

impl Rims {
    /// A pane contributes its own half of a top or bottom rule. Keep both
    /// vertical claims for the two pane colors, regardless of priority.
    pub(super) fn accept(&mut self, owner: Painter, rim: &Rim, claim: Claim) {
        let slot = claim.slot;
        let Some(cell) = rim.cells.get(&slot.index) else {
            return;
        };
        if let Some(east) = cell.east
            && !slot.vertical()
            && east != (slot.segment % 2 != 0)
        {
            return;
        }
        let contour = Contour {
            order: owner.order,
            frame: (!rim.shared).then_some(claim.frame),
        };
        let entry = self.0.entry(slot.index).or_default();
        if entry.contour != contour {
            *entry = SupportingCell {
                contour,
                ..SupportingCell::default()
            };
        }
        entry.shared |= cell.east.is_some();
        let incumbent = &mut entry.halves[slot.segment];
        if incumbent
            .as_ref()
            .is_none_or(|old| claim.rank() >= old.rank())
        {
            *incumbent = Some(claim);
        }
    }

    /// Keep connected contours on a single rendering profile. If an
    /// undisplaced side would touch exterior text, drop the whole side
    /// including its end cells instead of cutting a notch at every glyph.
    pub(super) fn paint(mut self, buf: &mut TermBuf, frames: &[Frame], features: FrameFeatures) {
        let pitch = features.pitch.unwrap_or((17, 37));
        let mut base = BTreeSet::new();
        for cell in self.0.values() {
            if !cell.can_displace(frames, features, pitch) {
                base.insert(cell.contour);
            }
        }
        let mut omit = BTreeSet::new();
        for cell in self.0.values().filter(|c| base.contains(&c.contour)) {
            for claim in cell.halves.iter().flatten() {
                if cell.shared && claim.slot.vertical() {
                    continue;
                }
                if claim
                    .slot
                    .edge(buf.size)
                    .1
                    .is_some_and(|i| needs_gap(buf, i))
                {
                    omit.insert((cell.contour, claim.slot.side()));
                }
            }
        }
        // Clearances are properties of the assembled surface. Restoring
        // one letter must not suppress a stroke in the next cell.
        self.0.retain(|&index, cell| {
            let displaced = !base.contains(&cell.contour);
            !(occupied(buf, index)
                || cell.abuts_text(buf, displaced)
                || !displaced
                    && cell.halves.iter().flatten().any(|claim| {
                        let vertical = claim.slot.vertical();
                        let space = travel(pitch, claim.stroke.width, vertical);
                        if cell.shared && vertical {
                            space < 2
                        } else {
                            space == 0 || omit.contains(&(cell.contour, claim.slot.side()))
                        }
                    }))
        });
        let retain =
            features.color && features.junction && features.overlay_fills && features.overlay_gap;
        for (&index, cell) in &self.0 {
            let displaced = !base.contains(&cell.contour);
            let text = if retain && displaced {
                cell.text(frames, pitch).filter(|(letter, _)| {
                    letter.span.clone().all(|i| {
                        i == index
                            || self.0.get(&i).is_some_and(|other| {
                                other.contour == cell.contour
                                    && other
                                        .text(frames, pitch)
                                        .is_some_and(|(part, _)| part.span == letter.span)
                            })
                    })
                })
            } else {
                None
            };
            let mut paint = Paint {
                buf,
                frames,
                features,
                index,
                pitch,
                displaced,
                text: text.is_some(),
            };
            let mut set = paint.compose(cell);
            if let Some((letter, background)) = text
                && let Some(junction) = &mut set.junction
                && junction.overlay_fills
            {
                junction.gap = Some(paint.fill(Channel::Gap, background));
                letter.restore(paint.buf, index);
            }
            paint.buf.borders.insert(index, set);
        }
    }
}

impl SupportingCell {
    /// Narrow vertical strips retain their usual blank cell. A horizontal
    /// strip, including an elbow or T, has room to reveal part of a letter
    /// when its exterior is wider than the snapped gap.
    fn text<'a>(&self, frames: &'a [Frame], pitch: (u16, u16)) -> Option<(&'a Letter, &'a Sample)> {
        let horizontal = self
            .halves
            .iter()
            .flatten()
            .find(|claim| !claim.slot.vertical())?;
        let index = horizontal.slot.index;
        let rim = frames[horizontal.frame].rim.as_ref()?;
        let width = horizontal.stroke.width;
        let distance = offset(pitch, width, false, rim.clearance)?;
        let sample = rim.cells.get(&index)?;
        let letter = sample.letter.as_deref()?;
        // B snaps ties toward the top, including for the reflected band.
        let travel = travel(pitch, width, false);
        let snap = |y: u16| (travel * u32::from(y) + 127) / 256;
        let outside = if horizontal.slot.segment < 2 {
            snap(distance)
        } else {
            travel - snap(256 - distance)
        };
        if outside <= thickness(pitch.0, width) {
            return None;
        }
        if self.shared {
            // Without a stem, compose emits ordinary segments. They
            // cannot cover text, even the second half of a wide glyph.
            self.divider(0)?;
            // Only the two independently sampled panes of a complete T
            // can agree on a backdrop. An internal seam has no exterior.
            for claim in self.halves.iter().flatten() {
                let peer = frames[claim.frame].rim.as_ref()?.cells.get(&index)?;
                if peer.letter.as_deref() != Some(letter) || peer.inside.is_none() {
                    return None;
                }
            }
        }
        Some((letter, &sample.outside))
    }

    /// An open end runs all the way to the next cell even when the line is
    /// inset. An elbow stops it short, except across the bar of a shared T.
    fn abuts_text(&self, buf: &TermBuf, displaced: bool) -> bool {
        self.halves.iter().flatten().any(|claim| {
            let end = [3, 1, 0, 2][claim.slot.segment % 4];
            if displaced && !(self.shared && end % 2 == 1) && self.halves[end * 2].is_some() {
                return false;
            }
            let edge = Slot {
                index: claim.slot.index,
                segment: end * 2,
            };
            edge.edge(buf.size).1.is_some_and(|i| needs_gap(buf, i))
        })
    }

    /// Select the winning vertical half on a shared pane divider.
    fn divider(&self, half: usize) -> Option<&Claim> {
        [
            self.halves[2 + half].as_ref(),
            self.halves[6 + half].as_ref(),
        ]
        .into_iter()
        .flatten()
        .max_by_key(|claim| claim.rank())
    }

    /// Select a complete contour when all of its strokes can be displaced.
    fn can_displace(&self, frames: &[Frame], features: FrameFeatures, pitch: (u16, u16)) -> bool {
        if !(features.offset
            && features.style
            && features.round
            && features.radius
            && features.outside)
        {
            return false;
        }
        // One supporting cell cannot have two T ends or two inside gaps
        // wider than the space left between opposite strokes.
        if (self.halves[0].is_some() && self.halves[4].is_some())
            || (!self.shared && self.halves[2].is_some() && self.halves[6].is_some())
        {
            return false;
        }
        let stem = self.divider(0).filter(|_| self.shared);
        let junction = stem.is_some();
        let mut ink = None;
        let mut horizontal = None;
        for claim in self.halves.iter().flatten() {
            let Some(rim) = &frames[claim.frame].rim else {
                return false;
            };
            let vertical = claim.slot.vertical();
            let stroke = claim.stroke;
            if (rim.shared && !features.junction)
                || stroke.style != Style::Solid
                || travel(pitch, stroke.width, vertical) < 2
            {
                return false;
            }
            // A B-only peer would give the entire bar the stem color.
            // Fall back together before any of the row has been emitted.
            if !vertical
                && features.color
                && !features.arm_colors
                && stem.is_some_and(|s| !s.same_ink(claim))
            {
                return false;
            }
            let color = (stroke.width, stroke.color, &claim.motion);
            if !junction && ink.replace(color).is_some_and(|old| old != color) {
                return false;
            }
            // A T and its neighbors each have their own wire width. They
            // must agree on the actual snapped band at the current pitch.
            let band = (thickness(pitch.0, stroke.width), rim.clearance);
            if junction
                && !vertical
                && (travel(pitch, stroke.width, true) < 2
                    || horizontal.replace(band).is_some_and(|old| old != band))
            {
                return false;
            }
        }
        let (sides, _) = self.halves.as_chunks::<2>();
        sides.iter().all(|[a, b]| a.is_some() == b.is_some())
    }
}

/// One cell's geometry and the motion sink shared by all of its samples.
struct Paint<'a> {
    /// Final border sets and component motions.
    buf: &'a mut TermBuf,
    /// Outline provenance, including both sides of a divider.
    frames: &'a [Frame],
    /// Negotiated host support.
    features: FrameFeatures,
    /// Target physical index.
    index: usize,
    /// Cell width and height in device pixels.
    pitch: (u16, u16),
    /// All cells of the connected frame support the extensions.
    displaced: bool,
    /// This horizontal rim can retain its complete backdrop grapheme.
    text: bool,
}

impl Paint<'_> {
    /// Resolve one component at rest, retaining its animated color channel.
    fn fill(&mut self, channel: Channel, sample: &Sample) -> Outside {
        if !self.features.color {
            return Outside::Default;
        }
        if let Some(motion) = &sample.motion {
            self.buf
                .border_motion
                .insert((self.index, channel), motion.clone());
        }
        sample.color
    }

    /// Preserve arbitration before reducing colors or patterns for the host.
    fn stroke(&mut self, channel: Channel, claim: &Claim, above: bool) -> Stroke {
        let mut stroke = claim.stroke;
        stroke.placement = Placement::Inside;
        if above {
            stroke.layer = Layer::Above;
        }
        if !self.features.style {
            stroke.style = Style::Solid;
        }
        if !self.features.priority {
            stroke.priority = 0;
        }
        if !self.features.color {
            stroke.color = Color::Foreground;
        } else if let Some(motion) = &claim.motion {
            self.buf
                .border_motion
                .insert((self.index, channel), motion.clone());
        }
        stroke
    }

    /// Build a junction or the reserved perimeter, including base fallback.
    fn compose(&mut self, cell: &SupportingCell) -> BorderSet {
        let mut set = BorderSet::default();
        let above = cell.halves.iter().flatten().any(|claim| claim.gutter);
        if cell.shared
            && self.displaced
            && let Some(stem) = cell.divider(0)
        {
            set.junction = Some(self.junction(cell, stem, above));
            return set;
        }
        if !cell.shared
            && self.displaced
            && self.features.color
            && self.features.junction
            && self.features.overlay_fills
            && let Some(overlay) = self.overlay(cell)
        {
            set.junction = Some(overlay);
            return set;
        }
        for claim in cell.halves.iter().flatten() {
            let segment = claim.slot.segment;
            let vertical = claim.slot.vertical();
            if cell.shared && vertical {
                continue;
            }
            let mut stroke = self.stroke(Channel::Ink(segment), claim, above);
            if self.displaced
                && let Some(rim) = &self.frames[claim.frame].rim
            {
                stroke.offset =
                    offset(self.pitch, stroke.width, vertical, rim.clearance).unwrap_or_default();
            }
            set.segments[segment] = Some(stroke);
        }
        if cell.shared {
            for i in 0..2 {
                if let Some(claim) = cell.divider(i) {
                    set.segments[10 + i] = Some(self.stroke(Channel::Ink(10 + i), claim, above));
                }
            }
        }
        self.corners(cell, &mut set);
        set
    }

    /// Convert the complete sides of one displaced cell to a straight
    /// junction or an elbow. Only the panel quadrants cover the image.
    fn overlay(&mut self, cell: &SupportingCell) -> Option<Junction> {
        let claim = cell.halves.iter().flatten().next()?;
        let frame = &self.frames[claim.frame];
        let rim = frame.rim.as_ref()?;
        let tile = rim.cells.get(&self.index)?.tile.as_ref();
        if tile.is_none() && !self.text {
            return None;
        }
        let [top, right, bottom, left] = [0, 2, 4, 6].map(|i| cell.halves[i].is_some());
        // The mask uses NW, NE, SE, SW order, starting at the low bit.
        let (arms, inside, corner) = match (top, right, bottom, left) {
            (true, false, false, false) => (768, 0b1100, None),
            (false, true, false, false) => (3072, 0b1001, None),
            (false, false, true, false) => (768, 0b0011, None),
            (false, false, false, true) => (3072, 0b0110, None),
            (true, false, false, true) => (2560, 0b0100, Some(0)),
            (true, true, false, false) => (2304, 0b1000, Some(1)),
            (false, true, true, false) => (1280, 0b0001, Some(2)),
            (false, false, true, true) => (1536, 0b0010, Some(3)),
            _ => return None,
        };
        let radius = corner
            .and_then(|i: usize| frame.corners[i].as_ref())
            .filter(|corner| corner.index == self.index)
            .map_or(0, |corner| corner.radius);
        let position = |vertical, near: bool, far: bool| {
            if !near && !far {
                return Some(128);
            }
            let n = offset(self.pitch, claim.stroke.width, vertical, rim.clearance)?;
            Some(if near { n } else { 256 - n })
        };
        let x = position(true, left, right)?;
        let y = position(false, top, bottom)?;
        let panel = ground(self.buf, self.index);
        let stroke = self.stroke(Channel::Junction, claim, true);
        let fills = array::from_fn(|i| {
            (inside & (1 << i) != 0).then(|| self.fill(Channel::Fill(i), &panel))
        });
        if let Some(tile) = tile {
            tile.restore(self.buf, self.index);
        }
        Some(Junction {
            gap: None,
            arms,
            x,
            y,
            width: stroke.width,
            layer: stroke.layer,
            color: stroke.color,
            arm_colors: [None; 4],
            radius,
            fills,
            overlay_fills: true,
        })
    }

    /// Only a free, continuous elbow can carry its original rounding.
    fn corners(&mut self, cell: &SupportingCell, set: &mut BorderSet) {
        let Some(first) = cell.halves.iter().flatten().next() else {
            return;
        };
        let frames = self.frames;
        let frame = &frames[first.frame];
        if !cell.shared && self.features.round && self.features.outside {
            for (i, (horizontal, vertical)) in
                [(0, 6), (1, 2), (5, 3), (4, 7)].into_iter().enumerate()
            {
                if let Some(corner) = &frame.corners[i]
                    && corner.sample.is_some()
                    && corner.index == self.index
                    && set.segments[horizontal].is_some()
                    && set.segments[vertical].is_some()
                {
                    set.joints |= 1 << i;
                    if self.features.radius {
                        set.radius = Some(set.radius.unwrap_or(corner.radius).min(corner.radius));
                    }
                }
            }
        }
        if (self.displaced || set.joints != 0)
            && let Some(ground) = frame
                .rim
                .as_ref()
                .and_then(|rim| rim.cells.get(&self.index))
        {
            set.outside = Some(self.fill(Channel::Outside, &ground.outside));
        }
    }

    /// The top or bottom bar has two arms. A vertical divider has one
    /// connected exterior region and a distinct fill for each adjacent pane.
    fn junction(&mut self, cell: &SupportingCell, stem: &Claim, above: bool) -> Junction {
        let frames = self.frames;
        let mut panes = [None; 2];
        let mut tiles = [None; 2];
        let mut outside = None;
        for claim in cell.halves.iter().flatten() {
            if let Some(rim) = &frames[claim.frame].rim
                && let Some(sample) = rim.cells.get(&self.index)
                && let Some(east) = sample.east
            {
                panes[usize::from(east)] = sample.inside.as_ref();
                tiles[usize::from(east)] = sample.tile.as_ref();
                outside = Some(&sample.outside);
            }
        }
        let [west, east] = panes;
        let bar = cell
            .halves
            .iter()
            .flatten()
            .filter(|claim| !claim.slot.vertical())
            .max_by_key(|claim| claim.rank());
        // At the ends of a divider, preserve the picture above or below
        // the T only if both panes sampled the same tile and cover their
        // own interiors. The rest of the divider has no exterior.
        let overlay = tiles[0].filter(|_| {
            bar.is_some()
                && self.features.color
                && self.features.overlay_fills
                && west.is_some()
                && east.is_some()
                && tiles[0] == tiles[1]
        });
        if let Some(tile) = overlay {
            tile.restore(self.buf, self.index);
            outside = None;
        }
        let overlay_fills = overlay.is_some() || self.text;
        if self.text {
            outside = None;
        }
        let above = above || overlay_fills;
        // The divider owns the center. Each pane keeps its horizontal
        // half even when the other pane wins the divider.
        let stroke = self.stroke(Channel::Junction, stem, above);
        let mut arm_colors = [None; 4];
        if self.features.color
            && self.features.arm_colors
            && let Some(bar) = bar
        {
            let start = bar.slot.segment & !1;
            for (i, claim) in cell.halves[start..start + 2].iter().enumerate() {
                if let Some(arm) = claim
                    && !arm.same_ink(stem)
                {
                    arm_colors[i] = Some(self.stroke(Channel::Arm(i), arm, above).color);
                }
            }
        }
        // A thumb can make the stem thicker, but the T must remain flush
        // with the horizontal bands that meet it on both sides.
        let width = bar.map_or(stroke.width, |bar| bar.stroke.width);
        let (arms, y, regions) = if let Some(bar) = bar
            && let Some(rim) = &frames[bar.frame].rim
        {
            let y = offset(self.pitch, width, false, rim.clearance).unwrap_or(128);
            if bar.slot.segment < 2 {
                (2816, y, [outside, outside, east, west])
            } else {
                (1792, 256 - y, [west, east, outside, outside])
            }
        } else {
            (3072, 128, [west, east, east, west])
        };
        Junction {
            arms,
            x: 128,
            y,
            width,
            layer: stroke.layer,
            color: stroke.color,
            arm_colors,
            overlay_fills,
            gap: None,
            radius: 0,
            fills: array::from_fn(|i| regions[i].map(|sample| self.fill(Channel::Fill(i), sample))),
        }
    }
}
