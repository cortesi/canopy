//! The dialogs move in physical cells. Their holder takes no input so users
//! can still change the pane focus and drag the dividers behind them.

use canopy::{
    Context, EventOutcome, NodeId, TypedId, ViewContext, Widget,
    error::Result,
    geom::{Line, Point, PointI32, Rect, Size},
    input::{Event, mouse},
    layout::{CanvasContext, Direction, Edges, Layout, LayoutOverride, ScrollOp},
    render::Render,
    text::Truncate,
};
use canopy_widgets::{Band, BoxGlyphs, Caption, Dialog, Frame, Pattern, Track};

use super::{BoxGym, PATTERNS, Settings, WIDTHS};

/// Layout in the root stack. Padding positions the single child of this node.
pub(super) fn position(rect: Rect) -> LayoutOverride {
    LayoutOverride::fill()
        .max_width(rect.right())
        .max_height(rect.bottom())
        .padding(Edges::new(rect.tl.y, 0, 0, rect.tl.x))
}

/// A floating dialog above the panes without a modal focus trap.
struct Holder;

impl Widget for Holder {
    fn layout(&self) -> Layout {
        Layout::fill().direction(Direction::Stack)
    }

    fn accept_pointer(&self, _: &dyn ViewContext) -> bool {
        false
    }
}

/// A window retains its requested size if a resize temporarily clips it.
pub(super) struct Window {
    /// The root stack controls the position and visibility.
    host: TypedId<Holder>,
    /// The normal frame inside the dialog.
    pub(super) frame: TypedId<Frame>,
    /// The same scrolling body handles keyboard and scrollbar input.
    body: TypedId<Body>,
    /// Requested physical cells before fitting.
    pub(super) requested: Rect,
}

impl Window {
    /// Start Help over both seams at 80 by 24, as in borders-help.
    fn initial(index: usize) -> Rect {
        if index == 0 {
            Rect::new(17, 5, 40, 13)
        } else {
            Rect::new(32, 9, 31, 9)
        }
    }

    /// Register a hidden overlay which lives as long as the gym.
    pub(super) fn mount(c: &mut dyn Context, index: usize) -> Result<Self> {
        let owner = c.node_id();
        let host = c.add_modal(Holder)?;
        let (dialog, body) = Dialog::new().with_margin(Edges::all(0)).add(
            c,
            host,
            Body {
                owner,
                index,
                track: Track::Off,
                drag: None,
            },
        )?;
        let frame = Dialog::frame(c, dialog)?;
        c.set_layout_override(frame, LayoutOverride::fill())?;
        Ok(Self {
            host,
            frame,
            body,
            requested: Self::initial(index),
        })
    }

    /// Move the canvas by one column to reveal fractional thumb motion.
    pub(super) fn scroll(&self, c: &mut dyn Context, dx: i32) -> Result<()> {
        c.scroll_node(self.body, ScrollOp::By(dx, 0))?;
        Ok(())
    }

    /// Return to the reference position.
    pub(super) fn reset(&mut self, c: &mut dyn Context, index: usize) -> Result<()> {
        self.requested = Self::initial(index);
        c.scroll_node(self.body, ScrollOp::To(Point::ZERO))?;
        Ok(())
    }

    /// Leave the toolbar available even when the user asks for a taller dialog.
    pub(super) fn fitted(&self, c: &dyn ViewContext) -> Rect {
        let available = c.view().outer.size();
        let height = available.h.saturating_sub(3);
        let w = self.requested.w.min(available.w);
        let h = self.requested.h.min(height);
        Rect::new(
            self.requested.tl.x.min(available.w - w),
            self.requested.tl.y.min(height - h),
            w,
            h,
        )
    }

    /// Keep a drag relative to the visible origin, even after terminal resize.
    pub(super) fn nudge(&mut self, c: &dyn ViewContext, dx: i32, dy: i32, resize: bool) {
        let fitted = self.fitted(c);
        if resize {
            self.requested.w = fitted.w.saturating_add_signed(dx).max(8);
            self.requested.h = fitted.h.saturating_add_signed(dy).max(4);
        } else {
            self.requested.tl.x = fitted.tl.x.saturating_add_signed(dx);
            self.requested.tl.y = fitted.tl.y.saturating_add_signed(dy);
        }
    }

    /// Change the layout without replacing the overlay.
    pub(super) fn place(&self, c: &mut dyn Context, visible: bool) -> Result<()> {
        c.set_hidden(self.host, !visible)?;
        if visible {
            let rect = self.fitted(c);
            c.set_layout_override(self.host, position(rect))?;
        }
        Ok(())
    }

