//! Host an interactive Canopy app in a terminal and drive it as a person does.
//!
//! [`TermHost`] runs an app in a pseudo-terminal behind an Itty terminal
//! emulator, so the app runs exactly as it does for a person: in its
//! interactive mode, with terminal input parsing and rendering. Keys and clicks
//! reach it as the bytes a terminal sends, and the screen reads back what the
//! terminal shows. Its live automation socket serves scripts beside the
//! terminal. What the app copies, and the URLs that it opens, stay in its
//! desktop log, which a script reads with `canopy.desktop_log()`.
//!
//! The host never judges from elapsed or quiet time whether the app is done.
//! It starts once the app signals that its automation socket accepts
//! connections. After it sends input, it waits on the live socket until the
//! app's input count has risen by the keys, the pastes, and the presses it
//! sent. To read the screen, it asks the app to write an APC marker after its
//! latest frame, and waits for the terminal to read it: terminal output is
//! ordered, so the terminal has then read that frame. Timeouts only turn a
//! hang into an error.
//!
//! A test starts its package's binary with [`TermHost::start`], passing
//! `{socket}` where the app takes its live automation socket, then drives it
//! with [`TermHost::keys`] and [`TermHost::click`] and reads it with
//! [`TermHost::screen`] and [`TermHost::eval`].
//! `examples/gyms/tests/terminal.rs` shows the shape.

mod ready;

use std::{
    collections::BTreeMap,
    convert::Infallible,
    env,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    result::Result as StdResult,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use canopy::layout::FrameMode;
use canopy_mcp::{
    EVAL_MARGIN, EvalReport, LOG_DESKTOP_ENV, READY_SOCKET_ENV, ScreenSize, ScriptEvalRequest,
};
use itty_core::backend::input::MouseButton;
use itty_headless::{
    BorderCell, ChildExit, DriverError, DriverHandle, EnvironmentPolicy, GraphicPlacement,
    GraphicsStats, HeadlessError, HeadlessRequest, HeadlessTerminal, HostCapabilities, Key,
    KeyCode, MatchSpec, Modifiers, Signal, WaitOptions,
};
pub use ready::ReadySignal;
use serde_json::Value as JsonValue;
use tempfile::TempDir;
use tmcp::{Client, schema::ToolResultMode};
use tokio::{net::UnixStream, time::sleep};

/// Transcript retained by a hosted terminal, in bytes.
const TRANSCRIPT_BYTES: usize = 4 * 1024 * 1024;
/// How long a stopping app has to exit before the host forces it.
const STOP_GRACE: Duration = Duration::from_secs(2);
/// Longest wait for the app or the terminal to acknowledge input, a frame, or
/// expected text. The waits end on the acknowledgment, so only a hang
/// reaches this.
const ACK_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest wait [`TermHost::start`] allows the app to report ready.
const START_TIMEOUT: Duration = Duration::from_secs(60);
/// Shortest time between two reports of the output of a starting app.
const PROGRESS_INTERVAL: Duration = Duration::from_secs(1);
/// Longest wait for the app to exit, after which the host waits again.
const EXIT_WATCH: Duration = Duration::from_secs(3600);
/// Prefix of an input entry that pastes the rest of the entry.
const PASTE_PREFIX: &str = "paste:";
/// Prefix of the APC payload that itty records as a marker.
const MARK_PREFIX: &str = "itty:mark:";
/// The placeholder [`TermHost::start`] replaces with the automation socket.
const SOCKET_PLACEHOLDER: &str = "{socket}";
/// MCP client name reported to the app.
const CLIENT_NAME: &str = "canopy-term";
/// MCP client version reported to the app.
const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// A command to run in a hosted terminal.
#[derive(Debug, Clone)]
pub struct TermCommand {
    /// The program to run.
    program: OsString,
    /// Its arguments.
    args: Vec<OsString>,
    /// Its working directory, or the host's.
    cwd: Option<PathBuf>,
    /// Extensions this test terminal can inspect, configured before spawn.
    host: HostCapabilities,
    /// Variables added to the host's environment.
    env: BTreeMap<OsString, OsString>,
}

impl TermCommand {
    /// Run `program`.
    pub fn new(program: impl Into<OsString>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            host: Self::capabilities(FrameMode::default()),
            env: BTreeMap::new(),
        }
    }

    /// Select the capabilities this test terminal offers during discovery.
    /// By default offer full junction support and pixel input. Native modes use
    /// 9 × 18 pixel cells. The child still negotiates and selects its own
    /// layout.
    #[must_use]
    pub fn frame_mode(mut self, mode: FrameMode) -> Self {
        self.host = Self::capabilities(mode);
        self
    }

    /// Map the requested layout to the extensions the terminal advertises.
    fn capabilities(mode: FrameMode) -> HostCapabilities {
        match mode {
            FrameMode::Glyphs => HostCapabilities::default(),
            FrameMode::Gutters | FrameMode::Precise => HostCapabilities {
                cell_borders: true,
                base_cell_borders: false,
                pixel_mouse: mode == FrameMode::Precise,
                cell_pixels: (9, 18),
            },
        }
    }

    /// Add one argument.
    #[must_use]
    pub fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Add arguments.
    #[must_use]
    pub fn args(mut self, args: impl IntoIterator<Item = impl Into<OsString>>) -> Self {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Run in `dir`.
    #[must_use]
    pub fn cwd(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cwd = Some(dir.into());
        self
    }

    /// Set an environment variable.
    #[must_use]
    pub fn env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }
}

