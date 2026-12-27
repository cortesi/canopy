//! Resolve visible physical half-segments once the tree has painted.
//!
//! Only cells supporting a claim or its opposite need an opaque writer.
//! Geometry uses doubled coordinates so that connectivity distinguishes
//! the two ends and the midpoint of each cell edge.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, btree_map::Entry},
    mem,
    ops::Range,
};

use itty_protocol::{BorderSet, Color, Layer, Outside, Placement, Stroke, Style};

use super::{MotionStyle, TermBuf};
use crate::{
    NodeId,
    geom::{Point, Size},
    input::mouse::FrameFeatures,
    render::PLACEHOLDER_CHAR,
    style::MotionClocks,
};

/// Displaced strokes in dedicated cells and shared pane junctions.
mod reserved;

/// One animated component of a cell's border set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Channel {
    /// Foreground of this half-segment.
    Ink(usize),
    /// Original background behind the cutout.
    Outside,
    /// Center and all arms without overrides.
    Junction,
    /// Independent foreground in mask order.
    Arm(usize),
    /// One quadrant of a junction background in clockwise wire order.
    Fill(usize),
    /// Clearance around a stroke that clips backdrop letters.
    Gap,
}

impl Channel {
    /// Apply just the selected paint to the cell's current border set.
    pub(super) fn apply(self, set: &mut BorderSet, motion: &MotionStyle, clocks: &MotionClocks) {
        let style = motion.resolve(clocks);
        match self {
            Self::Ink(segment) => {
                if let Some(stroke) = &mut set.segments[segment] {
                    stroke.color = style.fg.border_color();
                }
            }
            Self::Outside => set.outside = Some(style.bg.outside()),
            Self::Junction => {
                if let Some(point) = &mut set.junction {
                    point.color = style.fg.border_color();
                }
            }
            Self::Arm(i) => {
                if let Some(point) = &mut set.junction {
                    point.arm_colors[i] = Some(style.fg.border_color());
                }
            }
            Self::Gap => {
                if let Some(point) = &mut set.junction {
                    point.gap = Some(style.bg.outside());
                }
            }
            Self::Fill(quadrant) => {
                if let Some(point) = &mut set.junction {
                    point.fills[quadrant] = Some(style.bg.outside());
                }
            }
        }
    }
}

/// Animated components by supporting physical cell.
pub(super) type BorderMotion = BTreeMap<(usize, Channel), Box<MotionStyle>>;

/// A node's place in the current paint traversal.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct Painter {
    /// Node declaring a claim or covering a cell.
    node: Option<NodeId>,
    /// Preorder index, unique even when the tree recycles node slots.
    order: usize,
    /// Paint order of the root of this overlay or modal. Zero for the base.
    surface: usize,
}

/// A background sample saved before the outline's own fill.
#[derive(Clone, Debug, PartialEq)]
struct Sample {
    /// Resolved background at rest.
    color: Outside,
    /// Underlying motion retained independently of subsequent text writes.
    motion: Option<Box<MotionStyle>>,
}

/// A rounded corner request.
#[derive(Clone, Debug, PartialEq)]
struct Corner {
    /// Supporting physical cell.
    index: usize,
    /// Requested radius.
    radius: u16,
    /// A flat cutout is unavailable over an image. A reserved rim can
    /// still round the corner by retaining the original tile.
    sample: Option<Sample>,
}

/// Shared provenance and saved colors for one outline.
#[derive(Clone, Debug, PartialEq)]
struct Frame {
    /// The node and surface that declared this frame.
    owner: Painter,
    /// Clockwise from top left.
    corners: [Option<Corner>; 4],
    /// Additional samples for an outline with dedicated supporting cells.
    rim: Option<reserved::Rim>,
}

/// The physical place where two claims for a monochrome track meet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Mask {
    /// Ordinary claims touch on the boundary between neighboring cells.
    Edge(Half),
    /// Both panes use the same physical column for their common divider.
    Divider(usize, bool),
}

impl Frame {
    /// The east and west names of a shared divider refer to one stroke.
    fn mask(&self, slot: Slot, half: Half) -> Mask {
        if half.vertical && self.rim.as_ref().is_some_and(|rim| rim.divider(slot.index)) {
            Mask::Divider(slot.index, half.second)
        } else {
            Mask::Edge(half)
        }
    }
}

/// One candidate supporting cell and its protocol segment number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Slot {
    /// Row-major cell index.
    index: usize,
    /// Segment in protocol order, including the half.
    segment: usize,
}

