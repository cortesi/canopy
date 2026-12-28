//! Tests of mounted, ordinary constructors across session layouts.

use canopy::{
    ViewContext, Widget,
    error::Result,
    geom::{Point, Rect, Size},
    layout::{Edges, FrameMode, Layout, MeasureConstraints, Measurement},
    render::Render,
    style::{Color, themes},
    testing::harness::Harness,
    text::Truncate,
};

use crate::{
    Band, Border, BoxGlyphs, Button, ButtonLook, Caption, CaptionPlacement, Columns, Container,
    Dialog, Frame, FrameError, FrameSpec, Pattern, Text, Track,
};

/// A body larger than its enclosing dialog in both dimensions.
struct Large;

impl Widget for Large {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn measure(&self, c: MeasureConstraints) -> Measurement {
        c.clamp(Size::new(100, 100))
    }
}

#[test]
fn constructors_validate_the_complete_spec_and_its_focus_pair() {
    let mut patterned = FrameSpec::framed();
    patterned.pattern = Pattern::Dashed;
    assert!(matches!(
        Frame::from_spec(patterned.clone()),
        Err(FrameError::PatternedCorners)
    ));
    patterned.vertical = Track::Off;
    patterned.horizontal = Track::Off;
    assert!(matches!(
        Border::from_spec(patterned),
        Err(FrameError::PatternedCorners)
    ));
    let mut column = FrameSpec::outline("pane");
    column.pattern = Pattern::Dotted;
    assert!(matches!(
        Columns::new().with_frames(column.clone(), column),
        Err(FrameError::PatternedColumns)
    ));
    let spec = FrameSpec::framed();
    assert!(matches!(
        Border::from_spec(spec.clone()),
        Err(FrameError::BorderTrack)
    ));
    assert!(matches!(
        Columns::new().with_frames(spec.clone(), spec.clone()),
        Err(FrameError::HorizontalTrack)
    ));
    let mut altered = spec;
    altered.padding.right = 2;
    assert!(matches!(
        Dialog::new().with_focus_spec(altered),
        Err(FrameError::Geometry)
    ));
    let mut a = FrameSpec::outline("pane");
    a.header = Some(Band::default());
    let mut b = a.clone();
    b.caption_placement = CaptionPlacement::Separate;
    assert!(matches!(
        Columns::new().with_frames(a.clone(), b.clone()),
        Err(FrameError::Geometry)
    ));
    b.caption_placement = a.caption_placement;
    b.sides.left = None;
    assert!(matches!(
        Columns::new().with_frames(a.clone(), b),
        Err(FrameError::Geometry)
    ));
    let mut labelled = a.clone();
    labelled.header.as_mut().unwrap().end = Some(Caption {
        text: "edited".into(),
        style: "mark".into(),
        truncate: Truncate::End,
    });
    assert!(matches!(
        Frame::from_spec(a.clone())
            .unwrap()
            .with_focus_spec(labelled.clone()),
        Err(FrameError::Captions)
    ));
    assert!(matches!(
        Columns::new().with_frames(a, labelled),
        Err(FrameError::PaneCaption)
    ));
}

#[test]
fn inline_titles_shorten_a_measured_dialog_without_shrinking_its_body() -> Result<()> {
    for (placement, height) in [
        (CaptionPlacement::Inline, 3),
        (CaptionPlacement::Separate, 4),
    ] {
        let mut harness = Harness::builder(Container::stack()).size(34, 12).build()?;
        let (dialog, body) = harness.canopy.with_root_context(|ctx| {
            let root = ctx.node_id();
            Dialog::new()
                .with_title("Open")
                .with_caption_placement(placement)
                .add(ctx, root, Text::new("abcdefghij").with_fit(true))
        })?;
        let frame = harness
            .canopy
            .with_root_context(|ctx| Dialog::frame(ctx, dialog))?;
        for mode in [FrameMode::Precise, FrameMode::Gutters, FrameMode::Glyphs] {
            harness.canopy.set_frame_mode(mode);
            harness.render()?;
            let layout = harness.canopy.with_root_view(|ctx| {
                let view = ctx.view_of(frame).unwrap();
                assert_eq!(view.content, ctx.view_of(body).unwrap().outer);
                view.frame.unwrap()
            });
            assert_eq!(layout.outer.size(), Size::new(12, height));
            assert_eq!(layout.content.size(), Size::new(10, 1));
            assert_eq!(layout.caption_placement, placement);
            assert_eq!(layout.header.tl.y, height - 3);
            assert_eq!(
                harness.locate("Open").unwrap().tl.y + 1,
                harness.locate("abcdefghij").unwrap().tl.y
            );
        }
    }
    Ok(())
}