/// An app running in a terminal that the host owns.
pub struct TermHost {
    /// The terminal and its session worker.
    terminal: HeadlessTerminal,
    /// The app's live automation socket.
    socket: PathBuf,
    /// The live MCP client, which acknowledges input and frames, and serves
    /// the scripts of whoever hosts the app.
    client: Arc<Client<()>>,
    /// The last frame marker issued.
    marks: u64,
    /// The input count that the app reaches with the last input sent, until it
    /// has taken that.
    awaited_input: Option<u64>,
    /// The temporary directory that holds the sockets of a started app.
    _sockets: Option<TempDir>,
}

impl TermHost {
    /// Start `command` in a terminal of `size`, replacing `{socket}` in its
    /// arguments with a live automation socket in a temporary directory.
    pub async fn start(command: TermCommand, size: ScreenSize) -> Result<Self> {
        let sockets = tempfile::Builder::new().prefix("canopy-term").tempdir()?;
        let socket = sockets.path().join("app.sock");
        let args = command
            .args
            .iter()
            .map(|arg| match arg.to_str() {
                Some(text) if text.contains(SOCKET_PLACEHOLDER) => {
                    OsString::from(text.replace(SOCKET_PLACEHOLDER, &socket.display().to_string()))
                }
                _ => arg.clone(),
            })
            .collect();
        let command = TermCommand { args, ..command };
        let mut host = Self::launch(command, socket, size, START_TIMEOUT, |_| {}).await?;
        host._sockets = Some(sockets);
        Ok(host)
    }

    /// Start `command`, which serves live automation at `socket`, in a
    /// terminal of `size`, and wait up to `ready` for the app to report that
    /// the socket accepts connections.
    ///
    /// While the app starts, `progress` takes the last line of the terminal
    /// that is not blank, each time it changes and at most once a second.
    /// Dropping the future kills the app and its process group.
    pub async fn launch(
        command: TermCommand,
        socket: PathBuf,
        size: ScreenSize,
        ready: Duration,
        progress: impl FnMut(&str),
    ) -> Result<Self> {
        let signal = ReadySignal::bind(socket.with_extension("ready"))?;
        let command = command.env(READY_SOCKET_ENV, signal.path());
        let terminal = HeadlessTerminal::spawn(terminal_request(&command, size))
            .map_err(|error| anyhow!("{error}"))?;
        let handle = terminal.handle();
        let started = tokio::select! {
            started = wait_ready(&handle, signal, ready) => started,
            never = report_output(&handle, progress) => match never {},
        };
        let client = match started {
            Ok(()) => connect(&socket).await,
            Err(error) => Err(error),
        };
        match client {
            Ok(client) => Ok(Self {
                terminal,
                socket,
                client: Arc::new(client),
                marks: 0,
                awaited_input: None,
                _sockets: None,
            }),
            Err(error) => {
                // The app may have started without serving automation.
                drop(terminal.finish(STOP_GRACE).await);
                Err(error)
            }
        }
    }

    /// Return the app's live automation socket.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Return the live MCP client, to share with other script tools.
    pub fn client(&self) -> Arc<Client<()>> {
        Arc::clone(&self.client)
    }

    /// Return the terminal's driver handle.
    fn handle(&self) -> DriverHandle {
        self.terminal.handle()
    }

