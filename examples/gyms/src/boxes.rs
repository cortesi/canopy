//! Box gym: every variant of the box model on one screen.
//!
//! Three connected panes share their dividers along the top. Each independent
//! frame below them shows one look: the four line patterns, then sides in two
//! colors, captions in every slot, a lone rule, open sides, and ASCII. A
//! setting applies to all of them at once, so each look shows with each
//! width, clearance, radius, padding, ground, scrollbar and title.
//!
//! Focus moves between the boxes and recolors them in place. Any look can
//! also float over the others, where the keys that move focus move the box
//! instead. Its rules then cross text, a picture, dividers, thumbs and the
//! rules of the frames.
//!
//! The digits and letters around the edge of a frame's content count its
//! columns and rows. They show the bounds of the content, the clear space
//! beside each rule, and how far the content has scrolled.

use std::time::Duration;

use canopy::{
    CanopyBuilder, Context, EventOutcome, NodeId, Register, ScriptEnum, TypedId, ViewContext,
    Widget, derive_commands,
    error::{Error, Result},
    geom::{Line, Point, PointI32, Rect, Size},
    input::{Event, mouse},
    layout::{CanvasContext, Direction, Edges, FrameMode, Layout, LayoutOverride, ScrollOp},
    render::Render,
    runtime::FramePreference,
    style::{StyleRules, themes::Palette},
    text::{Span, Truncate},
};
use canopy_widgets::{
    Band, BoxGlyphs, Caption, CaptionPlacement, Columns, Container, Corner, Corners, Frame,
    FrameSpec, ImageView, Pattern, Radius, Track,
};
use image::{Rgba, RgbaImage};

use crate::{fixed_row, flex_row};

/// Focus keys apply among the boxes, and the same keys move a floating box.
const DEFAULT_BINDINGS: &str = r#"
root.default_bindings()
nav.default_bindings()
canopy.keymap({
    path = "box_gym",
    { key = "Tab", description = "Next box", action = command.root.focus("next") },
    { key = "BackTab", description = "Previous box", action = command.root.focus("prev") },
    { key = { "H", "shift-Left" }, description = "Scroll left", action = "canopy.nav.left" },
    { key = { "J", "shift-Down" }, description = "Scroll down", action = "canopy.nav.down" },
    { key = { "K", "shift-Up" }, description = "Scroll up", action = "canopy.nav.up" },
    { key = { "L", "shift-Right" }, description = "Scroll right", action = "canopy.nav.right" },
    { key = "Enter", description = "Float a copy of the box, or put it back", action = command.box_gym.float() },
    { key = "Esc", description = "Put the floating box back", action = command.box_gym.land() },
    { key = "w", description = "Rule width", action = command.box_gym.adjust("width") },
    { key = "c", description = "Clearance beside the rules", action = command.box_gym.adjust("clearance") },
    { key = "r", description = "Corner radius", action = command.box_gym.adjust("radius") },
    { key = "p", description = "Padding", action = command.box_gym.adjust("padding") },
    { key = "f", description = "Fill the boxes or leave them clear", action = command.box_gym.adjust("fill") },
    { key = "s", description = "Scrollbars", action = command.box_gym.adjust("scrollbars") },
    { key = "t", description = "Title placement", action = command.box_gym.adjust("titles") },
    { key = "m", description = "Draw rules or glyphs", action = command.box_gym.toggle_glyphs() },
    { key = "0", description = "Reset", action = command.box_gym.reset() },
})
canopy.keymap({
    path = "boxes/**/",
    { key = { "h", "Left" }, description = "Focus left", action = command.root.focus("left") },
    { key = { "j", "Down" }, description = "Focus down", action = command.root.focus("down") },
    { key = { "k", "Up" }, description = "Focus up", action = command.root.focus("up") },
    { key = { "l", "Right" }, description = "Focus right", action = command.root.focus("right") },
})
canopy.keymap({
    path = "floating/**/",
    { key = { "h", "Left" }, description = "Move the box left", action = command.box_gym.nudge(-1, 0) },
    { key = { "j", "Down" }, description = "Move the box down", action = command.box_gym.nudge(0, 1) },
    { key = { "k", "Up" }, description = "Move the box up", action = command.box_gym.nudge(0, -1) },
    { key = { "l", "Right" }, description = "Move the box right", action = command.box_gym.nudge(1, 0) },
})
"#;