#[test]
fn measured_titles_respect_dialog_caps_and_keep_their_explicit_style() -> Result<()> {
    let mut spec = FrameSpec::dialog();
    spec.header = Some(Band {
        start: Some(Caption {
            style: "project/title".into(),
            text: "x".into(),
            truncate: Truncate::Start,
        }),
        end: None,
    });
    let mut harness = Harness::builder(Container::stack()).size(32, 8).build()?;
    harness
        .canopy
        .style_mut()
        .rules()
        .fg("project/title", Color::Red)
        .bg("project/title", Color::Blue)
        .apply();
    let dialog = harness.canopy.with_root_context(|ctx| {
        let root = ctx.node_id();
        let (dialog, _) = Dialog::new()
            .with_frame_spec(spec)?
            .with_title("Settings")
            .with_max_width(16)
            .add(ctx, root, Text::new("x").with_fit(true))?;
        Ok(dialog)
    })?;
    let frame = harness
        .canopy
        .with_root_context(|ctx| Dialog::frame(ctx, dialog))?;
    for mode in [FrameMode::Glyphs, FrameMode::Precise] {
        harness.canopy.set_frame_mode(mode);
        for (title, width, shown) in [
            ("Settings", 14, "Settings"),
            ("long path/Settings", 16, "… Settings"),
        ] {
            harness
                .canopy
                .with_root_context(|ctx| Dialog::set_title(ctx, dialog, title))?;
            harness.render()?;
            let outer = harness
                .canopy
                .with_root_view(|ctx| ctx.view_of(frame).unwrap().outer);
            assert_eq!(outer.w, width);
            let title = harness.locate(shown).unwrap();
            for x in title.tl.x - 1..=title.right() {
                let style = harness.buf().get(Point::new(x, title.tl.y)).unwrap().style;
                assert_eq!((style.fg, style.bg), (Color::Red, Color::Blue));
            }
        }
    }
    Ok(())
}

#[test]
fn a_titled_dialog_reserves_one_header_while_modes_and_sizes_change() -> Result<()> {
    for tracks in [true, false] {
        let mut harness = Harness::builder(Container::stack()).size(32, 11).build()?;
        let mut normal = FrameSpec::framed();
        normal.padding = Edges::new(1, 2, 1, 2);
        if !tracks {
            normal.vertical = Track::Off;
            normal.horizontal = Track::Off;
        }
        let mut focused = normal.clone();
        focused.set_outline("frame/focused", 24)?;
        let (dialog, body) = harness.canopy.with_root_context(|ctx| {
            let root = ctx.node_id();
            Dialog::new()
                .with_frame_spec(normal)?
                .with_focus_spec(focused)?
                .with_title("Worktrees")
                .add(ctx, root, Large)
        })?;
        for mode in [FrameMode::Precise, FrameMode::Gutters, FrameMode::Glyphs] {
            harness.canopy.set_frame_mode(mode);
            for (w, h) in [(4, 3), (2, 2), (1, 1), (32, 11)] {
                harness.canopy.set_screen_size(Size::new(w, h))?;
                harness.render()?;
            }
            let frame = harness
                .canopy
                .with_root_context(|ctx| Dialog::frame(ctx, dialog))?;
            harness.canopy.with_root_view(|ctx| {
                let view = ctx.view_of(frame).unwrap();
                let layout = view.frame.unwrap();
                assert_eq!((view.outer.w, view.outer.h), (30, 9));
                assert_eq!((view.content.w, view.content.h), (24, 5), "{mode:?}");
                assert_eq!(layout.caption_placement, CaptionPlacement::Inline);
                assert_eq!(layout.header, Rect::new(1, 0, 28, 1));
                assert_eq!(layout.content, view.view_rect_local());
                assert_eq!(view.content, ctx.view_of(body).unwrap().outer);
            });
            assert!(harness.tbuf().contains_text("Worktrees"));
            assert_eq!(
                harness.buf().borders().is_empty(),
                mode == FrameMode::Glyphs
            );
            harness
                .canopy
                .with_root_context(|ctx| Dialog::set_title(ctx, dialog, "Updated"))?;
            harness.render()?;
            assert!(harness.tbuf().contains_text("Updated"));
            harness
                .canopy
                .with_root_context(|ctx| Dialog::set_title(ctx, dialog, "Worktrees"))?;
        }
    }
    Ok(())
}

