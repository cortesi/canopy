//! One pending perimeter per frame. The ordinary cell remains the backdrop
//! until every writer, track and overlapping frame has had its turn.

use std::{collections::BTreeMap, mem, ops::Range};

use itty_protocol::{Arms, Direction, Junction, Style};

use super::{MotionStyle, TermBuf};
use crate::{
    NodeId,
    error::Result,
    geom::{Point, Rect},
    input::mouse::FrameFeatures,
    render::{EdgeRole, EdgeStroke, Pattern, Side},
    style::{Color, MotionClocks, ResolvedStyle},
};

/// Choose the visible arms and backgrounds of each physical cell.
mod rules;

/// One independently animated component of a final rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Channel {
    /// Center and arms with the same paint source.
    Junction,
    /// Track outside a fractional thumb.
    Track,
    /// Independently colored arm in protocol mask order.
    Arm(usize),
    /// One quadrant of the panel or exterior.
    Fill(usize),
    /// Clearance around a stroke over backdrop text.
    Gap,
}

impl Channel {
    /// The terminal ignores glyph rendition when painting a rule.
    pub(super) fn apply(self, rule: &mut Junction, motion: &MotionStyle, clocks: &MotionClocks) {
        let style = motion.resolve(clocks);
        match self {
            Self::Junction => rule.color = style.fg.border_color(),
            Self::Track => {
                if let Some(span) = &mut rule.span {
                    span.color = style.fg.border_color();
                }
            }
            Self::Arm(i) => rule.arm_colors[i] = Some(style.fg.border_color()),
            Self::Fill(i) => rule.fills[i] = Some(style.bg.outside()),
            Self::Gap => rule.gap = Some(style.bg.outside()),
        }
    }
}

/// Animated components by physical cell.
pub(super) type BorderMotion = BTreeMap<(usize, Channel), Box<MotionStyle>>;

/// A node's place in the current paint traversal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Painter {
    /// Widget declaring a frame or painting a cell.
    node: Option<NodeId>,
    /// Monotonic visit number.
    order: usize,
    /// Visit number of the enclosing overlay, zero for the base surface.
    surface: usize,
}

/// Background at rest and its optional animated paint.
#[derive(Clone, Debug, PartialEq)]
struct Ground {
    /// Preserve the original color for the ordinary cell.
    color: Color,
    /// A later write cannot change a declared ground.
    motion: Option<Box<MotionStyle>>,
}

impl Ground {
    /// Capture only the background. The glyph and any image placement stay
    /// in the buffer, including the partner of a wide character.
    fn sample(buf: &TermBuf, index: usize) -> Self {
        let base = buf.grapheme_span(index).map_or(index, |span| span.start);
        Self {
            color: buf.cells[index].style.bg,
            motion: buf.background_motion(base).map(Box::new),
        }
    }

    /// Make one blank after a wide span, if any, has been split.
    fn blank(&self, buf: &mut TermBuf, index: usize, fg: Color) {
        let style = ResolvedStyle::new(fg, self.color, Default::default());
        buf.cells[index].set(' ', style);
        if let Some(motion) = &self.motion {
            let width = buf.size.w as usize;
            let rect = Rect::new((index % width) as u32, (index / width) as u32, 1, 1);
            buf.set_motion(rect, |_| (**motion).clone());
        } else {
            buf.clear_motion(index);
        }
    }
}

/// Properties shared by every supporting cell of one outline.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Frame {
    /// Node and surface declaring the frame.
    owner: Painter,
    /// Top left, top right, bottom right, bottom left.
    radii: [Option<u16>; 4],
    /// Desired inside distance in 1/256 columns.
    clearance: u16,
    /// Left and right divider columns.
    shared: [bool; 2],
    /// Owns the stem of a shared divider.
    focused: bool,
    /// Center the top band, including its corners and divider ends.
    center_top: bool,
    /// Some of the outline lies over the glyphs or pictures of a widget
    /// that painted earlier. No widget has to declare that it floats.
    covers: bool,
    /// Width and pattern of each supporting side, before track decoration.
    sides: [Option<(u8, Style)>; 4],
}

