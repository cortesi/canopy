#![deny(unsafe_code)]
//! Command-line entry point for the Hello example application.

use std::process::ExitCode;

use anyhow::Result;
use canopy_mcp::{LaunchArgs, launch};
use clap::{Parser, Subcommand};

/// Minimal Canopy application.
#[derive(Debug, Parser)]
#[command(author, version, about)]
struct Args {
    /// Headless operation.
    #[command(subcommand)]
    command: Option<Command>,

    /// The arguments of every Canopy application.
    #[command(flatten)]
    launch: LaunchArgs,
}

/// Headless command modes.
#[derive(Debug, Subcommand)]
enum Command {
    /// Serve headless MCP automation over stdio.
    Mcp,
}

fn main() -> Result<ExitCode> {
    let args = Args::parse();

    // The API and the defaults are properties of the application itself, so
    // they are printed without user state.
    if args.launch.api {
        print!("{}", hello::create_app(None)?.script_api()?);
        return Ok(ExitCode::SUCCESS);
    }
    if args.launch.default_config {
        print!("{}", hello::DEFAULT_CONFIG);
        return Ok(ExitCode::SUCCESS);
    }

    // Headless mode resolves no home, so automation runs stay hermetic. An
    // interactive first run writes a file for the user's own changes.
    let headless = matches!(args.command, Some(Command::Mcp));
    let run = args.launch.resolve(hello::APP, headless)?;
    run.write_stub(hello::APP);

    Ok(launch(hello::factory(run.home), run.mode)?)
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