#[test]
fn a_single_rule_uses_the_bottom_edge_and_no_other_slots() -> Result<()> {
    let mut spec = FrameSpec::outline("input");
    spec.sides.left = None;
    spec.sides.right = None;
    spec.sides.top = None;
    let mut harness = Harness::builder(Border::from_spec(spec)?)
        .size(9, 2)
        .frame_mode(FrameMode::Glyphs)
        .build()?;
    harness.render()?;
    assert_eq!(harness.tbuf().lines(), ["         ", "─────────"]);
    for mode in [FrameMode::Precise, FrameMode::Gutters] {
        harness.canopy.set_frame_mode(mode);
        harness.canopy.set_screen_size(Size::new(9, 1))?;
        harness.render()?;
        assert_eq!(harness.tbuf().lines(), ["         "]);
        assert!(harness.buf().borders().is_empty(), "keep one usable row");
        harness.canopy.set_screen_size(Size::new(9, 2))?;
        harness.render()?;
        let runs = harness.buf().borders();
        assert_eq!(runs.len(), 1);
        assert_eq!((runs[0].junction.arms, runs[0].len), (0b11 << 8, 9));
    }
    Ok(())
}

#[test]
fn frame_reservations_keep_hidden_captions_and_the_full_inspected_strings() -> Result<()> {
    let mut spec = FrameSpec::framed();
    spec.footer = Some(Band {
        start: Some(Caption {
            style: "frame/title".into(),
            text: "footer".into(),
            truncate: Truncate::End,
        }),
        end: None,
    });
    let mut harness = Harness::builder(Frame::from_spec(spec)?)
        .size(16, 7)
        .build()?;
    harness.canopy.set_frame_mode(FrameMode::Gutters);
    harness.with_root_widget(|frame: &mut Frame| {
        frame.set_header_reserved(false);
        frame.set_title("file");
        frame.set_footer_reserved(false);
    });
    harness.render()?;
    let bounds = |h: &Harness| h.canopy.with_root_view(|ctx| ctx.view().frame.unwrap());
    assert_eq!(bounds(&harness).content, Rect::new(1, 1, 14, 5));
    assert!(!harness.tbuf().contains_text("file"));
    let snapshot = harness.canopy.snapshot().unwrap();
    let info = &snapshot.nodes[0].semantics.frames[0];
    assert_eq!(
        (&*info.header_start, &*info.footer_start),
        ("file", "footer")
    );
    harness.with_root_widget(|frame: &mut Frame| {
        frame.set_header_reserved(true);
        frame.set_footer_reserved(true);
    });
    harness.render()?;
    let shown = bounds(&harness);
    assert_eq!(shown.content, Rect::new(1, 1, 14, 4));
    assert_eq!(shown.horizontal.tl.y, shown.footer.bottom());
    assert!(harness.tbuf().contains_text("file"));
    assert!(harness.tbuf().contains_text("footer"));
    Ok(())
}

