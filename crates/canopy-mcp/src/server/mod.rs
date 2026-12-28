use std::{
    fmt::Display,
    fs, io,
    os::unix::{fs::FileTypeExt, net::UnixStream as StdUnixStream},
    path::Path,
    result,
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

use canopy::script::AutomationHandle;
use ruau_script_api::{ScriptApiError, ScriptApiQuery, ScriptApiResponse};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use tmcp::{
    Server, ServerCtx, ToolError, ToolResult, mcp_server, schema::CallToolResult, tool_params,
};
use tokio::{
    net::{UnixListener, UnixStream},
    runtime::Builder,
    sync::{Semaphore, oneshot},
    task::{block_in_place, spawn_blocking},
    time::sleep,
};

use crate::{
    AppFactory, AppMetadata, BootstrapRequest, Error, Result,
    metadata::LiveContext,
    script::{
        ScriptEvalRequest, bootstrap_for_canopy, evaluate_live_request, query_script_api,
        validate_live_screen,
    },
};

#[cfg(test)]
mod headless_tests;

/// How long the live listener waits before it accepts again after an error
/// that can pass, such as too many open files.
const ACCEPT_RETRY: Duration = Duration::from_secs(1);

/// Convert an arbitrary error into a tmcp tool error.
fn tool_error(error: impl Display) -> ToolError {
    ToolError::new(error.to_string())
}

/// Stop work when its request is cancelled or the client ends the connection.
async fn request_cancelled(context: &ServerCtx) {
    tokio::select! {
        () = context.cancelled() => {},
        () = context.connection_closed() => {},
    }
}

/// Encode a typed payload as an MCP structured result.
fn to_tool_result(value: impl Serialize) -> ToolResult<CallToolResult> {
    CallToolResult::structured(value).map_err(tool_error)
}

/// Minimal stdio MCP server for canopy automation.
#[derive(Clone)]
struct CanopyMcpServer {
    /// Headless factory shared by all tool calls.
    factory: AppFactory,
    /// Bound app construction and execution across concurrent requests.
    workers: Arc<Semaphore>,
}

impl CanopyMcpServer {
    /// Share a small blocking-work budget between all connection clones.
    fn new(factory: AppFactory) -> Self {
        Self {
            factory,
            workers: Arc::new(Semaphore::new(4)),
        }
    }

    /// Keep the non-Send application on a blocking worker for its full
    /// lifetime.
    async fn run_headless<T: Send + 'static>(
        &self,
        context: &ServerCtx,
        work: impl FnOnce(AppFactory, oneshot::Receiver<()>) -> ToolResult<T> + Send + 'static,
    ) -> ToolResult<T> {
        let permit = tokio::select! {
            biased;
            () = request_cancelled(context) => return Err(tool_error("request cancelled")),
            permit = Arc::clone(&self.workers).acquire_owned() => permit.map_err(tool_error)?,
        };
        let factory = self.factory.clone();
        let (cancel, mut cancelled) = oneshot::channel();
        let worker = spawn_blocking(move || {
            // The worker retains its permit even if the async caller leaves.
            let _permit = permit;
            if !matches!(
                cancelled.try_recv(),
                Err(oneshot::error::TryRecvError::Empty)
            ) {
                return Err(tool_error("request cancelled"));
            }
            work(factory, cancelled)
        });
        tokio::select! {
            biased;
            () = request_cancelled(context) => {
                drop(cancel);
                Err(tool_error("request cancelled"))
            }
            result = worker => result.map_err(tool_error)?,
        }
        // Dropping the sender also cancels a worker when this future is
        // dropped.
    }
}

/// Request payload for applying a named fixture to a live app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[tool_params]
pub struct ApplyFixtureRequest {
    /// Registered fixture name.
    pub name: String,
}

/// Response returned after a fixture is applied to a live app.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ApplyFixtureResponse {
    /// Name of the applied fixture.
    pub applied: String,
}

/// Live MCP server that proxies tool calls onto a running canopy UI thread.
#[derive(Clone)]
struct LiveCanopyMcpServer {
    /// Handle used to marshal work onto the runloop thread.
    automation: AutomationHandle,
    /// One identity shared across reconnects.
    context: LiveContext,
}

#[mcp_server]
impl CanopyMcpServer {
    #[tool]
    /// Return the operating guide, generated API, fixtures, availability, and
    /// journal summary.
    async fn bootstrap(
        &self,
        context: &ServerCtx,
        params: BootstrapRequest,
    ) -> ToolResult<CallToolResult> {
        self.run_headless(context, move |factory, _cancelled| {
            let bootstrap = factory.bootstrap(&params);
            to_tool_result(bootstrap.map_err(|error| tool_error(error.report()))?)
        })
        .await
    }

