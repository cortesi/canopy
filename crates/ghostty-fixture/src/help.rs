//! A dialog across both shared columns. Geometry comes from the mounted
//! widgets, including the scroll track of the focused middle pane.

use canopy::{
    Canopy, CanopyBuilder, Context, ViewContext, Widget,
    error::{Error, Result},
    geom::{Line, Point, Rect, Size},
    layout::{CanvasContext, Direction, Edges, FrameMode, Layout, LayoutOverride, ScrollOp},
    render::{
        GraphicId, GraphicPlacement, Render,
        cursor::{self, CursorMotion, CursorRequest},
    },
    runtime::{FrameSnapshot, WidgetSemantics},
    text,
};
use canopy_widgets::{CaptionPlacement, Columns, Container, Dialog, FrameSpec, Track};

use crate::scene::Case;

/// Paint the two unmarked panes under the row. Each inherits its own
/// background at the shared seam. The middle pane has an explicit fill.
struct Stage {
    /// Only the inline case carries text and a live preview below the tab.
    preview: Option<GraphicId>,
}

impl Widget for Stage {
    fn layout(&self) -> Layout {
        Layout::fill()
            .direction(Direction::Stack)
            .padding(Edges::new(0, 0, 2, 0))
    }

    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let screen = ctx.view().outer_rect_local();
        render.fill("", screen, ' ')?;
        render.cursor(
            Point::new(1, screen.h.saturating_sub(2)),
            CursorRequest::new(cursor::TEXT).with_motion(CursorMotion::Steady),
        );
        let Some(&row) = ctx.children_of(ctx.node_id()).first() else {
            return Ok(());
        };
        let Some(layout) = ctx.view_of(row).and_then(|view| view.frame) else {
            return Ok(());
        };
        if let [west, _, east] = ctx.children_of(row).as_slice() {
            for (pane, path) in [(*west, "west"), (*east, "east")] {
                if let Some(body) = ctx
                    .view_of(pane)
                    .and_then(|view| view.outer.intersect_rect(screen))
                {
                    let outer = layout.pane(body).outer;
                    render.fill(path, outer, ' ')?;
                    if pane == *west && self.preview.is_some() {
                        // Four columns before the shared rule.
                        render.text(
                            path,
                            Line::new(outer.right().saturating_sub(5), 5, 2),
                            "AB",
                        )?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// The preview sits in viewport coordinates. Only the thumb moves on scroll.
struct Middle {
    /// Keep the Kitty placement, including its ID, between video frames.
    image: Option<GraphicPlacement>,
}

impl Widget for Middle {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }

    fn canvas(&self, view: Size, _ctx: &CanvasContext) -> Size {
        Size::new(view.w, 120)
    }

    fn render(&mut self, render: &mut Render, _ctx: &dyn ViewContext) -> Result<()> {
        if let Some(image) = &self.image {
            render.put_image("marked", Rect::new(1, 3, 6, 4), Point::ZERO, image.clone())?;
        }
        Ok(())
    }
}

/// A late opaque write, one cell above the left join.
struct Blank;

impl Widget for Blank {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        render.fill("cover", ctx.view().view_rect_local(), ' ')
    }

    fn semantics(&self, _ctx: &dyn ViewContext) -> Result<WidgetSemantics> {
        Ok(WidgetSemantics {
            role: Some("cover".into()),
            ..WidgetSemantics::default()
        })
    }
}

/// Use literal colors so palette and text rasterization cannot affect a join.
pub fn app(inline: bool) -> Result<Canopy> {
    let mut app = CanopyBuilder::new().build()?;
    let title = if inline {
        canopy::rgb!("613c76")
    } else {
        canopy::rgb!("482854")
    };
    app.style_mut()
        .rules()
        .bg("", canopy::rgb!("282c34"))
        .bg("west", canopy::rgb!("314658"))
        .fg("west", canopy::rgb!("ffffff"))
        .bg("marked", canopy::rgb!("465578"))
        .bg("east", canopy::rgb!("284860"))
        .fg("rule", canopy::rgb!("aab8c8"))
        .fg("active", canopy::rgb!("78baff"))
        .fg("active/thumb", canopy::rgb!("e5c07b"))
        .bg("dialog/background", canopy::rgb!("482854"))
        .bg("dialog/frame/title", title)
        .fg("dialog/frame/title", canopy::rgb!("ffffff"))
        .fg("dialog/rule", canopy::rgb!("aab8c8"))
        .bg("cover", canopy::rgb!("482854"))
        .apply();
    app.replace_root(Stage {
        preview: inline.then(GraphicId::allocate),
    })?;
    Ok(app)
}

/// Leave two rows clear for the cursor and relay stamp.
fn panes(ctx: &mut dyn Context, preview: Option<GraphicId>) -> Result<()> {
    let root = ctx.node_id();
    let mut normal = FrameSpec::outline("rule");
    normal.vertical = Track::RuleAndThumb;
    let mut marked = normal.clone();
    marked.set_outline("active", 24)?;
    marked.fill = Some("marked".into());
    let row = ctx.add_child(root, Columns::new().with_frames(normal, marked)?)?;
    ctx.set_layout_override(row, LayoutOverride::fill().max_width(80).max_height(22))?;
    ctx.add_child(row, Container::column())?;
    let image = preview.map(|id| Case::Combined.placement(id, 6, 4));
    let middle = ctx.add_child(row, Middle { image })?;
    ctx.add_child(row, Container::column())?;
    ctx.set_focus(middle)?;
    Ok(())
}

/// Position a box within the stack without changing the widget's layout.
fn place(area: Rect) -> LayoutOverride {
    LayoutOverride::fill()
        .max_width(area.right())
        .max_height(area.bottom())
        .padding(Edges::new(area.tl.y, 0, 0, area.tl.x))
}

/// Apply one deterministic edit. Retain focus on the middle pane while its
/// owned popup is present so both stems retain their focused color.
pub fn update(app: &mut Canopy, action: &str) -> Result<Option<u32>> {
    let preview = app
        .with_root_view(|ctx| ctx.with_widget(ctx.node_id(), |stage: &Stage| Ok(stage.preview)))?;
    let inline = preview.is_some();
    if inline && !app.graphics().kitty_placeholders {
        return Err(Error::Invalid(
            "inline Help requires Kitty placeholders".into(),
        ));
    }
    if action == "idle" {
        return Ok(preview.map(GraphicId::get));
    }
    let before = app.snapshot().as_deref().map(geometry);
    app.with_root_context(|ctx| {
        let root = ctx.node_id();
        let children = ctx.children_of(root);
        if action == "base" && children.is_empty() {
            return panes(ctx, preview);
        }
        let &row = children
            .first()
            .ok_or_else(|| Error::Invalid("missing columns".into()))?;
        let middle = *ctx
            .children_of(row)
            .get(1)
            .ok_or_else(|| Error::Invalid("missing middle pane".into()))?;
        let width = ctx
            .view_of(row)
            .ok_or_else(|| Error::Invalid("missing viewport".into()))?
            .outer
            .w;
        let left = || {
            before
                .as_ref()
                .and_then(|layout| layout.dividers.first().copied())
                .ok_or_else(|| Error::Invalid("missing left stem".into()))
        };
        // Anchor the trailing pad one column before the divider. Moving by
        // one cell then tests a pad, an internal space and finally a letter.
        let x = if inline {
            left()?.saturating_sub(8)
        } else {
            width.saturating_sub(40) / 2
        };
        let area = Rect::new(x, 5, 40, 13);
        match (action, children.as_slice()) {
            ("help", [_]) => {
                let mut spec = FrameSpec::outline("rule");
                spec.fill = Some("background".into());
                if !inline && ctx.frame_mode() != FrameMode::Glyphs {
                    spec.caption_placement = CaptionPlacement::Separate;
                }
                let (dialog, _) = Dialog::new()
                    .with_title("Help")
                    .with_margin(Edges::all(0))
                    .with_frame_spec(spec)?
                    .add(ctx, root, Container::column())?;
                ctx.with_widget_mut(middle, |_: &mut Middle, ctx| ctx.own_overlay(dialog))?;
                ctx.set_layout_override(dialog, place(area))?;
                let frame = Dialog::frame(ctx, dialog)?;
                ctx.set_layout_override(frame, LayoutOverride::fill())?;
            }
            ("thumb", [_, _]) => {
                ctx.scroll_node(middle, ScrollOp::To(Point::new(0, 18)))?;
            }
            ("blank", [_, _]) => {
                let x = left()?;
                let y = before
                    .as_ref()
                    .and_then(|layout| layout.help)
                    .ok_or_else(|| Error::Invalid("missing Help".into()))?[1];
                let cover = ctx.add_child(root, Blank)?;
                ctx.with_widget_mut(middle, |_: &mut Middle, ctx| ctx.own_overlay(cover))?;
                ctx.set_layout_override(cover, place(Rect::new(x, y.saturating_sub(1), 1, 1)))?;
            }
            ("move", [_, dialog, cover]) => {
                ctx.remove_subtree(*cover)?;
                ctx.scroll_node(middle, ScrollOp::To(Point::ZERO))?;
                ctx.set_layout_override(*dialog, place(area.translate(1, 0)))?;
            }
            ("expand", [_, dialog]) if inline => Dialog::set_title(ctx, *dialog, "Help words")?,
            ("slide", [_, dialog]) if inline => {
                ctx.set_layout_override(*dialog, place(area.translate(2, 0)))?;
            }
            ("video" | "shrink", [_, dialog]) if inline => {
                ctx.with_widget_mut(middle, |pane: &mut Middle, _| {
                    let image = pane
                        .image
                        .as_mut()
                        .ok_or_else(|| Error::Invalid("missing preview".into()))?;
                    image.revision += 1;
                    image.rgba = Case::Combined.texture(action == "video");
                    Ok(())
                })?;
                if action == "shrink" {
                    Dialog::set_title(ctx, *dialog, "Hi")?;
                }
            }
            ("dismiss", [_, dialog]) => ctx.remove_subtree(*dialog)?,
            _ => return Err(Error::Invalid(format!("invalid Help action {action}"))),
        }
        Ok(())
    })?;
    Ok(preview.map(GraphicId::get))
}

/// Screen-space measurements, independent of the captured rules.
#[derive(Default, serde::Serialize)]
pub struct Geometry {
    /// Bounding box of the complete row of panes.
    panes: Option<[u32; 4]>,
    /// Columns shared by adjacent panes.
    dividers: Vec<u32>,
    /// Outer rectangle of the popup.
    help: Option<[u32; 4]>,
    /// Column, first row and length of the thumb before clipping.
    thumb: Option<[u32; 3]>,
    /// Late opaque write over a single cell.
    blank: Option<[u32; 2]>,
    /// Actual bounds of the rendered title.
    caption: Option<[u32; 4]>,
    /// Opaque tab including the spaces on both sides.
    tab: Option<[u32; 4]>,
}

/// Read layout, title bounds and track data from the same publication.
pub fn geometry(frame: &FrameSnapshot) -> Geometry {
    let mut result = Geometry::default();
    let bounds = |area: Rect| [area.tl.x, area.tl.y, area.w, area.h];
    for node in frame.nodes.iter().filter(|node| node.displayed) {
        let Some(view) = node.view else { continue };
        let screen = |rect: Rect| rect.translate(view.outer.left(), view.outer.top());
        if node.semantics.role.as_deref() == Some("cover") {
            let p = screen(view.view_rect_local()).tl;
            result.blank = Some([p.x, p.y]);
        }
        match node.semantics.frames.as_slice() {
            [_, middle, last] => {
                result.panes = Some(bounds(screen(view.outer_rect_local())));
                result.dividers = [middle, last]
                    .map(|pane| screen(pane.layout.outer).tl.x)
                    .to_vec();
                result.thumb = node.tracks.first().map(|track| {
                    [
                        track.edge.saturating_sub(1),
                        track.thumb_start,
                        track.thumb_len,
                    ]
                });
            }
            [popup] => {
                let outer = screen(popup.layout.outer);
                result.help = Some(bounds(outer));
                let header = screen(popup.layout.header);
                let title = &popup.header_start;
                if title.is_empty() {
                    continue;
                }
                let y = header.tl.y;
                let start = (header.tl.x..header.right()).find(|&x| {
                    title.chars().enumerate().all(|(i, ch)| {
                        frame
                            .buffer
                            .get(Point::new(x + i as u32, y))
                            .is_some_and(|c| c.ch == ch)
                    })
                });
                if let Some(x) = start {
                    let len = text::width(title);
                    result.caption = Some([x, y, len, 1]);
                    if y == outer.tl.y {
                        result.tab = Some([x.saturating_sub(1), y, len + 2, 1]);
                    }
                }
            }
            _ => {}
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use canopy::{
        input::mouse::FrameFeatures,
        render::{GraphicsCapabilities, PLACEHOLDER_CHAR},
        runtime::TurnInput,
    };

    use super::*;

    #[test]
    fn inline_help_crosses_text_a_divider_and_a_live_picture() -> Result<()> {
        for mode in [FrameMode::Glyphs, FrameMode::Precise] {
            let mut app = app(true)?;
            app.set_frame_mode(mode);
            app.set_frame_features(FrameFeatures {
                color: true,
                pitch: Some((17, 37)),
            });
            app.set_graphics(GraphicsCapabilities {
                kitty_placeholders: true,
                cell_pixels: Some((17, 37)),
            });
            app.set_screen_size(Size::new(80, 24))?;
            app.turn(TurnInput::Prepare)?;
            let id = update(&mut app, "base")?.expect("live picture");
            app.turn(TurnInput::Prepare)?;
            let base = app.snapshot().expect("base");
            let left = geometry(&base).dividers[0];
            assert_eq!(base.buffer.get(Point::new(left - 4, 5)).unwrap().ch, 'A');
            assert_eq!(base.buffer.get(Point::new(left - 3, 5)).unwrap().ch, 'B');
            let mut prior = base.clone();
            for action in [
                "help", "thumb", "blank", "move", "expand", "video", "slide", "shrink", "dismiss",
                "idle",
            ] {
                assert_eq!(update(&mut app, action)?, Some(id));
                app.turn(TurnInput::Prepare)?;
                let frame = app.snapshot().expect("after action");
                let buf = &frame.buffer;
                assert_eq!(
                    frame.frame_id.0,
                    prior.frame_id.0 + u64::from(action != "idle")
                );
                let image = &buf.graphics()[0];
                assert_eq!((image.id.get(), image.cols, image.rows), (id, 6, 4));
                assert_eq!(
                    image.rgba,
                    Case::Combined.texture(matches!(action, "video" | "slide"))
                );
                for x in left + 2..left + 8 {
                    assert_eq!(
                        buf.get(Point::new(x, 4)).unwrap().ch,
                        PLACEHOLDER_CHAR,
                        "{mode:?} {action}"
                    );
                }
                if action == "video" {
                    assert_eq!(buf.cells(), prior.buffer.cells());
                    assert_eq!(buf.borders(), prior.buffer.borders());
                }
                prior = frame.clone();
                if matches!(action, "dismiss" | "idle") {
                    assert_eq!(buf.capture(), base.buffer.capture());
                    continue;
                }
                let layout = geometry(&frame);
                let (x, title) = match action {
                    "move" => (left - 7, "Help"),
                    "expand" | "video" => (left - 7, "Help words"),
                    "slide" => (left - 6, "Help words"),
                    "shrink" => (left - 6, "Hi"),
                    _ => (left - 8, "Help"),
                };
                let len = text::width(title);
                assert_eq!(
                    layout.caption,
                    Some([x + 3, 5, len, 1]),
                    "{mode:?} {action}"
                );
                assert_eq!(layout.tab, Some([x + 2, 5, len + 2, 1]));
                for (i, ch) in format!(" {title} ").chars().enumerate() {
                    let cell = buf.get(Point::new(x + 2 + i as u32, 5)).unwrap();
                    assert_eq!(cell.ch, ch, "{mode:?} {action}");
                    assert_eq!(cell.style.bg, canopy::rgb!("613c76"));
                }
                if mode == FrameMode::Precise {
                    let rules = buf.borders();
                    let joined = rules.iter().find(|r| r.x == left && r.y == 5);
                    if matches!(action, "move" | "expand" | "video" | "slide") {
                        assert!(joined.is_none());
                    } else {
                        let t = joined.expect("left T").junction();
                        assert_eq!((t.arms, t.y), (1792, 128));
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn the_four_joins_follow_the_thumb_and_restore_the_base() -> Result<()> {
        for (width, height) in [(80, 24), (79, 24), (82, 29)] {
            let mut app = app(false)?;
            app.set_frame_mode(FrameMode::Precise);
            app.set_frame_features(FrameFeatures {
                color: true,
                pitch: Some((17, 37)),
            });
            app.set_screen_size(Size::new(width, height))?;
            // The first callback can arrive before the initial publication.
            update(&mut app, "base")?;
            app.turn(TurnInput::Prepare)?;
            let base = app.snapshot().expect("base");
            let mut before = base.frame_id.0;
            for action in ["help", "thumb", "blank", "move", "dismiss", "idle"] {
                update(&mut app, action)?;
                app.turn(TurnInput::Prepare)?;
                let frame = app.snapshot().expect("published frame");
                assert_eq!(frame.frame_id.0, before + u64::from(action != "idle"));
                before = frame.frame_id.0;
                let layout = geometry(&frame);
                assert_eq!(layout.panes, Some([0, 0, width.min(80), 22]));
                assert_eq!(layout.dividers.len(), 2);
                let [a, b] = [layout.dividers[0], layout.dividers[1]];
                let crossing = matches!(action, "thumb" | "blank");
                assert_eq!(layout.thumb, Some([b, if crossing { 4 } else { 1 }, 4]));
                if matches!(action, "dismiss" | "idle") {
                    assert_eq!(frame.buffer.capture(), base.buffer.capture());
                    continue;
                }
                let x = (width.min(80) - 40) / 2 + u32::from(action == "move");
                assert_eq!(layout.help, Some([x, 5, 40, 13]));
                assert!(layout.caption.is_some());
                assert_eq!(layout.tab, None);
                assert_eq!(layout.blank, (action == "blank").then_some([a, 4]));
                let rules = frame.buffer.borders();
                let at = |x, y| {
                    rules.iter().find(|run| {
                        if run.vertical {
                            run.x == x && run.y <= y && y < run.y + run.len
                        } else {
                            run.y == y && run.x <= x && x < run.x + run.len
                        }
                    })
                };
                assert_eq!(at(a, 4).is_none(), action == "blank");
                for (col, west, east) in [(a, "314658", "465578"), (b, "465578", "284860")] {
                    for (row, arms, stem, region) in [
                        (5, 1792, 2, [west, east, "482854", "482854"]),
                        (17, 2816, 3, ["482854", "482854", east, west]),
                    ] {
                        let join = at(col, row).expect("join").junction();
                        assert_eq!((join.arms, join.width, join.x), (arms, 24, 128));
                        assert_eq!(join.y, if row == 5 { 197 } else { 59 });
                        assert_eq!(join.color.to_string(), "aab8c8");
                        let ink = if crossing && col == b && row == 5 {
                            "e5c07b"
                        } else {
                            "78baff"
                        };
                        assert_eq!(join.arm_colors[stem].expect("stem color").to_string(), ink);
                        let observed = join.fills.map(|f| f.expect("opaque fill").to_string());
                        assert_eq!(observed, region);
                    }
                }
                let thumb = at(b, 4).expect("thumb track").junction();
                assert_eq!(thumb.width, 128);
                assert_eq!(
                    thumb.span.map(|s| s.cuts(37)),
                    (!crossing).then_some([0, 12])
                );
            }
        }
        Ok(())
    }
}
