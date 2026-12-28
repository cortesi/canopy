//! Compact gallery and interactive frame laboratory.

use std::{
    sync::{
        Arc,
        mpsc::{Receiver, TryRecvError},
    },
    time::Duration,
};

use canopy::{
    CanopyBuilder, Context, EventOutcome, Register, TypedId, ViewContext, Widget, derive_commands,
    error::{Error, Result},
    geom::{Point, Rect},
    input::{Event, mouse},
    layout::{Direction, Edges, FrameMode, Layout, ScrollOp},
    render::Render,
    runtime::{FrameCell, FramePreference},
    style::{Animation, Color, StyleRules, themes::Palette},
};
use canopy_widgets::{
    BoxGlyphs, CaptionPlacement, Columns, Container, Corner, Corners, Frame, FrameSpec, Pattern,
    Radius, Text, Track, Width,
};

use crate::{fixed_row, flex_row};

/// Actual frame cells at a larger scale.
mod lens;
/// Scrollable specimens, live images and controls.
mod specimens;
/// The two floating dialogs.
mod windows;

use lens::Lens;
use specimens::{Specimen, Toolbar};
use windows::{Mask, Window};

/// Keyboard and Luau operate the same mounted scene.
const BINDINGS: &str = r#"
root.default_bindings()
columns.default_bindings()
canopy.keymap({
    path = "box_gym",
    { key = "Left", description = "Previous pane", action = command.columns.focus_column(-1) },
    { key = "Right", description = "Next pane", action = command.columns.focus_column(1) },
    { key = "g", description = "Cycle rule clearance", action = command.box_gym.adjust("gap") },
    { key = "p", description = "Cycle padding", action = command.box_gym.adjust("padding") },
    { key = "r", description = "Cycle radius", action = command.box_gym.adjust("radius") },
    { key = "w", description = "Cycle width", action = command.box_gym.adjust("width") },
    { key = "l", description = "Lines or boxes", action = command.box_gym.adjust("lines") },
    { key = "f", description = "Toggle fill", action = command.box_gym.adjust("fill") },
    { key = "0", description = "Reset gallery", action = command.box_gym.adjust("reset") },
    { key = "b", description = "Switch lab or gallery", action = command.box_gym.action("lab") },
    { key = "1", description = "Show or dismiss Help", action = command.box_gym.action("toggle") },
    { key = "2", description = "Toggle second dialog", action = command.box_gym.action("nested") },
    { key = "m", description = "Cycle frame mode", action = command.box_gym.action("mode") },
    { key = "t", description = "Advance thumb", action = command.box_gym.action("scroll") },
    { key = "h", description = "Cycle horizontal track", action = command.box_gym.adjust("track") },
    { key = ",", description = "Scroll the dialog left", action = command.box_gym.action("back") },
    { key = ".", description = "Scroll the dialog right", action = command.box_gym.action("forward") },
    { key = "s", description = "Cycle dialog pattern", action = command.box_gym.adjust("pattern") },
    { key = "c", description = "Inline or separate title", action = command.box_gym.adjust("caption") },
    { key = "k", description = "Cycle title colors", action = command.box_gym.adjust("tab") },
    { key = "v", description = "Advance video", action = command.box_gym.action("video") },
    { key = "i", description = "Toggle magnifier", action = command.box_gym.action("inspect") },
    { key = "x", description = "Dismiss top dialog", action = command.box_gym.action("close") },
    { key = "a", description = "Move left", action = command.box_gym.nudge(-1,0,false) },
    { key = "d", description = "Move right", action = command.box_gym.nudge(1,0,false) },
    { key = "Up", description = "Move up", action = command.box_gym.nudge(0,-1,false) },
    { key = "Down", description = "Move down", action = command.box_gym.nudge(0,1,false) },
    { key = "shift-Left", description = "Narrow dialog", action = command.box_gym.nudge(-1,0,true) },
    { key = "shift-Right", description = "Widen dialog", action = command.box_gym.nudge(1,0,true) },
    { key = "shift-Up", description = "Shorten dialog", action = command.box_gym.nudge(0,-1,true) },
    { key = "shift-Down", description = "Lengthen dialog", action = command.box_gym.nudge(0,1,true) },
})
"#;