    #[tool]
    /// Evaluate a Luau script against a fresh headless canopy app instance.
    async fn script_eval(
        &self,
        context: &ServerCtx,
        params: ScriptEvalRequest,
    ) -> ToolResult<CallToolResult> {
        self.run_headless(context, move |factory, cancelled| {
            Ok(factory
                .evaluate_cancellable(&params, cancelled)
                .to_tool_result())
        })
        .await
    }

    #[tool(read_only, output_schema = ScriptApiResponse)]
    /// Return shared discovery for the generated app API.
    async fn script_api(
        &self,
        context: &ServerCtx,
        params: ScriptApiQuery,
    ) -> ToolResult<CallToolResult> {
        self.run_headless(context, move |factory, _cancelled| {
            let api = factory.script_api();
            let api = api.map_err(|error| tool_error(error.report()))?;
            script_api_tool_result(query_script_api(api, &params))
        })
        .await
    }
}

#[mcp_server]
impl LiveCanopyMcpServer {
    #[tool]
    /// Return the operating guide, generated API, fixtures, availability, and
    /// journal summary.
    async fn bootstrap(&self, params: BootstrapRequest) -> ToolResult<CallToolResult> {
        let automation = self.automation.clone();
        let context = self.context.clone();
        let bootstrap = block_in_place(move || {
            automation.request(move |canopy| {
                let metadata = context.metadata(canopy)?;
                validate_live_screen(params.screen, &metadata)?;
                bootstrap_for_canopy(canopy, metadata)
            })
        })
        .map_err(tool_error)?;
        to_tool_result(bootstrap)
    }

    #[tool]
    /// Evaluate a Luau script against the currently running canopy app.
    async fn script_eval(
        &self,
        context: &ServerCtx,
        params: ScriptEvalRequest,
    ) -> ToolResult<CallToolResult> {
        tokio::select! {
            biased;
            () = request_cancelled(context) => Err(tool_error("request cancelled")),
            outcome = evaluate_live_request(self.automation.clone(), params, self.context.clone()) => Ok(outcome.to_tool_result()),
        }
    }

    #[tool(read_only, output_schema = ScriptApiResponse)]
    /// Return shared discovery for the generated running-app API.
    async fn script_api(&self, params: ScriptApiQuery) -> ToolResult<CallToolResult> {
        let automation = self.automation.clone();
        let api = block_in_place(move || {
            automation.request(|canopy| canopy.script_api().map(str::to_string))
        })
        .map_err(tool_error)?;
        script_api_tool_result(query_script_api(api, &params))
    }

    #[tool]
    /// Apply a named fixture to the running app and trigger a re-render.
    async fn apply_fixture(&self, params: ApplyFixtureRequest) -> ToolResult<CallToolResult> {
        let name = params.name;
        let applied_name = name.clone();
        let automation = self.automation.clone();
        block_in_place(move || automation.request(move |canopy| canopy.apply_fixture(&name)))
            .map_err(tool_error)?;
        to_tool_result(ApplyFixtureResponse {
            applied: applied_name,
        })
    }
}

/// Map shared discovery to one tmcp result envelope.
fn script_api_tool_result(
    result: result::Result<ScriptApiResponse, ScriptApiError>,
) -> ToolResult<CallToolResult> {
    match result {
        Ok(response) => {
            let structured = serde_json::to_value(&response).map_err(tool_error)?;
            Ok(CallToolResult::new()
                .with_structured_content(structured)
                .with_text_content(response.content))
        }
        Err(error) => {
            let structured = serde_json::to_value(&error).map_err(tool_error)?;
            Ok(CallToolResult::new()
                .with_is_error(true)
                .with_structured_content(structured)
                .with_text_content(error.message))
        }
    }
}

/// Serve `bootstrap`, `script_eval`, and `script_api` over stdio
/// for an app factory.
/// This low-level entry point grants trusted-local access to all exposed native
/// actions. Calling this function is the application's automation opt-in.
pub fn serve_stdio(factory: AppFactory) -> Result<()> {
    let server = CanopyMcpServer::new(factory);
    Server::new(move || server.clone())
        .serve_stdio_blocking()
        .map_err(Error::from)
}

/// Handle for a running live UDS MCP listener.
pub struct UdsServerHandle {
    /// Shutdown signal for the listener thread.
    shutdown_tx: Option<oneshot::Sender<()>>,
    /// Background listener thread, which removes the socket file at its end.
    thread: Option<thread::JoinHandle<Result<()>>>,
}

impl UdsServerHandle {
    /// Stop the listener and remove the socket path.
    pub fn stop(mut self) -> Result<()> {
        self.shutdown()
    }

    /// Signal the listener, and join its thread.
    fn shutdown(&mut self) -> Result<()> {
        if let Some(shutdown_tx) = self.shutdown_tx.take() {
            let _ignored = shutdown_tx.send(());
        }
        match self.thread.take() {
            Some(thread) => thread.join().map_err(|_| Error::ListenerThreadPanicked)?,
            None => Ok(()),
        }
    }
}