/// Paint on one side, after controls have declared their preferences.
#[derive(Clone, Debug, PartialEq)]
struct Ink {
    /// Wire width in 1/256 of a column.
    width: u8,
    /// Independent pattern for a straight track or mark.
    style: Style,
    /// Resolved foreground and animation.
    paint: Ground,
    /// Interaction state, independent of pane ownership.
    role: EdgeRole,
    /// Only the two cells at the ends of a moving thumb need a second ink.
    partial: Option<Box<PartialInk>>,
}

/// The two paint sources at a thumb endpoint share the same pane grounds.
#[derive(Clone, Debug, PartialEq)]
struct PartialInk {
    /// Thumb interval in 256ths of this cell.
    portion: Range<u16>,
    /// Underlying rule, absent on a thumb-only strip.
    track: Option<Ink>,
}

/// A pane's contribution to a cell. A divider has two contributions.
#[derive(Clone, Debug, PartialEq)]
struct Pane {
    /// Index into this scene's frame table.
    frame: usize,
    /// True for the east pane at a seam, absent away from seams.
    east: Option<bool>,
    /// The panel's declared fill, including inherited backgrounds.
    ground: Ground,
    /// Match ordinary panel blanks so each row can use one SGR run.
    foreground: Color,
    /// Clockwise from the top.
    sides: [Option<Ink>; 4],
}

/// One physical cell of a frame, including a possible pane seam.
#[derive(Clone, Debug, PartialEq)]
struct Rim {
    /// First declaration.
    first: Pane,
    /// Opposite pane when both share this column.
    peer: Option<Box<Pane>>,
    /// Sides explicitly removed at this position.
    masked: [bool; 4],
}

/// All frame declarations above one original cell. A real write separates
/// successive stacks. Opaque panel bodies need no representation here.
#[derive(Clone, Debug, PartialEq)]
struct Pending {
    /// The surface behind the bottom rim.
    outside: Ground,
    /// Declaration order from the lowest visible perimeter up.
    levels: Vec<Rim>,
    /// Last actual write to this position, including a blank.
    writer: Option<Painter>,
    /// A write to another column destroyed the old grapheme.
    invalidated: bool,
    /// The last write belongs to an inline title, including its spaces.
    title: bool,
}

/// Only these glyph-mode writes affect perpendicular title clearance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Glyph {
    /// A declared rule with an upward or downward arm.
    Stem {
        /// Actual directions of the painted glyph.
        arms: Arms,
        /// Horizontal rule that survives if a title interrupts a T.
        bar: Option<char>,
    },
    /// Part of the fitted title, including its clear spaces.
    Tab,
}

/// Temporary storage scales with the declared perimeter.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Scene {
    /// Optional stroke extensions negotiated for this frame.
    features: itty_protocol::Features,
    /// Current point in the widget traversal.
    painter: Painter,
    /// One entry per outline.
    frames: Vec<Frame>,
    /// Only visible supporting cells.
    cells: BTreeMap<usize, Pending>,
    /// Vertical glyphs and tabs outside the native perimeter.
    glyphs: BTreeMap<usize, Glyph>,
}

impl Scene {
    /// Retain a narrower thumb on peers without half-column strokes.
    fn max_width(&self) -> u8 {
        if self.features.wide_junction { 128 } else { 64 }
    }

    /// Identity bound to this render pass.
    pub(super) fn node(&self) -> Option<NodeId> {
        self.painter.node
    }

    /// Does a wide write cross a pending edge?
    pub(super) fn intersects(&self, range: Range<usize>) -> bool {
        !self.cells.is_empty() && self.cells.range(range).next().is_some()
    }

    /// Forget overwritten roles even when the replacement looks identical.
    fn clear_glyphs(&mut self, range: Range<usize>) {
        if !self.glyphs.is_empty() {
            if range.len() == 1 {
                self.glyphs.remove(&range.start);
            } else {
                self.glyphs.extract_if(range, |_, _| true).for_each(drop);
            }
        }
    }

    /// A visible tab can belong to a native frame or its glyph fallback.
    fn title_at(&self, index: usize) -> bool {
        match self.cells.get(&index) {
            Some(pending) => pending.title,
            None => self.glyphs.get(&index) == Some(&Glyph::Tab),
        }
    }