#[test]
fn columns_fit_a_short_label_without_losing_the_full_text() -> Result<()> {
    let row = Columns::new().with_frame(BoxGlyphs::SINGLE, BoxGlyphs::SINGLE_THICK);
    let mut harness = Harness::builder(row).size(8, 5).build()?;
    let pane = harness.with_root_widget_context(|row: &mut Columns, ctx| {
        let child = ctx.add_child(ctx.node_id(), Large)?;
        row.set_header_reserved(true);
        row.set_title(child, "title", "a/界/y", Truncate::Start);
        row.set_label_with_fallback(child, "label", "● edited", "●");
        Ok(child)
    })?;
    for mode in [FrameMode::Glyphs, FrameMode::Gutters, FrameMode::Precise] {
        harness.canopy.set_frame_mode(mode);
        harness.render()?;
        assert!(harness.tbuf().contains_text("●"), "{mode:?}");
        let snapshot = harness.canopy.snapshot().unwrap();
        let info = &snapshot.nodes[0].semantics.frames[0];
        assert_eq!(info.target, Some(pane.into()));
        assert_eq!(info.header_end, "● edited");
        assert_eq!(info.header_start, "a/界/y");
        assert_eq!(info.layout.content.tl.y, 1);
        harness.with_root_widget(|row: &mut Columns| row.set_header_reserved(false));
        harness.render()?;
        assert!(!harness.tbuf().contains_text("●"));
        harness.with_root_widget(|row: &mut Columns| row.set_header_reserved(true));
    }
    Ok(())
}

#[test]
fn a_custom_glyph_set_stays_on_cells_inside_a_precise_session() -> Result<()> {
    let spec = FrameSpec::ascii();
    let row = Columns::new().with_frames(spec.clone(), spec)?;
    let mut harness = Harness::builder(row).size(9, 3).build()?;
    harness.canopy.set_frame_mode(FrameMode::Precise);
    harness.canopy.with_root_context(|ctx| {
        ctx.add_child(ctx.node_id(), Large)?;
        ctx.add_child(ctx.node_id(), Large)?;
        Ok(())
    })?;
    harness.render()?;
    assert_eq!(
        harness.tbuf().lines(),
        ["+---+---+", "|   |   |", "+---+---+"]
    );
    assert!(harness.buf().borders().is_empty());
    Ok(())
}

#[test]
fn bordered_button_metrics_keep_clearance_in_every_mode() -> Result<()> {
    let look = ButtonLook::Bordered(BoxGlyphs::ROUND);
    for mode in [FrameMode::Glyphs, FrameMode::Gutters, FrameMode::Precise] {
        let button = Button::new("Save").with_look(look).with_accelerator('a');
        let size = button.size(mode);
        let glyphs = mode == FrameMode::Glyphs;
        assert_eq!(size, Size::new(8, 3));
        let mut harness = Harness::builder(button).size(size.w, size.h).build()?;
        harness.canopy.set_frame_mode(mode);
        harness.render()?;
        assert_eq!(harness.buf().borders().is_empty(), glyphs);
        assert_eq!(harness.locate("Save").unwrap().tl, Point::new(2, 1));
    }
    Ok(())
}

/// Paint inspectable text and a contrasting background behind the frame.
struct Underlay;

impl Widget for Underlay {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        render.fill("underlay", ctx.view().outer_rect_local(), 'x')
    }
}

