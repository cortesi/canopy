//! Compare the gym's live session with what the offscreen itty PTY received.

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use canopy::{ScriptEnum, layout::FrameMode};
    use canopy_mcp::ScreenSize;
    use canopy_term::{TermCommand, TermHost};
    use serde_json::Value;

    /// Wait for the terminal to consume the matching frame, including any
    /// repaint that removed rules from cells that still contain the same text.
    async fn session(app: &mut TermHost, expected: FrameMode) -> Result<Value> {
        let frame = app
            .eval(
                r#"
            local session = canopy.frame_session()
            canopy.assert(session.mode == assert(canopy.snapshot()).frame_mode)
            return session
            "#,
            )
            .await?;
        assert_eq!(frame["mode"], expected.name(), "{frame}");
        assert_eq!(frame["headless"], false);
        assert_eq!(
            app.borders().await?.is_empty(),
            expected == FrameMode::Glyphs
        );
        Ok(frame)
    }

    /// Switch between glyphs and the best frames of the terminal, through the
    /// command that the gym binds to a key.
    async fn toggle_glyphs(app: &TermHost) -> Result<()> {
        app.eval(
            r#"local gym = assert(canopy.find_node("**/box_gym"))
           canopy.run(command.box_gym.toggle_glyphs(), gym)"#,
        )
        .await?;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn live_preview_keeps_the_input_unit_and_cannot_override_startup() -> Result<()> {
        for (mode, no_color, forced) in [
            (FrameMode::Precise, false, false),
            (FrameMode::Gutters, true, false),
            (FrameMode::Glyphs, false, true),
        ] {
            let mut command = TermCommand::new(env!("CARGO_BIN_EXE_gyms"))
                .arg("--mcp={socket}")
                .env("NO_COLOR", if no_color { "1" } else { "" });
            command = if forced {
                command.arg("--glyph-frames")
            } else {
                command.frame_mode(mode)
            };
            let mut app = TermHost::start(
                command.arg("box"),
                ScreenSize {
                    width: 80,
                    height: 24,
                },
            )
            .await?;
            let before = session(&mut app, mode).await?;
            assert_eq!(before["color"], !no_color);
            assert_eq!(before["forced_glyphs"], forced);
            assert_eq!(
                before["graphics_probe"],
                if no_color { "unprobed" } else { "fresh" }
            );
            assert_eq!(
                before["mouse"],
                if mode == FrameMode::Precise {
                    "pixels"
                } else {
                    "cells"
                }
            );
            assert_eq!(before["pitch"]["width"], 9);
            assert_eq!(before["pitch"]["height"], 18);
            if forced {
                assert_eq!(before["fallback"], "startup");
                assert_eq!(before["borders_probe"], "unprobed");
                assert_eq!(before["mouse_probe"], "unprobed");
            } else {
                assert_eq!(before["features"]["junction_style"], true);
                assert_eq!(before["mouse_probe"], "fresh");
            }
            toggle_glyphs(&app).await?;
            let glyphs = session(&mut app, FrameMode::Glyphs).await?;
            assert_eq!(glyphs["preference"], "glyphs");
            assert_eq!(glyphs["fallback"], "requested");
            assert_eq!(glyphs["mouse"], before["mouse"]);
            assert_eq!(glyphs["features"], before["features"]);
            toggle_glyphs(&app).await?;
            assert_eq!(session(&mut app, mode).await?, before);
            app.stop().await?;
        }
        Ok(())
    }
}
