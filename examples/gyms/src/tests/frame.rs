use canopy::{
    ViewContext,
    error::Result,
    geom::{Point, RectI32, Size},
    input::key::KeyCode,
    layout::FrameMode,
    testing::harness::Harness,
};

use super::{Mount, root_harness};
use crate::frame::{FrameGym, FrameSlot, PatternSlot, binding_setup};

struct ViewMetrics {
    outer: RectI32,
    content: RectI32,
    canvas: Size,
}

fn metrics(ctx: &dyn ViewContext) -> ViewMetrics {
    let view = ctx.view();
    ViewMetrics {
        outer: view.outer,
        content: view.content,
        canvas: view.canvas,
    }
}

fn framegym_harness() -> Result<Harness> {
    root_harness(
        FrameGym::new(),
        binding_setup,
        Size::new(20, 20),
        Mount::Replace,
    )
}

fn frame_views(harness: &mut Harness) -> Result<(ViewMetrics, ViewMetrics)> {
    harness.with_root_widget_context(|_root: &mut FrameGym, ctx| {
        ctx.with_slot::<FrameSlot, _>(ctx.node_id(), |_frame, frame_ctx| {
            let frame_view = metrics(frame_ctx);
            let pattern_view = frame_ctx
                .with_slot::<PatternSlot, _>(frame_ctx.node_id(), |_pattern, pattern_ctx| {
                    Ok(metrics(pattern_ctx))
                })?;
            Ok((frame_view, pattern_view))
        })
    })
}

fn pattern_scroll(harness: &mut Harness) -> Result<Point> {
    harness.with_root_widget_context(|_root: &mut FrameGym, ctx| {
        ctx.with_slot::<FrameSlot, _>(ctx.node_id(), |_frame, frame_ctx| {
            frame_ctx.with_slot::<PatternSlot, _>(frame_ctx.node_id(), |_pattern, pattern_ctx| {
                Ok(pattern_ctx.view().scroll)
            })
        })
    })
}

#[test]
fn inline_frame_keeps_the_same_body_and_scrollbars_in_every_mode() -> Result<()> {
    let mut harness = framegym_harness()?;
    let expected = RectI32::new(1, 1, 18, 18);
    for mode in [FrameMode::Glyphs, FrameMode::Gutters, FrameMode::Precise] {
        harness.canopy.set_frame_mode(mode);
        harness.render()?;
        let (frame, pattern) = frame_views(&mut harness)?;
        assert_eq!(frame.outer, RectI32::new(0, 0, 20, 20));
        assert_eq!(frame.content, expected, "{mode:?}");
        assert_eq!(frame.canvas, expected.size());
        assert_eq!(pattern.outer, expected);
    }
    Ok(())
}

#[test]
fn an_inline_dialog_saves_one_row_at_the_same_body_size() -> anyhow::Result<()> {
    use canopy_widgets::{CaptionPlacement, Dialog};

    let compact = Dialog::new().with_title("Settings");
    let separate = Dialog::new()
        .with_title("Settings")
        .with_caption_placement(CaptionPlacement::Separate);

    let measure = |dialog: Dialog| -> Result<(u32, u32)> {
        let mut harness = framegym_harness()?;
        let (frame, body) = harness.canopy.with_root_context(|ctx| {
            let root = ctx.node_id();
            let (id, body) = dialog.add(ctx, root, canopy_widgets::Text::new("main"))?;
            Ok((Dialog::frame(ctx, id)?, body))
        })?;
        harness.render()?;
        harness.canopy.with_root_context(|ctx| {
            let outer = ctx.view_of(frame).unwrap().outer;
            let inner = ctx.view_of(body).unwrap().outer;
            Ok((outer.h, inner.h))
        })
    };
    let (short, body) = measure(compact)?;
    assert_eq!(body, 1);
    assert_eq!(measure(separate)?, (short + 1, body));
    Ok(())
}

#[test]
fn a_padded_dialog_in_a_precise_view() -> anyhow::Result<()> {
    use canopy::layout::Edges;
    use canopy_widgets::{Dialog, FrameSpec, Track};

    let mut spec = FrameSpec::framed();
    spec.padding = Edges::new(1, 2, 1, 2);
    spec.vertical = Track::Off;
    spec.horizontal = Track::Off;
    let dialog = Dialog::new()
        .with_frame_spec(spec)?
        .with_title("Choose a checkout");

    let mut harness = framegym_harness()?;
    harness.canopy.set_frame_mode(FrameMode::Precise);
    let (frame, body) = harness.canopy.with_root_context(|ctx| {
        let root = ctx.node_id();
        let (dialog, body) = dialog.add(ctx, root, canopy_widgets::Text::new("main"))?;
        Ok((Dialog::frame(ctx, dialog)?, body))
    })?;
    harness.render()?;
    harness.canopy.with_root_context(|ctx| {
        let outer = ctx.view_of(frame).unwrap().outer;
        let inner = ctx.view_of(body).unwrap().outer;
        assert_eq!(inner.tl.x - outer.tl.x, 3);
        assert_eq!(inner.tl.y - outer.tl.y, 2);
        assert_eq!(outer.w - inner.w, 6);
        assert_eq!(outer.h - inner.h, 4);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn test_framegym_basic() -> Result<()> {
    let mut harness = framegym_harness()?;
    harness.canopy.set_frame_mode(FrameMode::Glyphs);
    harness.render()?;
    let lines = harness.tbuf().lines();
    let last_col = lines[0].chars().count() - 1;
    assert_eq!(lines[0].chars().next(), Some('\u{256d}'));
    assert_eq!(lines[0].chars().nth(last_col), Some('\u{256e}'));
    assert_eq!(lines[19].chars().next(), Some('\u{2570}'));
    assert_eq!(lines[19].chars().nth(last_col), Some('\u{256f}'));

    for line in &lines[1..19] {
        assert_eq!(line.chars().next(), Some('\u{2502}'));
        let right = line.chars().nth(last_col);
        assert!(matches!(right, Some('\u{2502}' | '\u{2588}')));
    }
    Ok(())
}

#[test]
fn framegym_scroll_commands_update_vertical_scroll() -> Result<()> {
    let mut harness = framegym_harness()?;

    let initial_scroll = pattern_scroll(&mut harness)?.y;
    harness.key('j')?;
    let updated_scroll = pattern_scroll(&mut harness)?.y;
    assert!(updated_scroll > initial_scroll);

    Ok(())
}

#[test]
fn framegym_navigation_keys_scroll_horizontally() -> Result<()> {
    let mut harness = framegym_harness()?;
    harness.render()?;

    let initial_scroll = pattern_scroll(&mut harness)?.x;
    harness.key(KeyCode::Right)?;
    let updated_scroll = pattern_scroll(&mut harness)?.x;
    assert!(updated_scroll > initial_scroll);

    Ok(())
}