    /// The two dialog grounds remain opaque even above a transparent pane.
    pub(super) fn style(&self, c: &mut dyn Context, s: Settings, index: usize) -> Result<()> {
        let mut spec = s.look(false)?;
        spec.vertical = Track::Off;
        spec.set_outline("box/active", WIDTHS[s.width])?;
        spec.pattern = PATTERNS[s.pattern].1;
        if spec.pattern == Pattern::Double {
            spec.fallback = BoxGlyphs::DOUBLE;
        }
        let track = if index == 0 { s.track } else { Track::Off };
        spec.horizontal = track;
        if track == Track::Thumb {
            spec.sides.bottom = None;
            spec.sides.right = None;
            spec.vertical = Track::Thumb;
        }
        c.update(self.body, |body: &mut Body| body.track = track)?;
        let (title, style) = if track == Track::Thumb {
            ("Bare scrollbars", "box/help")
        } else if track != Track::Off {
            ("Horizontal scroll", "box/help")
        } else if index == 0 {
            ("Help", "box/help")
        } else {
            ("Details", "box/detail")
        };
        spec.fill = Some(style.into());
        spec.caption_placement = s.placement();
        spec.header = Some(Band {
            start: Some(Caption {
                style: super::TABS[s.tab].1.unwrap_or(style).into(),
                text: title.into(),
                truncate: Truncate::End,
            }),
            end: None,
        });
        c.update(self.frame, |f: &mut Frame| f.set_spec(spec.clone(), spec))??;
        Ok(())
    }
}

/// The dialog body owns its drag. Coordinates remain global as the window
/// moves.
struct Body {
    /// A wide canvas for testing native and glyph scrollbars.
    track: Track,
    /// The owning gym is outside this overlay's ancestry.
    owner: NodeId,
    /// Index in the dialog pair.
    index: usize,
    /// Last physical position and resize flag, valid only under capture.
    drag: Option<(PointI32, bool)>,
}

impl Widget for Body {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn canvas(&self, view: Size, _: &CanvasContext) -> Size {
        let wide = view.w.saturating_mul(4);
        match self.track {
            Track::Off => view,
            Track::RuleAndThumb => Size::new(wide, view.h),
            Track::Thumb => Size::new(wide, view.h.saturating_mul(4)),
        }
    }

    fn render(&mut self, r: &mut Render, c: &dyn ViewContext) -> Result<()> {
        let view = c.view().view_rect_local();
        if self.track != Track::Off {
            let offset = c.view().scroll.x;
            let position = if self.track == Track::Thumb {
                format!(" Column {} · row {}", offset + 1, c.view().scroll.y + 1)
            } else {
                format!(" Rule and thumb · column {}", offset + 1)
            };
            let labels = [
                position,
                " , .    Scroll one column".into(),
                " h      Cycle track".into(),
                " r      Cycle corner radius".into(),
                " s      Pattern at zero radius".into(),
                " i      Inspect a cell".into(),
            ];
            for (y, text) in labels
                .iter()
                .take(view.h.saturating_sub(2) as usize)
                .enumerate()
            {
                r.text(
                    "box/help",
                    Line::new(view.tl.x, view.tl.y + y as u32, view.w),
                    text,
                )?;
            }
            // A ruler and a row of full-height letters expose even a one-pixel
            // contact.
            for (i, sample) in ["0123456789", "Hgwm WpqM "]
                .iter()
                .rev()
                .enumerate()
                .take(view.h as usize)
            {
                let start = offset as usize % sample.len();
                let ruler = sample.repeat(view.w.div_ceil(10) as usize + 1);
                r.text(
                    "box/help",
                    Line::new(view.tl.x, view.bottom() - 1 - i as u32, view.w),
                    &ruler[start..],
                )?;
            }
            return Ok(());
        }
        let dims = format!(" Body {} × {}", view.w, view.h);
        let (style, rows) = if self.index == 0 {
            (
                "box/help",
                &[
                    " Drag to move · Right drag to resize",
                    " a d ↑ ↓ move · Shift + arrows resize",
                    " ← → focus · t thumb · v video",
                    " 2 Details · x close · i magnify",
                    " g gap · w width · p padding",
                    " r radius · s pattern (square only)",
                    " c title row · k title colors",
                    " f pane fill · m mode · b gallery",
                    &dims,
                ][..],
            )
        } else {
            (
                "box/detail",
                &[
                    " Second dialog",
                    " Drag or use a d ↑ ↓",
                    " x closes this panel",
                    &dims,
                ][..],
            )
        };
        for (y, line) in rows.iter().take(view.h as usize).enumerate() {
            r.text(
                style,
                Line::new(view.tl.x, view.tl.y + y as u32, view.w),
                line,
            )?;
        }
        Ok(())
    }

    fn on_event(&mut self, event: &Event, c: &mut dyn Context) -> Result<EventOutcome> {
        let Event::Mouse(m) = event else {
            return Ok(EventOutcome::Ignore);
        };
        let point = c.view().viewport_to_screen(m.location);
        match m.action {
            mouse::Action::Down
                if matches!(m.button, mouse::Button::Left | mouse::Button::Right) =>
            {
                c.capture_mouse()?;
                self.drag = Some((point, m.button == mouse::Button::Right));
            }
            mouse::Action::Drag if c.has_mouse_capture() => {
                if let Some((last, resize)) = self.drag {
                    let dx = point.x.saturating_sub(last.x);
                    let dy = point.y.saturating_sub(last.y);
                    c.with_widget_mut(self.owner, |gym: &mut BoxGym, c| {
                        gym.move_window(c, self.index, dx, dy, resize)
                    })?;
                    self.drag = Some((point, resize));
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

/// A one-cell opaque patch checks that even spaces remove old frame claims.
pub(super) struct Mask;

impl Widget for Mask {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn accept_pointer(&self, _: &dyn ViewContext) -> bool {
        false
    }

    fn render(&mut self, r: &mut Render, c: &dyn ViewContext) -> Result<()> {
        r.fill("box/detail", c.view().view_rect_local(), ' ')
    }
}