#[test]
fn adaptive_unfilled_boxes_cut_letters_on_the_edges_and_clear_the_sides_and_title() -> Result<()> {
    let mut spec = FrameSpec::framed();
    spec.fill = None;
    let mut harness = Harness::builder(Underlay).size(12, 5).build()?;
    harness.canopy.set_frame_mode(FrameMode::Gutters);
    harness
        .canopy
        .style_mut()
        .rules()
        .bg("underlay", Color::Red)
        .apply();
    harness.canopy.with_root_context(|ctx| {
        ctx.add_child(ctx.node_id(), Frame::from_spec(spec)?.with_title("T"))?;
        Ok(())
    })?;
    harness.render()?;
    let lines = harness.tbuf().lines();
    assert_eq!(lines[0], "xx T xxxxxxx");
    assert_eq!(lines[1], " xxxxxxxxxx ");
    assert_eq!(lines[2], " xxxxxxxxxx ");
    assert_eq!(lines[4], "xxxxxxxxxxxx");
    // Each letter on an edge has a gap beside the rule. The sides need none.
    let mut cut = 0;
    for run in harness.buf().borders() {
        let edge = run.y == 0 || run.y == 4;
        assert_eq!(run.junction.gap.is_some(), edge, "{run:?}");
        cut += if edge { run.len } else { 0 };
    }
    assert_eq!(cut, 9 + 12);
    let color = |x, y| harness.buf().get(Point::new(x, y)).unwrap().style.bg;
    assert_eq!(color(11, 0), Color::Red);
    assert_eq!(color(5, 4), Color::Red);
    for x in 2..=4 {
        assert_eq!(color(x, 0), Color::Red);
    }
    Ok(())
}

#[test]
fn adaptive_columns_preserve_pane_budgets_and_hide_before_distributing_width() -> Result<()> {
    let row = Columns::new().with_frame(BoxGlyphs::SINGLE, BoxGlyphs::SINGLE_THICK);
    let mut harness = Harness::builder(row).size(60, 12).build()?;
    let panes = harness.canopy.with_root_context(|ctx| {
        let mut panes = Vec::new();
        for _ in 0..3 {
            panes.push(ctx.add_child(ctx.node_id(), Container::column().with_focusable(true))?);
        }
        Ok(panes)
    })?;
    for (mode, caption, widths, rows) in [
        (FrameMode::Glyphs, false, [19, 19, 18], 10),
        (FrameMode::Gutters, false, [19, 19, 18], 10),
        (FrameMode::Precise, false, [19, 19, 18], 10),
        (FrameMode::Precise, true, [19, 19, 18], 10),
    ] {
        harness.canopy.set_frame_mode(mode);
        harness.with_root_widget(|row: &mut Columns| row.set_header_reserved(caption));
        for &pane in &panes {
            harness
                .canopy
                .with_root_context(|ctx| ctx.set_focus(pane).map(drop))?;
            harness.render()?;
            harness.canopy.with_root_view(|ctx| {
                for (&pane, width) in panes.iter().zip(widths) {
                    let outer = ctx.view_of(pane).unwrap().outer;
                    assert_eq!((outer.w, outer.h), (width, rows));
                }
            });
        }
    }
    harness
        .canopy
        .with_root_context(|ctx| ctx.set_hidden(panes[1], true).map(drop))?;
    harness.render()?;
    let snapshot = harness.canopy.snapshot().unwrap();
    let frames = &snapshot.nodes[0].semantics.frames;
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0].layout.content.w, 29);
    assert_eq!(frames[1].layout.content.w, 28);
    Ok(())
}

#[test]
fn an_edge_caption_fits_the_path_tail_with_one_separator_and_a_wide_grapheme() -> Result<()> {
    let row = Columns::new().with_frame(BoxGlyphs::SINGLE, BoxGlyphs::SINGLE_THICK);
    let mut harness = Harness::builder(row).size(23, 5).build()?;
    harness.canopy.set_frame_mode(FrameMode::Precise);
    harness.with_root_widget_context(|row: &mut Columns, ctx| {
        let child = ctx.add_child(ctx.node_id(), Large)?;
        row.set_title(child, "title", "a/long/dir/界", Truncate::Start);
        row.set_label(child, "label", "● edited");
        Ok(())
    })?;
    harness.render()?;
    assert_eq!(
        harness.screen().lines().next().unwrap().trim_end(),
        "   … r/界   ● edited"
    );
    harness.canopy.set_frame_mode(FrameMode::Glyphs);
    harness.render()?;
    assert_eq!(
        harness.screen().lines().next(),
        Some("┌─ … r/界 ─ ● edited ─┐")
    );
    Ok(())
}

