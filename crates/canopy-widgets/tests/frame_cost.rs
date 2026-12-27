//! Wire budgets on short cycles. The paired runner in benches/frame_cost.py
//! runs these same tests for a full trial in separate processes.

#[cfg(test)]
mod tests {
    use std::{env, error::Error, fs::File, result, sync::Arc, time::Duration};

    use canopy::{
        TypedId,
        error::Result,
        geom::Point,
        input::ModalOptions,
        layout::{Edges, FrameMode, LayoutOverride, ScrollOp, Sizing},
        render::GraphicsCapabilities,
        runtime::TurnInput,
        style::Color,
        testing::{ManualClock, backend::TerminalOutput, harness::Harness},
    };
    use canopy_widgets::{BoxGlyphs, Columns, Container, Dialog, Frame, ImageView, Text};
    use image::{Rgba, RgbaImage};
    use rustix::time::{ClockId, clock_gettime};
    use serde_json::json;

    /// The same cell pitch drives native rules and Kitty placement.
    const PITCH: (u16, u16) = (17, 37);

    /// An optional measurement file can fail independently of the UI.
    type Trial = result::Result<(), Box<dyn Error>>;

    /// Fix both the normal and focused looks, including the backgrounds
    /// that move with focus.
    fn scene(width: u32, height: u32) -> Result<Harness> {
        let mut h = Harness::builder(Container::stack())
            .size(width, height)
            .frame_mode(FrameMode::Precise)
            .clock(Arc::new(ManualClock::new()))
            .motion(false)
            .build()?;
        let mut features = h.canopy.frame_features();
        features.pitch = Some(PITCH);
        h.canopy.set_frame_features(features);
        h.canopy.set_kitty_local_transfer(false);
        h.canopy
            .style_mut()
            .rules()
            .bg("", Color::Black)
            .fg("", Color::White)
            .fg("frame", Color::Grey)
            .fg("frame/focused", Color::Blue)
            .fg("frame/thumb", Color::Red)
            .fg("frame/thumb/active", Color::Green)
            .fg("columns/divider", Color::Grey)
            .fg("columns/divider/focused", Color::Red)
            .fg("columns/thumb", Color::Yellow)
            .bg("pane/background", Color::DarkBlue)
            .bg("pane/focused/background", Color::Green)
            .bg("text", Color::DarkBlue)
            .bg("dialog/background", Color::DarkMagenta)
            .fg("dialog/frame", Color::Grey)
            .fg("dialog/frame/focused", Color::Yellow)
            .fg("dialog/frame/title", Color::White)
            .apply();
        Ok(h)
    }

    /// Each matching prefix starts a command. Kitty continuation chunks
    /// belong to the same upload.
    fn count(wire: &[u8], prefix: &[u8]) -> usize {
        wire.windows(prefix.len()).filter(|w| *w == prefix).count()
    }

    /// Time only the action, turn and incremental encoding. Check every
    /// update, including warmup, and verify that its next wake is idle.
    fn trial(
        mut h: Harness,
        mut action: impl FnMut(&mut Harness, u32) -> Result<()>,
        mut check: impl FnMut(&Harness, u32, &[u8]),
    ) -> Trial {
        let output = env::var_os("CANOPY_FRAME_COST_OUTPUT");
        let mut samples = Vec::new();
        let mut terminal = TerminalOutput::default();
        let updates = if output.is_some() { 6 + 60 } else { 6 };
        for step in 0..=updates {
            let start = clock_gettime(ClockId::ProcessCPUTime);
            if step != 0 {
                action(&mut h, step)?;
            }
            h.canopy.turn(TurnInput::Prepare)?;
            let wire = terminal.emit(&mut h.canopy)?;
            let cpu = Duration::try_from(clock_gettime(ClockId::ProcessCPUTime) - start)?;
            let commands = count(&wire, b"\x1bP1+bcell-border;");
            let uploads = count(&wire, b"\x1b_Ga=t,");
            assert!(!wire.is_empty(), "step {step}");
            if step == 0 {
                assert!(commands > 0, "expected a native frame");
            }
            check(&h, step, &wire);
            if output.is_some() && (step == 0 || step > 6) {
                samples.push(json!({
                    "cpu_us": cpu.as_secs_f64() * 1e6,
                    "bytes": wire.len(),
                    "commands": commands,
                    "uploads": uploads,
                }));
            }
            h.canopy.turn(TurnInput::Wake)?;
            assert!(
                terminal.emit(&mut h.canopy)?.is_empty(),
                "idle after step {step}"
            );
        }
        if let Some(path) = output {
            serde_json::to_writer(File::create(path)?, &samples)?;
        }
        Ok(())
    }

    /// Equally weighted panes with the leftmost one initially focused.
    fn panes(h: &mut Harness) -> Result<(TypedId<Columns>, Vec<TypedId<Container>>)> {
        h.canopy.with_root_context(|ctx| {
            let row = ctx.add_child(
                ctx.node_id(),
                Columns::new().with_frame(BoxGlyphs::ROUND, BoxGlyphs::ROUND),
            )?;
            let mut panes = Vec::new();
            for _ in 0..3 {
                panes.push(ctx.add_child(row, Container::column().with_focusable(true))?);
            }
            ctx.set_focus(panes[0])?;
            Ok((row, panes))
        })
    }

