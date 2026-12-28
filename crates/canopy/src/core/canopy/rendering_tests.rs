//! Published snapshots and emitted frames have separate baselines.

use std::sync::Arc;

use super::{Canopy, CanopyBuilder};
use crate::{
    ViewContext, Widget,
    commands::ArgValue,
    error::{Error, Result},
    geom::{Line, Point, Rect, Size},
    layout::{FrameMode, Layout, MeasureConstraints, Measurement},
    render::{Render, RenderBackend, TermBuf},
    runtime::{FrameId, FrameSnapshot},
    style::{AttrSet, Color, GradientSpec, GradientStop, Paint as StylePaint, ResolvedStyle},
    testing::backend::TestRender,
};

struct Paint(char);

impl Widget for Paint {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        render.fill("", ctx.view().outer_rect_local(), self.0)
    }
}

fn app() -> Result<Canopy> {
    let mut canopy = CanopyBuilder::new().build()?;
    canopy.replace_root(Paint('a'))?;
    canopy.set_screen_size(Size::new(1, 1))?;
    Ok(canopy)
}

fn paint(canopy: &mut Canopy, character: char) -> Result<()> {
    canopy.with_root_context(|ctx| {
        let root = ctx.node_id();
        ctx.update(root, |widget: &mut Paint| widget.0 = character)
    })
}

#[test]
fn frame_mode_controls_measurement_paint_and_emission() -> Result<()> {
    struct Mode;
    impl Widget for Mode {
        fn layout(&self) -> Layout {
            Layout::column()
        }

        fn measure(&self, constraints: MeasureConstraints) -> Measurement {
            let width = match constraints.frame_mode {
                FrameMode::Glyphs => 1,
                FrameMode::Gutters => 2,
                FrameMode::Precise => 3,
            };
            constraints.clamp(Size::new(width, 1))
        }

        fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
            assert_eq!(ctx.frame_mode(), render.frame_mode());
            render.fill("", ctx.view().outer_rect_local(), 'a')
        }
    }

    let mut canopy = CanopyBuilder::new().build()?;
    canopy.replace_root(Mode)?;
    canopy.set_screen_size(Size::new(3, 1))?;
    let mut backend = TestRender::new();
    assert_eq!(canopy.frame_mode(), FrameMode::Precise);
    for (mode, width) in [
        (FrameMode::Glyphs, 1),
        (FrameMode::Gutters, 2),
        (FrameMode::Precise, 3),
    ] {
        canopy.set_frame_mode(mode);
        assert!(canopy.frame.emitted_buf.is_none());
        canopy.render(&mut backend)?;
        assert_eq!(canopy.core.nodes[canopy.root_id()].rect.w, width);
        canopy.set_frame_mode(mode);
        assert!(canopy.frame.emitted_buf.is_some());
    }
    Ok(())
}

#[test]
fn script_snapshot_refresh_preserves_backend_diff_baseline() -> Result<()> {
    let mut canopy = app()?;
    let mut backend = TestRender::new();
    canopy.render(&mut backend)?;
    assert_eq!(backend.text, ["a"]);

    paint(&mut canopy, 'b')?;
    assert_eq!(
        canopy.eval_script("return canopy.screen_text()")?,
        ArgValue::String("b".into())
    );
    assert_eq!(canopy.published_buf().unwrap().screen_text(), "b");
    assert_eq!(
        canopy.frame.emitted_buf.as_ref().unwrap().screen_text(),
        "a"
    );

    canopy.emit_frame(&mut backend)?;
    assert_eq!(backend.text, ["b"]);
    canopy.emit_frame(&mut backend)?;
    assert!(backend.text.is_empty());
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    Reset,
    Style,
    Text,
    Shift,
    Flush,
    Border,
}

#[derive(Default)]
struct FailingBackend {
    capture: TestRender,
    fail_at: Option<Failure>,
    shifts: usize,
    flushes: usize,
    recoveries: usize,
    borders: Vec<u8>,
}

impl FailingBackend {
    fn check_failure(&mut self, operation: Failure) -> Result<()> {
        if self.fail_at == Some(operation) {
            self.fail_at = None;
            Err(Error::Driver("injected backend failure".into()))
        } else {
            Ok(())
        }
    }
}

impl RenderBackend for FailingBackend {
    fn border(
        &mut self,
        _: Point,
        rule: Option<itty_protocol::Junction>,
        _: u16,
        _: u16,
    ) -> Result<()> {
        if let Some(rule) = rule {
            self.borders.push(rule.width);
        }
        self.check_failure(Failure::Border)
    }

    fn recover(&mut self) -> Result<()> {
        self.recoveries += 1;
        Ok(())
    }

    fn reset(&mut self) -> Result<()> {
        self.capture.reset()?;
        self.check_failure(Failure::Reset)
    }