    /// Record actual writes, including empty fills.
    pub(super) fn cover(&mut self, range: Range<usize>) {
        self.clear_glyphs(range.clone());
        if !self.cells.is_empty() {
            for (_, pending) in self.cells.range_mut(range) {
                pending.writer = Some(self.painter);
                pending.title = false;
            }
        }
    }

    /// An erased continuation loses its old letter, but the writer only
    /// owns the columns that it explicitly wrote.
    pub(super) fn invalidate(&mut self, range: Range<usize>) {
        self.clear_glyphs(range.clone());
        if !self.cells.is_empty() {
            for (_, pending) in self.cells.range_mut(range) {
                pending.invalidated = true;
                pending.title = false;
            }
        }
    }
}

impl TermBuf {
    /// Enter a node, starting a new surface at each modal or overlay.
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

    /// Restore the caller's surface while retaining monotonic paint order.
    pub(crate) fn end_node(&mut self, surface: usize) {
        self.scene.painter.surface = surface;
    }

    /// Record geometry separately from the paint on each side.
    pub(crate) fn start_frame(
        &mut self,
        radii: [Option<u16>; 4],
        clearance: u16,
        shared: [bool; 2],
    ) -> usize {
        let slot = self.scene.frames.len();
        self.scene.frames.push(Frame {
            owner: self.scene.painter,
            radii,
            clearance,
            shared,
            focused: false,
            center_top: false,
            covers: false,
            sides: [None; 4],
        });
        slot
    }

    /// A title anywhere in a connected row centers every pane's top band.
    pub(crate) fn center_top(&mut self, frame: usize) {
        if let Some(frame) = self.scene.frames.get_mut(frame) {
            frame.center_top = true;
        }
    }

    /// Remember only vertical glyphs for composition. The optional trace
    /// separately records all glyph roles within its requested region.
    pub(crate) fn frame_glyphs(&mut self, rect: Rect, arms: Arms, role: EdgeRole) {
        self.observe_glyphs(rect, arms, role);
        if (arms.contains(Direction::Up) || arms.contains(Direction::Down))
            && let Some(area) = self.rect().intersect(rect)
        {
            for y in area.tl.y..area.bottom() {
                let start = y as usize * self.size.w as usize + area.tl.x as usize;
                for i in start..start + area.w as usize {
                    self.scene.glyphs.insert(i, Glyph::Stem { arms, bar: None });
                }
            }
        }
    }

    /// Keep the owning pane's straight glyph alongside the original T.
    pub(crate) fn frame_tee(&mut self, at: Point, arms: Arms, horizontal: char) -> Result<()> {
        let Some(i) = self.idx(at) else { return Ok(()) };
        let horizontal = super::cell_character(horizontal)?;
        self.observe_glyphs(Rect::new(at.x, at.y, 1, 1), arms, EdgeRole::Frame);
        self.scene.glyphs.insert(
            i,
            Glyph::Stem {
                arms,
                bar: Some(horizontal),
            },
        );
        Ok(())
    }

    /// Protect the complete fitted span from perpendicular stems. The
    /// ordinary text write already took ownership of the supporting cells.
    pub(crate) fn title_span(&mut self, area: Rect) {
        let Some(area) = self.rect().intersect(area) else {
            return;
        };
        let Some(start) = self.idx(area.tl) else {
            return;
        };
        for i in start..start + area.w as usize {
            if let Some(pending) = self.scene.cells.get_mut(&i) {
                pending.title = true;
            } else {
                self.scene.glyphs.insert(i, Glyph::Tab);
            }
        }
    }

    /// Set ownership before either pane starts painting.
    pub(crate) fn focus_frame(&mut self, frame: usize, focused: bool) -> [bool; 2] {
        let Some(frame) = self.scene.frames.get_mut(frame) else {
            return [false; 2];
        };
        frame.focused = focused;
        frame.shared
    }

    /// A nested blank or unfilled box sees the declared panel color.
    pub(super) fn pending_ground(&self, index: usize) -> Option<(Color, Option<MotionStyle>)> {
        let pending = self.scene.cells.get(&index)?;
        if pending.writer.is_some() {
            return None;
        }
        let ground = &pending.levels.last()?.owner(&self.scene.frames).ground;
        Some((ground.color, ground.motion.as_deref().cloned()))
    }

