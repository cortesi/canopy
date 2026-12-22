#![deny(unsafe_code)]
//! Command-line entry point for the Todo example application.

use std::process::ExitCode;

use anyhow::{Result, bail};
use canopy_mcp::{LaunchArgs, launch};
use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[clap(author, version, about, long_about = None)]
/// Todo command-line arguments.
struct Args {
    /// Optional headless operation.
    #[command(subcommand)]
    command: Option<Command>,

    /// The arguments of every Canopy application.
    #[command(flatten)]
    launch: LaunchArgs,

    /// SQLite database path for interactive mode.
    path: Option<String>,
}

#[derive(Subcommand, Debug)]
/// Headless Todo operations.
enum Command {
    /// Serve headless MCP automation over stdio.
    Mcp {
        /// SQLite database path for the todo app.
        path: String,
    },
}

fn main() -> Result<ExitCode> {
    let args = Args::parse();

    if args.launch.api {
        print!("{}", todo::api_app()?.script_api()?);
        return Ok(ExitCode::SUCCESS);
    }
    if args.launch.default_config {
        print!("{}", todo::DEFAULT_CONFIG);
        return Ok(ExitCode::SUCCESS);
    }
    let (path, headless) = match args.command {
        Some(Command::Mcp { path }) => (path, true),
        None => {
            let Some(path) = args.path else {
                bail!(
                    "specify a SQLite database path, --api, --default-config, or the mcp \
                     subcommand"
                );
            };
            (path, false)
        }
    };
    let run = args.launch.resolve(todo::APP, headless)?;
    run.write_stub(todo::APP);
    Ok(launch(todo::factory(path, run.home), run.mode)?)
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn the_arguments_are_sound() {
        Args::command().debug_assert();
    }
}
