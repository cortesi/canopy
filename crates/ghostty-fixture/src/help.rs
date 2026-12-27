//! A dialog across both shared columns. Geometry comes from the mounted
//! widgets, including the scroll track of the focused middle pane.

use canopy::{
    Canopy, CanopyBuilder, Context, ViewContext, Widget,
    error::{Error, Result},
    geom::{Point, Rect, Size},
    layout::{CanvasContext, Direction, Edges, Layout, LayoutOverride, ScrollOp},
    render::{
        Render,
        cursor::{self, CursorMotion, CursorRequest},
    },
    runtime::{FrameSnapshot, WidgetSemantics},
    text,
};
use canopy_widgets::{Columns, Container, Dialog, FrameSpec, Track};

/// Paint the two unmarked panes under the row. Each inherits its own
/// background at the shared seam. The middle pane has an explicit fill.
struct Stage;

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
                    render.fill(path, layout.pane(body).outer, ' ')?;
                }
            }
        }
        Ok(())
    }
}

/// An empty, scrollable middle pane. Only its thumb moves.
struct Middle;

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
pub fn app() -> Result<Canopy> {
    let mut app = CanopyBuilder::new().build()?;
    app.style_mut()
        .rules()
        .bg("", canopy::rgb!("282c34"))
        .bg("west", canopy::rgb!("314658"))
        .bg("marked", canopy::rgb!("465578"))
        .bg("east", canopy::rgb!("284860"))
        .fg("rule", canopy::rgb!("aab8c8"))
        .fg("active", canopy::rgb!("78baff"))
        .fg("columns/thumb", canopy::rgb!("e5c07b"))
        .bg("dialog/background", canopy::rgb!("482854"))
        .bg("dialog/frame/title", canopy::rgb!("482854"))
        .fg("dialog/frame/title", canopy::rgb!("ffffff"))
        .fg("dialog/rule", canopy::rgb!("aab8c8"))
        .bg("cover", canopy::rgb!("482854"))
        .apply();
    app.replace_root(Stage)?;
    Ok(app)
}

/// Leave two rows clear for the cursor and relay stamp.
fn panes(ctx: &mut dyn Context) -> Result<()> {
    let root = ctx.node_id();
    let mut normal = FrameSpec::outline("rule");
    normal.vertical = Track::RuleAndThumb;
    let mut marked = normal.clone();
    marked.set_outline("active", 24)?;
    marked.fill = Some("marked".into());
    let row = ctx.add_child(root, Columns::new().with_frames(normal, marked)?)?;
    ctx.set_layout_override(row, LayoutOverride::fill().max_width(80).max_height(22))?;
    ctx.add_child(row, Container::column())?;
    let middle = ctx.add_child(row, Middle)?;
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
pub fn update(app: &mut Canopy, action: &str) -> Result<()> {
    if action == "idle" {
        return Ok(());
    }
    let before = app.snapshot();
    app.with_root_context(|ctx| {
        let root = ctx.node_id();
        let children = ctx.children_of(root);
        if action == "base" && children.is_empty() {
            return panes(ctx);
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
        let area = Rect::new(width.saturating_sub(40) / 2, 5, 40, 13);
        match (action, children.as_slice()) {
            ("help", [_]) => {
                let mut spec = FrameSpec::outline("rule");
                spec.fill = Some("background".into());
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
                let joins = geometry(
                    before
                        .as_deref()
                        .ok_or_else(|| Error::Invalid("missing open dialog".into()))?,
                );
                let x = *joins
                    .dividers
                    .first()
                    .ok_or_else(|| Error::Invalid("missing left stem".into()))?;
                let y = joins
                    .help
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
            ("dismiss", [_, dialog]) => ctx.remove_subtree(*dialog)?,
            _ => return Err(Error::Invalid(format!("invalid Help action {action}"))),
        }
        Ok(())
    })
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
    use canopy::{input::mouse::FrameFeatures, layout::FrameMode, runtime::TurnInput};

    use super::*;

    #[test]
    fn the_four_joins_follow_the_thumb_and_restore_the_base() -> Result<()> {
        for (width, height) in [(80, 24), (79, 24), (82, 29)] {
            let mut app = app()?;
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
                assert_eq!(layout.thumb, Some([b, if crossing { 4 } else { 1 }, 3]));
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
                assert_eq!(
                    at(b, 4).expect("thumb track").junction.width,
                    if crossing { 64 } else { 24 }
                );
            }
        }
        Ok(())
    }
}