impl Slot {
    /// Physical side in clockwise order, starting at the top.
    fn side(self) -> usize {
        self.segment / 2
    }

    /// The right and left sides support vertical strokes.
    fn vertical(self) -> bool {
        self.side() % 2 == 1
    }

    /// Physical boundary and index of the opposite supporting cell if any.
    fn edge(self, size: Size) -> (Half, Option<usize>) {
        let width = size.w as usize;
        let x = (self.index % width) as u32;
        let y = (self.index / width) as u32;
        let side = self.side();
        let opposite = match side {
            0 => self.index.checked_sub(width),
            1 => (x + 1 < size.w).then_some(self.index + 1),
            2 => (y + 1 < size.h).then_some(self.index + width),
            _ => (x > 0).then(|| self.index - 1),
        };
        (
            Half {
                vertical: self.vertical(),
                x: x + u32::from(side == 1),
                y: y + u32::from(side == 2),
                second: self.segment % 2 == 1,
            },
            opposite,
        )
    }

    /// The lower or right cell supports the top or left edge.
    fn preferred(self) -> bool {
        matches!(self.side(), 0 | 3)
    }
}

/// A physical half, independent of which side declared it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Half {
    /// Column of the full edge's start vertex.
    x: u32,
    /// Row of the full edge's start vertex.
    y: u32,
    /// Vertical when true, horizontal otherwise.
    vertical: bool,
    /// Right or bottom half.
    second: bool,
}

/// A full vertex or a midpoint, on one surface only.
type Vertex = (usize, u64, u64);

impl Half {
    /// The full vertex first, then the midpoint.
    fn endpoints(self, surface: usize) -> [Vertex; 2] {
        let x = u64::from(self.x) * 2;
        let y = u64::from(self.y) * 2;
        let dx = u64::from(!self.vertical);
        let dy = u64::from(self.vertical);
        let end = u64::from(self.second) * 2;
        [
            (surface, x + dx * end, y + dy * end),
            (surface, x + dx, y + dy),
        ]
    }
}

/// One declared half-stroke.
#[derive(Debug, Clone, PartialEq)]
struct Claim {
    /// Index of the enclosing outline.
    frame: usize,
    /// Cell and segment in the unclipped frame.
    slot: Slot,
    /// The other supporting cell, absent only at a physical screen rim.
    opposite: Option<usize>,
    /// Ink at rest after resolving effects and gradients.
    stroke: Stroke,
    /// Optional animated ink.
    motion: Option<Box<MotionStyle>>,
    /// This slot is a physical scrollbar gutter.
    gutter: bool,
}

impl Claim {
    /// Matching colors can diverge on a later animation tick.
    fn same_ink(&self, other: &Self) -> bool {
        self.stroke.color == other.stroke.color && self.motion == other.motion
    }

    /// Later declarations win a tie on the same side. The caller visits
    /// them in order and replaces a winner on equality.
    fn rank(&self) -> (u8, u8, bool) {
        (
            self.stroke.priority,
            self.stroke.width,
            self.slot.preferred(),
        )
    }
}

/// Visible declarations for one physical half after occlusion.
struct Winner {
    /// Winning ink and provenance.
    ink: Claim,
    /// Surface containing the winning declarations.
    surface: usize,
    /// Both eligible supporting slots, right or lower last.
    slots: [Option<Slot>; 2],
    /// The scrolling pane retains its gutter even if the neighbor wins.
    gutter: Option<Slot>,
    /// Connectivity endpoints on the surface.
    ends: [Vertex; 2],
    /// Final slot, fixed once the component's placement is known.
    target: Slot,
}

impl Winner {
    /// Start a physical half with its first visible candidate.
    fn new(half: Half, surface: usize, claim: Claim) -> Self {
        let mut slots = [None; 2];
        slots[usize::from(claim.slot.preferred())] = Some(claim.slot);
        Self {
            surface,
            slots,
            gutter: claim.gutter.then_some(claim.slot),
            ends: half.endpoints(surface),
            target: claim.slot,
            ink: claim,
        }
    }

    /// Preserve both possible placements while selecting just one ink.
    fn accept(&mut self, claim: Claim) {
        self.slots[usize::from(claim.slot.preferred())] = Some(claim.slot);
        if claim.gutter {
            self.gutter = Some(claim.slot);
        }
        if claim.rank() >= self.ink.rank() {
            self.target = claim.slot;
            self.ink = claim;
        }
    }