/// Requested inner clearance, in 1/256 of a column.
const GAPS: [u16; 5] = [128, 192, 256, 0, 64];
/// Stroke widths in the same units.
const WIDTHS: [u8; 4] = [24, 40, 64, 12];
/// A radius of zero selects square corners.
const RADII: [u16; 4] = [96, 160, 256, 0];
/// Follow the panel or choose a contrasting foreground and ground.
const TABS: [(&str, Option<&str>); 3] = [
    ("Panel", None),
    ("Amber", Some("box/amber")),
    ("Ocean", Some("box/ocean")),
];
/// Only independent frames can select a pattern.
const PATTERNS: [(&str, Pattern); 4] = [
    ("Solid", Pattern::Solid),
    ("Double", Pattern::Double),
    ("Dashed", Pattern::Dashed),
    ("Dotted", Pattern::Dotted),
];

/// The controls that affect ink or layout.
#[derive(Clone, Copy, Default)]
struct Settings {
    /// Index in GAPS.
    gap: usize,
    /// Index in WIDTHS.
    width: usize,
    /// Index in RADII.
    radius: usize,
    /// Extra cells inside a frame.
    padding: u32,
    /// Leave the pane backgrounds clear.
    unfilled: bool,
    /// Show only the horizontal sides of the pattern samples.
    lines: bool,
    /// Index in PATTERNS for the dialogs.
    pattern: usize,
    /// Horizontal scrolling in the first dialog.
    track: Track,
    /// Reserve a dedicated row inside the outline instead of an inline tab.
    separate: bool,
    /// Index in TABS for both dialogs.
    tab: usize,
    /// Show the interactive laboratory instead of the compact samples.
    lab: bool,
}

impl Settings {
    /// Most runs use the stock inline title. The borders-help replay pins
    /// the older dedicated header row, matching the fixture.
    fn placement(self) -> CaptionPlacement {
        if self.separate {
            CaptionPlacement::Separate
        } else {
            CaptionPlacement::Inline
        }
    }

    /// Focus may recolor a pane, never move a rule.
    fn look(self, focused: bool) -> Result<FrameSpec> {
        let mut spec = FrameSpec::outline(if focused { "box/active" } else { "box/rule" });
        spec.width = Width::new(WIDTHS[self.width])?;
        if !self.unfilled && !self.lab {
            spec.fill = Some(
                if focused {
                    "box/selected"
                } else {
                    "box/ground"
                }
                .into(),
            );
        }
        if self.lab {
            spec.vertical = Track::RuleAndThumb;
        }
        spec.clearance = GAPS[self.gap];
        spec.padding = Edges::all(self.padding);
        if RADII[self.radius] != 0 {
            spec.corners = Corners::all(Corner::Round(Radius::new(RADII[self.radius])?));
            spec.fallback = BoxGlyphs::ROUND;
        }
        Ok(spec)
    }

    /// Construct the four independent gallery frames.
    fn sample(self, pattern: Pattern) -> Result<FrameSpec> {
        let mut spec = self.look(false)?;
        spec.vertical = Track::Off;
        spec.padding = Edges::default();
        spec.set_outline("box/sample", WIDTHS[self.width])?;
        if pattern != Pattern::Solid {
            spec.corners = Corners::default();
            spec.fallback = if pattern == Pattern::Double {
                BoxGlyphs::DOUBLE
            } else {
                BoxGlyphs::SINGLE
            };
        }
        spec.pattern = pattern;
        if self.lines {
            spec.sides.left = None;
            spec.sides.right = None;
            spec.corners = Corners::default();
            spec.fill = None;
        }
        Ok(spec)
    }
}