/// Stroke widths in 256ths of a column, the stock one first.
const WIDTHS: [u8; 4] = [24, 40, 64, 12];
/// Width from which the glyph fallback uses thick lines.
const THICK: u8 = 48;
/// Clearances in 256ths of a column, the stock one first.
const CLEARANCES: [u16; 5] = [128, 192, 256, 0, 64];
/// Corner radii in 256ths of a column. Zero stands for square corners.
const RADII: [u16; 4] = [96, 160, 256, 0];
/// Paddings in whole cells.
const PADDINGS: [u32; 3] = [0, 1, 2];
/// Title placements. The last releases the header.
const TITLES: [(&str, Option<CaptionPlacement>); 3] = [
    ("inline", Some(CaptionPlacement::Inline)),
    ("separate", Some(CaptionPlacement::Separate)),
    ("off", None),
];
/// Canvas cells for each visible cell of a body that scrolls. Four steps then
/// move a thumb by one cell.
const OVERFLOW: u32 = 4;

/// Rows of a floating box over panes too short to hold it.
const LEAST_ROWS: u32 = 5;

/// Prose in the panes, so that a floating box crosses words, wide characters
/// and combining marks.
const PROSE: [&str; 4] = [
    "Winding paths through the valley",
    "wide 界 cafe\u{301} and quick jumps",
    "Higher ground beyond the ridge",
    "Long shadows across the meadow",
];

/// One setting of every box.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ScriptEnum)]
pub enum Setting {
    /// Width of the rules.
    Width,
    /// Space between a rule and the content beside it.
    Clearance,
    /// Radius of the corners of solid boxes.
    Radius,
    /// Cells between a box and its content.
    Padding,
    /// Whether the boxes paint a ground.
    Fill,
    /// Whether the content overflows into scrollbars.
    Scrollbars,
    /// Where the titles go.
    Titles,
}

/// The settings, as indices into the values above.
#[derive(Clone, Copy, Default)]
struct Settings {
    /// Index in [`WIDTHS`].
    width: usize,
    /// Index in [`CLEARANCES`].
    clearance: usize,
    /// Index in [`RADII`].
    radius: usize,
    /// Index in [`PADDINGS`].
    padding: usize,
    /// Leave the grounds clear.
    clear: bool,
    /// Fit the content to its box and reserve no tracks.
    fitted: bool,
    /// Index in [`TITLES`].
    titles: usize,
}

impl Settings {
    /// Advance one setting to its next value.
    fn cycle(&mut self, setting: Setting) {
        let next = |index: &mut usize, count: usize| *index = (*index + 1) % count;
        match setting {
            Setting::Width => next(&mut self.width, WIDTHS.len()),
            Setting::Clearance => next(&mut self.clearance, CLEARANCES.len()),
            Setting::Radius => next(&mut self.radius, RADII.len()),
            Setting::Padding => next(&mut self.padding, PADDINGS.len()),
            Setting::Fill => self.clear = !self.clear,
            Setting::Scrollbars => self.fitted = !self.fitted,
            Setting::Titles => next(&mut self.titles, TITLES.len()),
        }
    }
}

/// Where a box stands, which decides its ground.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    /// Beside the other boxes.
    Resting,
    /// Over the other boxes. It keeps an opaque ground.
    Floating,
}

impl Place {
    /// Style path of the ground, or an empty one that leaves the box clear.
    fn ground(self, s: Settings, focused: bool) -> &'static str {
        match self {
            Self::Floating => "box/floating/ground",
            Self::Resting if s.clear => "",
            Self::Resting if focused => "box/focused/ground",
            Self::Resting => "box/ground",
        }
    }
}

/// What one independent frame shows of the box model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    /// The stock outline. The panes use it as well.
    Solid,
    /// Two rails.
    Double,
    /// Dashes.
    Dashed,
    /// Dots.
    Dotted,
    /// Two colors, which meet in two square corners between two round ones.
    Mixed,
    /// A caption in each slot of the header and the footer, and a title on a
    /// ground of its own.
    Bands,
    /// A single titled rule.
    Group,
    /// No right or bottom rule, so the thumbs stand alone.
    Open,
    /// ASCII characters in every mode.
    Ascii,
}

/// The independent frames, by row.
const LOOKS: [&[Look]; 2] = [
    &[Look::Solid, Look::Double, Look::Dashed, Look::Dotted],
    &[
        Look::Mixed,
        Look::Bands,
        Look::Group,
        Look::Open,
        Look::Ascii,
    ],
];

