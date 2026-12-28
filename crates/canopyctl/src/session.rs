//! MCP client sessions and the manager shared by the CLI and the proxy server.

use std::{
    num::NonZeroUsize,
    path::{Path, PathBuf},
    process::ExitStatus,
    sync::{Arc, Mutex as StdMutex, MutexGuard as StdMutexGuard, PoisonError},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use canopy::layout::FrameMode;
use canopy_mcp::{
    ApplyFixtureRequest, ApplyFixtureResponse, BootstrapRequest, BootstrapResponse, EVAL_MARGIN,
    EvalReport, ScreenSize, ScriptEvalRequest,
};
use canopy_term::TermHost;
use ruau_script_api::ScriptApiQuery;
use tmcp::{
    Client,
    schema::{CallToolResult, ToolResultMode},
};
use tokio::{
    net::UnixStream,
    process::Child,
    sync::{MappedMutexGuard, Mutex, MutexGuard, Notify},
    time::{Instant, sleep_until, timeout},
};

use crate::{
    READY_TIMEOUT,
    config::{LoadedConfig, ResolvedCommand},
    term::{self, Read},
};

/// MCP client name reported to spawned or connected servers.
const CLIENT_NAME: &str = "canopyctl";
/// MCP client version reported to spawned or connected servers.
const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// How long a headless app that closed its connection has to exit. It answers
/// nothing any more, so this only bounds the wait for its exit status.
const EXIT_GRACE: Duration = Duration::from_secs(1);

/// Active headless or live MCP client session.
pub struct Session {
    /// Connected MCP client, which a hosted app's terminal also uses.
    client: Arc<Client<()>>,
    /// What the client talks to, and the data that only it has.
    transport: Transport,
}

/// What a session's client talks to.
enum Transport {
    /// A headless stdio MCP server, which builds a fresh app for each eval.
    Headless {
        /// The server's process; `None` for an in-process test peer that
        /// speaks the headless protocol without a process.
        child: Option<Box<Mutex<Child>>>,
        /// Default fixture applied to future evals.
        default_fixture: Option<String>,
    },
    /// A live app's UDS MCP server.
    Live,
}

/// Session mode tracked by `canopyctl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionKind {
    /// Auto-spawned headless stdio MCP session.
    Headless,
    /// Connected live UDS MCP session.
    Live,
}

impl Session {
    /// Connect to a live UDS MCP server.
    pub async fn connect_live(socket: &Path) -> Result<Self> {
        let stream = UnixStream::connect(socket)
            .await
            .with_context(|| format!("connect to {}", socket.display()))?;
        let (reader, writer) = stream.into_split();
        let mut client = Client::new(CLIENT_NAME, CLIENT_VERSION);
        client.connect_stream(reader, writer).await?;
        Ok(Self::share_live(Arc::new(client)))
    }

    /// Use a live client that another owner connected, such as the terminal
    /// hosting an app.
    pub fn share_live(client: Arc<Client<()>>) -> Self {
        Self {
            client,
            transport: Transport::Live,
        }
    }

    /// Spawn a headless stdio MCP server and connect to it.
    pub async fn spawn_headless(command: &ResolvedCommand) -> Result<Self> {
        // The command may build the app before it answers the first request.
        let mut client =
            Client::new(CLIENT_NAME, CLIENT_VERSION).with_discovery_timeout(READY_TIMEOUT);
        let mut process = command.to_command();
        // A session that drops without shutdown() still ends its server.
        process.kill_on_drop(true);
        let spawned = client.connect_process(process).await?;
        Ok(Self {
            client: Arc::new(client),
            transport: Transport::Headless {
                child: Some(Box::new(Mutex::new(spawned.process))),
                default_fixture: None,
            },
        })
    }

    /// Return how the process of a headless session exited, or none while it
    /// runs. One that closed its connection is ending, so this waits for it.
    async fn exit_status(&self) -> Option<ExitStatus> {
        let Transport::Headless {
            child: Some(child), ..
        } = &self.transport
        else {
            return None;
        };
        let mut child = child.lock().await;
        if self.client.is_connected() {
            child.try_wait().ok().flatten()
        } else {
            timeout(EXIT_GRACE, child.wait()).await.ok()?.ok()
        }
    }

    /// Return whether the app of a headless session has ended, so that the
    /// session answers no more calls.
    async fn has_ended(&self) -> bool {
        self.kind() == SessionKind::Headless
            && (self.exit_status().await.is_some() || !self.client.is_connected())
    }

    /// Return the result of `call`. When the headless app ended during it, the
    /// error says so.
    async fn answer<T>(&self, call: impl IntoFuture<Output = tmcp::Result<T>>) -> Result<T> {
        let error = match call.await {
            Ok(result) => return Ok(result),
            Err(error) => anyhow::Error::from(error),
        };
        Err(match self.exit_status().await {
            Some(status) => error.context(format!("the headless app ended ({status})")),
            None => error,
        })
    }

    /// Take the default fixture of a headless session, which a later
    /// headless session can carry on with.
    fn take_default_fixture(&mut self) -> Option<String> {
        match &mut self.transport {
            Transport::Headless {
                default_fixture, ..
            } => default_fixture.take(),
            Transport::Live => None,
        }
    }

    /// Give a headless session the default fixture `fixture`.
    fn with_default_fixture(mut self, fixture: Option<String>) -> Self {
        if let Transport::Headless {
            default_fixture, ..
        } = &mut self.transport
        {
            *default_fixture = fixture;
        }
        self
    }