    #[test]
    fn focus() -> Trial {
        let mut h = scene(80, 24)?;
        let (row, panes) = panes(&mut h)?;
        let pane = |step: u32| panes[step as usize % panes.len()];
        trial(
            h,
            |h, step| {
                h.canopy
                    .with_root_context(|ctx| ctx.set_focus(pane(step)))?;
                Ok(())
            },
            |h, step, _| {
                h.canopy.with_root_view(|ctx| {
                    assert_eq!(Columns::marked_pane(ctx, row), Some(pane(step).into()));
                });
            },
        )
    }

    #[test]
    fn scroll() -> Trial {
        let mut h = scene(200, 60)?;
        let fill = "abcdef".repeat(30);
        let rows = (0..180)
            .map(|row| format!("界e\u{301} row {row:03} {fill}"))
            .collect::<Vec<_>>()
            .join("\n");
        let body = h.canopy.with_root_context(|ctx| {
            let frame = ctx.add_child(ctx.node_id(), Frame::new())?;
            let body = ctx.add_child(frame, Text::new(rows).with_focusable(true))?;
            ctx.set_layout_override(body, LayoutOverride::fill())?;
            ctx.set_focus(body)?;
            Ok(body)
        })?;
        trial(
            h,
            |h, step| {
                h.canopy.with_root_context(|ctx| {
                    ctx.scroll_node(body, ScrollOp::To(Point::new(0, step % 2)))
                })?;
                Ok(())
            },
            |h, step, wire| {
                if step != 0 {
                    let offset = h
                        .canopy
                        .with_root_view(|ctx| ctx.view_of(body).unwrap().scroll.y);
                    assert_eq!(offset, step % 2);
                    let shift = if offset == 1 { b"\x1b[1S" } else { b"\x1b[1T" };
                    assert_eq!(count(wire, shift), 1);
                    assert!(wire.len() < 2048, "{} bytes", wire.len());
                    assert!(count(wire, b"\x1bP1+bcell-border;") <= 16);
                }
            },
        )
    }

    #[test]
    fn help_separate() -> Trial {
        let mut h = scene(80, 24)?;
        let (row, _) = panes(&mut h)?;
        let margin = |step: u32| Edges::new(1, step % 2, 1, 1 - step % 2);
        let (dialog, frame) = h.canopy.with_root_context(|ctx| {
            let root = ctx.node_id();
            let text =
                "Keyboard shortcuts and help\nTab    Next pane\nEsc    Close\nF1     Toggle help";
            let (dialog, body) = Dialog::new()
                .with_title("Help")
                .with_margin(margin(0))
                .add(ctx, root, Text::new(text).with_focusable(true))?;
            let frame = Dialog::frame(ctx, dialog)?;
            ctx.set_layout_override(
                frame,
                LayoutOverride::new()
                    .fixed_width(32)
                    .height(Sizing::Measure),
            )?;
            ctx.open_modal(ModalOptions::new(root, dialog, body).with_dim_target(row))?;
            Ok((dialog, frame))
        })?;
        let mut first = None;
        trial(
            h,
            |h, step| {
                h.canopy.with_root_context(|ctx| {
                    ctx.set_layout_override(dialog, LayoutOverride::new().padding(margin(step)))
                })
            },
            |h, step, _| {
                let view = h.canopy.with_root_view(|ctx| ctx.view_of(frame).unwrap());
                let layout = view.frame.unwrap();
                assert_eq!(layout.header.tl.y, layout.outer.tl.y + 1);
                let mut bounds = view.outer;
                assert_eq!(bounds.w, 32);
                // Odd turns moved left one column. Nothing else may move or
                // resize.
                bounds.tl.x += (step % 2) as i32;
                assert_eq!(bounds, *first.get_or_insert(bounds));
            },
        )
    }

    #[test]
    fn video() -> Trial {
        let mut h = scene(80, 24)?;
        h.canopy.set_graphics(GraphicsCapabilities {
            kitty_placeholders: true,
            cell_pixels: Some(PITCH),
        });
        let frames = [0, 1].map(|phase| {
            Arc::new(RgbaImage::from_fn(320, 192, |x, y| {
                Rgba([((x / 8 + phase) * 5) as u8, (y / 8 * 5) as u8, 127, 255])
            }))
        });
        let image = h.canopy.with_root_context(|ctx| {
            let frame = ctx.add_child(ctx.node_id(), Frame::new())?;
            let image = ctx.add_child(frame, ImageView::new(&frames[0]))?;
            ctx.set_layout_override(image, LayoutOverride::fill())?;
            Ok(image)
        })?;
        let mut placement = None;
        let mut previous = None;
        trial(
            h,
            |h, step| {
                h.canopy.with_root_context(|ctx| {
                    ctx.update(image, |view: &mut ImageView| {
                        view.set_frame(Arc::clone(&frames[step as usize % 2]), None)
                    })
                })
            },
            |h, step, wire| {
                let [picture] = h.buf().graphics() else {
                    panic!("expected one Kitty placement")
                };
                let geometry = (
                    picture.id,
                    picture.cols,
                    picture.rows,
                    picture.src_x,
                    picture.src_y,
                    picture.src_width,
                    picture.src_height,
                );
                assert_eq!(geometry, *placement.get_or_insert(geometry));
                assert_eq!((picture.width, picture.height), (320, 192));
                assert!(picture.rgba.as_slice() == frames[step as usize % 2].as_raw().as_slice());
                assert_ne!(previous.replace(picture.revision), Some(picture.revision));
                assert_eq!(count(wire, b"\x1b_Ga=t,"), 1);
                assert_eq!(count(wire, b"\x1b_Ga=t,f=32,o=z,"), 1);
                if step != 0 {
                    assert_eq!(count(wire, b"\x1bP1+bcell-border;"), 0);
                }
            },
        )
    }
}