/// All parts are mounted once, including hidden overlays and inactive samples.
struct Parts {
    /// Compact gallery label.
    title: TypedId<Text>,
    /// The row that owns the connected frames.
    row: TypedId<Columns>,
    /// Left, middle and right panes.
    panes: Vec<TypedId<Specimen>>,
    /// Container for the four pattern samples.
    samples: TypedId<Container>,
    /// Sample frames and their labels, in pattern order.
    examples: Vec<(TypedId<Frame>, TypedId<Specimen>)>,
    /// Controls and fitted dimensions.
    toolbar: TypedId<Toolbar>,
    /// Help and the smaller overlapping panel.
    windows: [Window; 2],
    /// One opaque write over a divider end.
    blank: TypedId<Mask>,
    /// Simulated pixel view, shown only after the selected paint.
    lens: TypedId<Lens>,
}

/// The commands keep window positions separate from the fitted viewport.
pub struct BoxGym {
    /// Interactive styling controls.
    settings: Settings,
    /// Child identities survive all adjustments.
    parts: Option<Parts>,
    /// Number of open windows.
    depth: usize,
    /// Whether to mask one cell of the left stem.
    blank: bool,
    /// Physical cell for the magnifier.
    point: Point,
    /// One trace is delivered after the paint that excludes the magnifier.
    trace: Option<Receiver<Arc<FrameCell>>>,
    /// Whether the magnifier receives movement commands.
    inspecting: bool,
}

impl Default for BoxGym {
    fn default() -> Self {
        Self {
            settings: Settings::default(),
            parts: None,
            depth: 0,
            blank: false,
            point: Point::new(27, 5),
            trace: None,
            inspecting: false,
        }
    }
}