    /// A rim or gutter forces inside strokes on the entire component.
    fn needs_inside(&self) -> bool {
        self.gutter.is_some() || self.ink.opposite.is_none()
    }

    /// Never move to a cell that has no visible candidate.
    fn place_inside(&mut self) {
        self.ink.stroke.placement = Placement::Inside;
        self.target = self.gutter.or(self.slots[1]).unwrap_or(self.ink.slot);
    }
}

/// Accumulated sparse paint state. No plain text cell stores an outline,
/// owner, timestamp or pointer.
#[derive(Default, Clone, Debug, PartialEq)]
pub(super) struct Scene {
    /// Current node, ordering and surface.
    painter: Painter,
    /// One record per outline declaration.
    frames: Vec<Frame>,
    /// Candidates in declaration order.
    claims: Vec<(Half, Claim)>,
    /// Latest actual writes at cells watched by pending claims.
    writers: BTreeMap<usize, Painter>,
    /// Explicit gaps in monochrome track markings, by surface.
    masks: BTreeSet<(usize, Mask)>,
}

impl Scene {
    /// Record actual opaque writes, including blank fills and both partners
    /// when a write clears a wide grapheme.
    pub(super) fn cover(&mut self, range: Range<usize>) {
        if !self.writers.is_empty() {
            for (_, writer) in self.writers.range_mut(range) {
                *writer = self.painter;
            }
        }
    }

    /// Descendants preserve their frame on the same surface. An opaque
    /// overlay also hides a lower claim just across its perimeter.
    fn visible(
        &self,
        half: Half,
        claim: &Claim,
        ancestor: &impl Fn(NodeId, NodeId) -> bool,
    ) -> bool {
        let frame = &self.frames[claim.frame];
        let owner = frame.owner;
        if !self.masks.is_empty()
            && self
                .masks
                .contains(&(owner.surface, frame.mask(claim.slot, half)))
        {
            return false;
        }
        if let Some(writer) = self.writers.get(&claim.slot.index)
            && writer.order > owner.order
            && (writer.surface != owner.surface
                || !owner
                    .node
                    .zip(writer.node)
                    .is_some_and(|(a, b)| ancestor(a, b)))
        {
            return false;
        }
        !claim
            .opposite
            .and_then(|index| self.writers.get(&index))
            .is_some_and(|writer| {
                writer.order > owner.order && writer.surface != owner.surface && writer.surface != 0
            })
    }

    /// Resolve competing declarations. A later independent surface owns a
    /// coincident edge without inheriting the lower surface's connectivity.
    fn winners(
        &mut self,
        ancestor: impl Fn(NodeId, NodeId) -> bool,
    ) -> (Vec<Winner>, reserved::Rims) {
        let mut winners = BTreeMap::new();
        let mut rims = reserved::Rims::default();
        for (half, claim) in mem::take(&mut self.claims) {
            if !self.visible(half, &claim, &ancestor) {
                continue;
            }
            let frame = &self.frames[claim.frame];
            if let Some(rim) = &frame.rim {
                rims.accept(frame.owner, rim, claim);
                continue;
            }
            let surface = frame.owner.surface;
            match winners.entry(half) {
                Entry::Vacant(entry) => {
                    entry.insert(Winner::new(half, surface, claim));
                }
                Entry::Occupied(mut entry) => {
                    let winner = entry.get_mut();
                    if winner.surface == surface {
                        winner.accept(claim);
                    } else {
                        *winner = Winner::new(half, surface, claim);
                    }
                }
            }
        }
        (winners.into_values().collect(), rims)
    }
}

/// Incident half-segments at each vertex and edge midpoint.
type Incidence = HashMap<Vertex, Vec<usize>>;

/// Walk each component once and propagate its placement before emitting
/// any strokes. Midpoints connect only contiguous halves.
fn place(arms: &mut [Winner]) -> Incidence {
    let mut incidence = Incidence::new();
    for (index, arm) in arms.iter().enumerate() {
        for vertex in arm.ends {
            incidence.entry(vertex).or_default().push(index);
        }
    }
    let mut visited = vec![false; arms.len()];
    let mut component = Vec::new();
    for start in 0..arms.len() {
        if visited[start] {
            continue;
        }
        component.clear();
        component.push(start);
        visited[start] = true;
        let mut next = 0;
        let mut inside = false;
        while next < component.len() {
            let arm = &arms[component[next]];
            next += 1;
            inside |= arm.needs_inside();
            for end in arm.ends {
                for &other in &incidence[&end] {
                    if !visited[other] {
                        visited[other] = true;
                        component.push(other);
                    }
                }
            }
        }
        if inside {
            for &index in &component {
                arms[index].place_inside();
            }
        }
    }
    incidence
}

