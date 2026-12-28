#![deny(unsafe_code)]
//! Command-line tooling for running and automating canopy apps.

/// CLI configuration and `.canopyctl.toml` resolution.
mod config;
/// Why a script failed, as text.
mod failure;
/// Screenshot galleries.
mod gallery;
/// Replay journal types and their file IO.
mod replay;
/// Frames drawn as images.
mod screenshot;
/// MCP client sessions and the manager shared by the CLI and the proxy server.
mod session;
/// Interactive apps hosted in a terminal that canopyctl owns.
mod term;

use std::{
    env,
    fmt::Display,
    fs,
    io::{self, BufRead, Write},
    path::{Path, PathBuf, absolute},
    process::{self, Stdio, exit, id},
    result,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use canopy::{
    ScriptEnum,
    layout::FrameMode,
    render::{GraphicsCapabilities, ScreenCapture},
};
use canopy_mcp::{
    ApplyFixtureRequest, ApplyFixtureResponse, BootstrapRequest, EvalReport, READY_SOCKET_ENV,
    ScreenSize, ScriptErrorType, ScriptEvalRequest, SuiteConfig, plan_suite,
};
use canopy_term::{ReadySignal, TermHost};
use clap::{Args, Parser, Subcommand};
use ruau_script_api::{ScriptApiQuery, ScriptApiResponse};
use serde::Deserialize;
use serde_json::Value;
use tempfile::TempDir;
use tmcp::{
    ServerCtx, ToolError, ToolResult, mcp_server,
    schema::{CallToolResult, ContentBlock},
    tool_params,
};

use crate::{
    config::LoadedConfig,
    failure::write_failure,
    replay::{ReplayEnvelope, ReplayStep, load_replay, write_replay},
    screenshot::{Screenshot, ScreenshotOptions},
    session::{Session, SessionKind, SessionManager},
    term::{ControlSocket, Read, TermRequest},
};

/// How long an app may take to serve automation, builds included: the wait of
/// the `launch` tool and of a headless start, and the default of
/// `run --ready-timeout`.
const READY_TIMEOUT: Duration = Duration::from_secs(600);

/// How the `screenshot` tool draws a frame. The default screen, 120x40, takes
/// 1560x1120 pixels, near the largest image that an agent reads well.
const TOOL_SCREENSHOT: ScreenshotOptions = ScreenshotOptions {
    font_size: 14.0,
    scale: 1.5,
};

/// What stands before the source of a `screenshot` call, on its first line, so
/// that its lines keep their numbers. The source is the body of a function, so
/// it can return early. The function takes and returns any values, and none, as
/// the top level of a script does.
const TOOL_SOURCE_PREFIX: &str = "(function(...): (...any) ";

/// Top-level CLI arguments.
#[derive(Parser)]
#[command(author, version, about)]
struct Cli {
    /// Run as if started in this directory, which selects its
    /// `.canopyctl.toml`.
    #[arg(short = 'C', global = true, value_name = "DIR")]
    dir: Option<PathBuf>,
    /// Selected subcommand.
    #[command(subcommand)]
    command: Commands,
}

/// Supported `canopyctl` subcommands.
#[derive(Subcommand)]
enum Commands {
    /// Run an interactive app process with live UDS automation enabled.
    Run(RunArgs),
    /// Expose `canopyctl` itself as an MCP server on stdio.
    Mcp,
    /// Execute a Luau smoke suite against an app.
    Smoke(SmokeArgs),
    /// Capture the shots of the gallery scripts as PNG images, and write a
    /// viewer beside them.
    Gallery(GalleryArgs),
    /// Render a calibrated frame saved by the terminal fixture.
    RenderCapture(screenshot::RenderCapture),
    /// Replay a versioned envelope against an explicit live or headless target.
    Replay(ReplayArgs),
    /// Print the MCP bootstrap information of an app.
    Bootstrap(TargetArgs),
    /// List the fixtures that an app registers.
    Fixtures(TargetArgs),
    /// Evaluate one Luau script against an app.
    Eval(EvalArgs),
    /// Discover the checked Luau API of an app.
    Api(ApiArgs),
    /// Press keys in an app hosted with `run --pty`, through its terminal.
    Keys(KeysArgs),
    /// Print the screen of an app hosted with `run --pty`, as its terminal
    /// shows it.
    Screen(ScreenArgs),
    /// Stop an app hosted with `run --pty`.
    Stop(HostArgs),
}

/// Arguments for `canopyctl run`.
#[derive(Args)]
struct RunArgs {
    /// Offer PTY capabilities for glyphs, gutters, or precise (default).
    #[arg(long, requires = "pty", value_parser = parse_frame_mode)]
    frame_mode: Option<FrameMode>,
    /// Optional fixture to apply after the live UDS server is ready.
    #[arg(long)]
    fixture: Option<String>,
    /// Host the app in a terminal of this size, WIDTHxHEIGHT, that canopyctl
    /// owns, instead of the current terminal. `keys`, `screen`, and `stop`
    /// drive it, and the live socket serves scripts.
    #[arg(long, value_parser = parse_screen)]
    pty: Option<ScreenSize>,
    /// With `--pty`, return once the app serves automation, leaving it
    /// running in the background, and print its socket.
    #[arg(long, requires = "pty")]
    detach: bool,
    /// Seconds to wait for a hosted app to serve automation, builds included.
    #[arg(long, default_value_t = READY_TIMEOUT.as_secs())]
    ready_timeout: u64,
    /// The socket a detached host serves at; set by `--detach` itself.
    #[arg(long, hide = true, requires = "pty", conflicts_with = "detach")]
    host_socket: Option<PathBuf>,
    /// Command override passed after `--`.
    #[arg(last = true)]
    command: Vec<String>,
}

/// Arguments for commands that drive an app hosted with `run --pty`.
#[derive(Args)]
struct HostArgs {
    /// The hosted app's live socket, as `run --pty` printed it.
    #[arg(long)]
    socket: PathBuf,
}

/// Arguments for `canopyctl screen`.
#[derive(Args)]
struct ScreenArgs {
    /// Print the terminal's decorated cells as JSON instead of text.
    #[arg(long)]
    borders: bool,
    /// The hosted app's live socket, as `run --pty` printed it.
    #[arg(long)]
    socket: PathBuf,
    /// Wait until the screen shows this text, for a result that arrives
    /// later, such as a worker's.
    #[arg(long)]
    until: Option<String>,
}

/// Arguments for `canopyctl keys`.
#[derive(Args)]
struct KeysArgs {
    /// The hosted app's live socket, as `run --pty` printed it.
    #[arg(long)]
    socket: PathBuf,
    /// Print the screen once the app has drawn the keys.
    #[arg(long)]
    screen: bool,
    /// Wait until the screen shows this text, then print it.
    #[arg(long)]
    until: Option<String>,
    /// Input in order: a key, as a character or a name such as `enter`,
    /// `esc`, `tab`, or `up`, with optional modifiers such as `ctrl+c`; `:`
    /// and text to type as it stands, such as `:/links`; or `paste:` and text
    /// to paste at once, line breaks included.
    keys: Vec<String>,
}

/// The app that a command reads: a live one, or a headless one that the
/// command starts and ends.
#[derive(Args, Default)]
struct TargetArgs {
    /// Use the live app at this socket instead of a headless app.
    #[arg(long, conflicts_with = "command")]
    socket: Option<PathBuf>,
    /// Command override for the headless app, passed after `--`.
    #[arg(last = true)]
    command: Vec<String>,
}

/// Arguments for checked Luau API discovery.
#[derive(Args)]
struct ApiArgs {
    /// List canonical public paths.
    #[arg(long)]
    list: bool,
    /// Show one exact or unambiguous source or item.
    #[arg(long)]
    filter: Option<String>,
    /// The app whose API it shows.
    #[command(flatten)]
    target: TargetArgs,
}

/// Arguments for `canopyctl smoke`.
#[derive(Args)]
struct SmokeArgs {
    /// Headless frame layout (glyphs, gutters, or precise). Defaults to
    /// precise.
    #[arg(long, value_parser = parse_frame_mode, conflicts_with = "socket")]
    frame_mode: Option<FrameMode>,
    /// Optional explicit script paths relative to the suite root.
    scripts: Vec<PathBuf>,
    /// Suite directory, in place of `[smoke].suite`.
    #[arg(long)]
    suite: Option<PathBuf>,
    /// Stop after the first failing script.
    #[arg(long)]
    fail_fast: bool,
    /// Optional per-script timeout override in milliseconds.
    #[arg(long)]
    timeout_ms: Option<u64>,
    /// The app that runs the suite.
    #[command(flatten)]
    target: TargetArgs,
}

/// Arguments for `canopyctl gallery`.
#[derive(Args)]
struct GalleryArgs {
    /// Headless frame layout (glyphs, gutters, or precise). Defaults to
    /// precise.
    #[arg(long, value_parser = parse_frame_mode)]
    frame_mode: Option<FrameMode>,
    /// Scripts to run, relative to the suite. Every script runs by default.
    scripts: Vec<PathBuf>,
    /// Suite directory, in place of `[gallery].suite`.
    #[arg(long)]
    suite: Option<PathBuf>,
    /// Output directory, in place of `[gallery].out`.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Screen sizes as WIDTHxHEIGHT, in place of `[gallery].sizes`.
    #[arg(long = "size", value_parser = parse_screen_label)]
    sizes: Vec<String>,
    /// Per-script timeout in milliseconds.
    #[arg(long)]
    timeout_ms: Option<u64>,
    /// Command override passed after `--`.
    #[arg(last = true)]
    command: Vec<String>,
}

/// Arguments for `canopyctl replay`.
#[derive(Args, Default)]
struct ReplayArgs {
    /// Report and permit each compatibility mismatch before executing sources.
    #[arg(long)]
    allow_mismatch: bool,
    /// Path to a JSON replay journal.
    journal: PathBuf,
    /// Stop after the first failing replay entry.
    #[arg(long)]
    fail_fast: bool,
    /// Replay entries that originally failed.
    #[arg(long)]
    include_failed: bool,
    /// Optional per-entry timeout override in milliseconds.
    #[arg(long)]
    timeout_ms: Option<u64>,
    /// The app that replays the journal.
    #[command(flatten)]
    target: TargetArgs,
}

/// Arguments for `canopyctl eval`.
#[derive(Args)]
struct EvalArgs {
    /// Headless frame layout (glyphs, gutters, or precise). Defaults to
    /// precise.
    #[arg(long, value_parser = parse_frame_mode, conflicts_with = "socket")]
    frame_mode: Option<FrameMode>,
    /// Inline Luau source.
    script: Option<String>,
    /// Path to a Luau source file.
    #[arg(short = 'f', long)]
    file: Option<PathBuf>,
    /// Optional fixture to apply before evaluation.
    #[arg(long)]
    fixture: Option<String>,
    /// Optional evaluation timeout override in milliseconds.
    #[arg(long)]
    timeout_ms: Option<u64>,
    /// Optional headless screen as WIDTHxHEIGHT. A live app keeps its own.
    #[arg(long, value_parser = parse_screen, conflicts_with = "socket")]
    screen: Option<ScreenSize>,
    /// Write a versioned replay envelope containing this evaluation.
    #[arg(long)]
    replay_out: Option<PathBuf>,
    /// The app that evaluates the script.
    #[command(flatten)]
    target: TargetArgs,
}

/// MCP proxy server implementation for `canopyctl mcp`.
#[derive(Clone)]
struct CanopyctlMcpServer {
    /// Shared session manager for tool calls.
    sessions: Arc<SessionManager>,
}

/// Tool params for the `launch` tool.
#[derive(Debug, Clone, PartialEq)]
#[tool_params]
struct LaunchRequest {
    /// Capabilities offered by this test terminal. Defaults to precise.
    frame_mode: Option<FrameMode>,
    /// Command override for the configured `[app].run` command. The
    /// automation socket arguments are appended.
    #[serde(default)]
    command: Vec<String>,
    /// Terminal width in cells, 120 by default.
    width: Option<u32>,
    /// Terminal height in cells, 40 by default.
    height: Option<u32>,
    /// Fixture to apply once the app serves automation.
    fixture: Option<String>,
}

/// Tool params for the `keys` tool.
#[derive(Debug, Clone, PartialEq)]
#[tool_params]
struct KeysRequest {
    /// Input in order. Each entry is a key with optional modifiers, such as
    /// `i`, `enter`, `esc`, `up`, or `ctrl+c`, or `:` and text to type as it
    /// stands, such as `:/links`. A lone `:` presses the colon key. `paste:`
    /// and text pastes the text at once, line breaks included.
    keys: Vec<String>,
    /// Wait until the screen shows this text, for a result that arrives
    /// after the keys, such as a worker's.
    until: Option<String>,
}

/// Tool params for the `screen` tool.
#[derive(Debug, Clone, PartialEq)]
#[tool_params]
struct ScreenRequest {
    /// Wait until the screen shows this text, for a result that arrives
    /// later, such as a worker's.
    until: Option<String>,
}

/// Tool params for the `screenshot` tool.
#[derive(Debug, Clone, Default, PartialEq)]
#[tool_params]
struct ScreenshotRequest {
    /// Luau to run first, such as key presses. Its return value is ignored.
    source: Option<String>,
    /// Fixture to apply before the source.
    fixture: Option<String>,
    /// Screen size of a headless app, 120x40 by default. A live app is drawn
    /// at its own size, and refuses any other.
    screen: Option<ScreenSize>,
    /// Headless frame layout. The default is precise.
    frame_mode: Option<FrameMode>,
    /// Timeout of the source in milliseconds.
    timeout_ms: Option<u64>,
}

impl ScreenshotRequest {
    /// Return the evaluation that runs the source and then captures the frame.
    /// One evaluation does both, because a headless app is new for each.
    fn into_eval(self) -> ScriptEvalRequest {
        let capture = "return canopy.capture()";
        let graphics = Screenshot::new(TOOL_SCREENSHOT)
            .ok()
            .map(|shot| GraphicsCapabilities {
                kitty_placeholders: true,
                cell_pixels: Some(shot.cell_pixels()),
            });
        ScriptEvalRequest {
            fixture: self.fixture,
            screen: self.screen,
            timeout_ms: self.timeout_ms,
            graphics,
            frame_mode: self.frame_mode,
            ..ScriptEvalRequest::new(match self.source {
                Some(source) => format!("{TOOL_SOURCE_PREFIX}{source}\nend)()\n{capture}"),
                None => capture.to_owned(),
            })
        }
    }
}

/// Tool params for the `connect` tool.
#[derive(Debug, Clone, PartialEq)]
#[tool_params]
struct ConnectRequest {
    /// Unix-domain socket path to connect to.
    socket: String,
}

#[mcp_server]
impl CanopyctlMcpServer {
    /// Press `keys` in the launched app's terminal, then return what `read`
    /// asks for.
    async fn drive(&self, keys: &[String], read: Read) -> Result<CallToolResult> {
        let screen = self.sessions.terminal(keys, &read).await?;
        Ok(CallToolResult::new().with_text_content(screen.unwrap_or_default().join("\n")))
    }

    /// Run the work of one tool call. Every tool goes through here.
    ///
    /// The session manager counts as busy until the work ends. The work drops
    /// when the host cancels the call or ends the connection, because it can
    /// hold the session that every later call needs. A dropped call to the
    /// app is cancelled there, and a dropped start or stop of an app kills it.
    async fn run(
        &self,
        context: &ServerCtx,
        work: impl Future<Output = Result<CallToolResult>>,
    ) -> ToolResult<CallToolResult> {
        let _busy = self.sessions.busy();
        let stopped = async {
            tokio::select! {
                () = context.cancelled() => {}
                () = context.connection_closed() => {}
            }
        };
        tokio::select! {
            biased;
            () = stopped => Err(tool_error("request cancelled")),
            result = work => result.map_err(tool_error),
        }
    }

    #[tool]
    /// Connect to a live canopy UDS socket.
    async fn connect(
        &self,
        context: &ServerCtx,
        params: ConnectRequest,
    ) -> ToolResult<CallToolResult> {
        self.run(context, async {
            self.sessions
                .connect_live(Path::new(&params.socket))
                .await?;
            Ok(CallToolResult::new().with_text_content("connected"))
        })
        .await
    }

    #[tool]
    /// Launch the app in a terminal that canopyctl owns, as a person runs it,
    /// and connect to its live automation socket. Script tools then act on the
    /// interactive app; `keys` and `screen` drive and read its terminal.
    /// Returns the screen.
    async fn launch(
        &self,
        context: &ServerCtx,
        params: LaunchRequest,
    ) -> ToolResult<CallToolResult> {
        self.run(context, async {
            let config = self.sessions.config();
            let socket = temp_socket_path(&config.socket_dir())?;
            let command = config.run_command(&params.command, &socket)?;
            let default = ScreenSize::default();
            let size = ScreenSize {
                width: params.width.unwrap_or(default.width),
                height: params.height.unwrap_or(default.height),
            };
            let progress = |line: &str| context.send_progress_update(None, Some(line));
            self.sessions
                .launch(
                    &command,
                    socket,
                    size,
                    params.frame_mode.unwrap_or_default(),
                    READY_TIMEOUT,
                    progress,
                )
                .await?;
            if let Some(fixture) = params.fixture {
                self.sessions
                    .session()
                    .await?
                    .apply_fixture(fixture)
                    .await?;
            }
            self.drive(&[], Read::Now).await
        })
        .await
    }

    #[tool]
    /// Press keys in the launched app's terminal, as a person types them, and
    /// return the screen once the app has drawn them.
    async fn keys(&self, context: &ServerCtx, params: KeysRequest) -> ToolResult<CallToolResult> {
        let read = Read::new(true, params.until);
        self.run(context, self.drive(&params.keys, read)).await
    }

    #[tool(read_only)]
    /// Return the launched app's screen as its terminal shows it, once the
    /// terminal has read the app's latest frame.
    async fn screen(
        &self,
        context: &ServerCtx,
        params: ScreenRequest,
    ) -> ToolResult<CallToolResult> {
        let read = Read::new(true, params.until);
        self.run(context, self.drive(&[], read)).await
    }

    #[tool]
    /// Disconnect the current session and shut down any managed child process,
    /// including an app started with `launch`.
    async fn disconnect(&self, context: &ServerCtx) -> ToolResult<CallToolResult> {
        self.run(context, async {
            self.sessions.disconnect().await?;
            Ok(CallToolResult::new().with_text_content("disconnected"))
        })
        .await
    }

    #[tool]
    /// Evaluate a script on the active session.
    async fn script_eval(
        &self,
        context: &ServerCtx,
        params: ScriptEvalRequest,
    ) -> ToolResult<CallToolResult> {
        self.run(context, async {
            let outcome = self.sessions.session().await?.eval(params).await?;
            Ok(outcome.to_tool_result())
        })
        .await
    }

    #[tool]
    /// Draw the app's current frame as a PNG image, for what its text does not
    /// show, such as colors. A headless app starts new for each call, so
    /// `source` first brings it to the state to draw. Moving cells show at
    /// rest.
    async fn screenshot(
        &self,
        context: &ServerCtx,
        params: ScreenshotRequest,
    ) -> ToolResult<CallToolResult> {
        self.run(context, async {
            let source = params.source.clone();
            let session = self.sessions.session().await?;
            let mut report = session.eval(params.into_eval()).await?;
            // The code around the source moves its columns, and closes what it
            // leaves open. A source that fails the check has not run, and does
            // not run now, so its check alone gives its own diagnostics.
            if let Some(source) = source
                && fails_check(&report)
            {
                let alone = session.eval(ScriptEvalRequest::new(source)).await?;
                if fails_check(&alone) {
                    report.diagnostics = alone.diagnostics;
                }
            }
            drop(session);
            match &report.outcome {
                Ok(frame) => draw_frame(frame),
                Err(_) => Ok(report.to_tool_result()),
            }
        })
        .await
    }

    #[tool]
    /// Return bootstrap information for the active session.
    async fn bootstrap(
        &self,
        context: &ServerCtx,
        request: BootstrapRequest,
    ) -> ToolResult<CallToolResult> {
        self.run(context, async {
            let bootstrap = self.sessions.session().await?.bootstrap(request).await?;
            Ok(CallToolResult::structured(bootstrap)?)
        })
        .await
    }

    #[tool]
    /// Apply a fixture to the active session.
    async fn apply_fixture(
        &self,
        context: &ServerCtx,
        params: ApplyFixtureRequest,
    ) -> ToolResult<CallToolResult> {
        self.run(context, async {
            let applied = params.name;
            self.sessions
                .session()
                .await?
                .apply_fixture(applied.clone())
                .await?;
            Ok(CallToolResult::structured(ApplyFixtureResponse {
                applied,
            })?)
        })
        .await
    }

    #[tool(read_only, output_schema = ScriptApiResponse)]
    /// Return shared API discovery for the active session.
    async fn script_api(
        &self,
        context: &ServerCtx,
        params: ScriptApiQuery,
    ) -> ToolResult<CallToolResult> {
        self.run(context, async {
            self.sessions.session().await?.api(&params).await
        })
        .await
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Some(dir) = &cli.dir {
        env::set_current_dir(dir).with_context(|| format!("enter {}", dir.display()))?;
    }
    let config = LoadedConfig::load()?;

    match cli.command {
        Commands::Run(args) => run_command(config, args).await,
        Commands::Mcp => mcp_command(config).await,
        Commands::Smoke(args) => smoke_command(config, args).await,
        Commands::Gallery(args) => gallery_command(config, args).await,
        Commands::RenderCapture(args) => args.run(),
        Commands::Replay(args) => replay_command(config, args).await,
        Commands::Bootstrap(args) => bootstrap_command(config, &args, &mut io::stdout()).await,
        Commands::Fixtures(args) => fixtures_command(config, &args, &mut io::stdout()).await,
        Commands::Eval(args) => eval_command(config, args).await,
        Commands::Api(args) => api_command(config, args, &mut io::stdout()).await,
        Commands::Keys(args) => keys_command(args).await,
        Commands::Screen(args) => screen_command(args).await,
        Commands::Stop(args) => stop_command(args).await,
    }
}

/// Execute `canopyctl run`.
async fn run_command(config: LoadedConfig, args: RunArgs) -> Result<()> {
    if let Some(size) = args.pty {
        return if args.detach {
            detach_host(&config, &args, size).await
        } else {
            host_command(&config, args, size).await
        };
    }
    let socket_path = temp_socket_path(&config.socket_dir())?;
    let mut command = config
        .run_command(&args.command, &socket_path)?
        .to_command();
    // Only a fixture waits for the app to serve automation.
    let ready = match &args.fixture {
        Some(_) => {
            let ready = ReadySignal::bind(socket_path.with_extension("ready"))?;
            command.env(READY_SOCKET_ENV, ready.path());
            Some(ready)
        }
        None => None,
    };
    command.stdin(Stdio::inherit());
    command.stdout(Stdio::inherit());
    command.stderr(Stdio::inherit());

    eprintln!("{}", socket_path.display());
    let mut child = command.spawn().context("spawn interactive app")?;

    if let (Some(fixture), Some(ready)) = (args.fixture, ready) {
        // The app signals once its socket accepts connections.
        tokio::select! {
            ready = ready.wait(Duration::from_secs(args.ready_timeout)) => ready?,
            status = child.wait() => bail!("the app exited before serving automation ({})", status?),
        }
        let mut session = Session::connect_live(&socket_path).await?;
        session.apply_fixture(fixture).await?;
    }

    let status = child.wait().await.context("wait for interactive app")?;
    // An app that a signal ends has no code to pass on.
    let Some(code) = status.code() else {
        bail!("the app ended by {status}");
    };
    exit(code)
}

/// Host the app in a terminal that canopyctl owns and serve its control
/// socket until the app exits or a request stops it.
async fn host_command(config: &LoadedConfig, args: RunArgs, size: ScreenSize) -> Result<()> {
    let detached = args.host_socket.is_some();
    let socket = match args.host_socket {
        Some(socket) => socket,
        None => temp_socket_path(&config.socket_dir())?,
    };
    let command = config.run_command(&args.command, &socket)?;
    let host = TermHost::launch(
        command
            .to_term_command()
            .frame_mode(args.frame_mode.unwrap_or_default()),
        socket.clone(),
        size,
        Duration::from_secs(args.ready_timeout),
        |_| {},
    )
    .await?;
    let control = match open_host(&host, args.fixture).await {
        Ok(control) => control,
        Err(error) => {
            // Only a stop removes the app's socket.
            drop(host.stop().await);
            return Err(error);
        }
    };
    term::serve_control(host, control).await?;
    // A detached host logs only what fails, so a clean exit leaves no log.
    if detached {
        drop(fs::remove_file(term::log_path(&socket)));
    }
    Ok(())
}

/// Apply `fixture` to a hosted app, bind its control socket, and print the
/// app's socket.
async fn open_host(host: &TermHost, fixture: Option<String>) -> Result<ControlSocket> {
    if let Some(fixture) = fixture {
        Session::share_live(host.client())
            .apply_fixture(fixture)
            .await?;
    }
    let control = ControlSocket::bind(host.socket())?;
    // The socket is the readiness signal a detached launcher reads.
    let mut stdout = io::stdout();
    writeln!(stdout, "{}", host.socket().display())?;
    stdout.flush()?;
    Ok(control)
}

/// Start a host in the background, wait until it serves its control socket,
/// and print the app's live socket.
async fn detach_host(config: &LoadedConfig, args: &RunArgs, size: ScreenSize) -> Result<()> {
    use std::os::unix::process::CommandExt as _;

    let socket = temp_socket_path(&config.socket_dir())?;
    let log = term::log_path(&socket);
    let mut command = process::Command::new(env::current_exe()?);
    command
        .arg("run")
        .arg("--pty")
        .arg(format!("{}x{}", size.width, size.height))
        .arg("--ready-timeout")
        .arg(args.ready_timeout.to_string())
        .arg("--host-socket")
        .arg(&socket);
    if let Some(mode) = args.frame_mode {
        command.arg("--frame-mode").arg(mode.name());
    }
    if let Some(fixture) = &args.fixture {
        command.arg("--fixture").arg(fixture);
    }
    if !args.command.is_empty() {
        command.arg("--").args(&args.command);
    }
    // The host outlives this process and its terminal, and logs what fails.
    let output = fs::File::create(&log).with_context(|| format!("create {}", log.display()))?;
    command
        .current_dir(&config.config_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(output)
        .process_group(0);
    let mut child = command.spawn().context("spawn the terminal host")?;
    // The host prints its socket once it serves control requests, and a host
    // that fails exits, which ends the read. Its own ready timeout bounds both.
    let stdout = child.stdout.take().context("the host's output")?;
    let mut ready = String::new();
    io::BufReader::new(stdout).read_line(&mut ready)?;
    if ready.trim().is_empty() {
        let status = child.wait()?;
        let reason = fs::read_to_string(&log).unwrap_or_default();
        drop(fs::remove_file(&log));
        bail!(
            "the terminal host exited ({status}):\n{}",
            reason.trim_end()
        );
    }
    println!("{}", ready.trim());
    Ok(())
}

/// Execute `canopyctl keys`.
async fn keys_command(args: KeysArgs) -> Result<()> {
    let response = term::send(
        &args.socket,
        &TermRequest::Drive {
            keys: args.keys,
            read: Read::new(args.screen, args.until),
        },
    )
    .await?;
    if let Some(screen) = response.screen {
        println!("{}", screen.join("\n"));
    }
    Ok(())
}

/// Execute `canopyctl screen`.
async fn screen_command(args: ScreenArgs) -> Result<()> {
    if args.borders {
        let response =
            term::send(&args.socket, &TermRequest::Borders { until: args.until }).await?;
        let cells = response
            .borders
            .context("the terminal host does not support border inspection")?;
        println!("{}", serde_json::to_string(&cells)?);
        return Ok(());
    }
    let response = term::send(
        &args.socket,
        &TermRequest::Drive {
            keys: Vec::new(),
            read: Read::new(true, args.until),
        },
    )
    .await?;
    println!("{}", response.screen.unwrap_or_default().join("\n"));
    Ok(())
}

/// Execute `canopyctl stop`.
async fn stop_command(args: HostArgs) -> Result<()> {
    term::send(&args.socket, &TermRequest::Stop).await?;
    Ok(())
}

/// Connect to the live app of `target`, or start its headless app.
async fn connect_or_spawn(config: &LoadedConfig, target: &TargetArgs) -> Result<Session> {
    match &target.socket {
        Some(socket) => Session::connect_live(socket).await,
        None => Session::spawn_headless(&config.headless_command(&target.command)?).await,
    }
}

/// Return the directory that an option of the command line names, or
/// `configured` without one. As in any command line, a relative path is
/// relative to the current directory, and not to the directory of the config.
fn named_dir(named: Option<&Path>, configured: PathBuf) -> Result<PathBuf> {
    match named {
        Some(dir) => absolute(dir).with_context(|| format!("resolve {}", dir.display())),
        None => Ok(configured),
    }
}

/// Execute `canopyctl smoke`.
async fn smoke_command(config: LoadedConfig, args: SmokeArgs) -> Result<()> {
    let session = connect_or_spawn(&config, &args.target).await?;
    let suite_dir = named_dir(args.suite.as_deref(), config.smoke_suite_dir())?;
    let mut suite = SuiteConfig::new(&suite_dir);
    suite.scripts = args.scripts;
    suite.frame_mode = args.frame_mode;
    suite.timeout_ms = config.smoke_timeout_ms(args.timeout_ms);
    suite.fail_fast = config.smoke_fail_fast(args.fail_fast);

    smoke_scripts(&session, &suite, &mut io::stdout()).await
}

/// Run resolved smoke scripts through one connected session, and write the
/// result of each to `output`. A script that cannot run, such as one whose
/// fixture a live app refuses, ends the suite with an error that names it.
async fn smoke_scripts(
    session: &Session,
    suite: &SuiteConfig,
    output: &mut impl Write,
) -> Result<()> {
    let mut failed = 0usize;
    for script in plan_suite(suite)? {
        let fixture = script.request.fixture.clone();
        let test_name = smoke_test_name(&suite.suite_dir, &script.path, fixture.as_deref());
        let fixture = fixture.unwrap_or_else(|| "-".to_owned());
        let started = Instant::now();
        let outcome = session
            .eval(script.request)
            .await
            .with_context(|| format!("run fixture={fixture} test={test_name}"))?;
        let elapsed = started.elapsed().as_millis();
        if outcome.success() {
            writeln!(
                output,
                "PASS fixture={fixture} test={test_name} ({elapsed}ms)"
            )?;
        } else {
            failed += 1;
            writeln!(
                output,
                "FAIL fixture={fixture} test={test_name} ({elapsed}ms)"
            )?;
            write_failure(output, &outcome)?;
            if suite.fail_fast {
                break;
            }
        }
    }

    if failed > 0 {
        bail!("{failed} smoke script(s) failed");
    }
    Ok(())
}

/// Execute `canopyctl gallery`.
async fn gallery_command(config: LoadedConfig, args: GalleryArgs) -> Result<()> {
    let mut settings = config.gallery();
    settings.suite = named_dir(args.suite.as_deref(), settings.suite)?;
    settings.out = named_dir(args.out.as_deref(), settings.out)?;
    if !args.sizes.is_empty() {
        settings.sizes = args.sizes;
    }
    settings.timeout_ms = args.timeout_ms.or(settings.timeout_ms);
    settings.frame_mode = args.frame_mode;
    let fixture = gallery_fixture(&config).await?;
    let command = config.gallery_command(&args.command, fixture.as_ref().map(TempDir::path))?;
    let session = Session::spawn_headless(&command).await?;
    let result = gallery::run(&session, &settings, args.scripts).await;
    // The app goes before its fixture does.
    drop(session);
    drop(fixture);
    result
}

/// Build the fixture of a gallery run with `[gallery].setup`, in a new
/// temporary directory that goes when the returned value drops. Return none
/// when the config names no setup.
async fn gallery_fixture(config: &LoadedConfig) -> Result<Option<TempDir>> {
    let directory = tempfile::Builder::new()
        .prefix("canopyctl-gallery-")
        .tempdir()
        .context("create the gallery fixture directory")?;
    let Some(setup) = config.gallery_setup(directory.path()) else {
        return Ok(None);
    };
    let setup = setup?;
    let status = setup
        .to_command()
        .status()
        .await
        .with_context(|| format!("run the gallery setup: {setup}"))?;
    if !status.success() {
        bail!("the gallery setup failed ({status}): {setup}");
    }
    Ok(Some(directory))
}

/// Parse a frame mode with the same names as the script API.
fn parse_frame_mode(text: &str) -> result::Result<FrameMode, String> {
    FrameMode::from_name(text).ok_or_else(|| "expected glyphs, gutters, or precise".to_owned())
}

/// Validate a screen size and keep its text.
fn parse_screen_label(text: &str) -> result::Result<String, String> {
    parse_screen(text).map(|_| text.to_owned())
}

/// Parse and validate one CLI screen before an app is spawned.
fn parse_screen(text: &str) -> result::Result<ScreenSize, String> {
    let (width, height) = text
        .split_once('x')
        .ok_or_else(|| "screen must be WIDTHxHEIGHT".to_owned())?;
    let screen = ScreenSize {
        width: width.parse().map_err(|_| "invalid screen width")?,
        height: height.parse().map_err(|_| "invalid screen height")?,
    };
    screen.validate().map_err(|error| error.to_string())?;
    Ok(screen)
}

/// Execute `canopyctl replay` after parsing all sources and assumptions.
async fn replay_command(config: LoadedConfig, args: ReplayArgs) -> Result<()> {
    let envelope = load_replay(&args.journal)?;
    let session = connect_or_spawn(&config, &args.target).await?;
    let result = replay_file(&session, envelope, &args).await;
    session.shutdown().await;
    result
}

/// Validate compatibility before applying fixtures or running any replay step.
async fn replay_file(session: &Session, envelope: ReplayEnvelope, args: &ReplayArgs) -> Result<()> {
    envelope.validate()?;
    let requested = (session.kind() == SessionKind::Headless).then_some(envelope.screen);
    let target = session
        .bootstrap(BootstrapRequest { screen: requested })
        .await?;
    target
        .metadata
        .screen
        .context("target bootstrap has no screen")?
        .validate()?;
    if let Some(name) = &envelope.fixture
        && !target.fixtures.iter().any(|fixture| fixture.name == *name)
    {
        bail!("replay fixture {name:?} is not implemented by the target");
    }
    let differences = envelope.mismatches(&target.metadata)?;
    if !differences.is_empty() && !args.allow_mismatch {
        bail!("replay compatibility mismatch:\n{}", differences.join("\n"));
    }
    for difference in differences {
        eprintln!("OVERRIDE {difference}");
    }
    let frame_mode = requested.and(envelope.frame_mode);
    replay_entries(
        session,
        envelope.steps,
        envelope.fixture,
        requested,
        frame_mode,
        args,
    )
    .await
}

/// Execute selected steps and compare both successful and failed expectations.
/// Each headless step starts from `fixture`. The steps of a live session share
/// its state, so only the first that runs applies the fixture.
async fn replay_entries(
    session: &Session,
    steps: Vec<ReplayStep>,
    mut fixture: Option<String>,
    screen: Option<ScreenSize>,
    frame_mode: Option<FrameMode>,
    args: &ReplayArgs,
) -> Result<()> {
    let mut failed = 0usize;
    let mut skipped = 0usize;
    for (index, step) in steps.into_iter().enumerate() {
        let replay_id = index + 1;
        if !step.expect.success && !args.include_failed {
            skipped += 1;
            println!(
                "SKIP replay#{replay_id} (recorded failure; select --include-failed to execute)"
            );
            continue;
        }
        let step_fixture = match session.kind() {
            SessionKind::Headless => fixture.clone(),
            SessionKind::Live => fixture.take(),
        };
        let outcome = session
            .eval(ScriptEvalRequest {
                fixture: step_fixture,
                timeout_ms: args.timeout_ms,
                screen,
                frame_mode,
                ..ScriptEvalRequest::new(step.source)
            })
            .await?;
        if outcome.success() == step.expect.success {
            println!(
                "PASS replay#{replay_id} expected_success={}",
                step.expect.success
            );
        } else {
            failed += 1;
            println!(
                "FAIL replay#{replay_id} expected_success={} actual_success={}",
                step.expect.success,
                outcome.success()
            );
            write_failure(&mut io::stdout(), &outcome)?;
            if args.fail_fast {
                break;
            }
        }
    }
    if failed > 0 {
        bail!("{failed} replay entries failed; {skipped} skipped");
    }
    Ok(())
}

/// Execute `canopyctl bootstrap`, and write its result to `output`.
async fn bootstrap_command(
    config: LoadedConfig,
    target: &TargetArgs,
    output: &mut impl Write,
) -> Result<()> {
    let session = connect_or_spawn(&config, target).await?;
    let bootstrap = session.bootstrap(BootstrapRequest::default()).await?;
    writeln!(output, "{}", serde_json::to_string_pretty(&bootstrap)?)?;
    Ok(())
}

/// Format a smoke script path relative to the suite root and its fixture
/// directory.
fn smoke_test_name(suite_dir: &Path, script_path: &Path, fixture: Option<&str>) -> String {
    let relative = script_path.strip_prefix(suite_dir).unwrap_or(script_path);
    fixture
        .and_then(|fixture| relative.strip_prefix(fixture).ok())
        .unwrap_or(relative)
        .display()
        .to_string()
}

/// Execute `canopyctl fixtures`, and write one line for each to `output`.
async fn fixtures_command(
    config: LoadedConfig,
    target: &TargetArgs,
    output: &mut impl Write,
) -> Result<()> {
    let session = connect_or_spawn(&config, target).await?;
    let bootstrap = session.bootstrap(BootstrapRequest::default()).await?;
    for fixture in bootstrap.fixtures {
        writeln!(output, "{}\t{}", fixture.name, fixture.description)?;
    }
    Ok(())
}

/// Execute `canopyctl eval`.
async fn eval_command(config: LoadedConfig, args: EvalArgs) -> Result<()> {
    let script = read_eval_script(args.file.as_deref(), args.script.as_deref())?;
    let session = connect_or_spawn(&config, &args.target).await?;
    let outcome = session
        .eval(ScriptEvalRequest {
            fixture: args.fixture.clone(),
            timeout_ms: args.timeout_ms,
            screen: args.screen,
            frame_mode: args.frame_mode,
            ..ScriptEvalRequest::new(script.clone())
        })
        .await?;
    write_eval_output(
        &outcome,
        script,
        args.replay_out.as_deref(),
        args.fixture,
        args.frame_mode,
        &mut io::stdout().lock(),
    )?;
    if !outcome.success() {
        exit(1);
    }
    Ok(())
}

/// Write evaluation output and its optional journal before exit status
/// handling.
fn write_eval_output(
    outcome: &EvalReport,
    script: String,
    replay_out: Option<&Path>,
    fixture: Option<String>,
    frame_mode: Option<FrameMode>,
    output: &mut impl Write,
) -> Result<()> {
    serde_json::to_writer_pretty(&mut *output, outcome)?;
    writeln!(output)?;
    if let Some(path) = replay_out {
        write_replay(
            path,
            &ReplayEnvelope::record(script, fixture, frame_mode, outcome)?,
        )?;
    }
    Ok(())
}

/// Execute `canopyctl api`, and write its answer to `output`.
async fn api_command(config: LoadedConfig, args: ApiArgs, output: &mut impl Write) -> Result<()> {
    let session = connect_or_spawn(&config, &args.target).await?;
    let result = session
        .api(&ScriptApiQuery {
            list: args.list,
            filter: args.filter,
        })
        .await?;
    if result.is_error() {
        bail!(
            "{}",
            result
                .error_message()
                .unwrap_or_else(|| "script_api failed".to_owned())
        );
    }
    write!(
        output,
        "{}",
        result
            .text()
            .ok_or_else(|| anyhow::anyhow!("script_api returned no text"))?
    )?;
    Ok(())
}

/// Execute `canopyctl mcp`.
async fn mcp_command(config: LoadedConfig) -> Result<()> {
    let sessions = Arc::new(SessionManager::new(config.clone()));
    let idle_timeout = config.idle_shutdown_after();
    // An idle server releases its app but keeps serving its client.
    tokio::spawn(sessions.clone().watch_idle(idle_timeout));

    let server_sessions = sessions.clone();
    let served = tmcp::Server::new(move || CanopyctlMcpServer {
        sessions: server_sessions.clone(),
    })
    .serve_stdio()
    .await;
    sessions.disconnect().await?;
    Ok(served?)
}

/// Build a unique temporary Unix-domain socket path in `dir`, and create
/// `dir`.
fn temp_socket_path(dir: &Path) -> Result<PathBuf> {
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system clock before unix epoch")?
        .as_millis();
    Ok(dir.join(format!("cctl-{}-{stamp}.sock", id())))
}

/// Read an eval script from either a file or an inline string.
fn read_eval_script(file: Option<&Path>, inline: Option<&str>) -> Result<String> {
    match (file, inline) {
        (Some(file), None) => {
            fs::read_to_string(file).with_context(|| format!("read {}", file.display()))
        }
        (None, Some(inline)) => Ok(inline.to_string()),
        _ => bail!("pass exactly one of -f/--file or an inline SCRIPT"),
    }
}

/// Convert an error into a tmcp tool error, which names every cause.
fn tool_error(error: impl Display) -> ToolError {
    // The alternate form of an anyhow error holds the causes that its plain
    // form leaves out.
    ToolError::new(format!("{error:#}"))
}

/// Draw a frame from `canopy.capture()` as a PNG image. A line of text gives
/// its size, and the characters that show as boxes.
fn draw_frame(frame: &Value) -> Result<CallToolResult> {
    let capture = ScreenCapture::deserialize(frame).context("read the captured frame")?;
    let png = Screenshot::new(TOOL_SCREENSHOT)?.png(&capture)?;
    let mut text = format!(
        "{}x{} cells, {}x{} pixels",
        capture.width, capture.height, png.width, png.height
    );
    if !png.missing.is_empty() {
        let missing: String = png.missing.iter().collect();
        text.push_str("; the screenshot font lacks ");
        text.push_str(&missing);
    }
    Ok(CallToolResult::new()
        .with_content(ContentBlock::image(STANDARD.encode(&png.data), "image/png"))
        .with_text_content(text))
}

/// Return whether the type check refused a script, which then never ran.
fn fails_check(report: &EvalReport) -> bool {
    report
        .error()
        .is_some_and(|error| error.error_type == ScriptErrorType::Typecheck)
}

#[cfg(test)]
mod tests {
    use std::{
        panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc,
        },
        thread,
    };

    use async_trait::async_trait;
    use canopy::{
        Canopy, CanopyBuilder, geom::Size, runtime::TurnInput, script::Fixture, testing::contracts,
    };
    use canopy_mcp::{
        AppMetadata, BootstrapResponse, ExecutionMode, READY_LINE, ResetPolicy, serve_uds,
    };
    use futures::{StreamExt, executor};
    use tmcp::{
        Arguments, Client, ClientCtx, ClientHandler,
        schema::{ClientRequest, ServerNotification, ToolResultMode},
    };
    use tokio::{
        io::{AsyncWriteExt as _, duplex, split},
        net::{UnixListener, UnixStream},
        runtime::Builder,
        sync::{Mutex, mpsc as async_mpsc, oneshot},
        task::{self, JoinHandle},
        time::{sleep, timeout},
    };

    #[test]
    fn a_socket_path_is_new_and_in_the_socket_directory() -> Result<()> {
        let project = tempfile::tempdir()?;
        let dir = project.path().join("scratch/sockets");
        let socket = temp_socket_path(&dir)?;
        assert!(dir.is_dir());
        assert_eq!(socket.parent(), Some(dir.as_path()));
        assert!(!socket.exists());
        let name = socket.file_name().expect("a socket file name");
        assert!(name.to_string_lossy().starts_with("cctl-"), "{name:?}");
        Ok(())
    }

    /// Return the arguments that run the shell script `script` as the app.
    fn run_args(script: &str, fixture: Option<&str>) -> RunArgs {
        RunArgs {
            frame_mode: None,
            fixture: fixture.map(str::to_owned),
            pty: None,
            detach: false,
            ready_timeout: BOUND.as_secs(),
            host_socket: None,
            command: ["sh", "-c", script].map(str::to_owned).to_vec(),
        }
    }

    /// Serve live automation for the app of `config`, which serves none
    /// itself, once its launch waits for that. Return the app's socket and the
    /// serving task.
    async fn serve_for_app(config: &LoadedConfig) -> Result<(PathBuf, JoinHandle<()>)> {
        let sockets = config.socket_dir();
        let ready = timeout(BOUND, async {
            loop {
                let mut paths = fs::read_dir(&sockets)
                    .into_iter()
                    .flatten()
                    .filter_map(|entry| Some(entry.ok()?.path()));
                if let Some(ready) =
                    paths.find(|path| path.extension().is_some_and(|name| name == "ready"))
                {
                    break ready;
                }
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .context("a launch waits for its app")?;
        let socket = ready.with_extension("sock");
        let server = serve_peer(UnixListener::bind(&socket)?, Peer::default());
        UnixStream::connect(&ready)
            .await?
            .write_all(READY_LINE.as_bytes())
            .await?;
        Ok((socket, server))
    }

    #[tokio::test]
    async fn regression_a_host_whose_fixture_fails_leaves_no_socket() -> Result<()> {
        let project = tempfile::tempdir()?;
        let config = LoadedConfig::from_toml("", project.path());
        let args = run_args("exec cat", Some("bad"));
        let (hosted, served) = tokio::join!(
            host_command(&config, args, ScreenSize::default()),
            serve_for_app(&config)
        );
        let (socket, server) = served?;
        let error = hosted.expect_err("the app refuses the fixture");
        assert!(error.to_string().contains("fixture rejected"), "{error}");
        assert!(!socket.exists(), "the host removes the socket of its app");
        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn regression_a_run_that_a_signal_ends_fails() -> Result<()> {
        let project = tempfile::tempdir()?;
        let config = LoadedConfig::from_toml("", project.path());
        let error = run_command(config, run_args("kill -KILL $$", None))
            .await
            .expect_err("the app has no status of its own");
        assert!(error.to_string().contains("signal: 9"), "{error}");
        Ok(())
    }

    #[tokio::test]
    async fn a_gallery_fixture_lives_for_its_run() -> Result<()> {
        let project = tempfile::tempdir()?;
        let config = LoadedConfig::from_toml(
            r#"
            [gallery]
            setup = ["sh", "-c", "touch \"$1/made\"", "setup"]
            "#,
            project.path(),
        );
        let fixture = gallery_fixture(&config)
            .await?
            .expect("the setup builds a fixture");
        let path = fixture.path().to_path_buf();
        assert!(
            path.join("made").is_file(),
            "the setup ran in the directory"
        );
        drop(fixture);
        assert!(!path.exists(), "the directory goes after the run");

        let failing = LoadedConfig::from_toml("[gallery]\nsetup = [\"false\"]\n", project.path());
        assert!(gallery_fixture(&failing).await.is_err());
        let none = LoadedConfig::from_toml("", project.path());
        assert!(gallery_fixture(&none).await?.is_none());
        Ok(())
    }

    use super::*;
    use crate::{
        replay::ReplayExpectation,
        session::tests::{
            Peer, factory_session, manager_with_session, peer_session, request, serve_peer,
        },
    };

    #[test]
    fn regression_a_host_socket_needs_a_terminal() {
        assert!(Cli::try_parse_from(["canopyctl", "run", "--host-socket", "app.sock"]).is_err());
        assert!(
            Cli::try_parse_from([
                "canopyctl",
                "run",
                "--pty",
                "80x24",
                "--host-socket",
                "app.sock"
            ])
            .is_ok()
        );
        // A detached launch picks its own host socket.
        assert!(
            Cli::try_parse_from([
                "canopyctl",
                "run",
                "--pty",
                "80x24",
                "--detach",
                "--host-socket",
                "app.sock"
            ])
            .is_err()
        );
    }

    /// The context of a call that no host cancels.
    fn context() -> ServerCtx {
        ServerCtx::notification_only(async_mpsc::channel(1).0)
    }

    #[tokio::test]
    async fn a_proxy_tool_call_holds_the_busy_guard() -> Result<()> {
        let (session, calls, peer) = peer_session().await?;
        let sessions = manager_with_session(session).await?;
        let proxy = CanopyctlMcpServer {
            sessions: sessions.clone(),
        };
        assert!(!sessions.is_busy());
        let call =
            tokio::spawn(async move { proxy.script_eval(&context(), request("block")).await });
        // The peer holds the call, so it stays in flight.
        while !calls.lock().await.iter().any(|source| source == "block") {
            task::yield_now().await;
        }
        assert!(sessions.is_busy());
        call.abort();
        assert!(call.await.unwrap_err().is_cancelled());
        assert!(!sessions.is_busy());
        peer.abort();
        Ok(())
    }

    /// Bounds a step that ends on a signal, so a regression fails instead of
    /// hanging.
    const BOUND: Duration = Duration::from_secs(10);

    /// Passes on the progress messages that a host receives.
    struct ProgressLog(async_mpsc::UnboundedSender<String>);

    #[async_trait]
    impl ClientHandler for ProgressLog {
        async fn notification(
            &self,
            _context: &ClientCtx,
            notification: ServerNotification,
        ) -> tmcp::Result<()> {
            if let ServerNotification::Progress {
                message: Some(message),
                ..
            } = notification
            {
                self.0.send(message).expect("the test reads the progress");
            }
            Ok(())
        }
    }

    /// Serve the proxy for `sessions` to an MCP host in memory. Return the
    /// host, its progress messages, and the serving task.
    async fn connect_host(
        sessions: Arc<SessionManager>,
    ) -> Result<(
        Client<ProgressLog>,
        async_mpsc::UnboundedReceiver<String>,
        JoinHandle<tmcp::Result<()>>,
    )> {
        let (host_stream, proxy_stream) = duplex(65536);
        let (reader, writer) = split(proxy_stream);
        let proxy = tmcp::Server::new(move || CanopyctlMcpServer {
            sessions: sessions.clone(),
        });
        let serving = tokio::spawn(proxy.serve_stream(reader, writer));
        let (progress, messages) = async_mpsc::unbounded_channel();
        let mut host = Client::new("host", "1").with_handler(ProgressLog(progress));
        let (reader, writer) = split(host_stream);
        host.connect_stream(reader, writer).await?;
        Ok((host, messages, serving))
    }

    /// Build a request that calls `tool` with `params`.
    fn tool_request(tool: &str, params: impl serde::Serialize) -> Result<ClientRequest> {
        let arguments = Arguments::from_struct(params)?;
        Ok(ClientRequest::call_tool(tool, Some(arguments)))
    }

    /// Wait until the peer has recorded `call`.
    async fn peer_call(calls: &Mutex<Vec<String>>, call: &str) -> Result<()> {
        timeout(BOUND, async {
            while !calls.lock().await.iter().any(|seen| seen == call) {
                task::yield_now().await;
            }
        })
        .await
        .with_context(|| format!("the peer saw no {call:?}"))
    }

    #[tokio::test]
    async fn regression_a_failed_tool_call_names_its_cause() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let sessions = SessionManager::new(LoadedConfig::from_toml("", directory.path()));
        let (host, _messages, serving) = connect_host(Arc::new(sessions)).await?;
        let params = serde_json::json!({ "socket": directory.path().join("gone.sock") });
        let result = timeout(BOUND, host.call_tool("connect", params)).await??;
        let error = result.error_message().context("no app is there")?;
        assert!(error.contains("gone.sock: No such file"), "{error}");
        serving.abort();
        Ok(())
    }

    #[tokio::test]
    async fn regression_a_cancelled_script_stops_in_the_app_and_frees_the_session() -> Result<()> {
        for (tool, source) in [
            ("script_eval", "block".to_owned()),
            ("screenshot", after("block").into_eval().source),
        ] {
            let (session, calls, peer) = peer_session().await?;
            let sessions = manager_with_session(session).await?;
            let (host, _messages, serving) = connect_host(sessions).await?;
            let params = serde_json::json!({ "source": "block" });
            let running = host
                .request::<CallToolResult>(tool_request(tool, params)?, None)
                .await?;
            peer_call(&calls, &source).await?;
            drop(running);
            peer_call(&calls, "cancelled").await?;
            let next = timeout(BOUND, host.call_tool("script_eval", request("success"))).await??;
            assert!(!next.is_error(), "{next:?}");
            serving.abort();
            peer.abort();
        }
        Ok(())
    }

    #[tokio::test]
    async fn regression_a_script_stops_when_its_host_disconnects() -> Result<()> {
        let (session, calls, peer) = peer_session().await?;
        let sessions = manager_with_session(session).await?;
        let (mut host, _messages, serving) = connect_host(sessions.clone()).await?;
        let running = host
            .request::<CallToolResult>(tool_request("script_eval", request("block"))?, None)
            .await?;
        peer_call(&calls, "block").await?;
        host.disconnect().await;
        assert!(running.await.is_err());
        peer_call(&calls, "cancelled").await?;
        timeout(BOUND, serving).await???;
        assert!(!sessions.is_busy());
        peer.abort();
        Ok(())
    }

    /// An app that builds for as long as the test likes, and never serves.
    struct BuildingApp {
        /// Holds the pipes, and the sockets of the launch.
        project: TempDir,
        /// The next lines of the build.
        lines: fs::File,
        /// Resolves once the app runs.
        started: oneshot::Receiver<()>,
        /// Resolves once the app and its children have ended.
        ended: oneshot::Receiver<()>,
    }

    impl BuildingApp {
        /// Prepare an app that is not started yet.
        fn new() -> Result<Self> {
            let project = tempfile::tempdir()?;
            let alive = project.path().join("alive");
            let lines = project.path().join("lines");
            let made = process::Command::new("mkfifo")
                .args([&alive, &lines])
                .status()?;
            assert!(made.success());
            let (started_tx, started) = oneshot::channel();
            let (ended_tx, ended) = oneshot::channel();
            // The app and its children hold this pipe open while they live.
            thread::spawn(move || {
                let app = fs::File::open(&alive).expect("the app opens the pipe");
                started_tx.send(()).ok();
                io::copy(&mut &app, &mut io::sink()).expect("the pipe ends");
                ended_tx.send(()).ok();
            });
            Ok(Self {
                // A pipe that is open at both ends keeps no open waiting.
                lines: fs::OpenOptions::new().read(true).write(true).open(&lines)?,
                project,
                started,
                ended,
            })
        }

        /// Return a manager for the app, and the arguments that launch it.
        fn launch(&self) -> (Arc<SessionManager>, serde_json::Value) {
            let config = LoadedConfig::from_toml("", self.project.path());
            let script = "exec 3>alive; cat lines";
            (
                Arc::new(SessionManager::new(config)),
                serde_json::json!({ "command": ["sh", "-c", script] }),
            )
        }
    }

    #[tokio::test]
    async fn regression_a_cancelled_launch_ends_its_app() -> Result<()> {
        let mut app = BuildingApp::new()?;
        let (sessions, launch) = app.launch();
        let (host, _messages, serving) = connect_host(sessions.clone()).await?;
        let launching = host
            .request::<CallToolResult>(tool_request("launch", launch)?, None)
            .await?;
        timeout(BOUND, &mut app.started).await??;
        drop(launching);
        timeout(BOUND, &mut app.ended).await??;
        // The manager holds no app, and takes the next call.
        let next = timeout(BOUND, host.call_tool("screen", serde_json::json!({}))).await??;
        let error = next.error_message().context("no app is hosted")?;
        assert!(error.contains("no app is hosted"), "{error}");
        assert!(!sessions.is_busy());
        serving.abort();
        Ok(())
    }

    #[tokio::test]
    async fn regression_a_launch_reports_the_lines_of_a_build() -> Result<()> {
        let mut app = BuildingApp::new()?;
        let (sessions, launch) = app.launch();
        let (host, mut messages, serving) = connect_host(sessions).await?;
        let launching = host
            .call_tool("launch", launch)
            .with_progress_token("launch")
            .into_future();
        let reported = async {
            for line in ["Compiling one", "Compiling two"] {
                app.lines.write_all(format!("{line}\n\n").as_bytes())?;
                let message = timeout(BOUND, messages.recv()).await?;
                assert_eq!(message.as_deref(), Some(line));
            }
            anyhow::Ok(())
        };
        tokio::select! {
            result = launching => panic!("the app never serves: {result:?}"),
            reported = reported => reported?,
        }
        timeout(BOUND, &mut app.ended).await??;
        serving.abort();
        Ok(())
    }

    /// Serve `canopy` at a live socket, and take its turns until `client` ends.
    /// The client runs on a thread of its own, as another process would.
    fn serve_live(
        canopy: &mut Canopy,
        client: impl AsyncFnOnce(PathBuf) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        canopy.turn(TurnInput::Prepare)?;
        let automation = canopy.automation_handle();
        let mut events = canopy.take_event_receiver().expect("test owns events");
        let directory = tempfile::tempdir()?;
        let socket = directory.path().join("live.sock");
        let listener = serve_uds(
            &socket,
            automation.clone(),
            AppMetadata {
                app: "canopyctl-test".into(),
                reset: ResetPolicy::External,
            },
        )?;
        let (done_tx, done_rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(|| -> Result<()> {
                Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(client(socket))
            }));
            done_tx.send(result).expect("test observer connected");
            automation
                .submit(Box::new(|_| {}))
                .expect("wake test observer");
        });
        let result = loop {
            if let Ok(result) = done_rx.try_recv() {
                break result;
            }
            executor::block_on(events.next()).expect("live MCP wakes the UI");
            canopy.turn(TurnInput::Wake)?;
        };
        worker.join().expect("live client exits");
        listener.stop()?;
        result.unwrap_or_else(|panic| resume_unwind(panic))
    }

    #[test]
    fn live_replay_applies_fixture_once_and_preserves_state_between_steps() -> Result<()> {
        let applications = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&applications);
        let mut canopy = CanopyBuilder::new()
            .configure(move |setup| {
                setup.register_fixture(Fixture::new("seed", "Seed live state", move |canopy| {
                    observed.fetch_add(1, Ordering::Relaxed);
                    canopy.enter_mode("seed")?;
                    Ok(())
                }))
            })
            .build()?;
        canopy.set_screen_size(Size::new(20, 5))?;
        serve_live(&mut canopy, async |socket| {
            let session = Session::connect_live(&socket).await?;
            assert_eq!(session.kind(), SessionKind::Live);
            let bootstrap = session.bootstrap(BootstrapRequest::default()).await?;
            let envelope = ReplayEnvelope {
                schema: "canopy.replay/1".into(),
                app: bootstrap.metadata.app,
                api_digest: bootstrap.metadata.api_digest.expect("live digest"),
                execution: ExecutionMode::LiveSession,
                screen: bootstrap.metadata.screen.context("live screen")?,
                frame_mode: None,
                fixture: Some("seed".into()),
                reset: ResetPolicy::External,
                steps: [
                    "canopy.assert(canopy.mode() == \"seed\"); canopy.enter_mode(\"first\")",
                    "canopy.assert(canopy.mode() == \"first\"); canopy.enter_mode(\"second\")",
                ]
                .into_iter()
                .map(|source| ReplayStep {
                    source: source.into(),
                    expect: ReplayExpectation { success: true },
                })
                .collect(),
            };
            replay_file(&session, envelope, &ReplayArgs::default()).await
        })?;
        assert_eq!(applications.load(Ordering::Relaxed), 1);
        assert_eq!(canopy.mode(), Some("second"));
        Ok(())
    }

    #[test]
    fn a_live_app_answers_bootstrap_fixtures_and_api() -> Result<()> {
        let mut canopy = CanopyBuilder::new()
            .configure(|setup| {
                setup.register_fixture(Fixture::new("seed", "Seed live state", |_| Ok(())))
            })
            .build()?;
        canopy.set_screen_size(Size::new(20, 5))?;
        serve_live(&mut canopy, async |socket| {
            let config = LoadedConfig::from_toml("", Path::new("."));
            let target = || TargetArgs {
                socket: Some(socket.clone()),
                command: Vec::new(),
            };
            let mut output = Vec::new();
            bootstrap_command(config.clone(), &target(), &mut output).await?;
            let bootstrap: BootstrapResponse = serde_json::from_slice(&output)?;
            assert_eq!(bootstrap.metadata.execution, ExecutionMode::LiveSession);
            assert_eq!(bootstrap.metadata.app, "canopyctl-test");

            output.clear();
            fixtures_command(config.clone(), &target(), &mut output).await?;
            assert_eq!(str::from_utf8(&output)?, "seed\tSeed live state\n");

            output.clear();
            let args = ApiArgs {
                list: false,
                filter: Some("canopy.mode".into()),
                target: target(),
            };
            api_command(config, args, &mut output).await?;
            let api = str::from_utf8(&output)?;
            assert!(api.contains("mode: () -> string"), "{api}");
            Ok(())
        })
    }

    /// Return the PNG file and the line of text of a screenshot.
    fn image_and_text(result: &CallToolResult) -> (Vec<u8>, &str) {
        let [ContentBlock::Image(image), ContentBlock::Text(text)] = result.content.as_slice()
        else {
            panic!("an image and a text: {result:?}");
        };
        assert_eq!(image.mime_type, "image/png");
        let data = STANDARD.decode(&image.data).expect("base64 image data");
        (data, &text.text)
    }

    /// Return a screenshot request that runs `source` first.
    fn after(source: &str) -> ScreenshotRequest {
        ScreenshotRequest {
            source: Some(source.to_owned()),
            screen: Some(ScreenSize {
                width: 12,
                height: 3,
            }),
            ..ScreenshotRequest::default()
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_screenshot_shows_the_frame_after_its_source() -> Result<()> {
        let (session, _, peer) = factory_session().await?;
        let proxy = CanopyctlMcpServer {
            sessions: manager_with_session(session).await?,
        };
        let result = proxy
            .screenshot(&context(), ScreenshotRequest::default())
            .await?;
        let (data, text) = image_and_text(&result);
        assert_eq!(text, "120x40 cells, 1560x1120 pixels");
        let image = image::load_from_memory(&data)?;
        assert_eq!((image.width(), image.height()), (1560, 1120));

        let blank = proxy.screenshot(&context(), after("")).await?;
        let (blank, text) = image_and_text(&blank);
        assert_eq!(text, "12x3 cells, 156x84 pixels");
        let pressed = proxy
            .screenshot(&context(), after("canopy.send_key(\"x\")"))
            .await?;
        let (pressed, _) = image_and_text(&pressed);
        assert!(blank != pressed, "the key press shows");
        for source in [
            "--!strict\ncanopy.send_key(\"x\") -- press",
            "(canopy.send_key)(\"x\")",
            // The top level of a script takes any arguments.
            "local first = ...\nif first == nil then canopy.send_key(\"x\") end",
            // Not every path returns, and the two values differ in type.
            "canopy.send_key(\"x\")\n\
             if canopy.mode() == nil then return 1 end\n\
             if canopy.mode() == \"other\" then return \"two\" end\n\
             canopy.send_key(\"x\")",
        ] {
            let result = proxy.screenshot(&context(), after(source)).await?;
            assert!(image_and_text(&result).0 == pressed, "{source}");
        }
        peer.abort();
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_screenshot_of_a_failing_source_returns_its_report() -> Result<()> {
        let (session, _, peer) = factory_session().await?;
        let proxy = CanopyctlMcpServer {
            sessions: manager_with_session(session).await?,
        };
        for (source, position) in [
            ("return unknownValue", (1, 8)),
            ("local one = 1\nlocal text: string = one", (2, 22)),
            // What the source leaves open is not closed after it.
            ("return {1, (2}", (1, 14)),
            ("canopy.send_key(\"x\"", (1, 20)),
            ("if true then", (1, 13)),
            ("end", (1, 1)),
        ] {
            let result = proxy.screenshot(&context(), after(source)).await?;
            assert!(result.is_error(), "{source}");
            let report = result.extract_as::<EvalReport>(ToolResultMode::Structured)?;
            let positions: Vec<_> = report
                .diagnostics
                .iter()
                .map(|diagnostic| (diagnostic.line, diagnostic.column))
                .collect();
            assert_eq!(positions, [position], "{source}");
            let alone = proxy
                .script_eval(&context(), ScriptEvalRequest::new(source))
                .await?;
            let alone = alone.extract_as::<EvalReport>(ToolResultMode::Structured)?;
            assert_eq!(report.diagnostics, alone.diagnostics, "{source}");
        }

        let result = proxy
            .screenshot(&context(), after("canopy.log(\"before\")\nerror(\"boom\")"))
            .await?;
        assert!(result.is_error());
        assert!(
            !result
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::Image(_))),
            "a failure has no image"
        );
        let report = result.extract_as::<EvalReport>(ToolResultMode::Structured)?;
        assert_eq!(report.logs, ["before"]);
        let message = &report.error().context("the source fails")?.message;
        assert!(message.contains("canopy:2: boom"), "{message}");
        peer.abort();
        Ok(())
    }

    #[test]
    fn a_screenshot_names_the_characters_that_its_font_lacks() -> Result<()> {
        let result = draw_frame(&serde_json::json!({
            "width": 2,
            "height": 1,
            "styles": [{ "fg": "#ffffff", "bg": "#000000" }],
            "rows": [[{ "text": "界", "style": 0, "cells": 2 }]],
        }))?;
        assert_eq!(
            image_and_text(&result).1,
            "2x1 cells, 26x28 pixels; the screenshot font lacks 界"
        );
        Ok(())
    }

    #[test]
    fn a_screenshot_of_a_live_app_draws_it_as_it_is() -> Result<()> {
        serve_live(&mut contracts::app()?, async |socket| {
            let config = LoadedConfig::from_toml("", Path::new("."));
            let proxy = CanopyctlMcpServer {
                sessions: Arc::new(SessionManager::new(config)),
            };
            proxy.sessions.connect_live(&socket).await?;
            let before = proxy
                .screenshot(&context(), ScreenshotRequest::default())
                .await?;
            let (before, text) = image_and_text(&before);
            assert_eq!(text, "12x3 cells, 156x84 pixels");
            let pressed = proxy
                .screenshot(&context(), after("canopy.send_key(\"x\")"))
                .await?;
            let (pressed, _) = image_and_text(&pressed);
            assert!(before != pressed, "the key press shows");
            let kept = proxy
                .screenshot(&context(), ScreenshotRequest::default())
                .await?;
            assert!(
                image_and_text(&kept).0 == pressed,
                "the app keeps its state"
            );

            let source = "canopy.send_key(\"x\")\nreturn unknownValue";
            assert!(
                proxy
                    .screenshot(&context(), after(source))
                    .await?
                    .is_error()
            );
            let same = proxy
                .screenshot(&context(), ScreenshotRequest::default())
                .await?;
            assert!(
                image_and_text(&same).0 == pressed,
                "a source that does not compile changes nothing"
            );

            let resized = proxy
                .screenshot(
                    &context(),
                    ScreenshotRequest {
                        screen: Some(ScreenSize::default()),
                        ..ScreenshotRequest::default()
                    },
                )
                .await?;
            assert!(resized.is_error(), "a live app keeps its size");
            Ok(())
        })
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn shared_contract_crosses_real_factory_proxy_and_versioned_replay() -> Result<()> {
        let (session, _, peer) = factory_session().await?;
        let proxy = CanopyctlMcpServer {
            sessions: manager_with_session(session).await?,
        };
        let mut request = request(contracts::SCRIPT);
        request.screen = Some(ScreenSize {
            width: 12,
            height: 3,
        });
        let response = proxy.script_eval(&context(), request).await?;
        let outcome = response.extract_as::<EvalReport>(ToolResultMode::Structured)?;
        assert!(outcome.success(), "{:?}", outcome.error());
        assert_eq!(
            outcome.value(),
            Some(&contracts::expected().to_external_json_value()?)
        );
        let envelope = ReplayEnvelope::record(contracts::SCRIPT.to_owned(), None, None, &outcome)?;
        let encoded = serde_json::to_string(&envelope)?;
        let replay = replay::parse_replay(&encoded)?;
        let (session, calls, replay_peer) = factory_session().await?;
        replay_file(&session, replay, &ReplayArgs::default()).await?;
        assert_eq!(calls.lock().await.as_slice(), [contracts::SCRIPT]);
        peer.abort();
        replay_peer.abort();
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn replay_uses_the_recorded_headless_frame_mode() -> Result<()> {
        let (session, _, peer) = factory_session().await?;
        for (mode, expected) in [
            (None, FrameMode::Precise),
            (Some(FrameMode::Glyphs), FrameMode::Glyphs),
        ] {
            let source = format!(
                r#"canopy.assert(assert(canopy.snapshot()).frame_mode == "{}")"#,
                expected.name()
            );
            let mut request = request(&source);
            request.frame_mode = mode;
            let outcome = session.eval(request).await?;
            assert!(outcome.success(), "{:?}", outcome.error());
            let recorded = ReplayEnvelope::record(source, None, mode, &outcome)?;
            let replay = replay::parse_replay(&serde_json::to_string(&recorded)?)?;
            assert_eq!(replay.frame_mode, Some(expected));
            replay_file(&session, replay, &ReplayArgs::default()).await?;
        }
        peer.abort();
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn strict_preflight_blocks_execution_and_overrides_never_hide_missing_fixtures()
    -> Result<()> {
        let (session, calls, peer) = factory_session().await?;
        let target = session
            .bootstrap(BootstrapRequest {
                screen: Some(ScreenSize {
                    width: 12,
                    height: 3,
                }),
            })
            .await?;
        let mut envelope = ReplayEnvelope {
            schema: "canopy.replay/1".into(),
            app: "wrong app".into(),
            api_digest: "wrong digest".into(),
            execution: ExecutionMode::LiveSession,
            screen: target.metadata.screen.context("target screen")?,
            frame_mode: None,
            fixture: None,
            reset: ResetPolicy::External,
            steps: vec![ReplayStep {
                source: contracts::SCRIPT.into(),
                expect: ReplayExpectation { success: true },
            }],
        };
        let error = replay_file(&session, envelope.clone(), &ReplayArgs::default())
            .await
            .unwrap_err();
        for field in ["app:", "api_digest:", "execution:", "reset:"] {
            assert!(error.to_string().contains(field), "{error:#}");
        }
        assert!(calls.lock().await.is_empty());
        let args = ReplayArgs {
            allow_mismatch: true,
            ..ReplayArgs::default()
        };
        replay_file(&session, envelope.clone(), &args).await?;
        assert_eq!(calls.lock().await.len(), 1);
        calls.lock().await.clear();
        envelope.fixture = Some("missing fixture".into());
        let error = replay_file(&session, envelope, &args).await.unwrap_err();
        assert!(error.to_string().contains("not implemented"));
        assert!(calls.lock().await.is_empty());
        peer.abort();
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn selected_recorded_failures_are_executed_and_compared() -> Result<()> {
        let (session, calls, peer) = factory_session().await?;
        let steps = vec![ReplayStep {
            source: "error(\"expected failure\")".into(),
            expect: ReplayExpectation { success: false },
        }];
        replay_entries(
            &session,
            steps.clone(),
            None,
            None,
            None,
            &ReplayArgs::default(),
        )
        .await?;
        assert!(calls.lock().await.is_empty());
        let args = ReplayArgs {
            include_failed: true,
            ..ReplayArgs::default()
        };
        replay_entries(&session, steps, None, None, None, &args).await?;
        assert_eq!(calls.lock().await.len(), 1);
        let error = replay_entries(
            &session,
            vec![ReplayStep {
                source: "return true".into(),
                expect: ReplayExpectation { success: false },
            }],
            None,
            None,
            None,
            &args,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("1 replay entries failed"));
        peer.abort();
        Ok(())
    }

    #[test]
    fn commands_that_read_an_app_take_a_socket_or_a_command() {
        for command in [
            &["bootstrap"][..],
            &["fixtures"],
            &["api"],
            &["smoke"],
            &["replay", "trace.json"],
            &["eval", "return 1"],
        ] {
            let parse = |rest: &[&str]| {
                Cli::try_parse_from([&["canopyctl"], command, rest].concat()).map(|_| ())
            };
            parse(&["--socket", "app.sock"]).expect("a live app");
            parse(&["--", "todo", "mcp"]).expect("a headless app");
            assert!(
                parse(&["--socket", "app.sock", "--", "todo", "mcp"]).is_err(),
                "{command:?} takes one app"
            );
        }
        // A live app has the size of its terminal.
        let sized = ["canopyctl", "eval", "return 1", "--screen", "80x24"];
        assert!(Cli::try_parse_from(sized).is_ok());
        assert!(Cli::try_parse_from([&sized[..], &["--socket", "app.sock"]].concat()).is_err());
    }

    #[test]
    fn frame_mode_selection_is_local_to_a_headless_run() {
        for mode in FrameMode::ALL {
            for subcommand in ["eval", "gallery", "smoke"] {
                let command = ["canopyctl", subcommand, "--frame-mode", mode.name()];
                let args = Cli::try_parse_from(command).expect("headless arguments");
                let selected = match args.command {
                    Commands::Eval(args) => args.frame_mode,
                    Commands::Gallery(args) => args.frame_mode,
                    Commands::Smoke(args) => args.frame_mode,
                    _ => unreachable!(),
                };
                assert_eq!(selected, Some(*mode));
                if subcommand != "gallery" {
                    let live = [&command[..], &["--socket", "app.sock"]].concat();
                    assert!(Cli::try_parse_from(live).is_err());
                }
            }
        }
        assert!(Cli::try_parse_from(["canopyctl", "eval", "--frame-mode", "other"]).is_err());
    }

    #[test]
    fn a_host_offers_frame_extensions_only_when_requested() -> Result<()> {
        let args = ["canopyctl", "run", "--frame-mode", "precise"];
        assert!(Cli::try_parse_from(args).is_err());
        let hosted = [&args[..], &["--pty", "60x12", "--detach"]].concat();
        let Commands::Run(run) = Cli::try_parse_from(hosted)?.command else {
            unreachable!();
        };
        assert_eq!(run.frame_mode, Some(FrameMode::Precise));
        let screen = ["canopyctl", "screen", "--socket", "app.sock"];
        for borders in [false, true] {
            let command = screen.into_iter().chain(borders.then_some("--borders"));
            let Commands::Screen(args) = Cli::try_parse_from(command)?.command else {
                unreachable!();
            };
            assert_eq!(args.borders, borders);
        }
        Ok(())
    }

    #[test]
    fn a_screen_has_both_dimensions() {
        assert!(parse_screen("0x3").is_err());
        assert!(parse_screen("12x0").is_err());
        assert!(parse_screen("12x3").is_ok());
    }

    #[test]
    fn regression_a_directory_of_the_command_line_is_relative_to_the_current_one() -> Result<()> {
        let configured = PathBuf::from("/repo/smoke");
        assert_eq!(
            named_dir(Some(Path::new("other")), configured.clone())?,
            env::current_dir()?.join("other")
        );
        assert_eq!(
            named_dir(Some(Path::new("/other")), configured.clone())?,
            Path::new("/other")
        );
        assert_eq!(named_dir(None, configured.clone())?, configured);
        Ok(())
    }

    #[tokio::test]
    async fn smoke_failure_accounting_preserves_fail_fast() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let scripts = vec![
            directory.path().join("first.luau"),
            directory.path().join("second.luau"),
        ];
        fs::write(&scripts[0], "failure")?;
        fs::write(&scripts[1], "success")?;
        for fail_fast in [false, true] {
            let (session, calls, peer) = peer_session().await?;
            let mut suite = SuiteConfig::new(directory.path());
            suite.scripts = scripts.clone();
            suite.fail_fast = fail_fast;
            let error = smoke_scripts(&session, &suite, &mut io::sink())
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), "1 smoke script(s) failed");
            assert_eq!(
                *calls.lock().await,
                if fail_fast {
                    vec!["failure"]
                } else {
                    vec!["failure", "success"]
                }
            );
            peer.abort();
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_smoke_script_that_cannot_run_is_named() -> Result<()> {
        let directory = tempfile::tempdir()?;
        // The peer refuses the fixture that this directory names.
        fs::create_dir(directory.path().join("bad"))?;
        fs::write(directory.path().join("bad/first.luau"), "success")?;
        let (session, calls, peer) = peer_session().await?;
        let suite = SuiteConfig::new(directory.path());
        let error = smoke_scripts(&session, &suite, &mut io::sink())
            .await
            .unwrap_err();
        let error = format!("{error:#}");
        assert!(
            error.starts_with("run fixture=bad test=first.luau: "),
            "{error}"
        );
        assert_eq!(*calls.lock().await, ["apply_fixture bad"]);
        peer.abort();
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn regression_a_smoke_failure_says_why() -> Result<()> {
        let directory = tempfile::tempdir()?;
        fs::write(
            directory.path().join("a_types.luau"),
            "local one = 1\nlocal text: string = 5\n",
        )?;
        fs::write(
            directory.path().join("b_assert.luau"),
            "canopy.log(\"before\")\ncanopy.assert(false, \"the reason\")\n",
        )?;
        let (session, _, peer) = factory_session().await?;
        let mut output = Vec::new();
        let error = smoke_scripts(&session, &SuiteConfig::new(directory.path()), &mut output)
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "2 smoke script(s) failed");
        let output = String::from_utf8(output)?;
        let (types, asserts) = output
            .split_once("FAIL fixture=- test=b_assert.luau")
            .context("both scripts report")?;
        assert!(types.contains("\n  error: canopy:2:22: "), "{types}");
        assert!(asserts.contains("canopy:2: the reason\n"), "{asserts}");
        assert!(
            asserts.ends_with("\n  assertion failed: the reason\n  log: before\n"),
            "{asserts}"
        );
        peer.abort();
        Ok(())
    }

    #[tokio::test]
    async fn replay_failure_accounting_preserves_fail_fast() -> Result<()> {
        for fail_fast in [false, true] {
            let (session, calls, peer) = peer_session().await?;
            let journal = vec![
                ReplayStep {
                    source: "failure".into(),
                    expect: ReplayExpectation { success: true },
                },
                ReplayStep {
                    source: "success".into(),
                    expect: ReplayExpectation { success: true },
                },
            ];
            let args = ReplayArgs {
                fail_fast,
                ..ReplayArgs::default()
            };
            let error = replay_entries(&session, journal, None, None, None, &args)
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), "1 replay entries failed; 0 skipped");
            assert_eq!(
                *calls.lock().await,
                if fail_fast {
                    vec!["failure"]
                } else {
                    vec!["failure", "success"]
                }
            );
            peer.abort();
        }
        Ok(())
    }

    #[tokio::test]
    async fn failed_eval_writes_json_and_replay_journal() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let journal = directory.path().join("journal.json");
        let (session, _, peer) = peer_session().await?;
        let outcome = session.eval(request("failure")).await?;
        let mut output = Vec::new();
        write_eval_output(
            &outcome,
            "failure".to_owned(),
            Some(&journal),
            None,
            Some(FrameMode::Gutters),
            &mut output,
        )?;
        let decoded: EvalReport = serde_json::from_slice(&output)?;
        assert!(!decoded.success());
        assert_eq!(decoded, outcome);
        let envelope = load_replay(&journal)?;
        assert_eq!(envelope.frame_mode, Some(FrameMode::Gutters));
        assert_eq!(envelope.steps.len(), 1);
        assert!(!envelope.steps[0].expect.success);
        assert_eq!(envelope.steps[0].source, "failure");
        peer.abort();
        Ok(())
    }

    #[tokio::test]
    async fn proxy_does_not_acknowledge_failed_fixture() -> Result<()> {
        let (session, _, peer) = peer_session().await?;
        let server = CanopyctlMcpServer {
            sessions: manager_with_session(session).await?,
        };
        assert!(
            server
                .apply_fixture(
                    &context(),
                    ApplyFixtureRequest {
                        name: "bad".to_owned()
                    }
                )
                .await
                .is_err()
        );
        let success = server
            .apply_fixture(
                &context(),
                ApplyFixtureRequest {
                    name: "good".to_owned(),
                },
            )
            .await?;
        assert_eq!(
            success.structured_content,
            Some(serde_json::json!({"applied":"good"}))
        );
        peer.abort();
        Ok(())
    }

    #[test]
    fn api_command_accepts_shared_query_forms() {
        let cli = Cli::try_parse_from([
            "canopyctl",
            "api",
            "--filter",
            "canopy.screen_text",
            "--",
            "todo",
            "mcp",
        ])
        .expect("API query");
        let Commands::Api(args) = cli.command else {
            panic!("API command");
        };
        assert_eq!(args.filter.as_deref(), Some("canopy.screen_text"));
        assert!(!args.list);
        assert_eq!(args.target.command, ["todo", "mcp"]);
    }
}
