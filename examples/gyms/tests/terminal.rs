//! Gyms driven through a real terminal, as a person drives them.
//! Keys reach the app as a terminal's bytes, so these tests cover what
//! headless input skips: terminal key parsing and input timing.

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use canopy_mcp::ScreenSize;
    use canopy_term::{TermCommand, TermHost};
    use serde_json::{Value, json};

    /// Start the Markdown gym, and wait until its reader has prepared the
    /// document.
    async fn markdown_gym() -> Result<TermHost> {
        let command =
            TermCommand::new(env!("CARGO_BIN_EXE_gyms")).args(["--mcp={socket}", "markdown"]);
        let app = TermHost::start(
            command,
            ScreenSize {
                width: 100,
                height: 30,
            },
        )
        .await?;
        app.eval(
            r#"local reader = assert(canopy.find_node("**/markdown"))
            canopy.wait_for(function() return canopy.run(command.markdown.ready(), reader) end, 30000)"#,
        )
        .await?;
        Ok(app)
    }

    /// Return the object that the object cursor of the reader's block cursor
    /// selects.
    async fn active_object(app: &TermHost) -> Result<Value> {
        app.eval(
            r#"local reader = assert(canopy.find_node("**/markdown"))
            local state: any = canopy.run(command.markdown.state(), reader)
            return state.active_object"#,
        )
        .await
    }

    /// Return whether an inspector covers the reader.
    async fn inspector_open(app: &TermHost) -> Result<bool> {
        let open = app
            .eval(r#"return canopy.find_node("**/markdown_inspector") ~= nil"#)
            .await?;
        Ok(open == Value::Bool(true))
    }

    /// The terminal here belongs to the test, so a copy must not reach the
    /// clipboard of the person who runs it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_copy_in_a_hosted_terminal_stays_in_the_desktop_log() -> Result<()> {
        let command =
            TermCommand::new(env!("CARGO_BIN_EXE_gyms")).args(["--mcp={socket}", "table"]);
        let mut app = TermHost::start(
            command,
            ScreenSize {
                width: 80,
                height: 24,
            },
        )
        .await?;
        app.keys(&["shift+down", "y"]).await?;
        let copied = app.eval("return canopy.desktop_log().copied").await?;
        assert_eq!(copied, json!(["0\n1\n"]));
        app.stop().await
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn shift_tab_steps_back_to_the_previous_object() -> Result<()> {
        let mut app = markdown_gym().await?;
        assert!(
            app.screen()
                .await?
                .join("\n")
                .contains("clear explanations")
        );
        // `i` enters the block cursor, and tab selects its first object.
        app.keys(&["i", "tab"]).await?;
        let first = active_object(&app).await?;
        assert_ne!(first, Value::Null, "tab selects an object");
        app.keys(&["tab"]).await?;
        let second = active_object(&app).await?;
        assert_ne!(first, second, "tab steps to the next object");
        // A terminal sends Shift+Tab as back tab.
        app.keys(&["shift+tab"]).await?;
        assert_eq!(active_object(&app).await?, first, "shift+tab steps back");
        app.stop().await
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_key_after_escape_reaches_the_reader_the_inspector_left() -> Result<()> {
        let mut app = markdown_gym().await?;
        app.keys(&["i"]).await?;
        let first = active_object(&app).await?;
        app.keys(&["ctrl+s"]).await?;
        assert!(
            inspector_open(&app).await?,
            "ctrl+s opens the source inspector"
        );
        // Escape closes the inspector on the reader's next poll, and the tab
        // right behind it must reach the reader, not the closing inspector.
        app.keys(&["esc", "tab"]).await?;
        assert!(!inspector_open(&app).await?, "escape closes the inspector");
        assert_ne!(
            active_object(&app).await?,
            first,
            "tab steps to the next object"
        );
        app.stop().await
    }
}