impl Drop for UdsServerHandle {
    fn drop(&mut self) {
        let _ignored = self.shutdown();
    }
}

/// Remove the socket that an ended app left at `path`, so that a listener can
/// bind it. A path that holds no socket, and a socket on which an app answers,
/// stay as they are and are errors.
fn remove_stale_socket(path: &Path) -> Result<()> {
    let failed = |error: io::Error| Error::file(path, &error);
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_socket() => {}
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("MCP socket path is not a socket: {}", path.display()),
            )
            .into());
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(failed(error)),
    }
    match StdUnixStream::connect(path) {
        Ok(_) => Err(failed(io::Error::new(
            io::ErrorKind::AddrInUse,
            "a running app already serves this socket",
        ))),
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
            fs::remove_file(path).map_err(failed)
        }
        // The app that served it has just ended.
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(failed(error)),
    }
}

/// What the live listener does after an accept fails.
#[derive(Debug, PartialEq, Eq)]
enum AcceptFailure {
    /// Accept at once: a client that gave up ends only its own connection.
    Accept,
    /// Accept after [`ACCEPT_RETRY`]: the cause can pass.
    Wait,
    /// End: the listening socket itself is broken, so no accept can work.
    End,
}

impl AcceptFailure {
    /// Return what follows `error`.
    fn of(error: &io::Error) -> Self {
        if matches!(
            error.kind(),
            io::ErrorKind::ConnectionAborted | io::ErrorKind::Interrupted
        ) {
            return Self::Accept;
        }
        match Errno::from_io_error(error) {
            Some(Errno::BADF | Errno::FAULT | Errno::INVAL | Errno::NOTSOCK | Errno::OPNOTSUPP) => {
                Self::End
            }
            _ => Self::Wait,
        }
    }
}

/// Give each connection of `accept` to `serve`, until `shutdown` or an error
/// that cannot pass.
async fn listen<A>(
    mut accept: impl FnMut() -> A,
    mut serve: impl FnMut(UnixStream),
    mut shutdown: oneshot::Receiver<()>,
) -> Result<()>
where
    A: Future<Output = io::Result<UnixStream>>,
{
    loop {
        let error = tokio::select! {
            _ = &mut shutdown => return Ok(()),
            accepted = accept() => match accepted {
                Ok(stream) => {
                    serve(stream);
                    continue;
                }
                Err(error) => error,
            },
        };
        match AcceptFailure::of(&error) {
            AcceptFailure::Accept => {}
            AcceptFailure::Wait => {
                tracing::warn!(%error, "the live automation socket could not accept a client");
                tokio::select! {
                    _ = &mut shutdown => return Ok(()),
                    () = sleep(ACCEPT_RETRY) => {}
                }
            }
            AcceptFailure::End => return Err(error.into()),
        }
    }
}