    /// Send input in order, and wait until the app has taken all of it.
    ///
    /// Each entry is a key with optional modifiers, such as `i`, `enter`,
    /// `esc`, `shift+tab`, or `ctrl+c`, or `:` and text to type as it stands,
    /// such as `:/needle`, one key per character. A lone `:` presses the colon
    /// key. An entry of `paste:` and text pastes the text at once, line breaks
    /// included, as the paste key of a terminal does.
    pub async fn keys(&mut self, input: &[impl AsRef<str>]) -> Result<()> {
        for step in parse_input(input)? {
            match step {
                // A terminal reads an escape and the key after it in one read
                // as that key with Alt, so a bare escape goes alone, and the
                // next key waits until the app has taken it.
                Step::Keys(keys) => {
                    for batch in split_after_escapes(keys) {
                        self.press(batch).await?;
                    }
                }
                Step::Paste(text) => self.paste(&text).await?,
            }
        }
        Ok(())
    }

    /// Paste `text`, and wait until the app has taken it.
    async fn paste(&mut self, text: &str) -> Result<()> {
        // The terminal has read that the app asks for a paste as one text once
        // it has read a frame.
        self.screen().await?;
        let handle = self.handle();
        self.send(1, handle.paste_text(text)).await
    }

    /// Press `keys`, and wait until the app has taken every one.
    async fn press(&mut self, keys: Vec<Key>) -> Result<()> {
        let handle = self.handle();
        let count = keys.len() as u64;
        self.send(count, handle.keys(keys)).await
    }

    /// Click the left button on the cell at `column` and `row` of the screen,
    /// counted from zero at the top left, and wait until the app has taken the
    /// press.
    ///
    /// The app gets the mouse report that a terminal sends. The release goes
    /// with the press, and the app takes it before any later input. Fails when
    /// the app has not asked for mouse reports, and for a cell that is not on
    /// the screen.
    pub async fn click(&mut self, column: u32, row: u32) -> Result<()> {
        // The terminal has read that the app asks for mouse reports once it
        // has read a frame.
        self.screen().await?;
        let (column, row) = (usize::try_from(column)?, usize::try_from(row)?);
        let handle = self.handle();
        let click = handle.mouse_click(row, column, MouseButton::Left, Modifiers::empty(), 1);
        self.send(1, click).await
    }

    /// Send `input`, which the app counts as `count` inputs, and wait until
    /// the app has taken it.
    async fn send(
        &mut self,
        count: u64,
        input: impl Future<Output = StdResult<(), DriverError>>,
    ) -> Result<()> {
        // A caller that dropped an earlier call may have left input on its
        // way, which would count as this.
        self.await_input().await?;
        self.awaited_input = Some(self.input_count().await? + count);
        if let Err(error) = input.await {
            self.awaited_input = None;
            bail!("{error}");
        }
        self.await_input().await
    }

    /// Wait until the app has taken the last input sent.
    async fn await_input(&mut self) -> Result<()> {
        let Some(target) = self.awaited_input else {
            return Ok(());
        };
        let taken = self
            .eval(&format!(
                "canopy.wait_for(function() return canopy.input_count() >= {target} end, {})",
                ACK_TIMEOUT.as_millis()
            ))
            .await
            .context("waiting for the app to take the input");
        self.awaited_input = None;
        taken.map(drop)
    }

    /// Return how many input events the app has taken.
    async fn input_count(&self) -> Result<u64> {
        let value = self.eval("return canopy.input_count()").await?;
        value
            .as_u64()
            .with_context(|| format!("the app reported an input count of {value}"))
    }

    /// Wait until the terminal has processed the app's latest rendered frame
    /// by writing an `itty:mark:` APC sentinel after it.
    async fn sync_frame(&mut self) -> Result<()> {
        self.marks += 1;
        let token = self.marks.to_string();
        let queued = self
            .eval(&format!(
                "return canopy.terminal_apc(\"{MARK_PREFIX}{token}\")"
            ))
            .await?;
        if queued != JsonValue::Bool(true) {
            bail!("the app draws on no terminal that can mark its frames");
        }
        self.handle()
            .wait_for_marker(&token, ACK_TIMEOUT)
            .await
            .map_err(|error| anyhow!("waiting for the terminal to read a frame: {error}"))
    }

    /// Return the visible screen, one string per row without trailing
    /// blanks, once the terminal has read the app's latest frame.
    pub async fn screen(&mut self) -> Result<Vec<String>> {
        self.sync_frame().await?;
        self.visible_text().await
    }

    /// Return the decorated cells retained by the terminal after it has
    /// read the latest frame. The application snapshot is independent.
    pub async fn borders(&mut self) -> Result<Vec<BorderCell>> {
        self.sync_frame().await?;
        self.handle()
            .visible_borders()
            .await
            .map_err(|error| anyhow!("{error}"))
    }

    /// Return Kitty graphics storage and placement statistics once the
    /// terminal has read the app's latest frame.
    pub async fn graphics_stats(&mut self) -> Result<GraphicsStats> {
        self.sync_frame().await?;
        self.handle()
            .graphics_stats()
            .await
            .map_err(|error| anyhow!("{error}"))
    }