    fn style(&mut self, style: &ResolvedStyle) -> Result<()> {
        self.capture.style(style)?;
        self.check_failure(Failure::Style)
    }

    fn text(&mut self, point: Point, text: &str) -> Result<()> {
        self.capture.text(point, text)?;
        self.check_failure(Failure::Text)
    }

    fn supports_char_shift(&self) -> bool {
        true
    }

    fn shift_chars(&mut self, _point: Point, _count: i32) -> Result<()> {
        self.shifts += 1;
        self.check_failure(Failure::Shift)
    }

    fn flush(&mut self) -> Result<()> {
        self.flushes += 1;
        self.check_failure(Failure::Flush)
    }
}

#[test]
fn a_gradient_root_style_paints_the_blank_screen_at_its_top_left() -> Result<()> {
    let mut canopy = app()?;
    canopy.set_screen_size(Size::new(4, 1))?;
    let gradient: StylePaint = GradientSpec::with_stops(
        0.0,
        vec![
            GradientStop::new(0.0, Color::Red),
            GradientStop::new(1.0, Color::Blue),
        ],
    )
    .into();
    canopy
        .style_mut()
        .rules()
        .fg("", gradient.clone())
        .bg("", gradient.clone())
        .apply();
    canopy.render(&mut TestRender::new())?;
    let cell = canopy
        .published_buf()
        .and_then(|buf| buf.get(Point::ZERO))
        .expect("the frame has its top left cell")
        .clone();
    let top_left = gradient.resolve(Rect::new(0, 0, 4, 1), Point::ZERO);
    assert_eq!((cell.style.fg, cell.style.bg), (top_left, top_left));
    Ok(())
}

#[test]
fn failed_output_repaints_even_when_the_next_frame_reverts() -> Result<()> {
    for operation in [
        Failure::Reset,
        Failure::Style,
        Failure::Text,
        Failure::Flush,
    ] {
        let mut canopy = app()?;
        let mut backend = FailingBackend::default();
        canopy.render(&mut backend)?;
        paint(&mut canopy, 'b')?;
        canopy.prepare(None)?;

        backend.fail_at = Some(operation);
        assert!(matches!(
            canopy.emit_frame(&mut backend),
            Err(Error::Driver(message)) if message == "injected backend failure"
        ));
        assert_eq!(backend.recoveries, 1);
        assert_eq!(canopy.published_buf().unwrap().screen_text(), "b");

        // The failed output may already have painted 'b'. A diff against the
        // last successful 'a' would leave that cell unchanged on the terminal.
        paint(&mut canopy, 'a')?;
        canopy.prepare(None)?;
        canopy.emit_frame(&mut backend)?;
        assert_eq!(backend.capture.text, ["a"], "failed at {operation:?}");
        assert_eq!(
            canopy.frame.emitted_buf.as_ref().unwrap().screen_text(),
            "a"
        );
        canopy.emit_frame(&mut backend)?;
        assert!(backend.capture.text.is_empty());
    }
    Ok(())
}

/// Publish `buffer` as the frame the next emit writes.
fn publish(canopy: &mut Canopy, buffer: TermBuf) {
    canopy.frame.snapshot = Some(Arc::new(FrameSnapshot {
        frame_id: FrameId(0),
        frame_mode: canopy.frame_mode(),
        buffer: Arc::new(buffer),
        nodes: Vec::new(),
        focus: None,
        cursors: Vec::new(),
    }));
}

fn frame(text: &str) -> Result<TermBuf> {
    let style = ResolvedStyle::new(Color::White, Color::Black, AttrSet::default());
    let width = text.len() as u32;
    let mut frame = TermBuf::new(Size::new(width, 1), ' ', style)?;
    frame.text(&style, Line::new(0, 0, width), text)?;
    Ok(frame)
}

#[test]
fn failed_shift_is_not_repeated_on_retry() -> Result<()> {
    let mut canopy = CanopyBuilder::new().build()?;
    let mut backend = FailingBackend::default();
    publish(&mut canopy, frame("abcdef")?);
    canopy.emit_frame(&mut backend)?;
    publish(&mut canopy, frame("Zabcde")?);

    // A backend can apply a shift before reporting a write failure. Repeating
    // that relative operation would shift the existing content twice.
    backend.fail_at = Some(Failure::Shift);
    assert!(canopy.emit_frame(&mut backend).is_err());
    assert_eq!(backend.shifts, 1);
    canopy.emit_frame(&mut backend)?;
    assert_eq!(backend.shifts, 1);
    assert_eq!(backend.capture.text, ["Zabcde"]);
    canopy.emit_frame(&mut backend)?;
    assert!(backend.capture.text.is_empty());
    Ok(())
}