#[derive_commands]
impl BoxGym {
    /// Cycle a control on the mounted frames.
    #[command]
    #[allow(
        clippy::needless_pass_by_value,
        reason = "command arguments are owned values"
    )]
    pub fn adjust(&mut self, c: &mut dyn Context, setting: String) -> Result<()> {
        let mut next = self.settings;
        match setting.as_str() {
            "gap" => next.gap = (next.gap + 1) % GAPS.len(),
            "padding" => next.padding = (next.padding + 1) % 3,
            "radius" => next.radius = (next.radius + 1) % RADII.len(),
            "width" => next.width = (next.width + 1) % WIDTHS.len(),
            "lines" => next.lines = !next.lines,
            "fill" => next.unfilled = !next.unfilled,
            "pattern" => next.pattern = (next.pattern + 1) % PATTERNS.len(),
            "track" => {
                next.track = match next.track {
                    Track::Off => Track::RuleAndThumb,
                    Track::RuleAndThumb => Track::Thumb,
                    Track::Thumb => Track::Off,
                }
            }
            "caption" => next.separate = !next.separate,
            "tab" => next.tab = (next.tab + 1) % TABS.len(),
            "reset" => return self.reset(c, Settings::default()),
            _ => return Err(Error::Invalid(format!("unknown box control {setting}"))),
        }
        if next.pattern != 0 && RADII[next.radius] != 0 {
            return Err(Error::Invalid(
                "Patterns need square corners. Set radius to zero or choose Solid.".into(),
            ));
        }
        if matches!(setting.as_str(), "caption" | "tab" | "pattern" | "track") {
            next.lab = true;
            self.depth = self.depth.max(1);
        }
        self.settings = next;
        self.apply(c)
    }

    /// Choose a live preference or a headless simulation.
    #[command]
    #[allow(
        clippy::needless_pass_by_value,
        reason = "command arguments are owned values"
    )]
    pub fn mode(&self, c: &mut dyn Context, mode: String) -> Result<()> {
        let session = c.frame_session();
        match (session.headless, mode.as_str()) {
            (true, "precise" | "auto") => c.set_frame_preview(FrameMode::Precise),
            (true, "gutters") => c.set_frame_preview(FrameMode::Gutters),
            (true, "glyphs") => c.set_frame_preview(FrameMode::Glyphs),
            (false, "glyphs") => c.set_frame_preference(FramePreference::Glyphs),
            (false, "auto") => c.set_frame_preference(FramePreference::Auto),
            _ => Err(Error::Invalid(
                "Use auto or glyphs live. Headless adds precise and gutters.".into(),
            )),
        }
    }

    /// Replay a borders-help action, or operate one of the lab controls.
    #[command]
    #[allow(
        clippy::needless_pass_by_value,
        reason = "command arguments are owned values"
    )]
    pub fn action(&mut self, c: &mut dyn Context, action: String) -> Result<()> {
        match action.as_str() {
            "base" => {
                return self.reset(
                    c,
                    Settings {
                        lab: true,
                        separate: true,
                        ..Settings::default()
                    },
                );
            }
            "lab" => {
                return self.reset(
                    c,
                    Settings {
                        lab: !self.settings.lab,
                        ..Settings::default()
                    },
                );
            }
            "mode" => {
                let s = c.frame_session();
                let next = if s.headless {
                    match s.mode {
                        FrameMode::Glyphs => "gutters",
                        FrameMode::Gutters => "precise",
                        FrameMode::Precise => "glyphs",
                    }
                } else if s.preference == FramePreference::Glyphs {
                    "auto"
                } else {
                    "glyphs"
                };
                return self.mode(c, next.into());
            }
            "idle" => return Ok(()),
            "back" | "forward" if self.settings.track != Track::Off && self.depth > 0 => {
                let dx = if action == "back" { -1 } else { 1 };
                return self.parts()?.windows[0].scroll(c, dx);
            }
            "back" | "forward" => return Ok(()),
            "inspect" => {
                if self.inspecting {
                    self.hide_lens(c)?;
                    return Ok(());
                }
                return self.trace(c, self.point);
            }
            "help" => self.depth = 1,
            "toggle" => self.depth = usize::from(self.depth == 0),
            "nested" => self.depth = if self.depth == 2 { 1 } else { 2 },
            "close" => self.depth = self.depth.saturating_sub(1),
            "dismiss" => self.depth = 0,
            "blank" => self.blank = !self.blank,
            "move" => {
                self.blank = false;
                self.scroll(c, 0)?;
                return self.nudge(c, 1, 0, false);
            }
            "thumb" => {
                let y = self.parts()?.windows[0].fitted(c).tl.y;
                return self.scroll(c, y.saturating_sub(1) * 4);
            }
            "scroll" => {
                let pane = self.parts()?.panes[1];
                let view = c.view_of(pane).unwrap_or_default();
                let last = view.canvas.h.saturating_sub(view.content.h);
                return self.scroll(
                    c,
                    if view.scroll.y >= last {
                        0
                    } else {
                        (view.scroll.y + 1).min(last)
                    },
                );
            }
            "video" => {
                return c.update(self.parts()?.panes[1], |pane: &mut Specimen| pane.advance());
            }
            _ => return Err(Error::Invalid(format!("unknown lab action {action}"))),
        }
        if self.depth == 0 {
            self.blank = false;
        }
        if !self.settings.lab {
            self.settings.lab = true;
            self.apply(c)?;
        }
        self.position(c)
    }

    /// Move or resize the top dialog by whole cells. While inspecting, move the
    /// lens selection.
    #[command]
    pub fn nudge(&mut self, c: &mut dyn Context, dx: i32, dy: i32, resize: bool) -> Result<()> {
        if self.inspecting && !resize {
            return self.trace(
                c,
                Point::new(
                    self.point.x.saturating_add_signed(dx),
                    self.point.y.saturating_add_signed(dy),
                ),
            );
        }
        if self.depth == 0 {
            return Err(Error::Invalid(
                "Open Help with 1 before moving a dialog.".into(),
            ));
        }
        self.move_window(c, self.depth - 1, dx, dy, resize)
    }

    /// Trace a zero-based physical cell. Hide any previous lens before
    /// sampling.
    #[command]
    pub fn inspect(&mut self, c: &mut dyn Context, x: u32, y: u32) -> Result<()> {
        let point = Point::new(x, y);
        if !c
            .view_of(c.root_id())
            .unwrap_or_default()
            .outer
            .size()
            .rect()
            .contains_point(point)
        {
            return Err(Error::Invalid("Cell outside the visible grid.".into()));
        }
        self.trace(c, point)
    }

    /// Get stable identities after mount.
    fn parts(&self) -> Result<&Parts> {
        self.parts
            .as_ref()
            .ok_or_else(|| Error::Internal("box gallery has not mounted".into()))
    }

    /// The laboratory and gallery share the same mounted frames.
    fn reset(&mut self, c: &mut dyn Context, settings: Settings) -> Result<()> {
        self.settings = settings;
        self.depth = 0;
        self.blank = false;
        self.hide_lens(c)?;
        if let Some(p) = &mut self.parts {
            for (i, w) in p.windows.iter_mut().enumerate() {
                w.reset(c, i)?;
            }
        }
        self.apply(c)?;
        self.scroll(c, 0)?;
        c.set_focus(self.parts()?.panes[1])?;
        Ok(())
    }

    /// Scroll the middle pane without replacing its image or focus.
    fn scroll(&self, c: &mut dyn Context, y: u32) -> Result<()> {
        c.scroll_node(self.parts()?.panes[1], ScrollOp::To(Point::new(0, y)))?;
        Ok(())
    }

    /// Reconfigure the existing nodes. The children, IDs and scroll positions
    /// stay mounted.
    fn apply(&self, c: &mut dyn Context) -> Result<()> {
        let s = self.settings;
        let p = self.parts()?;
        let (normal, marked) = (s.look(false)?, s.look(true)?);
        c.update(p.row, |row: &mut Columns| row.set_frames(normal, marked))??;
        c.set_hidden(p.title, s.lab)?;
        c.set_hidden(p.samples, s.lab)?;
        c.set_layout_override(p.toolbar, fixed_row(if s.lab { 3 } else { 1 }))?;
        let title = format!(
            " Boxes   g gap {:3}   p pad {}   r radius {:3}   w width {:2}   f fill {}   b Lab",
            GAPS[s.gap],
            s.padding,
            RADII[s.radius],
            WIDTHS[s.width],
            if s.unfilled { "off" } else { "on" }
        );
        c.update(p.title, |t: &mut Text| t.set_text(title))?;
        for &id in &p.panes {
            c.with_widget_mut(id, |pane: &mut Specimen, c| {
                if s.lab
                    && s.track == Track::Off
                    && (!pane.settings.lab || pane.settings.track != Track::Off)
                {
                    c.request_poll()?;
                }
                pane.settings = s;
                Ok(())
            })?;
        }
        for (&(frame, label), (_, pattern)) in p.examples.iter().zip(PATTERNS) {
            let sample = s.sample(pattern)?;
            c.update(frame, |f: &mut Frame| f.set_spec(sample.clone(), sample))??;
            c.update(label, |pane: &mut Specimen| pane.settings = s)?;
        }
        for (i, w) in p.windows.iter().enumerate() {
            w.style(c, s, i)?;
        }
        self.position(c)
    }

    /// Pointer drags and key commands use the same fitted viewport.
    fn move_window(
        &mut self,
        c: &mut dyn Context,
        index: usize,
        dx: i32,
        dy: i32,
        resize: bool,
    ) -> Result<()> {
        if let Some(parts) = &mut self.parts {
            parts.windows[index].nudge(c, dx, dy, resize);
        }
        self.position(c)
    }

    /// Apply overlay geometry after resize and after each motion.
    fn position(&self, c: &mut dyn Context) -> Result<()> {
        let p = self.parts()?;
        for (i, w) in p.windows.iter().enumerate() {
            w.place(c, i < self.depth)?;
        }
        c.set_hidden(p.blank, !self.blank || self.depth == 0)?;
        if self.blank && self.depth > 0 {
            let seam = c
                .view_of(p.panes[0])
                .unwrap_or_default()
                .outer
                .right()
                .max(0) as u32;
            let y = p.windows[0].fitted(c).tl.y.saturating_sub(1);
            c.set_layout_override(p.blank, windows::position(Rect::new(seam, y, 1, 1)))?;
        }
        c.update(p.toolbar, |bar: &mut Toolbar| {
            bar.update(self.settings, &p.windows, self.depth)
        })?;
        Ok(())
    }

    /// Close the previous overlay before asking the renderer for a sample.
    fn hide_lens(&mut self, c: &mut dyn Context) -> Result<()> {
        self.trace = None;
        self.inspecting = false;
        c.set_hidden(self.parts()?.lens, true)?;
        Ok(())
    }

    /// Clamp keyboard and pointer selection to a nonempty viewport.
    fn trace(&mut self, c: &mut dyn Context, point: Point) -> Result<()> {
        let size = c.view_of(c.root_id()).unwrap_or_default().outer.size();
        if size.w == 0 || size.h == 0 {
            return Ok(());
        }
        self.hide_lens(c)?;
        self.point = Point::new(point.x.min(size.w - 1), point.y.min(size.h - 1));
        self.trace = Some(c.watch_frame_cell(self.point)?);
        self.inspecting = true;
        Ok(())
    }
}

