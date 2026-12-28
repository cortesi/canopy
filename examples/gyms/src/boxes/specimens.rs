//! Gallery labels and the three panes that move underneath the dialogs.

use std::{iter, sync::Arc, time::Duration};

use canopy::{
    Context, EventOutcome, TypedId, ViewContext, Widget,
    commands::CommandTarget,
    error::Result,
    geom::{Line, Point, Rect, Size},
    input::{Event, mouse},
    layout::{CanvasContext, Layout},
    render::{GraphicId, GraphicPlacement, Render},
    text::Span,
};
use canopy_widgets::{Frame, Track};

use super::{BoxGym, GAPS, PATTERNS, RADII, Settings, TABS, WIDTHS, Window};

/// Backgrounds on either side of a seam.
pub(super) const GROUND: [&str; 3] = ["box/left", "box/middle", "box/right"];

/// Squares shift over a diagonal gradient in the video. One fixed frame
/// produces the companion still. Keep this small for a real Kitty upload.
fn pixels(phase: u32) -> Arc<Vec<u8>> {
    let mut rgba = Vec::with_capacity(64 * 64 * 4);
    for y in 0..64 {
        for x in 0..64 {
            let bright = ((x + phase) / 8 + y / 8) % 2 != 0;
            let v = if bright { 75 } else { 8 };
            rgba.extend([
                v + (x * 2) as u8,
                v + (y * 2) as u8,
                185 - (x + y) as u8,
                255,
            ]);
        }
    }
    Arc::new(rgba)
}

/// Reuses a single image ID for all frames of the video.
pub(super) struct Specimen {
    /// Text at the center.
    label: &'static str,
    /// Only the three main panes take focus.
    pane: Option<usize>,
    /// Frame controls for this paint.
    pub(super) settings: Settings,
    /// The still image or the latest frame of the video.
    graphic: Option<GraphicPlacement>,
}

impl Specimen {
    /// Gallery samples are labels. The middle and right panes can show media.
    pub(super) fn new(label: &'static str, pane: Option<usize>) -> Self {
        let graphic = matches!(pane, Some(1 | 2)).then(|| GraphicPlacement {
            id: GraphicId::allocate(),
            revision: 1,
            rgba: pixels(0),
            width: 64,
            height: 64,
            cols: 0,
            rows: 0,
            src_x: 0,
            src_y: 0,
            src_width: 0,
            src_height: 0,
        });
        Self {
            label,
            pane,
            settings: Settings::default(),
            graphic,
        }
    }

    /// A manual step also works in deterministic headless tests.
    pub(super) fn advance(&mut self) {
        if let Some(frame) = &mut self.graphic {
            frame.revision += 1;
            frame.rgba = pixels((frame.revision % 16) as u32);
        }
    }