impl Look {
    /// Title of the frame.
    fn title(self) -> &'static str {
        match self {
            Self::Solid => "Solid",
            Self::Double => "Double",
            Self::Dashed => "Dashed",
            Self::Dotted => "Dotted",
            Self::Mixed => "Mixed",
            Self::Bands => "Bands",
            Self::Group => "Group",
            Self::Open => "Open",
            Self::Ascii => "ASCII",
        }
    }

    /// Build the frame with or without focus. Focus recolors the rules and
    /// the ground, and moves nothing.
    fn spec(self, s: Settings, place: Place, focused: bool) -> Result<FrameSpec> {
        let mut spec = match self {
            Self::Group => FrameSpec::group(),
            Self::Ascii => FrameSpec::ascii(),
            _ => FrameSpec::outline(""),
        };
        let width = WIDTHS[s.width];
        spec.set_outline(if focused { "box/focused" } else { "box/rule" }, width)?;
        spec.clearance = CLEARANCES[s.clearance];
        spec.padding = Edges::all(PADDINGS[s.padding]);
        let ground = place.ground(s, focused);
        spec.fill = (!ground.is_empty()).then(|| ground.into());
        if !s.fitted {
            spec.vertical = Track::RuleAndThumb;
            spec.horizontal = Track::RuleAndThumb;
        }
        let round = match RADII[s.radius] {
            0 => Corners::default(),
            radius => Corners::all(Corner::Round(Radius::new(radius)?)),
        };
        match self {
            Self::Solid | Self::Bands | Self::Mixed | Self::Open => {
                spec.corners = round;
                spec.fallback = if width >= THICK {
                    BoxGlyphs::SINGLE_THICK
                } else if RADII[s.radius] == 0 {
                    BoxGlyphs::SINGLE
                } else {
                    BoxGlyphs::ROUND
                };
            }
            Self::Double => {
                spec.pattern = Pattern::Double;
                spec.fallback = BoxGlyphs::DOUBLE;
            }
            Self::Dashed => spec.pattern = Pattern::Dashed,
            Self::Dotted => spec.pattern = Pattern::Dotted,
            Self::Group | Self::Ascii => {}
        }
        match self {
            Self::Mixed => {
                spec.sides.right = Some("box/accent".into());
                spec.sides.bottom = Some("box/accent".into());
            }
            Self::Open => {
                spec.sides.right = None;
                spec.sides.bottom = None;
                if !s.fitted {
                    spec.vertical = Track::Thumb;
                    spec.horizontal = Track::Thumb;
                }
            }
            Self::Group => {
                spec.vertical = Track::Off;
                spec.horizontal = Track::Off;
            }
            _ => {}
        }
        let caption = |style: &str, text: &str| {
            Some(Caption {
                text: text.into(),
                style: style.into(),
                truncate: Truncate::End,
            })
        };
        if let Some(placement) = TITLES[s.titles].1 {
            spec.caption_placement = placement;
            spec.header = Some(match self {
                Self::Bands => Band {
                    start: caption("box/tab", self.title()),
                    end: caption("box/label", "●"),
                },
                _ => Band {
                    start: caption("frame/title", self.title()),
                    end: None,
                },
            });
        }
        if self == Self::Bands {
            spec.footer = Some(Band {
                start: caption("box/label", "foot"),
                end: caption("box/label", "end"),
            });
        }
        Ok(spec)
    }

    /// Build one of the connected panes, which take the solid outline, a
    /// vertical track, and titles from their row.
    fn pane(s: Settings, focused: bool) -> Result<FrameSpec> {
        let mut spec = Self::Solid.spec(s, Place::Resting, focused)?;
        spec.horizontal = Track::Off;
        spec.header = spec.header.map(|_| Band::default());
        Ok(spec)
    }
}

/// What a body draws.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Content {
    /// Lines of text to the edges.
    Prose,
    /// A ruler around the edges, and the size of the content inside it.
    Ruler,
}

/// The body of a box.
struct Specimen {
    /// What to draw.
    content: Content,
    /// Whether the canvas is wider and higher than the view.
    overflow: [bool; 2],
    /// Grounds of the box without and with focus, under the text.
    grounds: [&'static str; 2],
}

impl Specimen {
    /// Construct a body that fits its box until the settings apply.
    fn new(content: Content) -> Self {
        Self {
            content,
            overflow: [false; 2],
            grounds: [""; 2],
        }
    }