    /// Shut down the session and any managed child process.
    pub async fn shutdown(self) {
        if let Transport::Headless {
            child: Some(child), ..
        } = self.transport
        {
            let mut child = child.into_inner();
            let _ignored = child.kill().await;
            let _ignored = child.wait().await;
        }
    }

    /// Evaluate one Luau script through the session, after its fixture. A
    /// script without a timeout has the default deadline of a request. A
    /// headless app takes the fixture, else the session's default, with the
    /// script. A live app refuses one with a script, so the session applies it
    /// first, and the app keeps the state that it sets.
    pub async fn eval(&self, mut request: ScriptEvalRequest) -> Result<EvalReport> {
        match &self.transport {
            Transport::Headless {
                default_fixture, ..
            } => {
                if request.fixture.is_none() {
                    request.fixture.clone_from(default_fixture);
                }
            }
            Transport::Live => {
                if let Some(name) = request.fixture.take() {
                    self.apply_live_fixture(name).await?;
                }
            }
        }
        let timeout = request.timeout();
        let mut call = self.client.call_tool("script_eval", request);
        if let Some(timeout) = timeout {
            call = call.with_timeout(timeout.saturating_add(EVAL_MARGIN));
        }
        self.answer(call)
            .await?
            .extract_as::<EvalReport>(ToolResultMode::Structured)
            .context("decode structured script_eval outcome")
    }

    /// Request shared API discovery.
    pub async fn api(&self, query: &ScriptApiQuery) -> Result<CallToolResult> {
        self.answer(self.client.call_tool("script_api", query))
            .await
    }

    /// Return the explicitly selected transport mode.
    pub fn kind(&self) -> SessionKind {
        match self.transport {
            Transport::Headless { .. } => SessionKind::Headless,
            Transport::Live => SessionKind::Live,
        }
    }

    /// Request bootstrap information at an optional headless screen.
    pub async fn bootstrap(&self, request: BootstrapRequest) -> Result<BootstrapResponse> {
        self.answer(self.client.call_tool("bootstrap", request).structured())
            .await
    }

    /// Apply or remember a fixture for the session.
    pub async fn apply_fixture(&mut self, name: String) -> Result<()> {
        match &mut self.transport {
            Transport::Live => self.apply_live_fixture(name).await?,
            Transport::Headless {
                default_fixture, ..
            } => {
                *default_fixture = Some(name);
            }
        }
        Ok(())
    }

    /// Apply a fixture to the live app.
    async fn apply_live_fixture(&self, name: String) -> Result<()> {
        let result = self
            .client
            .call_tool("apply_fixture", ApplyFixtureRequest { name })
            .await?;
        if result.is_error() {
            bail!(
                "{}",
                result
                    .error_message()
                    .unwrap_or_else(|| "apply_fixture failed".to_owned())
            );
        }
        let _: ApplyFixtureResponse = result
            .extract_as(ToolResultMode::Structured)
            .context("decode structured apply_fixture response")?;
        Ok(())
    }
}

/// The connection a session manager holds, with where it came from.
enum Current {
    /// A headless app that the manager started.
    Headless(Session),
    /// A live app that canopyctl did not start.
    Live {
        /// The session on the app's socket.
        session: Session,
        /// The socket it connected to.
        socket: PathBuf,
    },
    /// An app canopyctl hosts in a terminal, and a session that shares the
    /// host's live client.
    Hosted {
        /// The terminal hosting the app.
        host: TermHost,
        /// The session that shares the host's client.
        session: Session,
        /// The command that started the app.
        command: ResolvedCommand,
    },
    /// The manager released its connection after it sat idle.
    Released {
        /// What it released.
        was: Released,
    },
}

/// What an idle release ended, so the next call can follow it.
enum Released {
    /// A headless app: the next call starts another, with the same default
    /// fixture.
    Headless {
        /// The default fixture of the released session.
        default_fixture: Option<String>,
    },
    /// A live app's session: the next call connects to its socket again.
    Live(PathBuf),
    /// An app hosted in a terminal, stopped with its host: the next call
    /// fails until `launch` starts it again.
    Hosted {
        /// The command that started the app.
        command: ResolvedCommand,
    },
}

impl Released {
    /// The error of a call that needs a hosted app that an idle release
    /// stopped.
    fn hosted_error(command: &ResolvedCommand) -> anyhow::Error {
        anyhow::anyhow!(
            "the app `{command}` that `launch` started was stopped after it sat idle; \
             call `launch` to start it again, or `disconnect` to use a headless app"
        )
    }
}

/// How busy the tools are, for the idle watchdog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Activity {
    /// This many tool calls are running.
    Busy(NonZeroUsize),
    /// No tool call has run since this instant.
    Idle(Instant),
}

/// The tools' activity, and a signal for the watchdog when they go idle.
struct ActivityState {
    /// The current activity.
    activity: StdMutex<Activity>,
    /// Notified when the last running call ends.
    idle: Notify,
}

impl ActivityState {
    /// Activity that is idle from now.
    fn new() -> Self {
        Self {
            activity: StdMutex::new(Activity::Idle(Instant::now())),
            idle: Notify::new(),
        }
    }

    /// Lock the activity. Its transitions cannot panic, so a poisoned lock
    /// still holds a valid value.
    fn lock(&self) -> StdMutexGuard<'_, Activity> {
        self.activity.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Return the current activity.
    fn get(&self) -> Activity {
        *self.lock()
    }