    /// Put text, color and a real image directly behind the moving rules.
    fn laboratory(&self, r: &mut Render, c: &dyn ViewContext, i: usize, view: Rect) -> Result<()> {
        let bg = if self.settings.unfilled {
            ""
        } else {
            GROUND[i]
        };
        let title = match i {
            0 => "Text",
            1 if self.settings.track != Track::Off => "Text · thumb",
            1 => "Video · thumb",
            _ => "Still image",
        };
        let style = if c.is_on_focus_path(c.node_id()) {
            "box/active"
        } else {
            "box/label"
        };
        r.spans_over(
            Line::new(view.tl.x, view.tl.y, view.w),
            bg,
            [Span::new(style, title)],
        )?;
        if view.h > 1 {
            r.fill(
                "box/motion",
                Rect::new(view.tl.x, view.tl.y + 1, view.w, 1),
                ' ',
            )?;
        }
        if view.h <= 2 {
            return Ok(());
        }
        let dest = Rect::new(
            view.tl.x,
            view.tl.y + 2,
            view.w.min(256),
            (view.h - 2).min(256),
        );
        if self.settings.track != Track::Off && i < 2 {
            let samples = [
                "Winding paths through the valley",
                "Quick jumps over a narrow stream",
                "Higher ground beyond the ridge",
                "Long shadows across the meadow",
            ];
            for y in 0..dest.h {
                let n = dest.tl.y + y;
                let row = format!("{n:02}  {}", samples[n as usize % samples.len()]);
                r.spans_over(
                    Line::new(dest.tl.x, dest.tl.y + y, dest.w),
                    bg,
                    [Span::new(style, &row)],
                )?;
            }
        } else if let Some(graphic) = &self.graphic {
            if c.graphics().kitty_placeholders && c.frame_session().color {
                let mut image = graphic.clone();
                image.cols = dest.w;
                image.rows = dest.h;
                return r.put_image(bg, dest, Point::ZERO, image);
            }
            for y in 0..dest.h {
                let dark = ((graphic.revision / 3) + u64::from(y)).is_multiple_of(2);
                let pattern = if dark {
                    "░▒▓▓▒░  "
                } else {
                    "  ░▒▓▓▒░"
                };
                let line = pattern.repeat(dest.w.div_ceil(8) as usize);
                r.spans_over(
                    Line::new(dest.tl.x, dest.tl.y + y, dest.w),
                    bg,
                    [Span::new(style, line)],
                )?;
            }
        } else {
            for y in 0..dest.h {
                let line = format!("{:02}  wide 界  cafe\u{301}  abc", y + 1);
                r.spans_over(
                    Line::new(dest.tl.x, dest.tl.y + y, dest.w),
                    bg,
                    [Span::new(style, line)],
                )?;
            }
        }
        Ok(())
    }
}

impl Widget for Specimen {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn accept_focus(&self, _: &dyn ViewContext) -> bool {
        self.pane.is_some()
    }

    fn canvas(&self, view: Size, _: &CanvasContext) -> Size {
        if self.settings.lab && self.pane == Some(1) {
            Size::new(view.w, view.h.saturating_mul(4))
        } else {
            view
        }
    }

    fn poll(&mut self, c: &mut dyn Context) -> Result<Option<Duration>> {
        if self.settings.lab
            && self.pane == Some(1)
            && self.settings.track == Track::Off
            && c.motion_active()
            && !c.frame_session().headless
        {
            self.advance();
            return Ok(Some(Duration::from_millis(150)));
        }
        Ok(None)
    }

    fn render(&mut self, r: &mut Render, c: &dyn ViewContext) -> Result<()> {
        let rect = c.view().view_rect_local();
        if rect.is_empty() {
            return Ok(());
        }
        if self.settings.lab
            && let Some(i) = self.pane
        {
            return self.laboratory(r, c, i, rect);
        }
        let active = c.is_on_focus_path(c.node_id());
        let style = if active { "box/active" } else { "box/label" };
        let ground = match (self.settings.unfilled, active) {
            (true, _) => "",
            (false, true) => "box/selected",
            (false, false) => "box/ground",
        };
        if self.pane.is_some() && rect.w >= 4 && rect.h >= 5 {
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
        if self.pane.is_some() && rect.h >= 5 {
            center(rect.h / 2 - 1, self.label)?;
            center(rect.h / 2 + 1, &format!("{} x {}", rect.w, rect.h))?;
        } else {
            center(rect.h / 2, self.label)?;
        }
        Ok(())
    }
}

/// Button text and action name, both keyboard and pointer targets.
const BUTTONS: [(&str, &str); 8] = [
    (" b Gallery ", "lab"),
    (" 1 Help ", "toggle"),
    (" 2 Nest ", "nested"),
    (" t Thumb ", "scroll"),
    (" v Video ", "video"),
    (" i Lens ", "inspect"),
    (" m Mode ", "mode"),
    (" x Close ", "close"),
];

/// Values follow the focused window, including its actual fitted size.
#[derive(Default)]
pub(super) struct Toolbar {
    /// Current styling.
    settings: Settings,
    /// Outer size request and the mounted frame that fitted it.
    window: Option<(Rect, TypedId<Frame>)>,
}

impl Toolbar {
    /// The fitted dimensions are read at paint, after the layout pass.
    pub(super) fn update(&mut self, s: Settings, windows: &[Window; 2], depth: usize) {
        self.settings = s;
        self.window = depth
            .checked_sub(1)
            .map(|i| (windows[i].requested, windows[i].frame));
    }