    /// Follow the box around this body.
    fn apply(&mut self, spec: &FrameSpec, s: Settings, place: Place) {
        self.overflow = [spec.horizontal, spec.vertical].map(|track| track != Track::Off);
        self.grounds = [false, true].map(|focused| place.ground(s, focused));
    }
}

impl Widget for Specimen {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }

    fn canvas(&self, view: Size, _ctx: &CanvasContext) -> Size {
        let [w, h] = self.overflow.map(|over| if over { OVERFLOW } else { 1 });
        Size::new(view.w.saturating_mul(w), view.h.saturating_mul(h))
    }

    fn render(&mut self, r: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let view = ctx.view();
        let area = view.view_rect_local();
        if area.is_empty() {
            return Ok(());
        }
        let Point { x: left, y: top } = view.scroll;
        let line = |y| Line::new(area.tl.x, area.tl.y + y, area.w);
        let ground = self.grounds[usize::from(ctx.is_focused())];
        let mut put =
            |line, style: &str, text: &str| r.spans_over(line, ground, [Span::new(style, text)]);
        if self.content == Content::Prose {
            for y in 0..area.h {
                let row = top + y;
                let text = PROSE[row as usize % PROSE.len()];
                put(line(y), "box/label", &format!("{row:02} {text}"))?;
            }
            return Ok(());
        }
        // Tall digits run along the top and letters with descenders along the
        // bottom, so that ink comes as near to each rule as text can.
        let ruler = |first: char| {
            (0..area.w)
                .map(|x| char::from(first as u8 + ((left + x) % 10) as u8))
                .collect::<String>()
        };
        for y in 0..area.h {
            let digit = ((top + y) % 10).to_string();
            for x in [0, area.w - 1] {
                let cell = Line::new(area.tl.x + x, area.tl.y + y, 1);
                put(cell, "box/ruler", &digit)?;
            }
        }
        put(line(0), "box/ruler", &ruler('0'))?;
        if area.h > 1 {
            put(line(area.h - 1), "box/ruler", &ruler('a'))?;
        }
        let size = format!("{} × {}", area.w, area.h);
        let width = size.chars().count() as u32;
        if area.h > 2 && area.w > width + 2 {
            let at = Point::new(
                area.tl.x + (area.w - width) / 2,
                area.tl.y + (area.h - 1) / 2,
            );
            put(Line::new(at.x, at.y, width), "box/label", &size)?;
        }
        Ok(())
    }
}

/// The values of the settings, and the way that this session draws frames.
struct Readout {
    /// The settings to show.
    settings: Settings,
}

impl Widget for Readout {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn render(&mut self, r: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let s = self.settings;
        let text = format!(
            " width {}  clearance {}  radius {}  pad {}  {}  titles {}  {}",
            WIDTHS[s.width],
            CLEARANCES[s.clearance],
            RADII[s.radius],
            PADDINGS[s.padding],
            if s.clear { "clear" } else { "filled" },
            TITLES[s.titles].0,
            ctx.frame_session().mode.name(),
        );
        let row = ctx.view().view_rect_local();
        r.text("box/label", Line::new(row.tl.x, row.tl.y, row.w), &text)
    }
}

/// Places the floating box. Pointer input beside the box reaches the boxes
/// behind it.
struct Host;

impl Widget for Host {
    fn layout(&self) -> Layout {
        Layout::fill().direction(Direction::Stack)
    }

    fn accept_pointer(&self, _ctx: &dyn ViewContext) -> bool {
        false
    }
}

/// An independent frame and its body.
#[derive(Clone, Copy)]
struct Framed {
    /// The frame.
    frame: TypedId<Frame>,
    /// Its body, which takes the focus.
    body: TypedId<Specimen>,
    /// What the frame shows.
    look: Look,
}

impl Framed {
    /// Mount a frame of `look` under `parent`.
    fn mount(c: &mut dyn Context, parent: impl Into<NodeId>, look: Look) -> Result<Self> {
        let frame = c.add_child(parent, Frame::new())?;
        let body = c.add_child(frame, Specimen::new(Content::Ruler))?;
        Ok(Self { frame, body, look })
    }

    /// Restyle the mounted frame, so that focus and scroll positions stay.
    fn apply(&self, c: &mut dyn Context, s: Settings, place: Place) -> Result<()> {
        let normal = self.look.spec(s, place, false)?;
        let focused = self.look.spec(s, place, true)?;
        c.update(self.body, |body: &mut Specimen| {
            body.apply(&normal, s, place);
        })?;
        c.update(self.frame, |frame: &mut Frame| {
            frame.set_spec(normal, focused)
        })??;
        Ok(())
    }
}

