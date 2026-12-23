//! Gyms driven through a real terminal, as a person drives them.
//! Input reaches the app as a terminal's bytes, and the app writes to a
//! terminal, so these tests cover what a headless run skips: the parsing of
//! keys and mouse reports, input timing, and the copies of the run loop.

#[cfg(test)]
mod tests {
    use anyhow::{Context, Result};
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
            return canopy.run(command.markdown.state(), reader).active_object"#,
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

    /// Start the table gym.
    async fn table_gym() -> Result<TermHost> {
        let command =
            TermCommand::new(env!("CARGO_BIN_EXE_gyms")).args(["--mcp={socket}", "table"]);
        let size = ScreenSize {
            width: 80,
            height: 24,
        };
        TermHost::start(command, size).await
    }

    /// Return how many rows the table has, and the place of the cursor's row.
    async fn table_rows(app: &TermHost) -> Result<Value> {
        app.eval(
            r#"local gym = assert(canopy.find_node("**/table_gym"))
            local state = canopy.run(command.table_gym.state(), gym)
            return { state.rows, state.row }"#,
        )
        .await
    }

    /// Return the command that the palette selects, or null while it is
    /// closed.
    async fn selected_command(app: &TermHost) -> Result<Value> {
        app.eval(
            r#"for _, node in assert(canopy.snapshot()).nodes do
                if node.displayed and node.semantics.label == "Commands" then
                    return node.semantics.value
                end
            end
            return nil"#,
        )
        .await
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_palette_runs_a_command_by_key_and_by_click() -> Result<()> {
        const REVERSE: &str = "Reverse keyed rows";
        let mut app = table_gym().await?;
        assert_eq!(table_rows(&app).await?, json!([64, 1]));

        // F1 opens the palette, the text narrows it, and Enter runs a row.
        app.keys(&["f1"]).await?;
        assert!(app.screen().await?.join("\n").contains(REVERSE));
        app.keys(&[":append"]).await?;
        assert_eq!(selected_command(&app).await?, json!("Append keyed row"));
        assert!(!app.screen().await?.join("\n").contains(REVERSE));
        app.keys(&["enter"]).await?;
        assert_eq!(selected_command(&app).await?, Value::Null, "it closes");
        assert_eq!(table_rows(&app).await?, json!([65, 1]));

        // A click selects a row, and a second click runs it.
        app.keys(&["f1"]).await?;
        assert_ne!(selected_command(&app).await?, json!(REVERSE));
        let screen = app.screen().await?;
        let (row, column) = screen
            .iter()
            .enumerate()
            .find_map(|(row, line)| {
                let start = line.find(REVERSE)?;
                Some((row, line[..start].chars().count()))
            })
            .context("the palette lists the command")?;
        let (column, row) = (u32::try_from(column)?, u32::try_from(row)?);
        app.click(column, row).await?;
        assert_eq!(selected_command(&app).await?, json!(REVERSE));
        assert_eq!(table_rows(&app).await?, json!([65, 1]), "nothing ran yet");
        app.click(column, row).await?;
        assert_eq!(selected_command(&app).await?, Value::Null, "it closes");
        assert_eq!(table_rows(&app).await?, json!([65, 65]));
        app.stop().await
    }

    /// A terminal sends a paste as one text only to a program that asks for
    /// it. Otherwise each line break arrives as Enter, which runs a row here.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_paste_of_two_lines_fills_a_field_and_submits_nothing() -> Result<()> {
        let mut app = table_gym().await?;
        app.keys(&["f1", "paste:append\nkeyed"]).await?;
        assert_eq!(selected_command(&app).await?, json!("Append keyed row"));
        let screen = app.screen().await?.join("\n");
        assert!(screen.contains("append keyed"), "{screen}");
        assert_eq!(table_rows(&app).await?, json!([64, 1]), "no row ran");
        app.stop().await
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_paste_into_a_vi_editor_is_text_and_never_commands() -> Result<()> {
        let file = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        let command =
            TermCommand::new(env!("CARGO_BIN_EXE_gyms")).args(["--mcp={socket}", "cedit", file]);
        let size = ScreenSize {
            width: 80,
            height: 24,
        };
        let mut app = TermHost::start(command, size).await?;
        let before = app.screen().await?;
        let first = before
            .iter()
            .position(|row| row.contains("[package]"))
            .context("the editor shows the file")?;

        // As commands, these keys would delete lines and enter insert mode.
        app.keys(&["paste:dd\nddix"]).await?;
        let screen = app.screen().await?;
        assert_eq!(screen[first], before[first]);
        assert!(screen.join("\n").contains("Not pasted"), "{screen:#?}");

        // Many terminals send a line break of a paste as a carriage return.
        app.keys(&["i", "paste:one\rtwo\n"]).await?;
        let screen = app.screen().await?;
        for (row, text) in ["one", "two", "[package]"].into_iter().enumerate() {
            assert!(screen[first + row].contains(text), "{text}: {screen:#?}");
        }
        app.stop().await
    }

    /// The app runs with the stock desktop here, in a `Terminal` that takes
    /// what it writes with OSC 52. The test needs a host where a program
    /// without a display has no system clipboard. On macOS the app would write
    /// the pasteboard of the person who runs the test.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_copy_without_a_system_clipboard_goes_to_the_terminal() -> Result<()> {
        use std::time::Duration;

        use canopy::{input::key, testing::harness::Harness};
        use canopy_mcp::LOG_DESKTOP_ENV;
        use canopy_widgets::{Terminal, terminal::TerminalConfig};

        const LIMIT: Duration = Duration::from_secs(60);
        let program = [
            "env",
            "--unset=DISPLAY",
            "--unset=WAYLAND_DISPLAY",
            &format!("--unset={LOG_DESKTOP_ENV}"),
            env!("CARGO_BIN_EXE_gyms"),
            "table",
        ];
        let terminal = Terminal::new(TerminalConfig::new().with_program(program));
        let mut harness = Harness::builder(terminal).size(80, 24).build()?;
        harness.wait_for_text(LIMIT, "Multiline");
        harness.key(key::Shift + key::KeyCode::Down)?;
        harness.key('y')?;
        harness.wait_until(LIMIT, |harness| {
            Ok(!harness.canopy.desktop_log().copied.is_empty())
        })?;
        assert_eq!(harness.canopy.desktop_log().copied, ["0\n1\n".into()]);
        Ok(())
    }

    /// The terminal here belongs to the test, so a copy must not reach the
    /// clipboard of the person who runs it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_copy_in_a_hosted_terminal_stays_in_the_desktop_log() -> Result<()> {
        let mut app = table_gym().await?;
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