/// A cell can store only one outside color and radius. Keep the smallest
/// radius and square the cell if unrelated samples conflict.
struct Joints<'a> {
    /// Shared lower background, including its independent motion.
    sample: &'a Sample,
    /// Smallest requested radius.
    radius: u16,
    /// Zero permanently disqualifies a conflicting set.
    mask: u8,
}

/// A free elbow must still be supported by both of its original winners
/// in its own cell. No branch, midpoint, relocated or mixed-frame joint
/// can qualify.
fn elbow<'a>(frames: &'a [Frame], a: &Winner, b: &Winner) -> Option<(u8, &'a Corner)> {
    if a.ink.frame != b.ink.frame
        || a.target.index != b.target.index
        || a.target != a.ink.slot
        || b.target != b.ink.slot
    {
        return None;
    }
    let pair = (1 << a.target.segment) | (1 << b.target.segment);
    let number = match pair {
        65 => 0,  // top left, left top
        6 => 1,   // top right, right top
        40 => 2,  // bottom right, right bottom
        144 => 3, // bottom left, left bottom
        _ => return None,
    };
    let corner = frames[a.ink.frame].corners[number].as_ref()?;
    (corner.index == a.target.index).then_some((1 << number, corner))
}

/// Resolve rounded corners only after the incident arms and placement
/// are final. Shared joints in one cell receive the same attributes.
fn joints<'a>(
    frames: &'a [Frame],
    arms: &[Winner],
    incidence: &Incidence,
    color: bool,
) -> BTreeMap<usize, Joints<'a>> {
    let mut cells: BTreeMap<usize, Joints<'a>> = BTreeMap::new();
    for ends in incidence.values() {
        let [a, b] = ends.as_slice() else {
            continue;
        };
        let Some((bit, corner)) = elbow(frames, &arms[*a], &arms[*b]) else {
            continue;
        };
        let Some(sample) = &corner.sample else {
            continue;
        };
        cells
            .entry(corner.index)
            .and_modify(|joint| {
                if joint.mask == 0 || (color && joint.sample != sample) {
                    joint.mask = 0;
                } else {
                    joint.mask |= bit;
                    joint.radius = joint.radius.min(corner.radius);
                }
            })
            .or_insert(Joints {
                mask: bit,
                radius: corner.radius,
                sample,
            });
    }
    cells
}

impl TermBuf {
    /// Enter one widget's paint pass. Preserve the caller's surface across
    /// recursion; the order counter is monotonic across the whole scene.
    pub(crate) fn begin_node(&mut self, node: NodeId, overlay: bool) -> usize {
        let painter = &mut self.scene.painter;
        let previous = painter.surface;
        painter.node = Some(node);
        painter.order += 1;
        if overlay {
            painter.surface = painter.order;
        }
        previous
    }

    /// Leave a subtree, returning subsequent siblings to their own surface.
    pub(crate) fn end_node(&mut self, surface: usize) {
        self.scene.painter.surface = surface;
    }

    /// Preserve each requested radius even when the corner covers an image
    /// and the terminal needs overlay fills to draw it.
    pub(crate) fn sample_outline(&mut self, points: [Option<(Point, u16)>; 4]) -> usize {
        let corners = points.map(|point| {
            let (at, radius) = point?;
            let index = self.idx(at)?;
            let sample =
                (self.cells[index].ch != PLACEHOLDER_CHAR).then(|| reserved::ground(self, index));
            Some(Corner {
                index,
                radius,
                sample,
            })
        });
        let slot = self.scene.frames.len();
        self.scene.frames.push(Frame {
            owner: self.scene.painter,
            corners,
            rim: None,
        });
        slot
    }

    /// Record the exposed background along each displaced side.
    pub(crate) fn reserve_frame(
        &mut self,
        frame: usize,
        clearance: u16,
        shared: bool,
        points: impl Iterator<Item = (Point, Option<bool>)>,
    ) {
        let rim = reserved::Rim::sample(self, clearance, shared, points);
        if let Some(frame) = self.scene.frames.get_mut(frame) {
            frame.rim = Some(rim);
        }
    }

    /// Suppress the same physical half regardless of which side would win.
    pub(crate) fn mask_edge(&mut self, frame: usize, at: Point, segment: usize) {
        let (Some(frame), Some(index)) = (self.scene.frames.get(frame), self.idx(at)) else {
            return;
        };
        let slot = Slot { index, segment };
        let (half, _) = slot.edge(self.size);
        self.scene
            .masks
            .insert((frame.owner.surface, frame.mask(slot, half)));
    }