    /// Return whether no call has run for `limit`.
    fn idle_for(&self, limit: Duration) -> bool {
        matches!(self.get(), Activity::Idle(since) if since.elapsed() >= limit)
    }

    /// Record that a call started.
    fn start(&self) {
        let mut activity = self.lock();
        *activity = Activity::Busy(match *activity {
            Activity::Busy(running) => running.saturating_add(1),
            Activity::Idle(_) => NonZeroUsize::MIN,
        });
    }

    /// Record that a call ended, and signal the watchdog if it was the last.
    fn end(&self) {
        let mut activity = self.lock();
        let Activity::Busy(running) = *activity else {
            return;
        };
        match NonZeroUsize::new(running.get() - 1) {
            Some(running) => *activity = Activity::Busy(running),
            None => {
                *activity = Activity::Idle(Instant::now());
                drop(activity);
                // One watchdog waits, so a stored permit is never lost.
                self.idle.notify_one();
            }
        }
    }
}

/// Marks a tool call as running while it is held, from the start of the
/// call to its result. Dropping it, as when the call is cancelled, ends the
/// call.
pub struct BusyGuard<'a> {
    /// The activity that the call counts in.
    activity: &'a ActivityState,
}

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        self.activity.end();
    }
}

/// Shared session manager used by the CLI and proxy MCP server.
pub struct SessionManager {
    /// Loaded CLI configuration.
    config: LoadedConfig,
    /// Current connection, if any.
    state: Mutex<Option<Current>>,
    /// Whether tool calls are running, for the idle watchdog.
    activity: ActivityState,
    /// A session that the next headless start takes instead of starting a
    /// process.
    #[cfg(test)]
    next_headless: StdMutex<Option<Session>>,
}

impl SessionManager {
    /// Construct a new session manager from loaded config.
    pub fn new(config: LoadedConfig) -> Self {
        Self {
            config,
            state: Mutex::new(None),
            activity: ActivityState::new(),
            #[cfg(test)]
            next_headless: StdMutex::new(None),
        }
    }

    /// Return whether a tool call is running.
    #[cfg(test)]
    pub fn is_busy(&self) -> bool {
        matches!(self.activity.get(), Activity::Busy(_))
    }

