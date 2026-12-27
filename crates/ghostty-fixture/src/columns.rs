//! Exercise both sides of a shared rule as focus crosses the first divider.

use canopy::{
    Canopy, CanopyBuilder, ViewContext, Widget,
    error::{Error, Result},
    geom::Point,
    layout::{Direction, Edges, Layout, LayoutOverride},
    render::{
        Render,
        cursor::{self, CursorMotion, CursorRequest},
    },
    style::Color,
};
use canopy_widgets::{Columns, Dialog, FrameSpec};

/// The blank ground makes a missing outside stroke visible and lets us
/// verify that unmounting removed all traces of the old frame.
struct Stage;

impl Widget for Stage {
    fn layout(&self) -> Layout {
        Layout::fill()
            .direction(Direction::Stack)
            .padding(Edges::new(3, 0, 0, 4))
    }

    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        // The last DCS lands at different places after a full and partial
        // paint. Park the cursor beside the panes for both draws.
        render.cursor(
            Point::new(48, 2),
            CursorRequest::new(cursor::TEXT).with_motion(CursorMotion::Steady),
        );
        render.fill("", ctx.view().view_rect_local(), ' ')
    }
}

/// Let the enclosing Columns paint the entire pane, including its fill.
struct Pane;

impl Widget for Pane {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }
}

/// Use opaque colors and empty panes so the entire region can be compared.
pub fn app() -> Result<Canopy> {
    let mut app = CanopyBuilder::new().build()?;
    let rgb = |r, g, b| Color::Rgb { r, g, b };
    app.style_mut()
        .rules()
        .bg("", rgb(40, 44, 52))
        .bg("pane", rgb(49, 70, 88))
        .bg("marked", rgb(70, 85, 120))
        .fg("rule", rgb(170, 184, 200))
        .fg("marked/rule", rgb(120, 186, 255))
        .bg("dialog/background", rgb(72, 40, 84))
        .fg("dialog/rule", rgb(170, 184, 200))
        .apply();
    app.replace_root(Stage)?;
    Ok(app)
}

/// After the incremental focus change, unmount and rebuild the entire row
/// with the same final focus. This also tests the removal of shared edges.
pub fn update(app: &mut Canopy, action: &str) -> Result<()> {
    app.with_root_context(|ctx| {
        let root = ctx.node_id();
        match (action, ctx.children_of(root).as_slice()) {
            ("middle" | "first-full", []) => {
                let mut normal = FrameSpec::outline("rule");
                normal.fill = Some("pane".into());
                let mut marked = normal.clone();
                marked.fill = Some("marked".into());
                // A T has one thickness. Change the winning color on focus
                // while keeping the adjoining rules aligned at every pitch.
                marked.set_outline("marked/rule", 24)?;
                let columns = Columns::new().with_frames(normal, marked)?;
                let row = ctx.add_child(root, columns)?;
                ctx.set_layout_override(row, LayoutOverride::fill().max_width(42).max_height(9))?;
                let first = ctx.add_child(row, Pane)?;
                let middle = ctx.add_child(row, Pane)?;
                ctx.add_child(row, Pane)?;
                ctx.set_focus(if action == "middle" { middle } else { first })?;
            }
            ("first" | "help", [row]) => {
                let first = ctx
                    .children_of(*row)
                    .into_iter()
                    .next()
                    .ok_or_else(|| Error::Invalid("missing first pane".into()))?;
                ctx.set_focus(first)?;
                if action == "help" {
                    // Let the first pane own this popup so its divider stays
                    // focused while the dialog crosses it in two places.
                    let mut spec = FrameSpec::outline("rule");
                    spec.fill = Some("background".into());
                    let (dialog, _) = Dialog::new()
                        .with_margin(Edges::new(2, 0, 0, 9))
                        .with_frame_spec(spec)?
                        .add(ctx, root, Pane)?;
                    ctx.with_widget_mut(first, |_: &mut Pane, ctx| ctx.own_overlay(dialog))?;
                    ctx.set_layout_override(
                        dialog,
                        LayoutOverride::fill().max_width(20).max_height(7),
                    )?;
                    let frame = Dialog::frame(ctx, dialog)?;
                    ctx.set_layout_override(frame, LayoutOverride::fill())?;
                }
            }
            ("dismiss", [_, dialog]) => ctx.remove_subtree(*dialog)?,
            ("clear", [row]) => ctx.remove_subtree(*row)?,
            _ => return Err(Error::Invalid(format!("invalid column action {action}"))),
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use canopy::{geom::Size, layout::FrameMode, testing::harness::Harness};

    use super::*;

    #[test]
    fn focus_changes_both_dividers_and_rebuilding_restores_them() -> Result<()> {
        for mode in [FrameMode::Gutters, FrameMode::Precise] {
            let mut app = app()?;
            app.set_frame_mode(mode);
            let mut fixture = Harness::from_canopy(app, Size::new(82, 29))?;
            update(&mut fixture.canopy, "middle")?;
            fixture.render()?;
            let initial = fixture.buf().borders();
            // These are also the two columns sampled by the live comparison.
            // Check the entire seven-row stem, even if the encoder splits a
            // run.
            for x in [18, 32] {
                for y in 4..11 {
                    let stem = initial
                        .iter()
                        .find(|run| run.x == x && run.y <= y && y < run.y + run.len && run.vertical)
                        .map(|run| run.junction())
                        .expect("connected divider");
                    assert_eq!((stem.arms, stem.x, stem.width), (3072, 128, 24));
                    assert_ne!(stem.fills[0], stem.fills[1]);
                }
            }
            let focused = fixture.buf().get(Point::new(25, 7)).unwrap().style.bg;
            assert_eq!(
                focused,
                Color::Rgb {
                    r: 70,
                    g: 85,
                    b: 120
                }
            );
            update(&mut fixture.canopy, "first")?;
            fixture.render()?;
            let incremental = fixture.buf().borders();
            assert_ne!(initial, incremental);
            assert_eq!(
                fixture.buf().get(Point::new(9, 7)).unwrap().style.bg,
                focused
            );
            let cells = fixture.buf().cells().to_vec();
            update(&mut fixture.canopy, "clear")?;
            fixture.render()?;
            assert!(fixture.buf().borders().is_empty());
            update(&mut fixture.canopy, "first-full")?;
            fixture.render()?;
            assert_eq!(fixture.buf().borders(), incremental);
            assert_eq!(fixture.buf().cells(), cells);
            update(&mut fixture.canopy, "help")?;
            fixture.render()?;
            let overlaid = fixture.buf().borders();
            for (y, arms, stem, fills) in [
                (5, 1792, 2, ["465578", "314658", "482854", "482854"]),
                (9, 2816, 3, ["482854", "482854", "314658", "465578"]),
            ] {
                let rule = overlaid
                    .iter()
                    .find(|run| run.x == 18 && run.y == y)
                    .expect("dialog meets the first divider")
                    .junction();
                assert_eq!((rule.arms, rule.width, rule.x), (arms, 24, 128));
                assert_eq!(rule.color.to_string(), "aab8c8");
                assert_eq!(
                    rule.arm_colors[stem].expect("focused stem").to_string(),
                    "78baff"
                );
                assert_eq!(
                    rule.fills.map(|f| f.expect("opaque ground").to_string()),
                    fills
                );
            }
            update(&mut fixture.canopy, "dismiss")?;
            fixture.render()?;
            assert_eq!(fixture.buf().borders(), incremental);
            assert_eq!(fixture.buf().cells(), cells);
        }
        Ok(())
    }
}