    /// Return all visible Kitty graphic placements in z-order once the
    /// terminal has read the app's latest frame.
    pub async fn renderable_graphics(&mut self) -> Result<Vec<GraphicPlacement>> {
        self.sync_frame().await?;
        self.handle()
            .renderable_graphics()
            .await
            .map_err(|error| anyhow!("{error}"))
    }

    /// Wait until the screen shows `text`, for a result that arrives after
    /// the input, such as a worker's, and return the screen.
    pub async fn screen_until(&mut self, text: &str) -> Result<Vec<String>> {
        self.handle()
            .wait_for_match(MatchSpec::text(text), WaitOptions::new(ACK_TIMEOUT))
            .await
            .map_err(|error| anyhow!("waiting for {text:?}: {error}"))?;
        self.screen().await
    }

    /// Return the terminal's visible rows, without trailing blanks.
    async fn visible_text(&self) -> Result<Vec<String>> {
        let rows = self
            .handle()
            .visible_text()
            .await
            .map_err(|error| anyhow!("{error}"))?;
        Ok(rows
            .into_iter()
            .map(|row| row.trim_end().to_owned())
            .collect())
    }

    /// Evaluate a Luau script on the app's live session and return its value.
    ///
    /// The app stops a script after a minute. The error of a script that fails
    /// is the [`EvalReport::failure_text`] of its report.
    pub async fn eval(&self, source: &str) -> Result<JsonValue> {
        let limit = ACK_TIMEOUT * 2;
        let mut request = ScriptEvalRequest::new(source);
        // The script's own waits end first, so a hang reports from there.
        request.timeout_ms = Some(u64::try_from(limit.as_millis())?);
        let report = self
            .client
            .call_tool("script_eval", request)
            .with_timeout(limit + EVAL_MARGIN)
            .await?
            .extract_as::<EvalReport>(ToolResultMode::Structured)
            .context("decode structured script_eval outcome")?;
        value_of(report)
    }

    /// Wait until the app exits, for as long as it runs.
    pub async fn exited(&self) {
        // A terminal that has ended has no app to wait for.
        drop(wait_exit(&self.handle(), EXIT_WATCH).await);
    }

    /// Stop the app, forcing it after a grace period, and the terminal.
    pub async fn stop(self) -> Result<()> {
        let Self {
            terminal, socket, ..
        } = self;
        // Closing the terminal hangs up the app, as closing a window does.
        let hung_up = terminal.handle().kill_child(Signal::Hup).await;
        let finished = terminal.finish(STOP_GRACE).await;
        // An app stopped by a signal leaves its socket behind.
        drop(fs::remove_file(&socket));
        stop_result(hung_up, finished.map(|outcome| outcome.exit))
    }
}

/// Return how a stop went, from the hangup of the app and the exit that the
/// terminal then saw.
///
/// An app that has ended takes no signal, which is no failure. macOS refuses a
/// signal to an app that has exited and still waits to be reaped, so a failed
/// hangup counts only when no exit follows it.
fn stop_result(
    hung_up: StdResult<(), DriverError>,
    exit: StdResult<ChildExit, HeadlessError>,
) -> Result<()> {
    if !matches!(
        exit,
        Ok(ChildExit::Exited { .. } | ChildExit::Signaled { .. })
    ) {
        hung_up.context("hang up the app")?;
    }
    exit.context("stop the terminal")?;
    Ok(())
}

/// Return the value of the script that `report` describes, or say why the
/// script failed.
fn value_of(report: EvalReport) -> Result<JsonValue> {
    match report.outcome {
        Ok(value) => Ok(value),
        Err(_) => bail!("{}", report.failure_text()),
    }
}

/// Wait until the app exits, and return its exit code or its signal as text.
/// The wait starts again each time that `watch` elapses, which the terminal
/// reports as a kind of exit and not as an error.
async fn wait_exit(handle: &DriverHandle, watch: Duration) -> StdResult<String, DriverError> {
    loop {
        match handle.wait_child_exit(watch).await? {
            ChildExit::Timeout { .. } => {}
            ChildExit::Exited { code, .. } => return Ok(format!("code {code}")),
            ChildExit::Signaled { signal, .. } => return Ok(format!("signal {signal}")),
        }
    }
}

/// Connect an MCP client to the live automation socket.
async fn connect(socket: &Path) -> Result<Client<()>> {
    let stream = UnixStream::connect(socket)
        .await
        .with_context(|| format!("connect to {}", socket.display()))?;
    let (reader, writer) = stream.into_split();
    let mut client = Client::new(CLIENT_NAME, CLIENT_VERSION);
    client.connect_stream(reader, writer).await?;
    Ok(client)
}

