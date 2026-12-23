#![deny(unsafe_code)]
//! Command-line entry point for the Reader example application.

use std::{path::PathBuf, process::ExitCode};

use anyhow::Result;
use canopy_mcp::{LaunchArgs, launch};
use clap::{Parser, Subcommand};

/// Read a Markdown file, and follow its links to other files.
#[derive(Debug, Parser)]
#[command(author, version, about)]
struct Args {
    /// Headless operation.
    #[command(subcommand)]
    command: Option<Command>,

    /// The arguments of every Canopy application.
    #[command(flatten)]
    launch: LaunchArgs,

    /// Markdown file to read.
    #[arg(default_value = "README.md")]
    file: PathBuf,
}

/// Headless command modes.
#[derive(Debug, Subcommand)]
enum Command {
    /// Serve headless MCP automation over stdio.
    Mcp {
        /// Markdown file to read.
        #[arg(default_value = "README.md")]
        file: PathBuf,
    },
}

fn main() -> Result<ExitCode> {
    let args = Args::parse();

    if args.launch.api {
        print!("{}", reader::api_app()?.script_api()?);
        return Ok(ExitCode::SUCCESS);
    }
    if args.launch.default_config {
        print!("{}", reader::DEFAULT_CONFIG);
        return Ok(ExitCode::SUCCESS);
    }

    let (file, headless) = match args.command {
        Some(Command::Mcp { file }) => (file, true),
        None => (args.file, false),
    };
    let run = args.launch.resolve(reader::APP, headless)?;
    run.write_stub(reader::APP);
    Ok(launch(reader::factory(file, run.home), run.mode)?)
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