#[test]
fn inline_titles_center_the_entire_row_and_only_mask_the_padded_tab() -> Result<()> {
    let row = Columns::new().with_frame(BoxGlyphs::ROUND, BoxGlyphs::SINGLE_THICK);
    let mut harness = Harness::builder(row).size(34, 6).build()?;
    let panes = harness.with_root_widget_context(|row: &mut Columns, ctx| {
        let mut children = Vec::new();
        for _ in 0..3 {
            children.push(ctx.add_child(ctx.node_id(), Container::column().with_focusable(true))?);
        }
        row.set_title(children[1], "frame/title", "Info", Truncate::End);
        Ok(children)
    })?;
    for (palette, color) in [
        (themes::default_dark(), true),
        (themes::solarized_light(), true),
        (themes::default_dark(), false),
    ] {
        harness.canopy.set_theme(palette);
        let mut features = harness.canopy.frame_features();
        features.color = color;
        features.pitch = Some((17, 37));
        harness.canopy.set_frame_features(features);
        for &pane in &panes {
            harness
                .canopy
                .with_root_context(|ctx| ctx.set_focus(pane))?;
            harness.render()?;
            assert_eq!(harness.locate("Info"), Some(Rect::new(14, 0, 4, 1)));
            let mut top = [None; 34];
            for run in harness.buf().borders().iter().filter(|r| r.y == 0) {
                assert_eq!((run.junction.y, run.junction.width), (128, 24));
                let len = if run.vertical { 1 } else { run.len };
                for x in run.x..run.x + len {
                    top[x as usize] = Some(run.junction);
                }
            }
            for (x, rule) in top.into_iter().enumerate() {
                assert_eq!(rule.is_none(), (13..19).contains(&x));
            }
            for x in [11, 22] {
                let tee = top[x].unwrap();
                assert_eq!((tee.arms, tee.x, tee.radius), (0b1011 << 8, 128, 0));
            }
            for x in [0, 33] {
                assert_eq!(top[x].unwrap().radius, 96);
            }
            harness.canopy.with_root_view(|ctx| {
                for (pane, left) in panes.iter().zip([1, 12, 23]) {
                    let body = ctx.view_of(*pane).unwrap().outer;
                    assert_eq!((body.tl.x, body.tl.y, body.w, body.h), (left, 1, 10, 4));
                }
            });
        }
    }
    Ok(())
}

#[test]
fn inline_group_inherits_the_ground_until_a_title_rule_sets_it() -> Result<()> {
    for mode in [FrameMode::Precise, FrameMode::Glyphs] {
        let mut harness = Harness::builder(Underlay)
            .size(16, 5)
            .frame_mode(mode)
            .build()?;
        harness
            .canopy
            .style_mut()
            .rules()
            .bg("underlay", Color::Red)
            .fg("frame/title", Color::Green)
            .apply();
        harness.canopy.with_root_context(|ctx| {
            ctx.add_child(
                ctx.node_id(),
                Frame::from_spec(FrameSpec::group())?.with_title("A B"),
            )?;
            Ok(())
        })?;
        for bg in [Color::Red, Color::Blue] {
            if bg == Color::Blue {
                harness
                    .canopy
                    .style_mut()
                    .rules()
                    .bg("frame/title", bg)
                    .apply();
            }
            harness.render()?;
            assert_eq!(harness.locate("A B"), Some(Rect::new(2, 0, 3, 1)));
            for x in 1..=5 {
                let style = harness.buf().get(Point::new(x, 0)).unwrap().style;
                assert_eq!((style.fg, style.bg), (Color::Green, bg), "{mode:?} x={x}");
            }
            assert_eq!(harness.tbuf().lines()[1], "xxxxxxxxxxxxxxxx");
        }
    }
    Ok(())
}