/// Wait up to `limit` for the app's ready signal, failing as soon as the app
/// exits.
async fn wait_ready(handle: &DriverHandle, signal: ReadySignal, limit: Duration) -> Result<()> {
    tokio::select! {
        ready = signal.wait(limit) => ready,
        ended = wait_exit(handle, EXIT_WATCH) => {
            let how = ended.context("wait for the app")?;
            // The last output often says why, so the terminal reads all of it
            // first.
            drop(handle.wait_child_drained(STOP_GRACE).await);
            let rows = handle.visible_text().await.unwrap_or_default();
            bail!(
                "the app exited before serving automation ({how}):\n{}",
                rows.join("\n").trim_end()
            );
        }
    }
}

/// Report the last line of the terminal that is not blank, each time it
/// changes and at most once in each [`PROGRESS_INTERVAL`].
async fn report_output(handle: &DriverHandle, mut progress: impl FnMut(&str)) -> Infallible {
    let mut reported = String::new();
    loop {
        // The wait for the app reports a terminal that has ended.
        let rows = handle.visible_text().await.unwrap_or_default();
        let mut lines = rows.iter().map(|row| row.trim());
        if let Some(line) = lines.rfind(|line| !line.is_empty())
            && line != reported
        {
            progress(line);
            reported = line.to_owned();
        }
        sleep(PROGRESS_INTERVAL).await;
    }
}

/// Return whether `key` is escape with no modifier.
fn is_bare_escape(key: &Key) -> bool {
    key.code == KeyCode::Escape && key.modifiers.is_empty()
}

/// Split `keys` into batches that each end at a bare escape, or at the end.
fn split_after_escapes(keys: Vec<Key>) -> Vec<Vec<Key>> {
    let mut batches = vec![Vec::new()];
    for key in keys {
        let escape = is_bare_escape(&key);
        batches.last_mut().expect("one batch").push(key);
        if escape {
            batches.push(Vec::new());
        }
    }
    batches.retain(|batch| !batch.is_empty());
    batches
}

/// One step of the input to an app.
#[derive(Debug, PartialEq)]
enum Step {
    /// Keys to press.
    Keys(Vec<Key>),
    /// Text to paste.
    Paste(String),
}

/// Parse input entries into steps, with adjacent keys in one step.
fn parse_input(input: &[impl AsRef<str>]) -> Result<Vec<Step>> {
    let mut steps = Vec::new();
    for entry in input {
        let entry = entry.as_ref();
        let text_after = |prefix: &str| entry.strip_prefix(prefix).filter(|text| !text.is_empty());
        if let Some(text) = text_after(PASTE_PREFIX) {
            steps.push(Step::Paste(text.to_owned()));
            continue;
        }
        let keys = match text_after(":") {
            Some(text) => text.chars().map(Key::from).collect(),
            None => vec![
                entry
                    .parse::<Key>()
                    .map_err(|error| anyhow!("{entry}: {error}"))?,
            ],
        };
        match steps.last_mut() {
            Some(Step::Keys(last)) => last.extend(keys),
            _ => steps.push(Step::Keys(keys)),
        }
    }
    Ok(steps)
}

/// Return whether `name` is a Cargo variable that names the launching
/// package. `cargo run` and `cargo test` set these for their child, and a
/// child Cargo command that inherits them can rebuild its dependencies, so
/// a launcher removes them.
///
/// `xtask/src/cargo_env.rs` keeps its own copy, because an xtask is a leaf.
pub fn is_cargo_package_var(name: &str) -> bool {
    name.starts_with("CARGO_PKG_")
        || matches!(
            name,
            "CARGO_MANIFEST_DIR" | "CARGO_MANIFEST_PATH" | "CARGO_MANIFEST_LINKS"
        )
}

/// Build the terminal request for `command`. The child inherits the
/// environment without the launching package's Cargo identity, so a Cargo
/// command keeps its own. It keeps its copies and URLs in its desktop log,
/// because the terminal belongs to the host and not to a person.
fn terminal_request(command: &TermCommand, size: ScreenSize) -> HeadlessRequest {
    let mut environment: BTreeMap<OsString, OsString> = env::vars_os()
        .filter(|(name, _)| !name.to_str().is_some_and(is_cargo_package_var))
        .collect();
    environment.insert(LOG_DESKTOP_ENV.into(), "1".into());
    environment.extend(command.env.clone());
    let mut request = HeadlessRequest::new(&command.program)
        .args(&command.args)
        .environment_policy(EnvironmentPolicy::Clear)
        .envs(environment)
        .dimensions(size.width as usize, size.height as usize)
        .host_capabilities(command.host)
        .transcript_bytes(TRANSCRIPT_BYTES);
    if let Some(cwd) = &command.cwd {
        request = request.cwd(cwd);
    }
    request
}

