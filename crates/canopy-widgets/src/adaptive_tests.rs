//! Tests of mounted, ordinary constructors across session layouts.

use canopy::{
    ViewContext, Widget,
    error::Result,
    geom::{Point, Rect, Size},
    layout::{Edges, FrameMode, Layout, MeasureConstraints, Measurement},
    render::Render,
    style::Color,
    testing::harness::Harness,
    text::Truncate,
};

use crate::{
    Band, Border, BoxGlyphs, Button, ButtonLook, Caption, Columns, Container, Dialog, Frame,
    FrameError, FrameSpec, Pattern, Track,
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
        for (mode, expected) in [
            (FrameMode::Precise, (24, 4)),
            (FrameMode::Gutters, (24, 4)),
            (FrameMode::Glyphs, (24, 5)),
        ] {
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
                assert_eq!((view.content.w, view.content.h), expected, "{mode:?}");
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
    assert_eq!(shown.content, Rect::new(1, 2, 14, 3));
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
        if mode != FrameMode::Glyphs {
            assert_eq!(info.layout.content.tl.y, 2);
            harness.with_root_widget(|row: &mut Columns| row.set_header_reserved(false));
            harness.render()?;
            assert!(!harness.tbuf().contains_text("●"));
            harness.with_root_widget(|row: &mut Columns| row.set_header_reserved(true));
        }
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
fn adaptive_unfilled_boxes_clear_whole_gutters_and_bands_only() -> Result<()> {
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
    assert_eq!(lines[0], "            ");
    assert_eq!(lines[1], " T          ");
    assert_eq!(lines[2], " xxxxxxxxxx ");
    assert_eq!(lines[4], "            ");
    let color = |x, y| harness.buf().get(Point::new(x, y)).unwrap().style.bg;
    assert_eq!(color(11, 0), Color::Red);
    assert_eq!(color(5, 4), Color::Red);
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
        (FrameMode::Precise, true, [19, 19, 18], 9),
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
    let mut harness = Harness::builder(row).size(17, 5).build()?;
    harness.canopy.set_frame_mode(FrameMode::Precise);
    harness.with_root_widget_context(|row: &mut Columns, ctx| {
        let child = ctx.add_child(ctx.node_id(), Large)?;
        row.set_title(child, "title", "a/long/dir/界", Truncate::Start);
        row.set_label(child, "label", "● edited");
        Ok(())
    })?;
    harness.render()?;
    assert_eq!(
        harness.screen().lines().nth(1).unwrap().trim_end(),
        " … r/界 ● edited"
    );
    Ok(())
}
