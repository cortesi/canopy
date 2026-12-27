//! The launch arguments that every application takes, and what they resolve to.

use std::{env, ffi::OsString, path::PathBuf};

use canopy::terminal::RunOptions;
use clap::Args;

use crate::{ConfigHome, Error, LaunchMode, Result};

/// The launch arguments that every Canopy application takes. Flatten them into
/// the arguments of the application.
///
/// The application answers `api` and `default_config` itself, before
/// [`resolve`](Self::resolve): both print and exit, and neither reads the
/// user's configuration.
///
/// An application whose help says more about an argument changes it by the name
/// of its field, with an attribute on the struct that flattens the arguments:
///
/// ```
/// #[derive(Parser)]
/// #[command(mut_arg("config_home", |arg| arg.help("Directory of the notes.")))]
/// struct Args {
///     #[command(flatten)]
///     launch: LaunchArgs,
/// }
/// ```
#[derive(Args, Clone, Debug, Default)]
pub struct LaunchArgs {
    /// Print the generated Luau API and exit.
    #[arg(long, conflicts_with = "mcp")]
    pub api: bool,

    /// Print the default Luau configuration and exit.
    #[arg(long, conflicts_with_all = ["api", "mcp"])]
    pub default_config: bool,

    /// Draw frames with text glyphs even when the terminal supports cell
    /// borders.
    #[arg(long, conflicts_with_all = ["api", "default_config"])]
    pub glyph_frames: bool,

    /// Serve live MCP automation over this Unix-domain socket.
    #[arg(long)]
    pub mcp: Option<PathBuf>,

    /// Do not read or create the user's configuration, or what is kept with
    /// it.
    #[arg(long, global = true, conflicts_with = "config_home")]
    pub no_config: bool,

    /// Directory that holds `init.luau`, in place of `<APP>_CONFIG_HOME` or
    /// `~/.<app>`.
    #[arg(long, global = true)]
    pub config_home: Option<PathBuf>,
}

/// How a run launches, and the configuration home that it reads.
pub struct Launch {
    /// Mode to pass to [`launch`](crate::launch).
    pub mode: LaunchMode,
    /// Configuration home of the run. `None` reads and writes no user state.
    pub home: Option<ConfigHome>,
}

impl Launch {
    /// Write the first `init.luau` of the user, unless one exists. A comment in
    /// it names `<app> --default-config` as the command that prints the
    /// defaults.
    ///
    /// Does nothing for a headless run or without a home. A failure is a
    /// warning on stderr, because a run without the file acts the same.
    pub fn write_stub(&self, app: &str) {
        let (LaunchMode::Run { .. }, Some(home)) = (&self.mode, &self.home) else {
            return;
        };
        if let Err(error) = home.write_stub(&format!("{app} --default-config")) {
            eprintln!(
                "warning: cannot write {}: {error}",
                home.init_path().display()
            );
        }
    }
}

impl LaunchArgs {
    /// Resolve the launch of `app`. `headless` is true under the `mcp`
    /// subcommand of the application.
    ///
    /// Headless MCP is hermetic: it resolves to no home, and refuses
    /// `--config-home` and `--mcp` with [`Error::Config`]. `--no-config` also
    /// resolves to no home. Otherwise the home is `--config-home`, then the
    /// environment variable `<APP>_CONFIG_HOME`, then `$HOME/.<app>`. An empty
    /// variable counts as unset. The variable of an app such as `my-app` is
    /// `MY_APP_CONFIG_HOME`.
    ///
    /// An interactive run negotiates frames unless `--glyph-frames` is set.
    /// Resolving the arguments touches no file.
    pub fn resolve(self, app: &str, headless: bool) -> Result<Launch> {
        if headless {
            let conflict = |message: &str| Err(Error::Config(message.into()));
            if self.config_home.is_some() {
                return conflict("--config-home conflicts with headless MCP, which reads no home");
            }
            if self.glyph_frames {
                return conflict(
                    "--glyph-frames conflicts with headless MCP, which takes a frame mode per evaluation",
                );
            }
            if self.mcp.is_some() {
                return conflict("--mcp conflicts with headless MCP, which serves over stdio");
            }
            return Ok(Launch {
                mode: LaunchMode::HeadlessMcp,
                home: None,
            });
        }
        let home = if self.no_config {
            // Clap finds this conflict only when both arguments are on one
            // side of a subcommand.
            if self.config_home.is_some() {
                return Err(Error::Config(
                    "--no-config conflicts with --config-home".into(),
                ));
            }
            None
        } else {
            Some(config_home(app, self.config_home, |name| {
                env::var_os(name)
            })?)
        };
        Ok(Launch {
            mode: LaunchMode::Run {
                mcp_socket: self.mcp,
                options: RunOptions {
                    force_glyphs: self.glyph_frames,
                    ..RunOptions::default()
                },
            },
            home,
        })
    }
}