    /// Start the configured headless app, with `default_fixture`.
    async fn spawn_headless(&self, default_fixture: Option<String>) -> Result<Session> {
        #[cfg(test)]
        if let Some(session) = self
            .next_headless
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            return Ok(session.with_default_fixture(default_fixture));
        }
        let command = self.config.headless_command(&[])?;
        let session = Session::spawn_headless(&command).await?;
        Ok(session.with_default_fixture(default_fixture))
    }

    /// Return the loaded configuration.
    pub fn config(&self) -> &LoadedConfig {
        &self.config
    }

    /// Mark a tool call as running until the guard drops. Each MCP tool
    /// holds one for its whole length, so the watchdog does not release an
    /// app that a call still uses.
    pub fn busy(&self) -> BusyGuard<'_> {
        self.activity.start();
        BusyGuard {
            activity: &self.activity,
        }
    }

    /// Connect to a live UDS session, replacing any existing session.
    pub async fn connect_live(&self, socket: &Path) -> Result<()> {
        let mut state = self.state.lock().await;
        self.release(&mut state).await?;
        let session = Session::connect_live(socket).await?;
        *state = Some(Current::Live {
            session,
            socket: socket.to_owned(),
        });
        Ok(())
    }

    /// Launch an app in a terminal that canopyctl owns, serving automation at
    /// `socket`, and make it the current session, replacing any existing one.
    /// `progress` takes the app's output as [`TermHost::launch`] describes.
    pub async fn launch(
        &self,
        command: &ResolvedCommand,
        socket: PathBuf,
        size: ScreenSize,
        frame_mode: FrameMode,
        ready: Duration,
        progress: impl FnMut(&str),
    ) -> Result<()> {
        let mut state = self.state.lock().await;
        self.release(&mut state).await?;
        let host = TermHost::launch(
            command.to_term_command().frame_mode(frame_mode),
            socket,
            size,
            ready,
            progress,
        )
        .await?;
        let session = Session::share_live(host.client());
        *state = Some(Current::Hosted {
            host,
            session,
            command: command.clone(),
        });
        Ok(())
    }

    /// Press `keys` in the terminal hosting the current app, then return the
    /// screen if `read` asks for it.
    pub async fn terminal(&self, keys: &[String], read: &Read) -> Result<Option<Vec<String>>> {
        // The host acknowledges input through the app's session, which the
        // state lock also guards from script tools.
        let mut state = self.state.lock().await;
        match state.as_mut() {
            Some(Current::Hosted { host, .. }) => term::drive(host, keys, read).await,
            Some(Current::Released {
                was: Released::Hosted { command },
            }) => Err(Released::hosted_error(command)),
            _ => bail!("no app is hosted in a terminal; launch one first"),
        }
    }

    /// Drop and shut down the current session and any app canopyctl hosts.
    /// The next call starts a headless app.
    pub async fn disconnect(&self) -> Result<()> {
        let mut state = self.state.lock().await;
        self.release(&mut state).await
    }

    /// Release the app whenever no tool has run for `limit`, and keep
    /// watching. The server keeps serving its client.
    pub async fn watch_idle(self: Arc<Self>, limit: Duration) {
        loop {
            match self.activity.get() {
                Activity::Busy(_) => self.activity.idle.notified().await,
                Activity::Idle(since) => {
                    sleep_until(since + limit).await;
                    if self.release_if_idle(limit).await {
                        // Nothing changes until a call ends.
                        self.activity.idle.notified().await;
                    }
                }
            }
        }
    }

    /// Release the connection, remembering what it was, if no tool has run
    /// for `limit`. Return whether the tools were idle that long.
    async fn release_if_idle(&self, limit: Duration) -> bool {
        if !self.activity.idle_for(limit) {
            return false;
        }
        let mut state = self.state.lock().await;
        // A call that started while this waited for the lock keeps its
        // session.
        if !self.activity.idle_for(limit) {
            return false;
        }
        let was = match state.take() {
            None => None,
            Some(Current::Released { was }) => Some(was),
            Some(Current::Headless(mut session)) => {
                let default_fixture = session.take_default_fixture();
                session.shutdown().await;
                Some(Released::Headless { default_fixture })
            }
            Some(Current::Live { session, socket }) => {
                session.shutdown().await;
                Some(Released::Live(socket))
            }
            Some(Current::Hosted { host, command, .. }) => {
                if let Err(error) = host.stop().await {
                    eprintln!("stop the idle app `{command}`: {error:#}");
                }
                Some(Released::Hosted { command })
            }
        };
        *state = was.map(|was| Current::Released { was });
        true
    }

    /// Shut down the connection in `state`, and the app if canopyctl hosts
    /// it, and leave nothing to follow. The caller holds the state lock, so
    /// no operation sees a half-released connection.
    async fn release(&self, state: &mut Option<Current>) -> Result<()> {
        match state.take() {
            Some(Current::Headless(session) | Current::Live { session, .. }) => {
                session.shutdown().await;
            }
            Some(Current::Hosted { host, .. }) => host.stop().await?,
            Some(Current::Released { .. }) | None => {}
        }
        Ok(())
    }

    /// Lock the active session. With none connected, start a headless one,
    /// or follow what an idle release ended: connect to a released live app
    /// again, or fail for a released hosted app. A headless app that ended by
    /// itself, as in a crash, starts again as after an idle release.
    pub async fn session(&self) -> Result<MappedMutexGuard<'_, Session>> {
        let mut state = self.state.lock().await;
        if let Some(Current::Headless(session)) = state.as_mut()
            && session.has_ended().await
        {
            let default_fixture = session.take_default_fixture();
            *state = Some(Current::Released {
                was: Released::Headless { default_fixture },
            });
        }
        match state.as_ref() {
            None => *state = Some(Current::Headless(self.spawn_headless(None).await?)),
            Some(Current::Released {
                was: Released::Headless { default_fixture },
            }) => {
                let session = self.spawn_headless(default_fixture.clone()).await?;
                *state = Some(Current::Headless(session));
            }
            Some(Current::Released {
                was: Released::Live(socket),
            }) => {
                let session = Session::connect_live(socket).await.with_context(|| {
                    format!(
                        "reconnect to the live app at {}, released after it sat idle",
                        socket.display()
                    )
                })?;
                let socket = socket.clone();
                *state = Some(Current::Live { session, socket });
            }
            Some(Current::Released {
                was: Released::Hosted { command },
            }) => return Err(Released::hosted_error(command)),
            Some(Current::Headless(_) | Current::Live { .. } | Current::Hosted { .. }) => {}
        }
        MutexGuard::try_map(state, |state| match state.as_mut() {
            Some(
                Current::Headless(session)
                | Current::Live { session, .. }
                | Current::Hosted { session, .. },
            ) => Some(session),
            Some(Current::Released { .. }) | None => None,
        })
        .map_err(|_| anyhow::anyhow!("no session is connected"))
    }
}

#[cfg(test)]
pub mod tests {
    use std::{
        fs, future,
        process::Stdio,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };

    use canopy::testing::contracts;
    use canopy_mcp::{
        AppFactory, AppMetadata, ExecutionMetadata, ExecutionMode, ResetPolicy, ScreenSize,
        ScriptErrorInfo, ScriptErrorType, ScriptTaskState, ScriptTiming,
    };
    use serde_json::{Value, json};
    use tmcp::{Server, ServerCtx, ToolError, ToolResult, mcp_server};
    use tokio::{
        io::{duplex, split},
        net::UnixListener,
        process::Command,
        sync::oneshot,
        task::{self, JoinHandle, block_in_place},
        time::sleep,
    };

    use super::*;

    /// Real factory exposed over MCP for cross-adapter contract tests.
    #[derive(Clone)]
    struct FactoryPeer {
        /// The same public factory used by headless MCP applications.
        factory: AppFactory,
        /// Sources observed at the transport boundary.
        calls: Arc<Mutex<Vec<String>>>,
    }

    #[mcp_server]
    impl FactoryPeer {
        #[tool]
        async fn script_eval(&self, request: ScriptEvalRequest) -> ToolResult<CallToolResult> {
            self.calls.lock().await.push(request.source.clone());
            Ok(block_in_place(|| self.factory.evaluate(&request)).to_tool_result())
        }

        #[tool]
        async fn bootstrap(&self, request: BootstrapRequest) -> ToolResult<CallToolResult> {
            let response = block_in_place(|| self.factory.bootstrap(&request))
                .map_err(|error| ToolError::new(error.to_string()))?;
            CallToolResult::structured(response).map_err(|error| ToolError::new(error.to_string()))
        }
    }

