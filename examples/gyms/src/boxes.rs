//! Exercise the actual pane compositor and the four frame stroke patterns.

use canopy::{
    CanopyBuilder, Context, Register, ViewContext, Widget, derive_commands,
    error::{Error, Result},
    geom::Line,
    layout::{Direction, Edges, Layout},
    render::Render,
    style::{StyleRules, themes::Palette},
    text::Span,
};
use canopy_widgets::{
    BoxGlyphs, Columns, Container, Corner, Corners, Frame, FrameSpec, Pattern, Radius, Text,
};

use crate::{fixed_row, flex_row};

/// Keep focus changes incremental. Only style changes rebuild the specimens.
const BINDINGS: &str = r#"
root.default_bindings()
columns.default_bindings()
canopy.keymap({
    path = "box_gym",
    { key = "Left", description = "Previous pane", action = command.columns.focus_column(-1) },
    { key = "Right", description = "Next pane", action = command.columns.focus_column(1) },
    { key = "g", description = "Cycle rule clearance", action = command.box_gym.adjust("gap") },
    { key = "p", description = "Cycle cell padding", action = command.box_gym.adjust("padding") },
    { key = "r", description = "Cycle corner radius", action = command.box_gym.adjust("radius") },
    { key = "w", description = "Cycle stroke width", action = command.box_gym.adjust("width") },
    { key = "l", description = "Switch between lines and boxes", action = command.box_gym.adjust("lines") },
    { key = "f", description = "Toggle pane fills", action = command.box_gym.adjust("fill") },
    { key = "0", description = "Reset the boxes", action = command.box_gym.adjust("reset") },
})
"#;

/// Each control starts at the stock frame value, followed by stress cases.
const GAPS: [u16; 5] = [128, 192, 256, 0, 64];
/// Widths in 256ths of one column.
const WIDTHS: [u8; 4] = [24, 40, 64, 12];
/// Zero selects square corners.
const RADII: [u16; 4] = [96, 160, 256, 0];

/// Indexes into the controls above, plus optional whole cells and fill.
#[derive(Default)]
pub struct BoxGym {
    /// Index of the requested clearance.
    gap: usize,
    /// Index of the requested width.
    width: usize,
    /// Index of the corner radius.
    radius: usize,
    /// Extra cells around each pane body.
    padding: u32,
    /// Leave the background unpainted.
    unfilled: bool,
    /// Show open rules in place of the four small frames.
    lines: bool,
}

/// A specimen labels the size available to content after all reservations.
struct Specimen {
    /// Text at the center.
    label: &'static str,
    /// Only the three main panes take focus.
    pane: bool,
    /// Use the ground of the enclosing frame when drawing text.
    filled: bool,
}

impl Widget for Specimen {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn accept_focus(&self, _: &dyn ViewContext) -> bool {
        self.pane
    }

    fn render(&mut self, r: &mut Render, c: &dyn ViewContext) -> Result<()> {
        let rect = c.view().view_rect_local();
        let active = c.is_on_focus_path(c.node_id());
        let style = if active { "box/active" } else { "box/label" };
        let ground = match (self.filled, active) {
            (false, _) => "",
            (true, true) => "box/selected",
            (true, false) => "box/ground",
        };
        // These four corner markers show where content can actually start.
        if self.pane && rect.w >= 4 && rect.h >= 5 {
            for x in [rect.tl.x, rect.right() - 1] {
                for y in [rect.tl.y, rect.bottom() - 1] {
                    r.spans_over(Line::new(x, y, 1), ground, [Span::new(style, "+")])?;
                }
            }
        }
        let mut center = |y, text: &str| {
            let width = (text.len() as u32).min(rect.w);
            r.spans_over(
                Line::new(rect.tl.x + (rect.w - width) / 2, rect.tl.y + y, width),
                ground,
                [Span::new(style, text)],
            )
        };
        if rect.w != 0 && rect.h != 0 {
            if self.pane && rect.h >= 5 {
                center(rect.h / 2 - 1, self.label)?;
                center(rect.h / 2 + 1, &format!("{} x {}", rect.w, rect.h))?;
            } else {
                center(rect.h / 2, self.label)?;
            }
        }
        Ok(())
    }
}