#[cfg(test)]
mod tests {
    use std::io;

    use canopy_mcp::{
        ExecutionMetadata, READY_LINE, ScriptErrorInfo, ScriptErrorType, ScriptTiming,
    };
    use itty_core::error::Error as CoreError;
    use serde_json::json;
    use tmcp::{Server, ToolError, ToolResult, mcp_server, schema::CallToolResult};
    use tokio::{
        io::{duplex, split},
        net::UnixListener,
        pin,
        sync::{mpsc, oneshot},
        time::timeout,
    };

    use super::*;

    /// A script that an app received, and where its value goes.
    type Eval = (String, oneshot::Sender<JsonValue>);

    /// An app whose test answers each script.
    #[derive(Clone)]
    struct ScriptedApp(mpsc::UnboundedSender<Eval>);

    #[mcp_server]
    impl ScriptedApp {
        #[tool]
        async fn script_eval(&self, request: ScriptEvalRequest) -> ToolResult<CallToolResult> {
            let (reply, value) = oneshot::channel();
            self.0
                .send((request.source, reply))
                .map_err(|error| ToolError::new(error.to_string()))?;
            let value = value
                .await
                .map_err(|error| ToolError::new(error.to_string()))?;
            Ok(EvalReport {
                metadata: ExecutionMetadata::default(),
                outcome: Ok(value),
                logs: Vec::new(),
                assertions: Vec::new(),
                shots: Vec::new(),
                diagnostics: Vec::new(),
                timing: ScriptTiming::default(),
            }
            .to_tool_result())
        }
    }

    /// Host `cat` in a terminal, with an automation session whose scripts the
    /// test answers.
    async fn scripted_host() -> Result<(TermHost, mpsc::UnboundedReceiver<Eval>)> {
        let (evals, received) = mpsc::unbounded_channel();
        let app = ScriptedApp(evals);
        let (host_stream, app_stream) = duplex(8192);
        let (reader, writer) = split(app_stream);
        tokio::spawn(Server::new(move || app.clone()).serve_stream(reader, writer));
        let (reader, writer) = split(host_stream);
        let mut client = Client::new(CLIENT_NAME, CLIENT_VERSION);
        client.connect_stream(reader, writer).await?;
        let request = terminal_request(&TermCommand::new("cat"), ScreenSize::default());
        let terminal = HeadlessTerminal::spawn(request).map_err(|error| anyhow!("{error}"))?;
        let host = TermHost {
            terminal,
            socket: PathBuf::new(),
            client: Arc::new(client),
            marks: 0,
            awaited_input: None,
            _sockets: None,
        };
        Ok((host, received))
    }

    /// Expect a script that contains `source`, and answer it with `value`.
    async fn answer(
        evals: &mut mpsc::UnboundedReceiver<Eval>,
        source: &str,
        value: JsonValue,
    ) -> Result<()> {
        let (received, reply) = evals.recv().await.context("the host runs a script")?;
        assert!(
            received.contains(source),
            "expected {source:?} in {received:?}"
        );
        drop(reply.send(value));
        Ok(())
    }

