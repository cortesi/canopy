//! A real, scrollable dialog over an image and four different backgrounds.

use canopy::{
    Canopy, Context, TypedId, ViewContext, Widget,
    error::{Error, Result},
    geom::{Line, Rect, Size},
    input::{ModalOptions, ModalToken},
    layout::{CanvasContext, Direction, Edges, Layout, LayoutOverride, ScrollOp},
    render::Render,
    style::Color,
};
use canopy_widgets::{Dialog, FrameSpec};

/// Make the paint independent of any installed theme or user configuration.
pub fn styles(app: &mut Canopy) {
    let rgb = |r, g, b| Color::Rgb { r, g, b };
    let ground = rgb(70, 85, 120);
    app.style_mut()
        .rules()
        .bg("northwest", rgb(72, 40, 84))
        .bg("changed", rgb(112, 37, 71))
        .bg("northeast", rgb(40, 72, 96))
        .bg("southwest", rgb(32, 80, 72))
        .bg("southeast", rgb(104, 66, 48))
        .bg("dialog/background", ground)
        .bg("dialog/frame", ground)
        .fg("dialog/frame", rgb(170, 184, 200))
        .fg("dialog/frame/focused", rgb(120, 186, 255))
        .fg("dialog/frame/thumb", rgb(229, 192, 123))
        .bg("dialog/body", rgb(49, 70, 88))
        .apply();
}

/// The modal starts focused outside the frame, then gives its body focus.
struct Overlay;

impl Widget for Overlay {
    fn layout(&self) -> Layout {
        Layout::fill().direction(Direction::Stack)
    }

    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }
}

/// A tall solid body. Changing scroll offset repaints just the thumb.
struct Body;

impl Widget for Body {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }

    fn canvas(&self, view: Size, _ctx: &CanvasContext) -> Size {
        Size::new(view.w, 30)
    }

    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        render.fill("body", ctx.view().view_rect_local(), ' ')
    }
}

/// The modal is 30 by 9 in every frame mode and on every measured grid.
fn position(left: u32) -> LayoutOverride {
    LayoutOverride::fill()
        .max_width(left + 30)
        .max_height(13)
        .padding(Edges::new(4, 0, 0, left))
}

/// A mounted modal and the independently scrollable child of its frame.
struct Open {
    /// Owns the initial focus and positions the dialog.
    holder: TypedId<Overlay>,
    /// Takes focus and then scrolls to the end.
    body: TypedId<Body>,
    /// Restores the previous input scope on dismissal.
    token: ModalToken,
}

/// Retain the changed ground after dismissing the dialog.
#[derive(Default)]
pub struct Scene {
    /// The overlay while visible.
    open: Option<Open>,
    /// Whether the upper-left patch has changed color.
    changed: bool,
}

impl Scene {
    /// Paint this before the preview. Children sample these backgrounds.
    pub fn background(&self, render: &mut Render) -> Result<()> {
        let first = if self.changed { "changed" } else { "northwest" };
        render.fill(first, Rect::new(2, 1, 21, 8), ' ')?;
        render.fill("northeast", Rect::new(23, 1, 17, 8), ' ')?;
        render.fill("southwest", Rect::new(2, 9, 21, 8), ' ')?;
        render.fill("southeast", Rect::new(23, 9, 17, 8), ' ')?;
        render.text("northeast", Line::new(27, 8, 4), "Base")
    }

    /// Use the normal dialog and modal lifetime, including focus admission.
    fn show(&mut self, ctx: &mut dyn Context) -> Result<()> {
        let mut normal = FrameSpec::framed();
        normal.padding = Edges::new(1, 2, 1, 2);
        let mut focused = normal.clone();
        focused.set_outline("frame/focused", 24, 8)?;
        let dialog = Dialog::new()
            .with_title("Worktrees")
            .with_margin(Edges::all(0))
            .with_frame_spec(normal)?
            .with_focus_spec(focused)?;
        let root = ctx.node_id();
        let holder = ctx.add_child(root, Overlay)?;
        ctx.set_layout_override(holder, position(10))?;
        let (dialog, body) = dialog.add(ctx, holder, Body)?;
        let frame = Dialog::frame(ctx, dialog)?;
        ctx.set_layout_override(frame, LayoutOverride::fill())?;
        let token = ctx.open_modal(ModalOptions::new(root, holder, holder))?;
        self.open = Some(Open {
            holder,
            body,
            token,
        });
        Ok(())
    }