/// The mounted nodes, which stay through every change.
struct Nodes {
    /// The values above the boxes.
    readout: TypedId<Readout>,
    /// The row that owns the connected frames.
    row: TypedId<Columns>,
    /// Text on either side of a picture.
    panes: [NodeId; 3],
    /// The independent frames.
    frames: Vec<Framed>,
    /// Holds the floating box in place.
    host: TypedId<Host>,
    /// The floating box.
    floating: Framed,
}

impl Nodes {
    /// Return each box that rests on the screen: the node that takes its
    /// focus, and its look.
    fn boxes(&self) -> impl Iterator<Item = (NodeId, Look)> {
        let panes = self.panes.iter().map(|&pane| (pane, Look::Solid));
        panes.chain(self.frames.iter().map(|f| (f.body.into(), f.look)))
    }
}

/// The box gym.
#[derive(Default)]
pub struct BoxGym {
    /// The settings of every box.
    settings: Settings,
    /// The mounted nodes.
    nodes: Option<Nodes>,
    /// The box that the floating one copies, and that takes the focus back.
    source: Option<NodeId>,
    /// Cells from the place where a box starts to float.
    offset: PointI32,
    /// Last position of a drag of the floating box, on the screen.
    drag: Option<PointI32>,
}

#[derive_commands]
impl BoxGym {
    /// Change a setting of every box to its next value.
    /// @param setting The setting to change.
    #[command]
    pub fn adjust(&mut self, c: &mut dyn Context, setting: Setting) -> Result<()> {
        self.settings.cycle(setting);
        self.apply(c)
    }

    /// Return the settings, the scroll positions, the floating box and the
    /// focus to their first state.
    #[command]
    pub fn reset(&mut self, c: &mut dyn Context) -> Result<()> {
        self.settings = Settings::default();
        self.land(c)?;
        self.apply(c)?;
        let nodes = self.nodes()?;
        let floating = NodeId::from(nodes.floating.body);
        for (node, _) in nodes.boxes().chain([(floating, Look::Solid)]) {
            c.scroll_node(node, ScrollOp::To(Point::ZERO))?;
        }
        c.set_focus(nodes.panes[0])?;
        Ok(())
    }

    /// Float a copy of the focused box over the others, or put the floating
    /// box back when it has the focus.
    #[command]
    pub fn float(&mut self, c: &mut dyn Context) -> Result<()> {
        let focus = c.focused_node();
        let nodes = self.nodes_mut()?;
        if focus == Some(nodes.floating.body.into()) {
            return self.land(c);
        }
        let Some((node, look)) = nodes.boxes().find(|(node, _)| Some(*node) == focus) else {
            return Ok(());
        };
        nodes.floating.look = look;
        let (host, body) = (nodes.host, nodes.floating.body);
        c.set_hidden(host, false)?;
        c.scroll_node(body, ScrollOp::To(Point::ZERO))?;
        c.set_focus(body)?;
        self.source = Some(node);
        self.offset = PointI32::default();
        self.apply(c)
    }

    /// Put the floating box back, and its focus on the box that it copied.
    #[command]
    pub fn land(&mut self, c: &mut dyn Context) -> Result<()> {
        self.drag = None;
        let Some(source) = self.source.take() else {
            return Ok(());
        };
        let nodes = self.nodes()?;
        if c.is_on_focus_path(nodes.host) {
            c.set_focus(source)?;
        }
        c.set_hidden(nodes.host, true)?;
        Ok(())
    }

    /// Move the floating box by whole cells, within the gym.
    /// @param dx Columns to move; negative values move left.
    /// @param dy Rows to move; negative values move up.
    #[command]
    pub fn nudge(&mut self, c: &mut dyn Context, dx: i32, dy: i32) -> Result<()> {
        self.offset = self.offset.translate(dx.into(), dy.into());
        // Keep only the part of the move that fits, so that the next one
        // starts at the edge.
        let (home, rect) = self.fit(c)?;
        self.offset = PointI32::new(
            rect.tl.x as i32 - home.tl.x as i32,
            rect.tl.y as i32 - home.tl.y as i32,
        );
        self.place(c)
    }

