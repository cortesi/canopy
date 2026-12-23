//! The smoke suites: each directory with a tracked `.canopyctl.toml`, run
//! through `canopyctl smoke`.
//!
//! One Cargo command builds canopyctl and the app of every suite. `cargo run`
//! resolves the features of its one package alone, so a `cargo run` for each
//! suite would build canopy again for each app. The suites start the programs
//! that this build reports, so none is older than the sources.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde_json::Value;

use crate::{cargo_env, run_command};

/// The package, and the program, that runs a suite.
const CANOPYCTL: &str = "canopyctl";

/// A smoke suite, and how its app starts.
struct Suite {
    /// The directory of its `.canopyctl.toml`.
    directory: PathBuf,
    /// The app that its config starts.
    app: App,
}

/// The app of a `[app].headless` command.
#[derive(Debug, PartialEq, Eq)]
struct App {
    /// The package, which has one program of the same name.
    package: String,
    /// The arguments of the program.
    args: Vec<String>,
}

/// Run every tracked smoke suite, and return whether all of them passed. The
/// first suite that fails ends the run.
pub fn run(workspace_root: &Path) -> bool {
    run_suites(workspace_root).unwrap_or_else(|error| {
        eprintln!("{error}");
        false
    })
}

/// Build the programs of the tracked suites, then run each suite.
fn run_suites(workspace_root: &Path) -> Result<bool, String> {
    let suites = discover(workspace_root)?;
    let packages = suites
        .iter()
        .map(|suite| suite.app.package.as_str())
        .chain([CANOPYCTL])
        .collect::<BTreeSet<_>>();
    let programs = build(workspace_root, &packages)?;
    let program = |package: &str| {
        programs
            .get(package)
            .ok_or_else(|| format!("package `{package}` has no program `{package}`"))
    };
    for suite in &suites {
        let label = suite
            .directory
            .strip_prefix(workspace_root)
            .unwrap_or(&suite.directory)
            .display();
        println!("Suite {label}");
        let passed = run_command(
            cargo_env::command(program(CANOPYCTL)?)
                .args(["smoke", "--"])
                .arg(program(&suite.app.package)?)
                .args(&suite.app.args)
                .current_dir(&suite.directory),
            &format!("canopyctl smoke in {label}"),
        );
        if !passed {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Return the suites of the `.canopyctl.toml` files that Git tracks, in the
/// order of their directories. No suite at all is an error.
fn discover(workspace_root: &Path) -> Result<Vec<Suite>, String> {
    let output = Command::new("git")
        .args(["ls-files", "--", "*.canopyctl.toml"])
        .current_dir(workspace_root)
        .output()
        .map_err(|error| format!("listing tracked smoke suites failed: {error}"))?;
    if !output.status.success() {
        return Err("listing tracked smoke suites failed".to_string());
    }
    let files = String::from_utf8(output.stdout)
        .map_err(|error| format!("tracked smoke suite path is not UTF-8: {error}"))?;
    let mut suites = files
        .lines()
        .map(|file| suite(&workspace_root.join(file)).map_err(|error| format!("{file}: {error}")))
        .collect::<Result<Vec<_>, _>>()?;
    if suites.is_empty() {
        return Err(format!(
            "No smoke suites found under {}",
            workspace_root.display()
        ));
    }
    suites.sort_by(|a, b| a.directory.cmp(&b.directory));
    Ok(suites)
}

/// Return the suite of the `.canopyctl.toml` at `config`.
fn suite(config: &Path) -> Result<Suite, String> {
    let directory = config.parent().ok_or("the path has no directory")?;
    let text = fs::read_to_string(config).map_err(|error| error.to_string())?;
    Ok(Suite {
        directory: directory.to_path_buf(),
        app: app(&text)?,
    })
}

/// Return the app that the `[app].headless` command of a `.canopyctl.toml`
/// starts. The command must be `cargo run -p PACKAGE -- ARGS`: any other flag
/// would ask for a program that the shared build does not make.
fn app(config: &str) -> Result<App, String> {
    let config = config
        .parse::<toml::Table>()
        .map_err(|error| error.to_string())?;
    let command = config
        .get("app")
        .and_then(|app| app.get("headless"))
        .and_then(toml::Value::as_array)
        .and_then(|command| command.iter().map(toml::Value::as_str).collect())
        .unwrap_or_else(Vec::new);
    match command.as_slice() {
        ["cargo", "run", "-p", package, "--", args @ ..] => Ok(App {
            package: (*package).to_string(),
            args: args.iter().map(ToString::to_string).collect(),
        }),
        _ => Err("`[app].headless` is not `cargo run -p PACKAGE -- ARGS`".to_string()),
    }
}

/// Build `packages` with one Cargo command, and return the path of each program
/// that it made or found fresh, by name.
fn build(
    workspace_root: &Path,
    packages: &BTreeSet<&str>,
) -> Result<BTreeMap<String, PathBuf>, String> {
    let mut command = cargo_env::command("cargo");
    command.args([
        "build",
        "--quiet",
        "--message-format=json-render-diagnostics",
    ]);
    for package in packages {
        command.args(["-p", package]);
    }
    let output = command
        .current_dir(workspace_root)
        .stderr(Stdio::inherit())
        .output()
        .map_err(|error| format!("Failed to run `cargo build`: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "`cargo build` failed with status {}",
            output.status
        ));
    }
    Ok(programs(&String::from_utf8_lossy(&output.stdout)))
}

/// Return the path of each program that the messages of a Cargo build report,
/// by name.
fn programs(messages: &str) -> BTreeMap<String, PathBuf> {
    messages
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|message| message["reason"] == "compiler-artifact")
        .filter_map(|message| {
            let name = message["target"]["name"].as_str()?;
            let path = message["executable"].as_str()?;
            Some((name.to_string(), PathBuf::from(path)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_of_a_suite_is_the_package_that_cargo_run_names() {
        assert_eq!(
            app("[app]\nheadless = [\"cargo\", \"run\", \"-p\", \"gyms\", \"--\", \"list\"]\n"),
            Ok(App {
                package: "gyms".to_string(),
                args: vec!["list".to_string()],
            })
        );
        for config in [
            "",
            "[app]\nrun = [\"cargo\", \"run\", \"-p\", \"gyms\", \"--\"]\n",
            "[app]\nheadless = [\"gyms\", \"list\"]\n",
            "[app]\nheadless = [\"cargo\", \"run\", \"--release\", \"-p\", \"gyms\", \"--\"]\n",
            "[app]\nheadless = [\"cargo\", \"run\", \"-p\", \"gyms\", \"--\", 1]\n",
        ] {
            assert!(
                app(config).is_err_and(|error| error.contains("[app].headless")),
                "{config}"
            );
        }
        assert!(app("[app").is_err(), "a config that is not TOML");
    }

    #[test]
    fn the_messages_of_a_build_name_its_programs() {
        let messages = r#"{"reason":"compiler-artifact","target":{"name":"canopy"},"executable":null}
{"reason":"compiler-artifact","target":{"name":"gyms"},"executable":"/target/debug/gyms"}
{"reason":"build-script-executed"}
the output of a build tool
{"reason":"build-finished","success":true}"#;
        assert_eq!(
            programs(messages),
            BTreeMap::from([("gyms".to_string(), PathBuf::from("/target/debug/gyms"))])
        );
    }
}
