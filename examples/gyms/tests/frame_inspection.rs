//! Check that the receiving terminal retains exactly the edges the gym drew.

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use anyhow::{Context, Result};
    use canopy::{
        ScriptEnum,
        layout::FrameMode,
        render::{BorderRun, ScreenCapture},
    };
    use canopy_mcp::ScreenSize;
    use canopy_term::{TermCommand, TermHost};

    /// Expand a captured run in screen coordinates.
    fn positions(run: &BorderRun) -> impl Iterator<Item = (u32, u32)> {
        (0..run.len).map(|delta| {
            if run.vertical {
                (run.x, run.y + delta)
            } else {
                (run.x + delta, run.y)
            }
        })
    }

    /// Verify that layout and track geometry agree with the selected mode.
    async fn check_layout(app: &TermHost, mode: FrameMode) -> Result<()> {
        let observed = app
            .eval(
                r#"
                local snapshot = assert(canopy.snapshot())
                for _, node in snapshot.nodes do
                    for _, frame in node.semantics.frames do
                        if frame.header_start == "Frame Gym" then
                            canopy.assert(frame.mode == snapshot.frame_mode)
                            -- The demo shell reserves one row above or below the gym.
                            canopy.assert(frame.outer.w == 60 and frame.outer.h == 11)
                            local top = if frame.mode == "glyphs" then 1 else 2
                            canopy.assert(frame.content.x == frame.outer.x + 1 and frame.content.w == 58)
                            canopy.assert(frame.content.y == frame.outer.y + top and frame.content.h == 10 - top)
                            canopy.assert(frame.target == node.children[1], "target differs")
                            canopy.assert(#node.tracks == 2, "tracks " .. tostring(#node.tracks))
                            for _, track in node.tracks do
                                canopy.assert(track.target == frame.target)
                                canopy.assert(track.exposed_end > track.exposed_start)
                            end
                            return frame.mode
                        end
                    end
                end
                return "missing frame"
            "#,
            )
            .await?;
        assert_eq!(observed, mode.name());
        Ok(())
    }

    /// Match every physical segment, including those on cells with no text.
    async fn check(app: &mut TermHost, mode: FrameMode) -> Result<()> {
        check_layout(app, mode).await?;
        let capture: ScreenCapture =
            serde_json::from_value(app.eval("return canopy.capture()").await?)?;
        let mut cells: BTreeMap<_, _> = app
            .borders()
            .await?
            .into_iter()
            .map(|cell| ((cell.col, cell.row), cell.set))
            .collect();
        if mode == FrameMode::Glyphs {
            assert!(cells.is_empty());
            assert!(capture.borders.is_empty());
            assert_eq!(
                app.eval("return #assert(canopy.snapshot()).borders")
                    .await?,
                0
            );
            return Ok(());
        }
        let published: Vec<BorderRun> =
            serde_json::from_value(app.eval("return assert(canopy.snapshot()).borders").await?)?;
        assert_eq!(capture.borders, published);
        assert!(
            published.iter().any(|run| run.stroke.offset != 0),
            "pitched terminal did not receive a displaced frame in {mode:?}"
        );
        for run in published {
            for (x, y) in positions(&run) {
                let at = (x as usize, y as usize);
                let cell = cells
                    .get_mut(&at)
                    .with_context(|| format!("missing decorations at {x},{y} in {mode:?}"))?;
                if let Some(junction) = run.junction() {
                    assert_eq!(cell.junction.take(), Some(junction), "{x},{y} junction");
                    assert!(
                        cell.is_empty(),
                        "{x},{y} junction mixed with other attributes"
                    );
                    cells.remove(&at);
                    continue;
                }
                assert!(cell.junction.is_none());
                assert_eq!(cell.joints, run.joints);
                assert_eq!(cell.radius, run.radius);
                assert_eq!(cell.outside, run.outside);
                for (bit, slot) in cell.segments.iter_mut().enumerate() {
                    if run.mask & (1 << bit) != 0 {
                        assert_eq!(slot.take(), Some(run.stroke), "{x},{y} segment {bit}");
                    }
                }
                if cell.segments.iter().all(Option::is_none) {
                    cells.remove(&at);
                }
            }
        }
        assert!(cells.is_empty(), "extra attributes at {:?}", cells.keys());
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_terminal_receives_the_frame_and_its_updates() -> Result<()> {
        for mode in [FrameMode::Glyphs, FrameMode::Gutters, FrameMode::Precise] {
            let command = TermCommand::new(env!("CARGO_BIN_EXE_gyms"))
                .args(["--mcp={socket}", "frame"])
                .env("NO_COLOR", "")
                .frame_mode(mode);
            let mut app = TermHost::start(
                command,
                ScreenSize {
                    width: 60,
                    height: 12,
                },
            )
            .await?;
            let before = app.screen().await?;
            check(&mut app, mode).await?;
            app.keys(&["pagedown"]).await?;
            assert_ne!(app.screen().await?, before);
            check(&mut app, mode).await?;
            app.stop().await?;
        }
        Ok(())
    }
}