    /// Draw the frames with glyphs, or as well as the terminal can.
    #[command]
    pub fn toggle_glyphs(&self, c: &mut dyn Context) -> Result<()> {
        let session = c.frame_session();
        let glyphs = session.preference != FramePreference::Glyphs;
        match (session.headless, glyphs) {
            (true, true) => c.set_frame_preview(FrameMode::Glyphs),
            (true, false) => c.set_frame_preview(FrameMode::Precise),
            (false, true) => c.set_frame_preference(FramePreference::Glyphs),
            (false, false) => c.set_frame_preference(FramePreference::Auto),
        }
    }

    /// Return the nodes, which exist from the mount on.
    fn nodes(&self) -> Result<&Nodes> {
        self.nodes
            .as_ref()
            .ok_or_else(|| Error::Internal("the box gym is not mounted".into()))
    }

    /// Return the nodes for a change.
    fn nodes_mut(&mut self) -> Result<&mut Nodes> {
        self.nodes
            .as_mut()
            .ok_or_else(|| Error::Internal("the box gym is not mounted".into()))
    }

    /// Restyle every box in place.
    fn apply(&self, c: &mut dyn Context) -> Result<()> {
        let s = self.settings;
        let nodes = self.nodes()?;
        let (normal, focused) = (Look::pane(s, false)?, Look::pane(s, true)?);
        for pane in nodes.panes {
            if let Ok(pane) = c.typed_id::<Specimen>(pane) {
                c.update(pane, |body: &mut Specimen| {
                    body.apply(&normal, s, Place::Resting);
                })?;
            }
        }
        c.update(nodes.row, |row: &mut Columns| {
            row.set_frames(normal, focused)
        })??;
        for frame in &nodes.frames {
            frame.apply(c, s, Place::Resting)?;
        }
        nodes.floating.apply(c, s, Place::Floating)?;
        c.update(nodes.readout, |readout: &mut Readout| readout.settings = s)?;
        self.place(c)
    }

    /// Return where a box starts to float, and where the offset takes it
    /// inside the gym. It starts over both dividers of the panes, inside
    /// their top and bottom rules, at any width.
    fn fit(&self, c: &dyn Context) -> Result<(Rect, Rect)> {
        let gym = c.view().outer;
        let row = c.view_of(self.nodes()?.row).unwrap_or_default().outer;
        let home = Rect::new(
            (row.left() - gym.left()).max(0) as u32 + row.w / 4,
            (row.top() - gym.top()).max(0) as u32 + 2,
            row.w / 2,
            row.h.saturating_sub(4).max(LEAST_ROWS),
        );
        let (w, h) = (home.w.min(gym.w), home.h.min(gym.h));
        let rect = Rect::new(
            home.tl
                .x
                .saturating_add_signed(self.offset.x)
                .min(gym.w - w),
            home.tl
                .y
                .saturating_add_signed(self.offset.y)
                .min(gym.h - h),
            w,
            h,
        );
        Ok((home, rect))
    }

    /// Move the floating box to its place in the current layout.
    fn place(&self, c: &mut dyn Context) -> Result<()> {
        if self.source.is_some() {
            let (_, rect) = self.fit(c)?;
            c.set_layout_override(
                self.nodes()?.host,
                LayoutOverride::fill()
                    .max_width(rect.right())
                    .max_height(rect.bottom())
                    .padding(Edges::new(rect.tl.y, 0, 0, rect.tl.x)),
            )?;
        }
        Ok(())
    }

    /// Return the box under a point of the screen, the floating one first.
    fn box_at(&self, c: &dyn Context, point: PointI32) -> Result<Option<NodeId>> {
        let nodes = self.nodes()?;
        let floating = self.source.map(|_| nodes.floating);
        let framed = |f: &Framed| (NodeId::from(f.frame), NodeId::from(f.body));
        Ok(floating
            .iter()
            .chain(&nodes.frames)
            .map(framed)
            .chain(nodes.panes.map(|pane| (pane, pane)))
            .find(|(outer, _)| {
                c.view_of(*outer)
                    .is_some_and(|v| v.outer_point(v.screen_to_viewport(point)).is_some())
            })
            .map(|(_, body)| body))
    }
}

impl Widget for BoxGym {
    fn layout(&self) -> Layout {
        Layout::fill().direction(Direction::Stack)
    }