impl Widget for BoxGym {
    fn layout(&self) -> Layout {
        Layout::fill()
            .direction(Direction::Column)
            .gap(if self.settings.lab { 0 } else { 1 })
    }

    fn on_mount(&mut self, c: &mut dyn Context) -> Result<()> {
        let root = c.node_id();
        let title = c.add_child(root, Text::new("").with_style("box/active"))?;
        c.set_layout_override(title, fixed_row(1))?;
        let row = c.add_child(root, Columns::new())?;
        c.set_layout_override(row, flex_row(3))?;
        let mut panes = Vec::new();
        for (i, label) in ["Left", "Middle", "Right"].into_iter().enumerate() {
            panes.push(c.add_child(row, Specimen::new(label, Some(i)))?);
        }
        let samples = c.add_child(
            root,
            Container::new(Layout::fill().direction(Direction::Row).gap(1)),
        )?;
        c.set_layout_override(samples, flex_row(1))?;
        let mut examples = Vec::new();
        for (label, _) in PATTERNS {
            let frame = c.add_child(samples, Frame::new())?;
            examples.push((frame, c.add_child(frame, Specimen::new(label, None))?));
        }
        let toolbar = c.add_child(root, Toolbar::default())?;
        let windows = [Window::mount(c, 0)?, Window::mount(c, 1)?];
        self.parts = Some(Parts {
            title,
            row,
            panes,
            samples,
            examples,
            toolbar,
            windows,
            blank: c.add_modal(Mask)?,
            lens: c.add_modal(Lens::default())?,
        });
        c.observe_layout(root)?;
        self.reset(c, Settings::default())
    }