#[test]
fn each_emitted_frame_flushes_once() -> Result<()> {
    let mut canopy = CanopyBuilder::new().build()?;
    let mut backend = FailingBackend::default();
    // A full paint, a shifted diff, and an unchanged diff.
    for (count, text) in ["abcdef", "Zabcde", "Zabcde"].into_iter().enumerate() {
        publish(&mut canopy, frame(text)?);
        canopy.emit_frame(&mut backend)?;
        assert_eq!(backend.flushes, count + 1, "frame {text}");
    }
    assert_eq!(backend.shifts, 1);
    Ok(())
}

#[test]
fn backend_switch_and_resume_repaint_even_when_the_snapshot_is_unchanged() -> Result<()> {
    let mut canopy = app()?;
    let mut first = TestRender::new();
    let mut second = TestRender::new();
    canopy.render(&mut first)?;
    canopy.emit_frame(&mut second)?;
    assert_eq!(second.text, ["a"]);
    canopy.emit_frame(&mut second)?;
    assert!(second.text.is_empty());
    canopy.invalidate_output();
    canopy.emit_frame(&mut second)?;
    assert_eq!(second.text, ["a"]);
    Ok(())
}

/// Border-only changes walk the same frame lifecycle as text, including
/// snapshot publication and recovery after partially emitted commands.
struct Underline(u8);

impl Widget for Underline {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        use crate::render::{EdgeRole, EdgeStroke, Pattern, Side};

        let rect = ctx.view().outer_rect_local();
        let outline = render.frame_outline(rect, [None; 4], 128, [false; 2]);
        render.frame_ground(outline, [false, false, true, false], None, false);
        render.fill("", Rect::new(0, 0, rect.w, rect.h.saturating_sub(1)), 'x')?;
        render.edge(
            outline,
            Side::Bottom,
            0..rect.w,
            EdgeStroke {
                width: self.0,
                style: "",
                role: EdgeRole::Frame,
                pattern: Pattern::Solid,
            },
        );
        Ok(())
    }
}

#[test]
fn border_snapshot_and_failed_repair_do_not_advance_the_terminal() -> Result<()> {
    let mut canopy = app()?;
    canopy.set_screen_size(Size::new(5, 2))?;
    canopy.replace_root(Underline(24))?;
    let mut backend = FailingBackend::default();
    canopy.render(&mut backend)?;
    assert_eq!(backend.capture.text, ["xxxxx"]);
    assert_eq!(backend.borders, [24]);
    canopy
        .with_root_context(|ctx| ctx.update(ctx.node_id(), |line: &mut Underline| line.0 = 48))?;
    canopy.prepare(None)?;
    assert_eq!(
        canopy.published_buf().unwrap().borders()[0].junction.width,
        48
    );
    assert_eq!(
        canopy.frame.emitted_buf.as_ref().unwrap().borders()[0]
            .junction
            .width,
        24
    );
    backend.fail_at = Some(Failure::Border);
    assert!(canopy.emit_frame(&mut backend).is_err());
    assert_eq!(backend.recoveries, 1);
    assert!(backend.capture.text.is_empty());
    assert_eq!(backend.borders, [24, 48]);
    assert!(canopy.frame.emitted_buf.is_none());
    canopy.emit_frame(&mut backend)?;
    assert_eq!(backend.capture.text, ["xxxxx"]);
    assert_eq!(backend.borders, [24, 48, 48]);
    canopy.emit_frame(&mut backend)?;
    assert!(backend.capture.text.is_empty());
    assert_eq!(backend.borders, [24, 48, 48]);
    Ok(())
}

#[test]
fn pitch_and_screen_changes_rebuild_the_border_baseline() -> Result<()> {
    let mut canopy = app()?;
    canopy.set_screen_size(Size::new(5, 2))?;
    canopy.replace_root(Underline(24))?;
    let mut backend = FailingBackend::default();
    canopy.render(&mut backend)?;
    let first = canopy.published_buf().unwrap().borders()[0];
    assert_eq!((first.y, first.len, first.junction.y), (1, 5, 59));
    let mut features = canopy.frame_features();
    features.pitch = Some((10, 20));
    canopy.set_frame_features(features);
    assert!(canopy.frame.emitted_buf.is_none());
    canopy.render(&mut backend)?;
    let changed = canopy.published_buf().unwrap().borders()[0];
    assert_eq!((changed.y, changed.len, changed.junction.y), (1, 5, 67));
    assert_eq!(backend.borders, [24, 24]);
    canopy.set_frame_features(features);
    canopy.emit_frame(&mut backend)?;
    assert!(backend.capture.text.is_empty());
    assert_eq!(backend.borders, [24, 24]);
    canopy.set_screen_size(Size::new(8, 3))?;
    canopy.render(&mut backend)?;
    let resized = canopy.published_buf().unwrap().borders()[0];
    assert_eq!((resized.y, resized.len, resized.junction.y), (2, 8, 67));
    assert_eq!(backend.borders, [24, 24, 24]);
    Ok(())
}