    #[tokio::test]
    async fn regression_keys_wait_for_the_keys_of_a_dropped_call() -> Result<()> {
        const COUNT: &str = "return canopy.input_count()";
        let (mut host, mut evals) = scripted_host().await?;
        tokio::select! {
            pressed = host.keys(&["esc"]) => panic!("the app took no key: {pressed:?}"),
            waiting = async {
                answer(&mut evals, COUNT, 0.into()).await?;
                // The app is busy, and has yet to take the key.
                evals.recv().await.context("the host waits for the key")
            } => assert!(waiting?.0.contains(">= 1")),
        }
        let app = async {
            answer(&mut evals, ">= 1", true.into()).await?;
            answer(&mut evals, COUNT, 1.into()).await?;
            answer(&mut evals, ">= 2", true.into()).await
        };
        tokio::try_join!(host.keys(&["j"]), app)?;
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn regression_a_script_can_wait_for_the_acknowledgment_time() -> Result<()> {
        let (host, mut evals) = scripted_host().await?;
        let app = async {
            let (_, reply) = evals.recv().await.context("the host runs a script")?;
            sleep(ACK_TIMEOUT + Duration::from_secs(1)).await;
            drop(reply.send(true.into()));
            anyhow::Ok(())
        };
        let (value, ()) = tokio::try_join!(host.eval("return wait()"), app)?;
        assert_eq!(value, JsonValue::Bool(true));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn regression_a_script_at_its_limit_can_still_report() -> Result<()> {
        let (host, mut evals) = scripted_host().await?;
        let app = async {
            let (_, reply) = evals.recv().await.context("the host runs a script")?;
            // The app stops the script at its limit, and then ends its turn.
            sleep(ACK_TIMEOUT * 2 + Duration::from_secs(1)).await;
            drop(reply.send(true.into()));
            anyhow::Ok(())
        };
        let (value, ()) = tokio::try_join!(host.eval("return wait()"), app)?;
        assert_eq!(value, JsonValue::Bool(true));
        Ok(())
    }

    #[test]
    fn regression_a_script_that_fails_its_typecheck_says_where() -> Result<()> {
        let report = EvalReport {
            metadata: ExecutionMetadata::default(),
            outcome: Err(ScriptErrorInfo {
                error_type: ScriptErrorType::Typecheck,
                kind: None,
                command: None,
                owner: None,
                message: "script failed Luau type checking".into(),
                traceback: None,
                screen: None,
            }),
            logs: Vec::new(),
            assertions: Vec::new(),
            shots: Vec::new(),
            diagnostics: serde_json::from_value(json!([{
                "source": "canopy",
                "severity": "error",
                "line": 2,
                "column": 4,
                "message": "unknown global 'canpoy'",
            }]))?,
            timing: ScriptTiming::default(),
        };
        let error = value_of(report).expect_err("the script failed");
        let text = format!("{error:#}");
        assert!(text.contains("unknown global 'canpoy'"), "{text}");
        Ok(())
    }

    #[tokio::test]
    async fn regression_an_elapsed_wait_is_no_exit() -> Result<()> {
        let (host, _evals) = scripted_host().await?;
        let handle = host.handle();
        let exit = wait_exit(&handle, Duration::from_millis(10));
        pin!(exit);
        let ended = timeout(Duration::from_millis(200), &mut exit).await;
        assert!(ended.is_err(), "the app still runs");
        handle.kill_child(Signal::Kill).await?;
        assert_eq!(exit.await?, "signal 9");
        Ok(())
    }

    #[tokio::test]
    async fn regression_a_slow_app_has_not_exited() -> Result<()> {
        let (host, _evals) = scripted_host().await?;
        let directory = tempfile::tempdir()?;
        // Two waits with one limit raced, so one try does not show the fault.
        for _ in 0..20 {
            let signal = ReadySignal::bind(directory.path().join("app.ready"))?;
            let error = wait_ready(&host.handle(), signal, Duration::from_millis(20))
                .await
                .expect_err("nothing reports ready");
            assert!(
                error.to_string().contains("did not report ready"),
                "{error}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn regression_an_app_that_ends_early_says_how() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let socket = directory.path().join("app.sock");
        let command = TermCommand::new("sh").args(["-c", "echo no such theme; exit 3"]);
        let host = TermHost::launch(
            command,
            socket,
            ScreenSize::default(),
            START_TIMEOUT,
            |_| {},
        )
        .await;
        let text = format!("{:#}", host.err().context("the app served nothing")?);
        assert!(text.contains("no such theme"), "{text}");
        assert!(text.contains("code 3"), "{text}");
        Ok(())
    }

    #[tokio::test]
    async fn a_stop_after_the_app_ended_removes_its_socket() -> Result<()> {
        let (mut host, _evals) = scripted_host().await?;
        let directory = tempfile::tempdir()?;
        host.socket = directory.path().join("app.sock");
        drop(UnixListener::bind(&host.socket)?);
        host.handle().kill_child(Signal::Kill).await?;
        host.exited().await;
        let socket = host.socket.clone();
        host.stop().await?;
        assert!(
            !socket.exists(),
            "a killed app leaves its socket to the host"
        );
        Ok(())
    }

    #[test]
    fn regression_a_refused_hangup_of_an_app_that_ended_is_no_failure() {
        // macOS answers so for an app that exited and is not reaped yet.
        let refused = || {
            Err(DriverError::Inner(CoreError::Io(io::Error::from(
                io::ErrorKind::PermissionDenied,
            ))))
        };
        for exit in [
            ChildExit::Exited { pid: 1, code: 0 },
            ChildExit::Signaled { pid: 1, signal: 9 },
        ] {
            assert!(stop_result(refused(), Ok(exit)).is_ok(), "{exit:?}");
        }
        let running = ChildExit::Timeout { pid: 1 };
        let error = stop_result(refused(), Ok(running)).expect_err("the app still runs");
        assert_eq!(error.to_string(), "hang up the app");
        // An app that ignores the hangup is forced, which is no failure.
        assert!(stop_result(Ok(()), Ok(running)).is_ok());
    }

    #[test]
    fn input_mixes_keys_and_typed_text() {
        let input = ["l", ":/links", "enter", ":", "::x", "ctrl+c"];
        let expected = [
            "l", "/", "l", "i", "n", "k", "s", "enter", ":", ":", "x", "ctrl+c",
        ]
        .map(|key| key.parse::<Key>().expect("key"));
        assert_eq!(
            parse_input(&input).expect("input"),
            [Step::Keys(expected.to_vec())]
        );
        assert!(parse_input(&["nokey"]).is_err());
    }

    #[test]
    fn a_paste_is_a_step_of_its_own() {
        let keys = |keys: &[char]| Step::Keys(keys.iter().copied().map(Key::from).collect());
        assert_eq!(
            parse_input(&["a", ":bc", "paste:one\ntwo: 3", ":paste:"]).expect("input"),
            [
                keys(&['a', 'b', 'c']),
                Step::Paste("one\ntwo: 3".into()),
                keys(&['p', 'a', 's', 't', 'e', ':']),
            ]
        );
        assert!(parse_input(&["paste:"]).is_err(), "nothing to paste");
    }

    #[test]
    fn a_bare_escape_ends_its_batch() {
        let keys =
            ["esc", "tab", "alt+esc", "j", "esc"].map(|key| key.parse::<Key>().expect("key"));
        let batches = split_after_escapes(keys.to_vec());
        assert_eq!(
            batches,
            [keys[..1].to_vec(), keys[1..].to_vec()],
            "alt+esc stays with its batch, and a final escape ends one"
        );
    }

    #[tokio::test]
    async fn a_ready_signal_ends_on_the_ready_line() -> Result<()> {
        use tokio::io::AsyncWriteExt as _;
        let dir = tempfile::tempdir()?;
        let signal = ReadySignal::bind(dir.path().join("app.ready"))?;
        let path = signal.path().to_path_buf();
        let wait = tokio::spawn(signal.wait(Duration::from_secs(10)));
        UnixStream::connect(&path)
            .await?
            .write_all(READY_LINE.as_bytes())
            .await?;
        wait.await??;
        assert!(!path.exists(), "the wait removes its socket");
        Ok(())
    }

    #[tokio::test]
    async fn a_ready_signal_removes_its_socket_when_it_drops_unawaited() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let signal = ReadySignal::bind(dir.path().join("app.ready"))?;
        let path = signal.path().to_path_buf();
        assert!(path.exists());
        drop(signal);
        assert!(
            !path.exists(),
            "a signal that never waited removes its socket"
        );
        Ok(())
    }

    #[test]
    fn inspection_hosts_default_to_precise_but_allow_fallbacks() {
        let command = TermCommand::new("app");
        let size = ScreenSize::default();
        assert_eq!(
            terminal_request(&command, size).host,
            terminal_request(&command.clone().frame_mode(FrameMode::Precise), size).host
        );
        for mode in [FrameMode::Glyphs, FrameMode::Gutters, FrameMode::Precise] {
            let request = terminal_request(&command.clone().frame_mode(mode), size);
            assert_eq!(request.host.cell_borders, mode != FrameMode::Glyphs);
            assert!(!request.host.base_cell_borders);
            assert_eq!(request.host.pixel_mouse, mode == FrameMode::Precise);
            if mode != FrameMode::Glyphs {
                assert_eq!(request.host.cell_pixels, (9, 18));
            }
        }
    }

    #[test]
    fn a_hosted_app_is_told_to_leave_the_desktop_alone() {
        let size = ScreenSize {
            width: 80,
            height: 24,
        };
        let request = terminal_request(&TermCommand::new("app"), size);
        let value = request.environment.get(&OsString::from(LOG_DESKTOP_ENV));
        assert_eq!(value, Some(&OsString::from("1")));
    }

    #[test]
    fn the_cargo_package_variables_are_the_launching_package_identity() {
        for name in [
            "CARGO_PKG_NAME",
            "CARGO_PKG_VERSION",
            "CARGO_MANIFEST_DIR",
            "CARGO_MANIFEST_PATH",
            "CARGO_MANIFEST_LINKS",
        ] {
            assert!(is_cargo_package_var(name), "{name}");
        }
        for name in ["CARGO_HOME", "CARGO_TARGET_DIR", "RUSTFLAGS", "PATH"] {
            assert!(!is_cargo_package_var(name), "{name}");
        }
    }
}