    fn poll(&mut self, c: &mut dyn Context) -> Result<Option<Duration>> {
        self.position(c)?;
        if let Some(receiver) = &self.trace {
            match receiver.try_recv() {
                Ok(cell) => {
                    let id = self.parts()?.lens;
                    c.update(id, |lens: &mut Lens| lens.sample = Some(cell))?;
                    c.set_hidden(id, false)?;
                    self.trace = None;
                }
                Err(TryRecvError::Disconnected) => self.hide_lens(c)?,
                Err(TryRecvError::Empty) => {}
            }
        }
        Ok(None)
    }

    fn render(&mut self, r: &mut Render, c: &dyn ViewContext) -> Result<()> {
        if self.settings.lab && !self.settings.unfilled {
            let p = self.parts()?;
            if let Some(v) = c.view_of(p.row)
                && let Some(row) = v.frame
            {
                // Paint both outer panes before the compositor samples the two
                // seams.
                for i in [1, 0, 2] {
                    if let Some(view) = c.view_of(p.panes[i]) {
                        let at = view.outer.tl.translate(-v.outer.left(), -v.outer.top());
                        if let Ok(tl) = Point::try_from(at) {
                            let body = Rect {
                                tl,
                                w: view.outer.w,
                                h: view.outer.h,
                            };
                            r.fill(
                                specimens::GROUND[i],
                                row.pane(body).outer.translate(
                                    v.outer.left() - c.view().outer.left(),
                                    v.outer.top() - c.view().outer.top(),
                                ),
                                ' ',
                            )?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn on_event(&mut self, event: &Event, c: &mut dyn Context) -> Result<EventOutcome> {
        if let Event::Mouse(m) = event
            && m.action == mouse::Action::Down
        {
            let point = c.view().viewport_to_screen(m.location);
            if m.button == mouse::Button::Right
                && let Ok(p) = Point::try_from(point)
            {
                self.trace(c, p)?;
                return Ok(EventOutcome::Handle);
            }
            if m.button == mouse::Button::Left {
                for &pane in &self.parts()?.panes {
                    if c.view_of(pane)
                        .is_some_and(|v| v.outer_point(v.screen_to_viewport(point)).is_some())
                    {
                        c.set_focus(pane)?;
                        return Ok(EventOutcome::Handle);
                    }
                }
            }
        }
        Ok(EventOutcome::Ignore)
    }
}

/// The lab uses explicit grounds so seams remain identifiable through motion.
fn styles(palette: &Palette, rules: StyleRules<'_>) {
    rules
        .fg("box/active", palette.focus)
        .fg("box/rule", palette.muted_fg)
        .fg("box/sample", palette.blue)
        .fg("box/label", palette.fg)
        .bg("box/ground", palette.panel_bg)
        .bg("box/selected", palette.element_bg)
        .fg("box/amber", canopy::rgb!("3b240a"))
        .bg("box/amber", canopy::rgb!("ffce72"))
        .fg("box/ocean", canopy::rgb!("d9f9ff"))
        .bg("box/ocean", canopy::rgb!("096379"))
        .bg(
            "box/left",
            Color::Rgb {
                r: 33,
                g: 53,
                b: 70,
            },
        )
        .bg(
            "box/middle",
            Color::Rgb {
                r: 50,
                g: 43,
                b: 73,
            },
        )
        .bg(
            "box/right",
            Color::Rgb {
                r: 26,
                g: 61,
                b: 60,
            },
        )
        .bg(
            "box/help",
            Color::Rgb {
                r: 46,
                g: 52,
                b: 75,
            },
        )
        .bg(
            "box/detail",
            Color::Rgb {
                r: 72,
                g: 46,
                b: 67,
            },
        )
        .bg(
            "box/motion",
            Animation::pulse(palette.blue, palette.magenta, Duration::from_secs(2)),
        )
        .fg(
            "box/help",
            Color::Rgb {
                r: 223,
                g: 234,
                b: 251,
            },
        )
        .fg(
            "box/detail",
            Color::Rgb {
                r: 255,
                g: 227,
                b: 240,
            },
        )
        .apply();
}

/// Register the gym and the same focus commands used by applications.
pub fn binding_setup(builder: CanopyBuilder) -> CanopyBuilder {
    builder
        .configure(|setup| {
            Columns::register(setup)?;
            setup.add_commands::<BoxGym>()?;
            setup.widget_styles(styles);
            Ok(())
        })
        .script("box", BINDINGS)
}