    fn on_mount(&mut self, c: &mut dyn Context) -> Result<()> {
        let gym = c.node_id();
        let boxes = c.add_child(gym, Container::column().named("boxes"))?;
        let settings = self.settings;
        let readout = c.add_child(boxes, Readout { settings })?;
        c.set_layout_override(readout, fixed_row(1))?;

        let row = c.add_child(boxes, Columns::new())?;
        c.set_layout_override(row, flex_row(2))?;
        // Bands of color with a period that no cell grid shares, so that a
        // missing or repeated cell shows.
        let picture = RgbaImage::from_fn(90, 72, |x, y| {
            let light = if (x / 7 + y / 7) % 2 == 0 { 8 } else { 75 };
            let ramp = |v: u32| (light + v) as u8;
            Rgba([ramp(x), ramp(y * 2), ramp(160 - x), 255])
        });
        let panes = [
            c.add_child(row, Specimen::new(Content::Prose))?.into(),
            c.add_child(row, ImageView::new(&picture))?.into(),
            c.add_child(row, Specimen::new(Content::Prose))?.into(),
        ];
        c.update(row, |row: &mut Columns| {
            for (pane, title) in panes.into_iter().zip(["Left", "Middle", "Right"]) {
                row.set_title(pane, "frame/title", title, Truncate::End);
            }
            row.set_label(panes[2], "box/label", "label");
        })?;

        let mut frames = Vec::new();
        for looks in LOOKS {
            let layout = Layout::fill().direction(Direction::Row).gap(1);
            let row = c.add_child(boxes, Container::new(layout))?;
            c.set_layout_override(row, flex_row(1))?;
            for &look in looks {
                frames.push(Framed::mount(c, row, look)?);
            }
        }

        let host = c.add_child(gym, Host.named("floating"))?;
        c.set_hidden(host, true)?;
        // Only an overlay lets the text behind it show through its rim.
        c.own_overlay(host)?;
        let floating = Framed::mount(c, host, Look::Solid)?;
        self.nodes = Some(Nodes {
            readout,
            row,
            panes,
            frames,
            host,
            floating,
        });
        c.observe_layout(row)?;
        self.apply(c)
    }

    fn poll(&mut self, c: &mut dyn Context) -> Result<Option<Duration>> {
        // A resize moves the panes, and the floating box with them.
        self.place(c)?;
        Ok(None)
    }

    fn on_event(&mut self, event: &Event, c: &mut dyn Context) -> Result<EventOutcome> {
        let Event::Mouse(m) = event else {
            return Ok(EventOutcome::Ignore);
        };
        let point = c.view().viewport_to_screen(m.location);
        match m.action {
            mouse::Action::Down if m.button == mouse::Button::Left => {
                let Some(node) = self.box_at(c, point)? else {
                    return Ok(EventOutcome::Ignore);
                };
                c.set_focus(node)?;
                if node == self.nodes()?.floating.body.into() {
                    c.capture_mouse()?;
                    self.drag = Some(point);
                }
            }
            mouse::Action::Drag if c.has_mouse_capture() => {
                if let Some(last) = self.drag.replace(point) {
                    self.nudge(
                        c,
                        point.x.saturating_sub(last.x),
                        point.y.saturating_sub(last.y),
                    )?;
                }
            }
            mouse::Action::Up if c.has_mouse_capture() => {
                c.release_mouse()?;
                self.drag = None;
            }
            _ => return Ok(EventOutcome::Ignore),
        }
        Ok(EventOutcome::Handle)
    }
}

/// Style the parts that the stock frames leave to their host.
fn styles(palette: &Palette, rules: StyleRules<'_>) {
    rules
        .fg("box/rule", palette.muted_fg)
        .fg("box/focused", palette.focus)
        .fg("box/accent", palette.magenta)
        .bg("box/ground", palette.panel_bg)
        .bg("box/focused/ground", palette.focus_bg())
        .bg("box/floating/ground", palette.element_bg)
        .fg("box/label", palette.fg)
        .fg("box/ruler", palette.faint_fg)
        .fg("box/tab", palette.bg)
        .bg("box/tab", palette.yellow)
        .apply();
}

/// Queue this demo's commands, styles and bindings.
#[must_use]
pub fn binding_setup(builder: CanopyBuilder) -> CanopyBuilder {
    builder
        .configure(|setup| {
            Columns::register(setup)?;
            setup.add_commands::<BoxGym>()?;
            setup.widget_styles(styles);
            Ok(())
        })
        .script("box", DEFAULT_BINDINGS)
}