    /// Split a blanked wide span into individual backgrounds. Save motion
    /// before replacing its base. The surviving columns keep their own color.
    pub(super) fn blank_backdrop(&mut self, span: Range<usize>) {
        let motion = self.background_motion(span.start);
        for i in span.clone() {
            let bg = self.cells[i].style.bg;
            self.cells[i].set(' ', ResolvedStyle::new(bg, bg, Default::default()));
        }
        self.clear_motion_range(span.clone());
        if let Some(motion) = motion {
            let width = self.size.w as usize;
            self.set_motion(
                Rect::new(
                    (span.start % width) as u32,
                    (span.start / width) as u32,
                    span.len() as u32,
                    1,
                ),
                |_| motion.clone(),
            );
        }
    }

    /// Add one pending cell. Sample all shared panes against the same
    /// exterior, even when only the second pane has an explicit fill.
    pub(crate) fn reserve_cell(
        &mut self,
        frame: usize,
        at: Point,
        east: Option<bool>,
        fill: Option<(ResolvedStyle, Option<Box<MotionStyle>>)>,
    ) {
        let Some(index) = self.idx(at) else { return };
        let covers = rules::occupied(self, index);
        let Some(info) = self.scene.frames.get_mut(frame) else {
            return;
        };
        info.covers |= covers;
        let owner = info.owner;
        if self
            .observations
            .as_ref()
            .and_then(|o| o.sample.as_ref())
            .is_some_and(|s| s.index == index)
        {
            let under = self.frame_content(at);
            if let Some(sample) = self.observations.as_mut().and_then(|o| o.sample.as_mut()) {
                sample.under = under;
            }
        }
        let pending = self.scene.cells.get(&index).filter(|p| p.writer.is_none());
        let levels = pending.map_or(&[][..], |p| p.levels.as_slice());
        if let Some(top) = levels.last()
            && (top.first.frame == frame || top.peer.as_ref().is_some_and(|p| p.frame == frame))
        {
            return;
        }
        let shared = levels.last().is_some_and(|top| {
            east.is_some()
                && top.first.east == east.map(|e| !e)
                && top.peer.is_none()
                && self.scene.frames[top.first.frame].owner == owner
        });
        let exterior = pending.is_none().then(|| Ground::sample(self, index));
        let foreground = fill.as_ref().map(|(style, _)| style.fg);
        let ground = match fill {
            Some((style, motion)) => Ground {
                color: style.bg,
                motion,
            },
            None => {
                let below = levels.iter().rev().nth(usize::from(shared));
                if let Some(below) = below {
                    below.owner(&self.scene.frames).ground.clone()
                } else if let Some(pending) = pending {
                    pending.outside.clone()
                } else {
                    Ground::sample(self, index)
                }
            }
        };
        let pane = Pane {
            frame,
            east,
            foreground: foreground.unwrap_or(ground.color),
            ground,
            sides: Default::default(),
        };
        if let Some(outside) = exterior {
            self.scene.cells.insert(
                index,
                Pending {
                    outside,
                    levels: Vec::with_capacity(1),
                    writer: None,
                    invalidated: false,
                    title: false,
                },
            );
        }
        if let Some(pending) = self.scene.cells.get_mut(&index) {
            if shared && let Some(top) = pending.levels.last_mut() {
                top.peer = Some(Box::new(pane));
            } else {
                pending.levels.push(Rim {
                    first: pane,
                    peer: None,
                    masked: [false; 4],
                });
            }
        }
    }

    /// Limit the entire scene to strokes the receiver can display.
    pub(crate) fn set_border_features(&mut self, features: Option<itty_protocol::Features>) {
        self.scene.features = features.unwrap_or_default();
    }