    /// Store a clipped claim and watch for subsequent opaque writes on
    /// this edge. Unrelated text cells need no extra storage.
    pub(crate) fn claim_edge(
        &mut self,
        frame: usize,
        at: Point,
        segment: usize,
        stroke: Stroke,
        gutter: bool,
        motion: Option<Box<MotionStyle>>,
    ) {
        let Some(index) = self.idx(at) else {
            return;
        };
        let Some(outline) = self.scene.frames.get(frame) else {
            return;
        };
        let slot = Slot { index, segment };
        let (half, mut opposite) = slot.edge(self.size);
        if let Some(rim) = &outline.rim {
            // This stroke is wholly within its own cell. An overlay on
            // the far side cannot cover it.
            opposite = None;
            if rim.needs_ground(index) {
                let sample = reserved::ground(self, index);
                if let Some(rim) = &mut self.scene.frames[frame].rim {
                    rim.set_ground(index, sample);
                }
            }
        }
        self.scene.writers.entry(index).or_default();
        if let Some(neighbor) = opposite {
            self.scene.writers.entry(neighbor).or_default();
        }
        self.scene.claims.push((
            half,
            Claim {
                frame,
                slot,
                opposite,
                stroke,
                motion,
                gutter,
            },
        ));
    }

    /// Finish the sparse surface after all opaque writes and before cursor
    /// overlays. The emitted buffer retains only resolved sets and motion.
    pub(crate) fn compose_borders(
        &mut self,
        features: FrameFeatures,
        ancestor: impl Fn(NodeId, NodeId) -> bool,
    ) {
        let mut scene = mem::take(&mut self.scene);
        if scene.claims.is_empty() {
            return;
        }
        let (mut arms, rims) = scene.winners(ancestor);
        let incidence = place(&mut arms);
        // Resolve priorities before dropping unsupported attributes. The
        // resulting capture, motion schedule and diff all describe the same
        // strokes. A cutout always needs a fill on a Canopy background.
        if features.round && features.outside {
            for (index, joint) in joints(&scene.frames, &arms, &incidence, features.color) {
                if joint.mask == 0 {
                    continue;
                }
                let set = self.borders.entry(index).or_default();
                set.joints = joint.mask;
                set.radius = features.radius.then_some(joint.radius);
                set.outside = Some(if features.color {
                    joint.sample.color
                } else {
                    Outside::Default
                });
                if features.color
                    && let Some(motion) = &joint.sample.motion
                {
                    self.border_motion
                        .insert((index, Channel::Outside), motion.clone());
                }
            }
        }
        for arm in arms {
            let Slot { index, segment } = arm.target;
            let mut stroke = arm.ink.stroke;
            // A child may have installed an image since the parent declared
            // the frame. Either supporting cell can cover a centered stroke.
            let image = |at: usize| self.cells[at].ch == PLACEHOLDER_CHAR;
            if arm.gutter.is_some()
                || image(arm.ink.slot.index)
                || arm.ink.opposite.is_some_and(image)
            {
                stroke.layer = Layer::Above;
            }
            if !features.style {
                stroke.style = Style::Solid;
            }
            if !features.priority {
                stroke.priority = 0;
            }
            if !features.color {
                stroke.color = Color::Foreground;
            }
            self.borders.entry(index).or_default().segments[segment] = Some(stroke);
            if features.color
                && let Some(motion) = arm.ink.motion
            {
                self.border_motion
                    .insert((index, Channel::Ink(segment)), motion);
            }
        }
        // A centered arc extends into the vertical arm's neighbor, but
        // inherits its layer from the horizontal arm. Keep that arc above
        // the same image without raising the rest of the horizontal edge.
        for set in self.borders.values_mut().filter(|set| set.joints != 0) {
            for (joint, horizontal, vertical) in [(1, 0, 6), (2, 1, 2), (4, 5, 3), (8, 4, 7)] {
                if set.joints & joint != 0
                    && set.segments[vertical].is_some_and(|stroke| stroke.layer == Layer::Above)
                    && let Some(stroke) = &mut set.segments[horizontal]
                    && stroke.placement == Placement::Centered
                {
                    stroke.layer = Layer::Above;
                }
            }
        }
        rims.paint(self, &scene.frames, features);
    }
}

#[cfg(test)]
mod tests;
