#![deny(unsafe_code)]
//! Command-line entry point for the Hello example application.

use std::process::ExitCode;

use anyhow::{Context, Result};
use canopy_mcp::{Launch, LaunchArgs, launch};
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
    // interactive first run writes the defaults for the user to edit.
    let headless = matches!(args.command, Some(Command::Mcp));
    let Launch { mode, home } = args.launch.resolve(hello::APP, headless)?;
    if let Some(home) = &home {
        home.write_defaults(hello::DEFAULT_CONFIG)
            .with_context(|| format!("write default config to {}", home.path().display()))?;
    }

    Ok(launch(hello::factory(home), mode)?)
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