    /// Connect a real fresh-app factory through an in-memory MCP transport.
    pub async fn factory_session() -> Result<(Session, Arc<Mutex<Vec<String>>>, JoinHandle<()>)> {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let peer = FactoryPeer {
            factory: AppFactory::new(
                AppMetadata {
                    app: "canopyctl-test".into(),
                    reset: ResetPolicy::Isolated,
                },
                || contracts::app().map_err(Into::into),
            ),
            calls: Arc::clone(&calls),
        };
        let (client_stream, server_stream) = duplex(65536);
        let task = tokio::spawn(async move {
            let (reader, writer) = split(server_stream);
            Server::new(move || peer.clone())
                .serve_stream(reader, writer)
                .await
                .expect("factory transport");
        });
        let (reader, writer) = split(client_stream);
        let mut client = Client::new(CLIENT_NAME, CLIENT_VERSION);
        client.connect_stream(reader, writer).await?;
        Ok((
            Session {
                client: Arc::new(client),
                transport: Transport::Headless {
                    child: None,
                    default_fixture: None,
                },
            },
            calls,
            task,
        ))
    }

    /// How long the peer runs the script `slow`.
    const SLOW: Duration = Duration::from_secs(60);

    /// A stateful app, which refuses the fixture `bad`.
    #[derive(Clone, Default)]
    pub struct Peer {
        calls: Arc<Mutex<Vec<String>>>,
    }

    #[mcp_server]
    impl Peer {
        #[tool]
        async fn script_eval(
            &self,
            context: &ServerCtx,
            request: ScriptEvalRequest,
        ) -> ToolResult<CallToolResult> {
            self.calls.lock().await.push(request.source.clone());
            match request.source.as_str() {
                "missing" => return Ok(CallToolResult::new()),
                "malformed" => {
                    return Ok(
                        CallToolResult::new().with_structured_content(json!({"success": "wrong"}))
                    );
                }
                _ => {}
            }
            if request.source.contains("block") {
                context.cancelled().await;
                self.calls.lock().await.push("cancelled".to_owned());
            }
            if request.source == "slow" {
                sleep(SLOW).await;
            }
            let state = match request.source.as_str() {
                "failure" => ScriptTaskState::Failed,
                "timeout" => ScriptTaskState::TimedOut,
                _ => ScriptTaskState::Completed,
            };
            let outcome = match state {
                ScriptTaskState::Completed => {
                    Ok(request.fixture.map_or(Value::Null, Value::String))
                }
                _ => Err(ScriptErrorInfo {
                    error_type: if state == ScriptTaskState::TimedOut {
                        ScriptErrorType::Timeout
                    } else {
                        ScriptErrorType::Runtime
                    },
                    kind: None,
                    command: None,
                    owner: None,
                    message: "script rejected".to_owned(),
                    traceback: None,
                    screen: None,
                }),
            };
            let outcome = EvalReport {
                metadata: ExecutionMetadata {
                    app: "test".into(),
                    execution: ExecutionMode::LiveSession,
                    instance_id: "test-session".into(),
                    screen: Some(ScreenSize::default()),
                    reset: ResetPolicy::External,
                    fixture: None,
                    api_digest: Some("test-digest".into()),
                },
                outcome,
                logs: Vec::new(),
                assertions: Vec::new(),
                shots: Vec::new(),
                diagnostics: Vec::new(),
                timing: ScriptTiming::default(),
            };
            Ok(outcome.to_tool_result())
        }

        #[tool]
        async fn apply_fixture(&self, request: ApplyFixtureRequest) -> ToolResult<CallToolResult> {
            self.calls
                .lock()
                .await
                .push(format!("apply_fixture {}", request.name));
            Ok(if request.name == "bad" {
                CallToolResult::new()
                    .with_is_error(true)
                    .with_text_content("fixture rejected")
            } else {
                CallToolResult::structured(ApplyFixtureResponse {
                    applied: request.name,
                })
                .map_err(|error| ToolError::new(error.to_string()))?
            })
        }
    }

    pub async fn peer_session() -> Result<(Session, Arc<Mutex<Vec<String>>>, JoinHandle<()>)> {
        let peer = Peer::default();
        let calls = peer.calls.clone();
        let (client_stream, server_stream) = duplex(8192);
        let task = tokio::spawn(async move {
            let (reader, writer) = split(server_stream);
            Server::new(move || peer.clone())
                .serve_stream(reader, writer)
                .await
                .expect("peer transport");
        });
        let (reader, writer) = split(client_stream);
        let mut client = Client::new(CLIENT_NAME, CLIENT_VERSION);
        client.connect_stream(reader, writer).await?;
        Ok((Session::share_live(Arc::new(client)), calls, task))
    }

    /// Connect to a stateful peer as a headless session, which keeps a
    /// default fixture.
    async fn headless_peer_session() -> Result<(Session, JoinHandle<()>)> {
        let (mut session, _, peer) = peer_session().await?;
        session.transport = Transport::Headless {
            child: None,
            default_fixture: None,
        };
        Ok((session, peer))
    }

    /// Bounds a step that ends on a signal, so a regression fails instead of
    /// hanging.
    const BOUND: Duration = Duration::from_secs(10);

    /// Return the transport of a headless app whose process is `app`.
    fn headless(app: Child, default_fixture: Option<String>) -> Transport {
        Transport::Headless {
            child: Some(Box::new(Mutex::new(app))),
            default_fixture,
        }
    }