    /// Derive click targets and displayed values from the same labels.
    fn controls(&self) -> [(&'static str, String); 8] {
        let s = self.settings;
        [
            ("gap", format!(" g gap {} ", GAPS[s.gap])),
            ("padding", format!(" p pad {} ", s.padding)),
            ("radius", format!(" r rad {} ", RADII[s.radius])),
            ("width", format!(" w {} ", WIDTHS[s.width])),
            (
                "fill",
                format!(" f {} ", if s.unfilled { "clear" } else { "fill" }),
            ),
            ("pattern", format!(" s {} ", PATTERNS[s.pattern].0)),
            ("caption", format!(" c {:?} ", s.placement())),
            ("tab", format!(" k {} ", TABS[s.tab].0)),
        ]
    }
}

impl Widget for Toolbar {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn render(&mut self, r: &mut Render, c: &dyn ViewContext) -> Result<()> {
        let view = c.view().view_rect_local();
        if view.is_empty() {
            return Ok(());
        }
        let session = c.frame_session();
        if !self.settings.lab {
            return r.text(
                "box/label",
                Line::new(0, 0, view.w),
                &format!(
                    " ← → focus   l lines   0 reset   b lab   1 Help   h scroll   m {:?}",
                    session.mode
                ),
            );
        }
        r.spans_over(
            Line::new(0, 0, view.w),
            "",
            BUTTONS
                .iter()
                .enumerate()
                .map(|(i, (label, _))| {
                    Span::new(
                        if i % 2 == 0 {
                            "box/active"
                        } else {
                            "box/label"
                        },
                        *label,
                    )
                })
                .chain(iter::once(Span::new(
                    "box/active",
                    format!(" {:?}", session.mode),
                ))),
        )?;
        let s = self.settings;
        r.spans_over(
            Line::new(0, 1, view.w),
            "",
            self.controls()
                .into_iter()
                .map(|(_, label)| Span::new("box/label", label)),
        )?;
        let status = if let Some((want, id)) = self.window
            && let Some(fit) = c.view_of(id)
        {
            let actual = fit.outer;
            format!(
                " Requested {},{} {}×{}  fitted {},{} {}×{}  {:?} → {:?}  body {} rows",
                want.tl.x,
                want.tl.y,
                want.w,
                want.h,
                actual.tl.x,
                actual.tl.y,
                actual.w,
                actual.h,
                s.placement(),
                fit.frame
                    .map_or(s.placement(), |layout| layout.caption_placement),
                fit.content.h
            )
        } else {
            let pitch = session
                .pitch
                .map_or_else(|| "unknown".into(), |(x, y)| format!("{x}×{y}"));
            format!(
                " {pitch} {:?} · {:?} · {:?} · right click to inspect",
                session.pitch_source, session.mouse, session.fallback
            )
        };
        r.text("box/label", Line::new(0, 2, view.w), &status)
    }

    fn on_event(&mut self, event: &Event, c: &mut dyn Context) -> Result<EventOutcome> {
        if let Event::Mouse(m) = event
            && m.action == mouse::Action::Down
            && m.button == mouse::Button::Left
            && let Some(p) = c.view().viewport_point(m.location)
            && let Some(parent) = c.parent_of(c.node_id())
        {
            let mut right = 0;
            let call = if !self.settings.lab {
                Some(BoxGym::call_action("lab".to_owned()))
            } else if p.y == 1 {
                self.controls().into_iter().find_map(|(setting, label)| {
                    right += label.len() as u32;
                    (p.x < right).then(|| BoxGym::call_adjust(setting.to_owned()))
                })
            } else {
                BUTTONS.iter().find_map(|(label, action)| {
                    right += label.len() as u32;
                    (p.y == 0 && p.x < right).then(|| BoxGym::call_action((*action).to_owned()))
                })
            };
            if let Some(call) = call {
                c.post(&call.with_target(CommandTarget::Exact(parent)))?;
                return Ok(EventOutcome::Handle);
            }
        }
        Ok(EventOutcome::Ignore)
    }
}