/// Return the configuration home of `app`: `flag`, then the directory that its
/// environment variable names, then a directory in the user's home. `variable`
/// reads an environment variable, and an empty one counts as unset.
fn config_home(
    app: &str,
    flag: Option<PathBuf>,
    variable: impl Fn(&str) -> Option<OsString>,
) -> Result<ConfigHome> {
    let directory = |name: &str| {
        variable(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let name = home_variable(app);
    if let Some(path) = flag.or_else(|| directory(&name)) {
        return Ok(ConfigHome::new(path));
    }
    let home = directory("HOME").ok_or_else(|| {
        Error::Config(format!("HOME is not set; set {name} or pass --config-home"))
    })?;
    Ok(ConfigHome::new(home.join(format!(".{app}"))))
}

/// Return the environment variable that names the configuration home of `app`:
/// the name in uppercase, with `_` for each `-`, which no shell can set.
fn home_variable(app: &str) -> String {
    let name = app.to_ascii_uppercase().replace('-', "_");
    format!("{name}_CONFIG_HOME")
}

#[cfg(test)]
mod tests {
    use std::{fs, iter, path::Path, result::Result as StdResult};

    use clap::{CommandFactory, Parser, Subcommand, error::ErrorKind};
    use tempfile::tempdir;

    use super::*;

    /// An application that adds nothing to the shared arguments.
    #[derive(Debug, Parser)]
    struct App {
        /// The shared arguments.
        #[command(flatten)]
        launch: LaunchArgs,
        /// Headless operation.
        #[command(subcommand)]
        command: Option<Command>,
    }

    /// The subcommands of [`App`].
    #[derive(Debug, Subcommand)]
    enum Command {
        /// Serve headless.
        Mcp,
    }

    /// Parse the words of `line` as the arguments of [`App`].
    fn parse(line: &str) -> StdResult<App, clap::Error> {
        App::try_parse_from(iter::once("app").chain(line.split_whitespace()))
    }

    /// Resolve the words of `line` as a launch of [`App`], or return the text
    /// of the error.
    fn resolve(line: &str) -> StdResult<Launch, String> {
        let app = parse(line).map_err(|error| error.to_string())?;
        let headless = matches!(app.command, Some(Command::Mcp));
        app.launch
            .resolve("app", headless)
            .map_err(|error| error.to_string())
    }

    /// Return the error of the launch that `line` asks for.
    fn refusal(line: &str) -> String {
        resolve(line).err().expect("the launch is refused")
    }

    #[test]
    fn the_flattened_arguments_are_sound_and_keep_the_text_of_the_application() {
        let command = App::command();
        command.clone().debug_assert();
        assert_eq!(
            command.get_about().map(ToString::to_string).as_deref(),
            Some("An application that adds nothing to the shared arguments")
        );
    }

    #[test]
    fn a_host_changes_the_help_of_a_flattened_argument() {
        /// An application that keeps more in its home.
        #[derive(Debug, Parser)]
        #[command(mut_arg("config_home", |arg| arg.help("Directory of the notes.")))]
        struct Notes {
            /// The shared arguments.
            #[command(flatten)]
            launch: LaunchArgs,
        }

        let command = Notes::command();
        command.clone().debug_assert();
        let help = |id: &str| {
            let mut arguments = command.get_arguments();
            let argument = arguments.find(|argument| argument.get_id() == id);
            argument.and_then(|argument| argument.get_help().map(ToString::to_string))
        };
        assert_eq!(
            help("config_home").as_deref(),
            Some("Directory of the notes.")
        );
        assert_eq!(
            help("api").as_deref(),
            Some("Print the generated Luau API and exit")
        );
        let app = Notes::parse_from(["notes", "--config-home", "there"]);
        assert_eq!(app.launch.config_home.as_deref(), Some(Path::new("there")));
    }

    #[test]
    fn the_home_is_the_argument_then_the_variable_then_a_directory_of_the_user() -> Result<()> {
        let variables = |set: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                set.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| OsString::from(value))
            }
        };
        let both = variables(&[("MY_APP_CONFIG_HOME", "/variable"), ("HOME", "/user")]);
        let home = config_home("my-app", Some("/argument".into()), both)?;
        assert_eq!(home.path(), Path::new("/argument"));
        let home = config_home("my-app", None, both)?;
        assert_eq!(home.path(), Path::new("/variable"));
        let home = config_home("my-app", None, variables(&[("HOME", "/user")]))?;
        assert_eq!(home.path(), Path::new("/user/.my-app"));

        let error = config_home("my-app", None, variables(&[])).expect_err("no home resolves");
        assert!(error.to_string().contains("MY_APP_CONFIG_HOME"), "{error}");
        Ok(())
    }

    #[test]
    fn regression_an_empty_variable_names_no_directory() -> Result<()> {
        // An empty path is the working directory, whose `init.luau` would run
        // as the trusted configuration of the user.
        let home = config_home("app", None, |name| match name {
            "HOME" => Some("/user".into()),
            _ => Some(OsString::new()),
        })?;
        assert_eq!(home.path(), Path::new("/user/.app"));

        config_home("app", None, |_| Some(OsString::new())).expect_err("no home resolves");
        Ok(())
    }

    #[test]
    fn regression_a_shell_can_set_the_variable_of_a_hyphenated_app() {
        assert_eq!(home_variable("fh"), "FH_CONFIG_HOME");
        assert_eq!(home_variable("verber-cli"), "VERBER_CLI_CONFIG_HOME");
    }

    #[test]
    fn an_interactive_run_takes_the_socket_and_the_home_of_its_arguments() -> StdResult<(), String>
    {
        let launch = resolve("--mcp live.sock --config-home there")?;
        assert_eq!(launch.home, Some(ConfigHome::new("there")));
        assert!(matches!(
            launch.mode,
            LaunchMode::Run { mcp_socket: Some(path), .. } if path == Path::new("live.sock")
        ));

        let launch = resolve("--no-config")?;
        assert_eq!(launch.home, None);
        assert!(matches!(
            launch.mode,
            LaunchMode::Run {
                mcp_socket: None,
                ..
            }
        ));
        Ok(())
    }

    #[test]
    fn only_an_explicit_switch_disables_frame_discovery() -> StdResult<(), String> {
        for (line, forced) in [("--no-config", false), ("--no-config --glyph-frames", true)] {
            let LaunchMode::Run { options, .. } = resolve(line)?.mode else {
                return Err("expected an interactive run".into());
            };
            assert_eq!(options.force_glyphs, forced);
        }
        Ok(())
    }

    #[test]
    fn a_headless_run_is_hermetic() -> StdResult<(), String> {
        for line in ["mcp", "--no-config mcp", "mcp --no-config"] {
            let launch = resolve(line)?;
            assert_eq!(launch.home, None, "{line}");
            assert!(matches!(launch.mode, LaunchMode::HeadlessMcp), "{line}");
        }
        for (line, argument) in [
            ("--config-home there mcp", "--config-home"),
            ("mcp --config-home there", "--config-home"),
            ("--mcp live.sock mcp", "--mcp"),
            ("--glyph-frames mcp", "--glyph-frames"),
        ] {
            let error = refusal(line);
            assert!(
                error.starts_with(&format!("configuration: {argument} conflicts")),
                "{line}: {error}"
            );
        }
        Ok(())
    }

    #[test]
    fn only_an_interactive_run_with_a_home_writes_a_stub() -> Result<()> {
        let directory = tempdir()?;
        let home = ConfigHome::new(directory.path().join("home"));
        let run = || LaunchMode::Run {
            mcp_socket: None,
            options: RunOptions::default(),
        };
        for (mode, home) in [(LaunchMode::HeadlessMcp, Some(home.clone())), (run(), None)] {
            Launch { mode, home }.write_stub("app");
        }
        assert!(!home.path().exists());

        let launch = Launch {
            mode: run(),
            home: Some(home.clone()),
        };
        launch.write_stub("app");
        let stub = fs::read_to_string(home.init_path())?;
        assert!(stub.contains("app --default-config\n"), "{stub}");
        Ok(())
    }

    #[test]
    fn a_home_that_it_cannot_write_does_not_stop_a_run() -> Result<()> {
        let directory = tempdir()?;
        let file = directory.path().join("file");
        fs::write(&file, "kept")?;
        let launch = LaunchArgs {
            config_home: Some(file.clone()),
            ..LaunchArgs::default()
        }
        .resolve("app", false)?;
        launch.write_stub("app");
        assert_eq!(fs::read_to_string(&file)?, "kept");
        assert!(launch.home.is_some_and(|home| !home.has_init()));
        Ok(())
    }

    #[test]
    fn arguments_that_exclude_each_other_are_refused() {
        for line in [
            "--no-config --config-home there",
            "mcp --no-config --config-home there",
            "--default-config --api",
            "--default-config --mcp live.sock",
            "--api --mcp live.sock",
        ] {
            let error = parse(line).expect_err(line);
            assert_eq!(error.kind(), ErrorKind::ArgumentConflict, "{line}");
        }

        // The arguments of an application with another subcommand, one on each
        // side of it.
        let split = LaunchArgs {
            no_config: true,
            config_home: Some("there".into()),
            ..LaunchArgs::default()
        };
        assert!(matches!(split.resolve("app", false), Err(Error::Config(_))));
    }
}