/// Serve live MCP automation for a running canopy app over a Unix-domain
/// socket.
///
/// The listener takes over a socket that an ended app left at the path, and
/// refuses one on which an app answers.
///
/// This low-level entry point grants trusted-local access. The application must
/// choose a private socket directory and enforce suitable host filesystem
/// permissions.
pub fn serve_uds(
    socket_path: impl AsRef<Path>,
    automation: AutomationHandle,
    metadata: AppMetadata,
) -> Result<UdsServerHandle> {
    let context = LiveContext::new(metadata);
    let socket_path = socket_path.as_ref().to_path_buf();
    remove_stale_socket(&socket_path)?;

    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let (ready_tx, ready_rx) = mpsc::channel();
    let thread = thread::spawn(move || {
        let runtime = match Builder::new_multi_thread().enable_all().build() {
            Ok(runtime) => runtime,
            Err(error) => {
                let _ignored = ready_tx.send(Err(Error::from(error)));
                return Ok(());
            }
        };
        runtime.block_on(async move {
            let listener = match UnixListener::bind(&socket_path) {
                Ok(listener) => {
                    let _ignored = ready_tx.send(Ok(()));
                    listener
                }
                Err(error) => {
                    let error = Error::file(&socket_path, &error);
                    let _ignored = ready_tx.send(Err(error));
                    return Ok(());
                }
            };

            let accept = async || listener.accept().await.map(|(stream, _)| stream);
            let serve = |stream: UnixStream| {
                let automation = automation.clone();
                let context = context.clone();
                tokio::spawn(async move {
                    let (reader, writer) = stream.into_split();
                    let _ignored = Server::new(move || LiveCanopyMcpServer {
                        automation: automation.clone(),
                        context: context.clone(),
                    })
                    .serve_stream(reader, writer)
                    .await;
                });
            };
            let result = listen(accept, serve, shutdown_rx).await;
            let _ignored = fs::remove_file(&socket_path);
            result
        })
    });

    ready_rx
        .recv()
        .map_err(|_| Error::ListenerReadinessClosed)??;

    Ok(UdsServerHandle {
        shutdown_tx: Some(shutdown_tx),
        thread: Some(thread),
    })
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        future,
        os::unix::{fs::symlink, net::UnixListener as StdUnixListener},
        panic::catch_unwind,
        path::Path,
    };

    use canopy::{
        CanopyBuilder, Register, Setup, Widget, derive_commands, error::Result as CanopyResult,
        geom::Size, runtime::TurnInput, script::Fixture, testing::contracts,
    };
    use tokio::{sync::mpsc as async_mpsc, time::timeout};

    use super::*;
    use crate::metadata::test_app_factory as app_factory;

    #[test]
    fn uds_preserves_non_socket_paths() -> crate::Result<()> {
        let directory = tempfile::tempdir()?;
        let file = directory.path().join("data");
        fs::write(&file, "preserve me")?;
        let link = directory.path().join("link");
        symlink(&file, &link)?;
        let dangling = directory.path().join("dangling");
        symlink(directory.path().join("absent"), &dangling)?;
        let folder = directory.path().join("folder");
        fs::create_dir(&folder)?;
        for path in [&file, &link, &dangling, &folder] {
            let error = serve_uds(
                path,
                CanopyBuilder::new().build()?.automation_handle(),
                AppMetadata::test(),
            )
            .err()
            .expect("reject non-socket");
            assert!(
                matches!(error, crate::Error::Io(error) if error.kind() == io::ErrorKind::AlreadyExists)
            );
        }
        assert_eq!(fs::read_to_string(&file)?, "preserve me");
        assert_eq!(fs::read_link(&link)?, file);
        assert_eq!(fs::read_link(&dangling)?, directory.path().join("absent"));
        Ok(())
    }

    #[test]
    fn a_socket_that_cannot_bind_is_named() -> crate::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("absent").join("app.sock");
        let error = serve_uds(
            &path,
            CanopyBuilder::new().build()?.automation_handle(),
            AppMetadata::test(),
        )
        .err()
        .expect("its directory is not there");
        assert!(
            error.to_string().starts_with(&path.display().to_string()),
            "{error}"
        );
        Ok(())
    }

    /// Return a copy of the socket on which this process listens at `path`.
    #[cfg(target_os = "linux")]
    fn listener_at(path: &Path) -> crate::Result<StdUnixListener> {
        use rustix::process::{PidfdFlags, PidfdGetfdFlags, getpid, pidfd_getfd, pidfd_open};

        let process = pidfd_open(getpid(), PidfdFlags::empty()).map_err(io::Error::from)?;
        for entry in fs::read_dir("/proc/self/fd")? {
            let Ok(number) = entry?.file_name().to_string_lossy().parse() else {
                continue;
            };
            let Ok(copy) = pidfd_getfd(&process, number, PidfdGetfdFlags::empty()) else {
                continue;
            };
            let listener = StdUnixListener::from(copy);
            if listener
                .local_addr()
                .is_ok_and(|address| address.as_pathname() == Some(path))
            {
                return Ok(listener);
            }
        }
        panic!("no socket listens at {}", path.display());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn regression_a_listener_that_failed_leaves_the_socket_of_a_later_app() -> crate::Result<()> {
        use std::{net::Shutdown, os::fd::OwnedFd, time::Instant};

        let directory = tempfile::tempdir()?;
        let path = directory.path().join("app.sock");
        let server = serve_uds(
            &path,
            CanopyBuilder::new().build()?.automation_handle(),
            AppMetadata::test(),
        )?;
        // A blocking accept fails on a listening socket that is shut down; a
        // nonblocking one would only wait for a client.
        let listener = listener_at(&path)?;
        listener.set_nonblocking(false)?;
        StdUnixStream::from(OwnedFd::from(listener)).shutdown(Shutdown::Both)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while !server
            .thread
            .as_ref()
            .is_some_and(thread::JoinHandle::is_finished)
        {
            assert!(Instant::now() < deadline, "the listener ends");
            thread::sleep(Duration::from_millis(1));
        }
        let later = StdUnixListener::bind(&path)?;
        assert!(server.stop().is_err(), "the accept failed");
        assert!(path.exists(), "the later app keeps its socket");
        drop(later);
        Ok(())
    }

    #[test]
    fn uds_starts_new_and_replaces_stale_socket() -> crate::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("app.sock");
        for stale in [false, true] {
            if stale {
                drop(StdUnixListener::bind(&path)?);
            }
            let server = serve_uds(
                &path,
                CanopyBuilder::new().build()?.automation_handle(),
                AppMetadata::test(),
            )?;
            assert!(fs::symlink_metadata(&path)?.file_type().is_socket());
            server.stop()?;
            assert!(!path.exists());
        }
        Ok(())
    }

    #[test]
    fn regression_a_socket_of_a_running_app_is_refused() -> crate::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("app.sock");
        let serve = || -> crate::Result<UdsServerHandle> {
            serve_uds(
                &path,
                CanopyBuilder::new().build()?.automation_handle(),
                AppMetadata::test(),
            )
        };
        let running = serve()?;
        let error = serve().err().expect("the socket is in use");
        assert!(
            matches!(&error, crate::Error::Io(error) if error.kind() == io::ErrorKind::AddrInUse),
            "{error:?}"
        );
        assert!(
            error.to_string().starts_with(&path.display().to_string()),
            "{error}"
        );
        StdUnixStream::connect(&path).expect("the running app still answers");
        running.stop()?;
        serve()?.stop()
    }

    /// Run the listener over accepts that end with each of `accepts` in turn,
    /// and then with none. Return the number of clients that it served as
    /// [`ACCEPT_RETRY`] passed for each accept, and its result, if it ended.
    async fn listen_to(
        accepts: impl IntoIterator<Item = io::Result<UnixStream>>,
    ) -> (usize, Option<crate::Result<()>>) {
        let mut accepts = accepts.into_iter().collect::<VecDeque<_>>();
        let limit = ACCEPT_RETRY * u32::try_from(accepts.len() + 1).expect("a few accepts");
        let accept = || {
            let next = accepts.pop_front();
            async move {
                match next {
                    Some(accepted) => accepted,
                    None => future::pending().await,
                }
            }
        };
        let mut served = 0;
        let (_shutdown, stopped) = oneshot::channel::<()>();
        let ended = timeout(limit, listen(accept, |_| served += 1, stopped)).await;
        (served, ended.ok())
    }

    #[tokio::test(start_paused = true)]
    async fn regression_an_accept_error_that_can_pass_keeps_the_listener() -> crate::Result<()> {
        let (client, _app) = UnixStream::pair()?;
        let errors =
            [Errno::CONNABORTED, Errno::MFILE, Errno::NFILE].map(|errno| Err(errno.into()));
        let (served, ended) = listen_to(errors.into_iter().chain([Ok(client)])).await;
        assert_eq!(served, 1, "the listener serves the client after the errors");
        assert!(ended.is_none(), "{ended:?}");
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn an_accept_error_that_cannot_pass_ends_the_listener() -> crate::Result<()> {
        let (client, _app) = UnixStream::pair()?;
        let (served, ended) = listen_to([Err(Errno::BADF.into()), Ok(client)]).await;
        assert_eq!(served, 0);
        assert!(matches!(ended, Some(Err(crate::Error::Io(_)))), "{ended:?}");
        Ok(())
    }

    struct EchoNode {
        value: i32,
        started: Option<mpsc::Sender<()>>,
    }

    #[derive_commands]
    impl EchoNode {
        fn new() -> Self {
            Self {
                value: 0,
                started: None,
            }
        }

        #[command]
        fn signal_started(&self) {
            if let Some(started) = &self.started {
                started.send(()).expect("test observer remains connected");
            }
        }

        #[command]
        fn ping(&self) -> &'static str {
            "pong"
        }

        #[command]
        fn set(&mut self, value: i32) {
            self.value = value;
        }

        #[command]
        fn get(&self) -> i32 {
            self.value
        }
    }

    impl Widget for EchoNode {}

    impl Register for EchoNode {
        fn register(setup: &mut Setup) -> CanopyResult<()> {
            setup.add_commands::<Self>()
        }
    }

    fn server() -> CanopyMcpServer {
        CanopyMcpServer::new(app_factory(|| {
            CanopyBuilder::new()
                .configure(|setup| {
                    EchoNode::register(setup)?;
                    setup.register_fixture(Fixture::new(
                        "seeded",
                        "Set echo_node to a known value",
                        |canopy| canopy.eval_script("echo_node.set(41)").map(|_| ()),
                    ))
                })
                .assemble(|canopy| {
                    canopy.replace_root(EchoNode::new())?;
                    Ok(())
                })
                .build()
                .map_err(Into::into)
        }))
    }

    fn context() -> ServerCtx {
        ServerCtx::notification_only(async_mpsc::channel(1).0)
    }

    #[tokio::test]
    async fn script_api_returns_shared_dynamic_discovery() {
        let server = server();
        let overview = server
            .script_api(&context(), ScriptApiQuery::default())
            .await
            .expect("overview");
        assert_eq!(overview.structured_content.unwrap()["mode"], "overview");

        let listed = server
            .script_api(&context(), ScriptApiQuery::list())
            .await
            .expect("list");
        assert!(listed.text().unwrap().contains("echo_node.ping"));

        let detail = server
            .script_api(&context(), ScriptApiQuery::detail("echo_node.ping"))
            .await
            .expect("detail");
        assert_eq!(detail.structured_content.unwrap()["mode"], "detail");

        let missing = server
            .script_api(&context(), ScriptApiQuery::detail("missing-path"))
            .await
            .expect("missing result");
        assert!(missing.is_error());
        assert_eq!(missing.structured_content.unwrap()["kind"], "not_found");
    }

    #[tokio::test]
    async fn bootstrap_returns_digest_inventory_and_availability() {
        let result = server()
            .bootstrap(&context(), BootstrapRequest::default())
            .await
            .expect("bootstrap");
        let payload = result.structured_content.expect("structured content");
        assert!(payload.get("api").is_none());
        assert!(
            !payload["metadata"]["api_digest"]
                .as_str()
                .expect("digest")
                .is_empty()
        );
        assert_eq!(payload["api_sources"][0]["source"], "canopy");
        assert!(
            payload["focus_commands"]
                .as_array()
                .expect("commands")
                .iter()
                .any(|command| command["owner"] == "echo_node" && command["name"] == "ping")
        );
        assert_eq!(payload["fixtures"][0]["name"], "seeded");
    }

    #[tokio::test]
    async fn shared_trace_through_direct_mcp_handler() -> crate::Result<()> {
        let server = CanopyMcpServer::new(AppFactory::new(
            AppMetadata {
                app: "contract".into(),
                reset: crate::ResetPolicy::Isolated,
            },
            || Ok(contracts::app()?),
        ));
        let response = server
            .script_eval(
                &context(),
                ScriptEvalRequest {
                    screen: Some(crate::ScreenSize {
                        width: 12,
                        height: 3,
                    }),
                    ..ScriptEvalRequest::new(contracts::SCRIPT)
                },
            )
            .await
            .expect("direct MCP evaluation");
        let outcome: crate::EvalReport =
            serde_json::from_value(response.structured_content.expect("structured result"))
                .expect("typed eval outcome");
        assert!(outcome.success(), "{outcome:?}");
        assert_eq!(
            outcome.value(),
            Some(
                &contracts::expected()
                    .to_external_json_value()
                    .expect("the expected value is JSON")
            )
        );
        assert_eq!(outcome.metadata.app, "contract");
        Ok(())
    }

    /// Connect one real MCP client to the test listener.
    async fn live_client(path: &Path) -> crate::Result<tmcp::Client<()>> {
        let stream = UnixStream::connect(path).await?;
        let (reader, writer) = stream.into_split();
        let mut client = tmcp::Client::new("metadata-test", "1");
        client.connect_stream(reader, writer).await?;
        Ok(client)
    }

    /// Apply a fixture from a script. Its own report names the fixture `before`
    /// it, and the next request names the one that the script applied.
    async fn script_fixture_trace(
        client: &tmcp::Client<()>,
        before: &crate::ExecutionMetadata,
    ) -> crate::Result<()> {
        let scripted: crate::EvalReport = client
            .call_tool(
                "script_eval",
                ScriptEvalRequest::new("canopy.apply_fixture(\"cleared\")\nreturn echo_node.get()"),
            )
            .structured()
            .await?;
        assert_eq!(scripted.value(), Some(&serde_json::Value::from(-1)));
        assert_eq!(scripted.metadata, *before, "none was applied before");
        let cleared: crate::BootstrapResponse = client
            .call_tool("bootstrap", BootstrapRequest::default())
            .structured()
            .await?;
        assert_eq!(cleared.metadata.fixture.as_deref(), Some("cleared"));
        Ok(())
    }

    /// Exercise successful and failed fixtures, then reconnect to the same
    /// listener.
    async fn reconnect_metadata_trace(path: &Path) -> crate::Result<()> {
        let client = live_client(path).await?;
        let before: crate::BootstrapResponse = client
            .call_tool("bootstrap", BootstrapRequest::default())
            .structured()
            .await?;
        assert_eq!(before.metadata.reset, crate::ResetPolicy::External);
        let missing = client
            .call_tool(
                "apply_fixture",
                ApplyFixtureRequest {
                    name: "missing".into(),
                },
            )
            .await?;
        assert!(missing.is_error());
        let unchanged: crate::BootstrapResponse = client
            .call_tool("bootstrap", BootstrapRequest::default())
            .structured()
            .await?;
        assert_eq!(unchanged.metadata, before.metadata);
        let recursive = client
            .call_tool(
                "apply_fixture",
                ApplyFixtureRequest {
                    name: "scripted".into(),
                },
            )
            .await?;
        assert!(recursive.is_error());
        assert!(
            recursive
                .error_message()
                .unwrap_or_default()
                .contains("another runtime turn or evaluation is active")
        );
        let still_external: crate::BootstrapResponse = client
            .call_tool("bootstrap", BootstrapRequest::default())
            .structured()
            .await?;
        assert_eq!(still_external.metadata, before.metadata);
        script_fixture_trace(&client, &before.metadata).await?;
        let applied = client
            .call_tool(
                "apply_fixture",
                ApplyFixtureRequest {
                    name: "seeded".into(),
                },
            )
            .await?;
        assert!(
            !applied.is_error(),
            "fixture application failed: {applied:?}"
        );
        let outcome: crate::EvalReport = client
            .call_tool(
                "script_eval",
                ScriptEvalRequest::new("return echo_node.get()"),
            )
            .structured()
            .await?;
        assert!(outcome.success());
        assert_eq!(outcome.value(), Some(&serde_json::Value::from(7)));
        assert_eq!(
            outcome.metadata,
            crate::ExecutionMetadata {
                fixture: Some("seeded".into()),
                ..before.metadata.clone()
            },
            "a fixture keeps the live instance and reset policy"
        );
        drop(client);
        let reconnected = live_client(path).await?;
        let after: crate::BootstrapResponse = reconnected
            .call_tool("bootstrap", BootstrapRequest::default())
            .structured()
            .await?;
        assert_eq!(after.metadata.instance_id, before.metadata.instance_id);
        assert_eq!(after.metadata.fixture.as_deref(), Some("seeded"));
        assert_eq!(after.metadata.execution, crate::ExecutionMode::LiveSession);
        Ok(())
    }

    #[test]
    fn live_metadata_survives_real_socket_reconnects() -> crate::Result<()> {
        use futures::{StreamExt, executor};
        let mut canopy = CanopyBuilder::new()
            .configure(|setup| {
                EchoNode::register(setup)?;
                for (name, value) in [("seeded", 7), ("cleared", -1)] {
                    setup.register_fixture(Fixture::new(
                        name,
                        "Set persistent live state",
                        move |canopy| {
                            canopy.with_root_context(|ctx| {
                                ctx.dispatch_exact(ctx.node_id(), &EchoNode::call_set(value))?;
                                Ok(())
                            })
                        },
                    ))?;
                }
                setup.register_fixture(Fixture::new(
                    "scripted",
                    "Attempt recursive top-level evaluation",
                    |canopy| canopy.eval_script("echo_node.set(99)").map(|_| ()),
                ))
            })
            .build()?;
        canopy.replace_root(EchoNode::new())?;
        canopy.set_screen_size(Size::new(20, 5))?;
        canopy.turn(TurnInput::Prepare)?;
        let automation = canopy.automation_handle();
        let mut events = canopy.take_event_receiver().expect("test owns events");
        let directory = tempfile::tempdir()?;
        let socket = directory.path().join("metadata.sock");
        let server = serve_uds(
            &socket,
            automation.clone(),
            AppMetadata {
                app: "live-test".into(),
                reset: crate::ResetPolicy::External,
            },
        )?;
        let (done_tx, done_rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let result = catch_unwind(|| {
                Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(crate::Error::from)
                    .and_then(|runtime| runtime.block_on(reconnect_metadata_trace(&socket)))
            });
            done_tx.send(result).expect("test observer connected");
            automation
                .submit(Box::new(|_| {}))
                .expect("wake test observer");
        });
        let result = loop {
            if let Ok(result) = done_rx.try_recv() {
                break result;
            }
            executor::block_on(events.next()).expect("MCP work wakes UI");
            canopy.turn(TurnInput::Wake)?;
        };
        worker.join().expect("MCP client worker");
        server.stop()?;
        result.expect("live transport metadata assertions")
    }

    #[tokio::test]
    async fn script_eval_returns_json_payload() {
        let result = server()
            .script_eval(
                &context(),
                ScriptEvalRequest::new("return echo_node.ping()".to_string()),
            )
            .await
            .expect("script_eval");
        let payload = result.structured_content.expect("structured content");
        assert_eq!(payload["success"], serde_json::Value::Bool(true));
        assert_eq!(
            payload["value"],
            serde_json::Value::String("pong".to_string())
        );
    }

    #[tokio::test]
    async fn script_eval_applies_headless_fixture() {
        let result = server()
            .script_eval(
                &context(),
                ScriptEvalRequest {
                    fixture: Some("seeded".to_string()),
                    ..ScriptEvalRequest::new("return echo_node.get()")
                },
            )
            .await
            .expect("script_eval");
        let payload = result.structured_content.expect("structured content");
        assert_eq!(payload["success"], serde_json::Value::Bool(true));
        assert_eq!(payload["value"], serde_json::Value::from(41));
    }

    #[tokio::test]
    async fn script_eval_with_many_waits_survives_tokio_coop_budget() {
        // Cross Tokio's cooperative budget with ready host roundtrips while
        // the synchronous factory is nested inside a Tokio task.
        let script =
            "for _ = 1, 300 do canopy.wait_for(function() return true end, 50) end return echo_node.ping()"
                .to_string();
        let result = server()
            .script_eval(
                &context(),
                ScriptEvalRequest {
                    timeout_ms: Some(20_000),
                    ..ScriptEvalRequest::new(script)
                },
            )
            .await
            .expect("script_eval");
        let payload = result.structured_content.expect("structured content");
        assert_eq!(payload["success"], serde_json::Value::Bool(true));
        assert_eq!(
            payload["value"],
            serde_json::Value::String("pong".to_string())
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn script_eval_under_tokio_preserves_execution_timeouts() {
        // Exercise both a parked publication waiter and a busy VM. Neither
        // execution limit may depend on Tokio's cooperative budget.
        for script in [
            "canopy.wait_for(function() return false end, 10000)",
            "while true do end",
        ] {
            let result = server()
                .script_eval(
                    &context(),
                    ScriptEvalRequest {
                        timeout_ms: Some(50),
                        ..ScriptEvalRequest::new(script)
                    },
                )
                .await
                .expect("script_eval");
            let payload = result.structured_content.expect("structured content");
            assert_eq!(payload["success"], serde_json::Value::Bool(false));
            assert_eq!(payload["state"], "timed_out");
            assert_eq!(payload["error"]["type"], "timeout");
        }
    }

    #[tokio::test]
    async fn script_eval_reports_typecheck_errors() {
        let result = server()
            .script_eval(
                &context(),
                ScriptEvalRequest::new("echo_node.ping(1)".to_string()),
            )
            .await
            .expect("script_eval");
        let payload = result.structured_content.expect("structured content");
        assert_eq!(payload["success"], serde_json::Value::Bool(false));
        assert_eq!(
            payload["state"],
            serde_json::Value::String("failed".to_string())
        );
        assert_eq!(
            payload["error"]["type"],
            serde_json::Value::String("typecheck".to_string())
        );
        assert!(
            payload["diagnostics"]
                .as_array()
                .is_some_and(|items| !items.is_empty())
        );
    }
    #[test]
    fn live_pending_eval_allows_native_progress_and_reports_busy() -> crate::Result<()> {
        use canopy::{
            error::Error as CanopyError, geom::Size, runtime::TurnInput, script::EvalRequest,
        };
        use futures::{StreamExt, executor};

        let mut canopy = CanopyBuilder::new().configure(EchoNode::register).build()?;
        let (started_tx, started_rx) = mpsc::channel();
        canopy.replace_root(EchoNode {
            value: 0,
            started: Some(started_tx),
        })?;
        canopy.set_screen_size(Size::new(20, 5))?;
        canopy.turn(TurnInput::Prepare)?;
        let automation = canopy.automation_handle();
        let mut events = canopy
            .take_event_receiver()
            .expect("test owns event receiver");
        let server = LiveCanopyMcpServer {
            automation: automation.clone(),
            context: LiveContext::new(AppMetadata::test()),
        };
        let worker = thread::spawn(move || {
            let runtime = Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(server.script_eval(&context(), ScriptEvalRequest::new("echo_node.signal_started(); canopy.wait_for(function() return echo_node.get() == 7 end); return echo_node.get()".to_string()))).expect("live eval transport")
        });
        while started_rx.try_recv().is_err() {
            executor::block_on(events.next()).expect("queued work wakes the UI");
            let outcome = canopy.turn(TurnInput::Wake)?;
            assert!(
                outcome.completed.is_empty(),
                "wait must remain pending before mutation"
            );
        }
        assert!(
            !worker.is_finished(),
            "MCP must await the pending runtime ticket"
        );
        let busy = automation.submit_eval(EvalRequest::new("return 99"))?;
        let (mutation_tx, mutation_rx) = mpsc::channel();
        automation.submit(Box::new(move |canopy| {
            let result = canopy.with_root_context(|ctx| {
                ctx.dispatch_exact(ctx.node_id(), &EchoNode::call_set(7))?;
                Ok(())
            });
            mutation_tx
                .send(result)
                .expect("mutation observer connected");
        }))?;
        executor::block_on(events.next()).expect("native mutation wakes the UI");
        canopy.turn(TurnInput::Wake)?;
        mutation_rx.recv().expect("native callback ran")?;
        let busy_result = executor::block_on(busy.completion).expect("busy request completed");
        assert!(matches!(
            busy_result.result.as_ref(),
            Err(CanopyError::ScriptBusy(_))
        ));
        while !worker.is_finished() {
            canopy.turn(TurnInput::Wake)?;
        }
        let response = worker.join().expect("MCP worker exits");
        let payload = response
            .structured_content
            .expect("structured evaluation result");
        assert_eq!(payload["success"], true);
        assert_eq!(payload["value"], 7);
        Ok(())
    }
}