    /// Select one decoration per side. A plain track signals the need for
    /// a monochrome cue but keeps the underlying frame's ink.
    pub(crate) fn claim_edge(
        &mut self,
        frame: usize,
        at: Point,
        side: Side,
        stroke: EdgeStroke<'_>,
        (color, motion): (Color, Option<Box<MotionStyle>>),
        portion: Range<u16>,
    ) {
        let Some(index) = self.idx(at) else { return };
        let width = stroke.width.clamp(1, self.scene.max_width());
        let Some(pane) = self
            .scene
            .cells
            .get_mut(&index)
            .and_then(|pending| pending.levels.last_mut())
            .and_then(|rim| rim.pane(frame))
        else {
            return;
        };
        let style = match stroke.pattern {
            Pattern::Solid => Style::Solid,
            Pattern::Double => Style::Double,
            Pattern::Dashed => Style::Dashed,
            Pattern::Dotted => Style::Dotted,
        };
        let support = &mut self.scene.frames[frame].sides[side as usize];
        if stroke.role == EdgeRole::Frame || (stroke.role == EdgeRole::Track && support.is_none()) {
            *support = Some((width, style));
        }
        let slot = &mut pane.sides[side as usize];
        let mut role = stroke.role;
        if let Some(existing) = slot {
            if role == EdgeRole::Track && existing.role == EdgeRole::Frame {
                existing.role = EdgeRole::Track;
                return;
            }
            if role == EdgeRole::Frame && existing.role == EdgeRole::Track {
                role = EdgeRole::Track;
            } else if existing.role > role {
                return;
            }
        }
        let partial = (self.scene.features.junction_span
            && role >= EdgeRole::Thumb
            && style == Style::Solid
            && portion != (0..256))
            .then(|| {
                Box::new(PartialInk {
                    portion,
                    track: slot.take(),
                })
            });
        *slot = Some(Ink {
            width,
            style,
            paint: Ground { color, motion },
            role,
            partial,
        });
    }

    /// Preserve the owner's style and motion, including the sampled bar
    /// owner in a trace. Only the glyph and its visible directions change.
    fn retain_glyph_bar(&mut self, index: usize, horizontal: char) {
        let cell = &mut self.cells[index];
        cell.set(horizontal, cell.style);
        let Some(obs) = &mut self.observations else {
            return;
        };
        if let Some(arms) = obs.glyphs.get_mut(&index) {
            *arms = Arms::LEFT_RIGHT;
        }
        if let Some(sample) = &mut obs.sample
            && sample.index == index
        {
            sample.stem = None;
        }
    }

    /// Stop a perpendicular glyph one cell short of the tab. A T keeps
    /// its bar and paint. A straight divider leaves only its background.
    /// Wait until later overlays can no longer replace either cell.
    fn clear_title_stems(&mut self, scene: &Scene) {
        let width = self.size.w as usize;
        for (&i, glyph) in &scene.glyphs {
            let Glyph::Stem { arms, bar } = *glyph else {
                continue;
            };
            if scene.cells.get(&i).is_some_and(|p| p.writer.is_none()) {
                continue;
            }
            if (arms.contains(Direction::Up) && i >= width && scene.title_at(i - width))
                || (arms.contains(Direction::Down) && scene.title_at(i + width))
            {
                if let Some(horizontal) = bar {
                    self.retain_glyph_bar(i, horizontal);
                } else {
                    let ground = Ground::sample(self, i);
                    ground.blank(self, i, ground.color);
                    self.cover(i..i + 1);
                }
            }
        }
    }

    /// Resolve every visible cell before retaining any backdrop text.
    pub(crate) fn compose_borders(
        &mut self,
        features: FrameFeatures,
        ancestor: impl Fn(NodeId, NodeId) -> bool,
    ) {
        let scene = mem::take(&mut self.scene);
        self.clear_title_stems(&scene);
        rules::compose(self, &scene, features, ancestor);
    }

    /// A shared divider's mask belongs to both panes.
    pub(crate) fn mask_edge(&mut self, frame: usize, at: Point, side: Side) {
        let Some(index) = self.idx(at) else { return };
        if let Some(rim) = self
            .scene
            .cells
            .get_mut(&index)
            .and_then(|pending| pending.levels.last_mut())
            && rim.pane(frame).is_some()
        {
            rim.masked[side as usize] = true;
        }
    }
}

#[cfg(test)]
mod tests;