    /// Move the lower right corner over the image, then change only the
    /// focus, scroll offset and underlying color in successive frames.
    pub fn change(&mut self, action: &str, ctx: &mut dyn Context) -> Result<()> {
        match (action, &self.open) {
            ("open", None) => self.show(ctx)?,
            ("move", Some(open)) => ctx.set_layout_override(open.holder, position(13))?,
            ("focus", Some(open)) => {
                ctx.set_focus(open.body)?;
            }
            ("thumb", Some(open)) => {
                ctx.scroll_node(open.body, ScrollOp::Bottom)?;
            }
            ("recolor", Some(_)) => self.changed = true,
            ("dismiss", Some(open)) => {
                ctx.close_modal(open.token)?;
                ctx.remove_subtree(open.holder)?;
                self.open = None;
            }
            _ => return Err(Error::Invalid(format!("invalid modal action {action}"))),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, slice};

    use canopy::{
        geom::Point,
        layout::FrameMode,
        render::{GraphicsCapabilities, PLACEHOLDER_CHAR},
        testing::harness::Harness,
    };

    use super::*;
    use crate::scene::{self, Case};

    #[test]
    fn mounted_dialog_preserves_the_preview_and_reveals_the_changed_ground() -> Result<()> {
        for (mode, movable, overlay) in [
            (FrameMode::Glyphs, false, false),
            (FrameMode::Gutters, true, true),
            (FrameMode::Precise, true, true),
            (FrameMode::Precise, true, false),
            (FrameMode::Precise, false, false),
        ] {
            let mut app = scene::app(Case::Combined)?;
            app.set_frame_mode(mode);
            let mut features = app.frame_features();
            features.offset = movable;
            features.junction = movable;
            features.overlay_fills = overlay;
            app.set_frame_features(features);
            app.set_graphics(GraphicsCapabilities {
                kitty_placeholders: true,
                cell_pixels: Some((19, 36)),
            });
            let mut fixture = Harness::from_canopy(app, Size::new(82, 29))?;
            scene::update(&mut fixture.canopy, "preview")?;
            fixture.render()?;
            let image = fixture.buf().graphics()[0].clone();
            let mut last_edges = Vec::new();
            let mut thumb_color = None;
            for action in ["open", "move", "focus", "thumb", "recolor", "dismiss"] {
                scene::update(&mut fixture.canopy, action)?;
                fixture.render()?;
                let buffer = fixture.buf();
                let edges = buffer.borders();
                let shown = action != "dismiss";
                let overlap = shown && action != "open";
                assert_eq!(buffer.graphics(), slice::from_ref(&image));
                // The overlap is three columns by four rows. Its right
                // and bottom strips retain six picture tiles with D.
                let live = overlap && overlay;
                let mut rim = BTreeSet::new();
                for run in edges
                    .iter()
                    .filter(|run| run.junction().is_some_and(|j| j.overlay_fills))
                {
                    for n in 0..run.len {
                        let x = run.x + if run.vertical { 0 } else { n };
                        let y = run.y + if run.vertical { n } else { 0 };
                        assert_eq!(buffer.get(Point::new(x, y)).unwrap().ch, PLACEHOLDER_CHAR);
                        rim.insert((x, y, run.mask, run.radius));
                    }
                }
                let expected_rim = if live {
                    BTreeSet::from([
                        (42, 9, 3072, None),
                        (42, 10, 3072, None),
                        (42, 11, 3072, None),
                        (40, 12, 768, None),
                        (41, 12, 768, None),
                        (42, 12, 1280, Some(96)),
                    ])
                } else {
                    BTreeSet::new()
                };
                assert_eq!(rim, expected_rim, "{mode:?} {action}");
                assert_eq!(
                    buffer
                        .cells()
                        .iter()
                        .filter(|c| c.ch == PLACEHOLDER_CHAR)
                        .count(),
                    if live {
                        90
                    } else if overlap {
                        84
                    } else {
                        96
                    },
                    "{mode:?} {action}"
                );
                assert_eq!(fixture.tbuf().contains_text("Base"), !shown);
                assert_eq!(fixture.tbuf().contains_text("Worktrees"), shown);
                assert_eq!(
                    fixture.tbuf().contains_text("╭"),
                    mode == FrameMode::Glyphs && shown
                );
                if mode != FrameMode::Glyphs && shown {
                    assert_ne!(edges, last_edges, "{mode:?} {action}");
                    assert_eq!(edges.iter().any(|r| r.stroke.offset != 0), movable);
                    if action == "open" {
                        thumb_color = Some(
                            edges
                                .iter()
                                .find(|r| r.stroke.priority == 13)
                                .expect("thumb")
                                .stroke
                                .color,
                        );
                    }
                    // An overlay junction preserves the winning thumb
                    // ink. Its wire format has no priority field.
                    assert!(
                        edges.iter().any(|r| r.stroke.priority == 13
                            || (live
                                && r.junction.is_some()
                                && Some(r.stroke.color) == thumb_color)),
                        "missing thumb over the preview in {mode:?} at {action}, movable={movable}"
                    );
                    let expected = if overlap {
                        BTreeSet::from([(13, 4), (42, 4), (13, 12)])
                    } else {
                        BTreeSet::from([(10, 4), (39, 4), (10, 12), (39, 12)])
                    };
                    // Each stroke at a joint carries its attributes.
                    let mut observed = BTreeSet::new();
                    for run in edges.iter().filter(|run| run.joints != 0) {
                        assert_eq!(run.radius, Some(96));
                        assert!(run.outside.is_some());
                        observed.insert((run.x, run.y));
                    }
                    assert_eq!(observed, expected, "{mode:?} {action}");
                } else {
                    assert!(edges.is_empty());
                }
                if shown {
                    let body = Color::Rgb {
                        r: 49,
                        g: 70,
                        b: 88,
                    };
                    let body_cells = buffer
                        .cells()
                        .iter()
                        .filter(|cell| cell.style.bg == body)
                        .count();
                    let expected = match mode {
                        FrameMode::Glyphs => 24 * 5,
                        FrameMode::Gutters | FrameMode::Precise => 24 * 4,
                    };
                    assert_eq!(body_cells, expected, "{mode:?} {action}");
                } else {
                    assert_eq!(
                        buffer.get(Point::new(13, 4)).unwrap().style.bg,
                        Color::Rgb {
                            r: 112,
                            g: 37,
                            b: 71
                        }
                    );
                }
                last_edges = edges;
            }
        }
        Ok(())
    }
}