    /// Start an app that exits with code 3 only once something waits for it,
    /// because the wait closes its input.
    fn ending_app() -> Result<Child> {
        Ok(Command::new("sh")
            .args(["-c", "read line; exit 3"])
            .stdin(Stdio::piped())
            .spawn()?)
    }

    pub fn request(script: &str) -> ScriptEvalRequest {
        ScriptEvalRequest::new(script.to_owned())
    }

    /// Return whether the manager holds a live session.
    async fn is_live(manager: &SessionManager) -> bool {
        matches!(*manager.state.lock().await, Some(Current::Live { .. }))
    }

    /// Return whether the manager released a live session at `at`.
    async fn released_live(manager: &SessionManager, at: &Path) -> bool {
        matches!(
            &*manager.state.lock().await,
            Some(Current::Released { was: Released::Live(socket) }) if socket == at
        )
    }

    #[tokio::test(start_paused = true)]
    async fn regression_a_call_longer_than_the_idle_limit_keeps_its_session() -> Result<()> {
        let limit = Duration::from_secs(10);
        let (session, _, peer) = peer_session().await?;
        let manager = manager_with_session(session).await?;
        let watchdog = tokio::spawn(manager.clone().watch_idle(limit));
        {
            let _busy = manager.busy();
            drop(manager.session().await?);
            // Only the busy guard holds the session: the watchdog can take
            // the state lock throughout.
            sleep(limit * 3).await;
            assert!(is_live(&manager).await);
        }
        // The next call follows at once.
        task::yield_now().await;
        assert!(is_live(&manager).await);
        // The release comes one limit after the call ends.
        sleep(limit - Duration::from_secs(1)).await;
        assert!(is_live(&manager).await);
        sleep(Duration::from_secs(2)).await;
        assert!(matches!(
            *manager.state.lock().await,
            Some(Current::Released { .. })
        ));
        watchdog.abort();
        peer.abort();
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_that_starts_while_the_watchdog_waits_for_the_lock_keeps_its_session()
    -> Result<()> {
        let limit = Duration::from_secs(10);
        let (session, _, peer) = peer_session().await?;
        let manager = manager_with_session(session).await?;
        let watchdog = tokio::spawn(manager.clone().watch_idle(limit));
        // Holding the lock stops the watchdog between its check and its lock.
        let state = manager.state.lock().await;
        sleep(limit * 2).await;
        let busy = manager.busy();
        drop(state);
        task::yield_now().await;
        assert!(is_live(&manager).await);
        drop(busy);
        sleep(limit + Duration::from_secs(1)).await;
        assert!(!is_live(&manager).await);
        watchdog.abort();
        peer.abort();
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_cancelled_call_ends_its_busy_guard() -> Result<()> {
        let manager = Arc::new(SessionManager::new(LoadedConfig::load()?));
        let calling = manager.clone();
        let (started_tx, started_rx) = oneshot::channel();
        let call = tokio::spawn(async move {
            let _busy = calling.busy();
            started_tx.send(()).expect("the test waits");
            future::pending::<()>().await;
        });
        started_rx.await?;
        assert!(matches!(manager.activity.get(), Activity::Busy(n) if n.get() == 1));
        call.abort();
        assert!(call.await.unwrap_err().is_cancelled());
        assert!(matches!(manager.activity.get(), Activity::Idle(_)));
        Ok(())
    }

    #[test]
    fn activity_counts_overlapping_calls() {
        let activity = ActivityState::new();
        activity.start();
        activity.start();
        activity.end();
        assert!(matches!(activity.get(), Activity::Busy(n) if n.get() == 1));
        activity.end();
        assert!(matches!(activity.get(), Activity::Idle(_)));
        // An unmatched end leaves the tools idle.
        activity.end();
        assert!(matches!(activity.get(), Activity::Idle(_)));
    }

    /// Serve a stateful peer on `socket`, one connection after another.
    pub fn serve_peer(listener: UnixListener, peer: Peer) -> JoinHandle<()> {
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let peer = peer.clone();
                tokio::spawn(async move {
                    let (reader, writer) = stream.into_split();
                    drop(
                        Server::new(move || peer.clone())
                            .serve_stream(reader, writer)
                            .await,
                    );
                });
            }
        })
    }

    #[tokio::test]
    async fn regression_an_idle_release_of_a_live_app_reconnects_to_it() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let socket = directory.path().join("live.sock");
        let peer = Peer::default();
        let calls = peer.calls.clone();
        let server = serve_peer(UnixListener::bind(&socket)?, peer);
        let manager = Arc::new(SessionManager::new(LoadedConfig::load()?));
        manager.connect_live(&socket).await?;
        manager.session().await?.eval(request("first")).await?;
        assert!(manager.release_if_idle(Duration::ZERO).await);
        assert!(released_live(&manager, &socket).await);
        let session = manager.session().await?;
        assert_eq!(session.kind(), SessionKind::Live);
        session.eval(request("second")).await?;
        drop(session);
        assert_eq!(*calls.lock().await, ["first", "second"]);
        assert!(is_live(&manager).await);
        manager.disconnect().await?;
        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn a_released_live_app_that_is_gone_fails_and_keeps_its_socket() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let socket = directory.path().join("live.sock");
        let peer = Peer::default();
        let calls = peer.calls.clone();
        let server = serve_peer(UnixListener::bind(&socket)?, peer.clone());
        let manager = Arc::new(SessionManager::new(LoadedConfig::load()?));
        manager.connect_live(&socket).await?;
        assert!(manager.release_if_idle(Duration::ZERO).await);
        server.abort();
        drop(server.await);
        fs::remove_file(&socket)?;
        let error = manager.session().await.err().context("a gone app fails")?;
        assert!(format!("{error:#}").contains("released after it sat idle"));
        assert!(released_live(&manager, &socket).await);
        // The app comes back at the same socket, and a retry reaches it.
        let server = serve_peer(UnixListener::bind(&socket)?, peer);
        manager.session().await?.eval(request("again")).await?;
        assert_eq!(*calls.lock().await, ["again"]);
        manager.disconnect().await?;
        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn regression_an_idle_release_of_a_headless_app_keeps_its_default_fixture() -> Result<()>
    {
        let (session, peer) = headless_peer_session().await?;
        let manager = manager_with_session(session).await?;
        manager
            .session()
            .await?
            .apply_fixture("seed".to_owned())
            .await?;
        assert!(manager.release_if_idle(Duration::ZERO).await);
        let (next, next_peer) = headless_peer_session().await?;
        *manager
            .next_headless
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(next);
        let report = manager.session().await?.eval(request("success")).await?;
        assert_eq!(report.value(), Some(&json!("seed")));
        manager.disconnect().await?;
        peer.abort();
        next_peer.abort();
        Ok(())
    }

    #[tokio::test]
    async fn regression_a_headless_app_that_ended_is_started_again() -> Result<()> {
        let mut ended = Command::new("true").spawn()?;
        ended.wait().await?;
        // The second app closed its connection, and has yet to exit.
        for app in [ended, ending_app()?] {
            let (mut session, peer) = headless_peer_session().await?;
            session.transport = headless(app, Some("seed".to_owned()));
            peer.abort();
            timeout(BOUND, async {
                while session.client.is_connected() {
                    task::yield_now().await;
                }
            })
            .await?;
            let manager = manager_with_session(session).await?;
            let (next, next_peer) = headless_peer_session().await?;
            *manager
                .next_headless
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(next);
            let report = manager.session().await?.eval(request("success")).await?;
            assert_eq!(report.value(), Some(&json!("seed")));
            manager.disconnect().await?;
            next_peer.abort();
        }
        Ok(())
    }

    #[tokio::test]
    async fn regression_a_call_says_how_the_headless_app_ended() -> Result<()> {
        let (mut session, calls, peer) = peer_session().await?;
        session.transport = headless(ending_app()?, None);
        let ending = async {
            while calls.lock().await.is_empty() {
                task::yield_now().await;
            }
            peer.abort();
        };
        let call = async { tokio::join!(session.eval(request("block")), ending).0 };
        let error = timeout(BOUND, call).await?.expect_err("the app ended");
        assert_eq!(error.to_string(), "the headless app ended (exit status: 3)");
        assert!(
            matches!(
                error.downcast_ref::<tmcp::Error>(),
                Some(tmcp::Error::ConnectionClosed)
            ),
            "{error:#}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_released_hosted_app_fails_with_a_launch_hint_until_a_disconnect() -> Result<()> {
        let manager = Arc::new(SessionManager::new(LoadedConfig::load()?));
        let command = ResolvedCommand::new(
            vec!["todo".into(), "--live".into()],
            PathBuf::from("."),
            Default::default(),
        )?;
        *manager.state.lock().await = Some(Current::Released {
            was: Released::Hosted { command },
        });
        for error in [
            manager.session().await.err(),
            manager.terminal(&[], &Read::Now).await.err(),
        ] {
            let error = error.context("a released hosted app fails")?.to_string();
            assert!(error.contains("`todo --live`"), "{error}");
            assert!(error.contains("`launch`"), "{error}");
        }
        assert!(matches!(
            *manager.state.lock().await,
            Some(Current::Released {
                was: Released::Hosted { .. }
            })
        ));
        // An explicit disconnect leaves nothing, so the next call starts
        // headless.
        manager.disconnect().await?;
        assert!(manager.state.lock().await.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn an_explicit_disconnect_forgets_a_live_app() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let socket = directory.path().join("live.sock");
        let server = serve_peer(UnixListener::bind(&socket)?, Peer::default());
        let manager = Arc::new(SessionManager::new(LoadedConfig::load()?));
        manager.connect_live(&socket).await?;
        manager.disconnect().await?;
        assert!(manager.state.lock().await.is_none());
        manager.connect_live(&socket).await?;
        assert!(manager.release_if_idle(Duration::ZERO).await);
        manager.disconnect().await?;
        assert!(manager.state.lock().await.is_none());
        server.abort();
        Ok(())
    }

    pub async fn manager_with_session(session: Session) -> Result<Arc<SessionManager>> {
        let manager = Arc::new(SessionManager::new(LoadedConfig::load()?));
        let current = match session.kind() {
            SessionKind::Headless => Current::Headless(session),
            // A test peer has no socket to reconnect to.
            SessionKind::Live => Current::Live {
                session,
                socket: PathBuf::from("/nonexistent/peer.sock"),
            },
        };
        *manager.state.lock().await = Some(current);
        Ok(manager)
    }

    #[tokio::test]
    async fn eval_decodes_outcomes_including_error_envelopes() -> Result<()> {
        let (session, _, peer) = peer_session().await?;
        for (script, state) in [
            ("success", ScriptTaskState::Completed),
            ("failure", ScriptTaskState::Failed),
            ("timeout", ScriptTaskState::TimedOut),
        ] {
            let outcome = session.eval(request(script)).await?;
            assert_eq!(outcome.state(), state);
            assert_eq!(outcome.success(), state == ScriptTaskState::Completed);
        }
        for script in ["missing", "malformed"] {
            let error = session.eval(request(script)).await.unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("decode structured script_eval outcome")
            );
        }
        peer.abort();
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn regression_a_script_can_use_its_whole_timeout() -> Result<()> {
        let (session, _, peer) = peer_session().await?;
        let within = |source| ScriptEvalRequest {
            timeout_ms: Some(u64::try_from(SLOW.as_millis()).expect("a short time")),
            ..request(source)
        };
        assert!(session.eval(within("slow")).await?.success());
        // An app that hangs still fails the call.
        let started = Instant::now();
        assert!(session.eval(within("block")).await.is_err());
        assert_eq!(started.elapsed(), SLOW + EVAL_MARGIN);
        peer.abort();
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn regression_a_headless_command_can_build_before_it_serves() -> Result<()> {
        // A command that does not serve yet, as while Cargo builds it.
        let building = ResolvedCommand::new(
            vec!["sleep".into(), "600".into()],
            PathBuf::from("."),
            Default::default(),
        )?;
        let started = Instant::now();
        assert!(Session::spawn_headless(&building).await.is_err());
        let waited = started.elapsed();
        assert!(waited >= READY_TIMEOUT, "gave up after {waited:?}");
        Ok(())
    }

    #[tokio::test]
    async fn fixture_acknowledgments_and_headless_defaults() -> Result<()> {
        let (mut session, _, peer) = peer_session().await?;
        session.apply_fixture("good".to_owned()).await?;
        assert!(
            session
                .apply_fixture("bad".to_owned())
                .await
                .unwrap_err()
                .to_string()
                .contains("fixture rejected")
        );
        session.transport = Transport::Headless {
            child: None,
            default_fixture: None,
        };
        session.apply_fixture("default".to_owned()).await?;
        assert_eq!(
            session.eval(request("success")).await?.value(),
            Some(&json!("default"))
        );
        let mut explicit = request("success");
        explicit.fixture = Some("explicit".to_owned());
        assert_eq!(
            session.eval(explicit).await?.value(),
            Some(&json!("explicit"))
        );
        peer.abort();
        Ok(())
    }

    #[tokio::test]
    async fn regression_a_live_eval_applies_its_fixture_before_the_script() -> Result<()> {
        let (session, calls, peer) = peer_session().await?;
        let mut seeded = request("success");
        seeded.fixture = Some("good".to_owned());
        // The peer returns the fixture of the eval request, which a live app
        // refuses.
        assert_eq!(session.eval(seeded).await?.value(), Some(&Value::Null));
        let mut refused = request("success");
        refused.fixture = Some("bad".to_owned());
        assert!(session.eval(refused).await.is_err());
        assert_eq!(
            *calls.lock().await,
            ["apply_fixture good", "success", "apply_fixture bad"],
            "a script does not run after its fixture failed"
        );
        peer.abort();
        Ok(())
    }

    #[tokio::test]
    async fn failed_connection_leaves_the_manager_empty() -> Result<()> {
        let (session, _, peer) = peer_session().await?;
        let manager = manager_with_session(session).await?;
        let directory = tempfile::tempdir()?;
        assert!(
            manager
                .connect_live(&directory.path().join("missing.sock"))
                .await
                .is_err()
        );
        assert!(manager.state.lock().await.is_none());
        peer.abort();
        Ok(())
    }

    #[tokio::test]
    async fn connect_serializes_eval_and_disconnect_until_handshake_finishes() -> Result<()> {
        for disconnect in [false, true] {
            let directory = tempfile::tempdir()?;
            let socket = directory.path().join("peer.sock");
            let listener = UnixListener::bind(&socket)?;
            let (accepted_tx, accepted_rx) = oneshot::channel();
            let (release_tx, release_rx) = oneshot::channel();
            let peer = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.expect("accept");
                accepted_tx.send(()).expect("accepted signal");
                release_rx.await.expect("release handshake");
                let (reader, writer) = stream.into_split();
                Server::new(Peer::default)
                    .serve_stream(reader, writer)
                    .await
                    .expect("serve");
            });
            let manager = Arc::new(SessionManager::new(LoadedConfig::load()?));
            let connecting_manager = manager.clone();
            let connecting =
                tokio::spawn(async move { connecting_manager.connect_live(&socket).await });
            accepted_rx.await?;
            assert!(
                manager.state.try_lock().is_err(),
                "connection must own the transition lock"
            );
            let finished = Arc::new(AtomicBool::new(false));
            let operation_manager = manager.clone();
            let operation_finished = finished.clone();
            let (started_tx, started_rx) = oneshot::channel();
            let operation = tokio::spawn(async move {
                started_tx.send(()).expect("operation started");
                if disconnect {
                    operation_manager.disconnect().await?;
                } else {
                    assert!(
                        operation_manager
                            .session()
                            .await?
                            .eval(request("success"))
                            .await?
                            .success()
                    );
                }
                operation_finished.store(true, Ordering::SeqCst);
                Ok::<_, anyhow::Error>(())
            });
            started_rx.await?;
            assert!(!finished.load(Ordering::SeqCst));
            release_tx.send(()).expect("release");
            connecting.await??;
            operation.await??;
            assert_eq!(manager.state.lock().await.is_none(), disconnect);
            manager.disconnect().await?;
            peer.abort();
        }
        Ok(())
    }
}