#[derive_commands]
impl BoxGym {
    /// Cycle one setting without losing the pane that has focus.
    #[command]
    #[allow(
        clippy::needless_pass_by_value,
        reason = "command arguments are owned values"
    )]
    pub fn adjust(&mut self, c: &mut dyn Context, setting: String) -> Result<()> {
        let mut selected = c
            .descendants::<Specimen>(c.node_id())
            .position(|id| c.is_on_focus_path(id))
            .unwrap_or(1);
        match setting.as_str() {
            "gap" => self.gap = (self.gap + 1) % GAPS.len(),
            "padding" => self.padding = (self.padding + 1) % 3,
            "radius" => self.radius = (self.radius + 1) % RADII.len(),
            "width" => self.width = (self.width + 1) % WIDTHS.len(),
            "lines" => self.lines = !self.lines,
            "fill" => self.unfilled = !self.unfilled,
            "reset" => {
                *self = Self::default();
                selected = 1;
            }
            _ => return Err(Error::Invalid(format!("unknown box control {setting}"))),
        }
        for id in c.children_of(c.node_id()) {
            c.remove_subtree(id)?;
        }
        self.mount_examples(c, selected)
    }

    /// Equal widths keep the shared horizontal runs connected at any pitch.
    fn look(&self, focused: bool) -> Result<FrameSpec> {
        let mut spec = FrameSpec::outline("box/rule");
        let (ink, fill, priority) = if focused {
            ("box/active", "box/selected", 8)
        } else {
            ("box/rule", "box/ground", 0)
        };
        spec.set_outline(ink, WIDTHS[self.width], priority)?;
        spec.fill = (!self.unfilled).then(|| fill.into());
        spec.clearance = GAPS[self.gap];
        spec.padding = Edges::all(self.padding);
        if RADII[self.radius] != 0 {
            spec.corners = Corners::all(Corner::Round(Radius::new(RADII[self.radius])?));
            spec.fallback = BoxGlyphs::ROUND;
        }
        Ok(spec)
    }

    /// Draw joined panes above independent frames with the same line width.
    fn mount_examples(&self, c: &mut dyn Context, selected: usize) -> Result<()> {
        let root = c.node_id();
        let info = format!(
            " Boxes    g gap {:3}    p pad {}    r radius {:3}    w width {:2}    f fill {}",
            GAPS[self.gap],
            self.padding,
            RADII[self.radius],
            WIDTHS[self.width],
            if self.unfilled { "off" } else { "on" }
        );
        let header = c.add_child(root, Text::new(info).with_style("box/active"))?;
        c.set_layout_override(header, fixed_row(1))?;
        let normal = self.look(false)?;
        let row = c.add_child(
            root,
            Columns::new().with_frames(normal.clone(), self.look(true)?)?,
        )?;
        c.set_layout_override(row, flex_row(3))?;
        for (i, label) in ["Left", "Middle", "Right"].into_iter().enumerate() {
            let pane = c.add_child(
                row,
                Specimen {
                    label,
                    pane: true,
                    filled: !self.unfilled,
                },
            )?;
            if i == selected {
                c.set_focus(pane)?;
            }
        }
        let samples = c.add_child(
            root,
            Container::new(Layout::fill().direction(Direction::Row).gap(1)),
        )?;
        c.set_layout_override(samples, flex_row(1))?;
        for (label, pattern) in [
            ("Solid", Pattern::Solid),
            ("Double", Pattern::Double),
            ("Dashed", Pattern::Dashed),
            ("Dotted", Pattern::Dotted),
        ] {
            let mut spec = normal.clone();
            spec.padding = Edges::default();
            spec.set_outline("box/sample", WIDTHS[self.width], 0)?;
            if pattern != Pattern::Solid {
                spec.corners = Corners::default();
                spec.fallback = if pattern == Pattern::Double {
                    BoxGlyphs::DOUBLE
                } else {
                    BoxGlyphs::SINGLE
                };
            }
            let sides = &mut spec.sides;
            for stroke in [
                &mut sides.left,
                &mut sides.right,
                &mut sides.top,
                &mut sides.bottom,
            ]
            .into_iter()
            .flatten()
            {
                stroke.pattern = pattern;
            }
            if self.lines {
                spec.sides.left = None;
                spec.sides.right = None;
                spec.corners = Corners::default();
                spec.fill = None;
            }
            let frame = c.add_child(samples, Frame::from_spec(spec)?)?;
            c.add_child(
                frame,
                Specimen {
                    label,
                    pane: false,
                    filled: !self.unfilled && !self.lines,
                },
            )?;
        }
        let hint = c.add_child(
            root,
            Text::new(
                " Tab / arrows   Focus     l   Lines / boxes     0   Reset     Ctrl+L   Resize",
            ),
        )?;
        c.set_layout_override(hint, fixed_row(1))?;
        Ok(())
    }
}

impl Widget for BoxGym {
    fn layout(&self) -> Layout {
        Layout::fill().direction(Direction::Column).gap(1)
    }

    fn on_mount(&mut self, c: &mut dyn Context) -> Result<()> {
        self.mount_examples(c, 1)
    }
}

/// Distinct grounds expose a spill into either adjacent pane.
fn styles(palette: &Palette, rules: StyleRules<'_>) {
    rules
        .fg("box/active", palette.focus)
        .fg("box/rule", palette.muted_fg)
        .fg("box/sample", palette.blue)
        .fg("box/label", palette.fg)
        .bg("box/ground", palette.panel_bg)
        .bg("box/selected", palette.element_bg)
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
