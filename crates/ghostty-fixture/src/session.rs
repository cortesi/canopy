//! Unix controller for a real interactive Canopy session.

use std::{
    env,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    thread,
};

use anyhow::{Context as _, Result, ensure};
use canopy::{
    Canopy,
    error::{self, Error},
    script::AutomationHandle,
    terminal::{RunOptions, runloop},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    columns,
    scene::{self, Case},
};

/// Apply a frame and report the persistent image ID for image scenes.
type Paint = fn(&mut Canopy, &str) -> error::Result<Option<u32>>;

/// Bound incoming JSON Lines without buffering an unbounded line on error.
const LINE_LIMIT: u64 = 4096;

/// A command describing a single frame. The terminal supplies the actual
/// capabilities, independently of the runner's measurements.
#[derive(Deserialize)]
struct Command {
    /// Checkpoint name shared with the literal client.
    action: String,
}

/// Read a complete line, including its delimiter.
fn next(input: &mut impl BufRead) -> Result<Option<Command>> {
    let mut line = Vec::new();
    if input.take(LINE_LIMIT).read_until(b'\n', &mut line)? == 0 {
        return Ok(None);
    }
    ensure!(line.ends_with(b"\n"), "long or incomplete command");
    Ok(Some(serde_json::from_slice(&line)?))
}

/// Report success or failure outside the PTY.
fn send(socket: &mut UnixStream, value: &Value) -> Result<()> {
    writeln!(socket, "{value}")?;
    Ok(())
}

/// Run the actions until EOF or until the last checkpoint needs the primary
/// screen. For that checkpoint the main thread must first restore the terminal.
fn drive(input: &mut BufReader<UnixStream>, app: &AutomationHandle, paint: Paint) -> Result<bool> {
    while let Some(Command { action }) = next(input)? {
        if action == "return" {
            return Ok(true);
        }
        let response = app.request(move |app| {
            let id = paint(app, &action)?;
            let marker = format!("parity:{action}");
            if !app.queue_terminal_apc(&marker)? {
                return Err(Error::Invalid("terminal unavailable".into()));
            }
            Ok(json!({
                "checkpoint":action, "marker":marker, "image_id":id,
                "graphics":app.graphics(), "local":app.kitty_local_transfer(),
                "offset":app.frame_features().offset, "junction":app.frame_features().junction,
                "arm-colors":app.frame_features().arm_colors,
                "overlay-fills":app.frame_features().overlay_fills,
                "overlay-gap":app.frame_features().overlay_gap,
                "frame_mode":format!("{:?}",app.frame_mode())
            }))
        })?;
        send(input.get_mut(), &response)?;
    }
    Ok(false)
}

/// Attach automation before the run loop starts. It services the first
/// command only after acquiring the alternate screen and probing the host.
pub fn run() -> Result<()> {
    let socket = UnixStream::connect(env::var("PARITY_SOCKET")?)?;
    let mut input = BufReader::new(socket);
    let (app, paint): (_, Paint) = match env::var("PARITY_CASE")?.as_str() {
        "borders-columns" => (columns::app()?, |app, action| {
            columns::update(app, action)?;
            Ok(None)
        }),
        name => (scene::app(Case::parse(name)?)?, |app, action| {
            scene::update(app, action).map(Some)
        }),
    };
    let automation = app.automation_handle();
    let controller = thread::Builder::new().spawn(move || -> Result<_> {
        let result = drive(&mut input, &automation, paint);
        let exit = automation.request(|app| {
            app.with_root_context(|ctx| {
                ctx.exit(0);
                Ok(())
            })
        });
        if let Err(error) = &result {
            send(input.get_mut(), &json!({"error":error.to_string()}))?;
        }
        Ok((input, result?, exit?))
    })?;
    let code = runloop(
        app,
        RunOptions {
            desktop: false,
            interrupt_dump: false,
            ..RunOptions::default()
        },
    )?;
    ensure!(code == 0, "fixture interrupted ({code})");
    let (mut input, returned, ()) = controller.join().ok().context("controller panicked")??;
    if returned {
        io::stderr().write_all(b"\x1b_parity:return\x1b\\")?;
        send(
            input.get_mut(),
            &json!({"checkpoint":"return","marker":"parity:return"}),
        )?;
        ensure!(next(&mut input)?.is_none(), "expected EOF after return");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_complete_and_bounded() -> Result<()> {
        let mut input = br#"{"action":"place","cell":[12,24]}
{"action":"delete"}
"#
        .as_slice();
        assert_eq!(next(&mut input)?.unwrap().action, "place");
        assert_eq!(next(&mut input)?.unwrap().action, "delete");
        assert!(next(&mut input)?.is_none());
        assert!(next(&mut br#"{"action":"place"}"#.as_slice()).is_err());
        assert!(next(&mut vec![b' '; 5000].as_slice()).is_err());
        Ok(())
    }
}
