use std::{
    borrow::Cow,
    result,
    time::{Duration, Instant},
};

use canopy::{
    Canopy,
    commands::{CommandStatus, CommandTarget, ScriptEnum},
    error::{Error as CanopyError, Result as CanopyResult, ScriptErrorKind},
    layout::FrameMode,
    render::{GraphicsCapabilities, NopBackend},
    script::{
        AutomationHandle, EvalOutcome, EvalRequest, FixtureInfo, ScriptAssertion,
        ScriptCheckDiagnostic, ScriptCheckSeverity, ScriptShot,
    },
};
use ruau_script_api::{
    ScriptApiAvailability, ScriptApiCatalog, ScriptApiEntry, ScriptApiError, ScriptApiGuide,
    ScriptApiLoad, ScriptApiQuery, ScriptApiResponse, ScriptApiSource, ScriptApiTask,
};
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use serde_json::Value as JsonValue;
use tmcp::{schema::CallToolResult, tool_params};
use tokio::{sync::oneshot, task::spawn_blocking};

#[cfg(test)]
use crate::metadata::test_app_factory as app_factory;
use crate::{AppFactory, ExecutionMetadata, Result, ScreenSize, metadata::LiveContext};

/// Short operating guide returned by the bootstrap tool.
const BOOTSTRAP_GUIDE: &str = "Use script_eval for actions and assertions. Scripts run against \
the generated Luau API. canopy.screen_text() returns the published frame's text after a prepare, \
canopy.shows(text) and canopy.find_text(text) search it, and canopy.snapshot() returns its cells \
and nodes. The screenshot tool of canopyctl draws the frame as an image. canopy.send_key(key), \
canopy.send_text(text), and canopy.send_click(at) send input, where a place is a point, a \
rectangle, or a node. canopy.available_bindings(), canopy.commands(), \
canopy.route_trace(), and canopy.script_journal() describe input and history. Prefer typed \
command calls over coordinate input when possible. owner.command(...) finds its \
node from the script origin, which is the root for a top-level script. \
canopy.run(command.owner.command(...), target) runs the command on exactly the node that target \
names, or finds its node from the focus when target is \"focus\".";

/// Request payload for the `script_eval` tool.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[tool_params]
pub struct ScriptEvalRequest {
    /// Luau source code to execute.
    pub source: String,
    /// Optional named fixture applied before evaluation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fixture: Option<String>,
    /// Optional evaluation timeout in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Optional headless dimensions; live requests may only confirm current
    /// dimensions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen: Option<ScreenSize>,
    /// Frame layout for a headless evaluation. The default is precise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_mode: Option<FrameMode>,
    /// Check content clearance against painted frame cells in headless
    /// captures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_frames: Option<bool>,
    /// Optional headless terminal graphics capabilities (for example Kitty
    /// `U=1` placeholders and cell pixel dimensions for screenshot rendering).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphics: Option<GraphicsCapabilities>,
}

impl ScriptEvalRequest {
    /// Construct a request with default fixture, timeout, screen, and graphics
    /// options.
    pub fn new(source: impl Into<String>) -> Self {
        Self {
            source: source.into(),
            fixture: None,
            timeout_ms: None,
            screen: None,
            frame_mode: None,
            audit_frames: None,
            graphics: None,
        }
    }

    /// Return the time limit of the evaluation, or `None` without one. A
    /// `timeout_ms` of zero sets no limit.
    pub fn timeout(&self) -> Option<Duration> {
        self.timeout_ms
            .filter(|timeout| *timeout > 0)
            .map(Duration::from_millis)
    }
}

/// How long an evaluation may take beyond the timeout of its script, for the
/// deadline of the client that calls it. A headless app is built, takes its
/// fixture, and draws around the script, and a live app first ends its current
/// turn. A client that waits less can miss the report of a script that timed
/// out.
pub const EVAL_MARGIN: Duration = Duration::from_secs(30);

/// Optional dimensions for bootstrap replay preflight.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[tool_params]
pub struct BootstrapRequest {
    /// Requested headless screen, or a live screen compatibility check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen: Option<ScreenSize>,
}

/// Timing information for a script evaluation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScriptTiming {
    /// Time spent constructing and rendering the headless app.
    pub build_ms: u64,
    /// Time spent executing the script and drawing its frames.
    pub exec_ms: u64,
    /// Total wall-clock time for the request.
    pub total_ms: u64,
}

/// Evaluation task state exposed to automation callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScriptTaskState {
    /// Evaluation completed successfully.
    Completed,
    /// Evaluation failed before completion.
    Failed,
    /// Evaluation stopped at the cooperative timeout boundary.
    TimedOut,
    /// Evaluation was explicitly cancelled.
    Cancelled,
}

/// Pipeline stage that caused a script evaluation to fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScriptErrorType {
    /// Application construction or initial rendering failed.
    Build,
    /// Luau typechecking failed.
    Typecheck,
    /// Evaluation exceeded its cooperative timeout.
    Timeout,
    /// Evaluation failed while running.
    Runtime,
    /// Evaluation was explicitly cancelled.
    Cancelled,
    /// Request metadata or options were invalid.
    Invalid,
}

impl From<ScriptErrorType> for ScriptTaskState {
    fn from(error_type: ScriptErrorType) -> Self {
        match error_type {
            ScriptErrorType::Timeout => Self::TimedOut,
            ScriptErrorType::Cancelled => Self::Cancelled,
            _ => Self::Failed,
        }
    }
}

/// Error details included in a failed script evaluation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScriptErrorInfo {
    #[serde(rename = "type")]
    /// Pipeline stage that failed.
    pub error_type: ScriptErrorType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Stable host error category such as `no_target` or `unknown_command`,
    /// when the failure carried structured fields.
    pub kind: Option<ScriptErrorKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Command id when the error came from command dispatch.
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Owner name when the error came from node-target resolution.
    pub owner: Option<String>,
    /// Human-readable error message.
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Calls that led to the failure of a script that ran, one on each line,
    /// the innermost first.
    pub traceback: Option<Box<str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Text of the last frame, for an evaluation that timed out.
    pub screen: Option<String>,
}

/// Structured response for the `script_eval` tool and smoke runner.
///
/// The JSON form states the outcome as `success`, `state`, `value`, and
/// `error`, which serde maps to and from [`Self::outcome`]. A report whose
/// fields disagree does not parse.
#[derive(Debug, Clone, PartialEq)]
pub struct EvalReport {
    /// Execution identity and domain reset behavior for this request.
    pub metadata: ExecutionMetadata,
    /// How the evaluation ended: the script's return value, or the error of
    /// a failure, a timeout, or a cancellation.
    pub outcome: result::Result<JsonValue, ScriptErrorInfo>,
    /// Log lines emitted during evaluation.
    pub logs: Vec<String>,
    /// Assertion outcomes recorded during evaluation.
    pub assertions: Vec<ScriptAssertion>,
    /// Shots that `canopy.shot` recorded, in order. A failure keeps them.
    pub shots: Vec<ScriptShot>,
    /// Typecheck diagnostics captured before execution.
    pub diagnostics: Vec<ScriptCheckDiagnostic>,
    /// Timing information for the request.
    pub timing: ScriptTiming,
}

impl EvalReport {
    /// Return whether the script completed successfully.
    pub fn success(&self) -> bool {
        self.outcome.is_ok()
    }

    /// Return the final task state, which a failure derives from its error
    /// type.
    pub fn state(&self) -> ScriptTaskState {
        match &self.outcome {
            Ok(_) => ScriptTaskState::Completed,
            Err(error) => error.error_type.into(),
        }
    }

    /// Return the script's return value, if it completed.
    pub fn value(&self) -> Option<&JsonValue> {
        self.outcome.as_ref().ok()
    }

    /// Return the error, if the evaluation failed.
    pub fn error(&self) -> Option<&ScriptErrorInfo> {
        self.outcome.as_ref().err()
    }

    /// Say why the script failed: its error with its traceback, its
    /// diagnostics, its failed assertions, its logs, and the screen of a script
    /// that timed out, each from a new line. A script that succeeds has no
    /// error, but can have the rest.
    pub fn failure_text(&self) -> String {
        let error = self.error().map(|error| error.message.clone());
        let traceback = self.error().and_then(|error| error.traceback.as_deref());
        let diagnostics = self.diagnostics.iter().map(|diagnostic| {
            let severity = match diagnostic.severity {
                ScriptCheckSeverity::Error => "error",
                ScriptCheckSeverity::Warning => "warning",
            };
            format!("{severity}: {diagnostic}")
        });
        let assertions = self
            .assertions
            .iter()
            .filter(|assertion| !assertion.passed)
            .map(|assertion| format!("assertion failed: {}", assertion.message));
        let logs = self.logs.iter().map(|log| format!("log: {log}"));
        let screen = self.error().and_then(|error| error.screen.as_deref());
        let screen = screen.map(|screen| {
            let rows: Vec<_> = screen.lines().map(str::trim_end).collect();
            format!("the screen:\n{}", rows.join("\n").trim_end())
        });
        error
            .into_iter()
            .chain(traceback.map(str::to_owned))
            .chain(diagnostics)
            .chain(assertions)
            .chain(logs)
            .chain(screen)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl Serialize for EvalReport {
    fn serialize<S: Serializer>(&self, serializer: S) -> result::Result<S::Ok, S::Error> {
        EvalReportWire::from_report(self.clone()).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for EvalReport {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> result::Result<Self, D::Error> {
        EvalReportWire::deserialize(deserializer)?
            .into_report()
            .map_err(de::Error::custom)
    }
}

impl JsonSchema for EvalReport {
    fn schema_name() -> Cow<'static, str> {
        EvalReportWire::schema_name()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        EvalReportWire::json_schema(generator)
    }
}

// The JSON form of an `EvalReport`, which the report's serde and schema
// impls delegate to. It stays private, so no public impl names it. Its doc
// comment is the schema's description, and its serialization attributes
// keep defaults out of the schema.
/// Structured response for the `script_eval` tool and smoke runner.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "EvalReport")]
struct EvalReportWire {
    /// Execution identity and domain reset behavior for this request.
    metadata: ExecutionMetadata,
    /// Whether the script completed successfully.
    success: bool,
    /// Final task state for the evaluation.
    state: ScriptTaskState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Optional JSON-serializable script return value.
    value: Option<JsonValue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    /// Log lines emitted during evaluation.
    logs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    /// Assertion outcomes recorded during evaluation.
    assertions: Vec<ScriptAssertion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    /// Shots that `canopy.shot` recorded, in order. A failure keeps them.
    shots: Vec<ScriptShot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    /// Typecheck diagnostics captured before execution.
    diagnostics: Vec<ScriptCheckDiagnostic>,
    /// Timing information for the request.
    timing: ScriptTiming,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Error payload when evaluation fails.
    error: Option<ScriptErrorInfo>,
}

impl EvalReportWire {
    /// Read the report, failing when its fields disagree. A success without
    /// a value returned null.
    fn into_report(self) -> result::Result<EvalReport, String> {
        let Self {
            metadata,
            success,
            state,
            value,
            logs,
            assertions,
            shots,
            diagnostics,
            timing,
            error,
        } = self;
        let outcome = match (success, error) {
            (true, None) => Ok(value.unwrap_or(JsonValue::Null)),
            (false, Some(error)) => Err(error),
            (true, Some(_)) => return Err("a successful eval report carries an error".into()),
            (false, None) => return Err("a failed eval report carries no error".into()),
        };
        let report = EvalReport {
            metadata,
            outcome,
            logs,
            assertions,
            shots,
            diagnostics,
            timing,
        };
        if report.state() != state {
            return Err(format!(
                "an eval report's state {state:?} disagrees with its outcome, {:?}",
                report.state()
            ));
        }
        Ok(report)
    }

    /// Write the report. A success always states its value, also a null.
    fn from_report(report: EvalReport) -> Self {
        let success = report.success();
        let state = report.state();
        let EvalReport {
            metadata,
            outcome,
            logs,
            assertions,
            shots,
            diagnostics,
            timing,
        } = report;
        let (value, error) = match outcome {
            Ok(value) => (Some(value), None),
            Err(error) => (None, Some(error)),
        };
        Self {
            metadata,
            success,
            state,
            value,
            logs,
            assertions,
            shots,
            diagnostics,
            timing,
            error,
        }
    }
}

/// Compact command availability record returned by bootstrap.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BootstrapCommand {
    /// Command name relative to its owner.
    pub name: String,
    /// Widget owner name.
    pub owner: String,
    /// Whether the command currently resolves.
    pub available: bool,
    /// Eligibility, when an owner resolves.
    pub status: Option<String>,
    /// User-facing reason for disabled eligibility.
    pub disabled_reason: Option<String>,
    /// Missing originating event or row context, separate from eligibility.
    pub missing_requirements: Vec<String>,
}

/// Compact script journal record returned by bootstrap.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BootstrapJournalEntry {
    /// Monotonic journal id.
    pub id: u64,
    /// Where the source came from, such as `eval` or `startup:NAME`.
    pub origin: String,
    /// Whether the evaluation completed successfully.
    pub ok: bool,
    /// Number of logs emitted by this evaluation.
    pub log_count: usize,
    /// Number of assertions emitted by this evaluation.
    pub assertion_count: usize,
    /// Wall-clock duration in milliseconds.
    pub duration_ms: u64,
}

/// Bootstrap payload for an agent entering a Canopy app.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BootstrapResponse {
    /// Execution identity and domain reset behavior for this bootstrap
    /// instance.
    pub metadata: ExecutionMetadata,
    /// Operating guide for the automation surface.
    pub guide: String,
    /// Compact discovery inventory for the generated API.
    pub api_sources: Vec<ScriptApiEntry>,
    /// Registered fixtures.
    pub fixtures: Vec<FixtureInfo>,
    /// Availability from the root used by top-level script evaluation.
    pub default_commands: Vec<BootstrapCommand>,
    /// Availability from the currently focused node.
    pub focus_commands: Vec<BootstrapCommand>,
    /// Recent script journal entries.
    pub journal: Vec<BootstrapJournalEntry>,
}

impl EvalReport {
    /// Attach boundary-owned metadata to any success or failure outcome.
    fn with_metadata(mut self, metadata: ExecutionMetadata) -> Self {
        self.metadata = metadata;
        self
    }
    /// Encode the outcome as an MCP tool result.
    pub fn to_tool_result(&self) -> CallToolResult {
        match serde_json::to_value(self) {
            Ok(value) => {
                let text = value.to_string();
                let mut result = CallToolResult::new()
                    .with_structured_content(value)
                    .with_text_content(text);
                if !self.success() {
                    result = result.with_is_error(true);
                }
                result
            }
            Err(error) => {
                CallToolResult::error(format!("failed to serialize script result: {error}"))
            }
        }
    }

    /// Build a failure payload with no result value.
    pub(crate) fn error_only(
        error_type: ScriptErrorType,
        message: impl Into<String>,
        timing: ScriptTiming,
    ) -> Self {
        Self {
            metadata: ExecutionMetadata::default(),
            outcome: Err(ScriptErrorInfo {
                error_type,
                kind: None,
                command: None,
                owner: None,
                message: message.into(),
                traceback: None,
                screen: None,
            }),
            logs: Vec::new(),
            assertions: Vec::new(),
            shots: Vec::new(),
            diagnostics: Vec::new(),
            timing,
        }
    }
}

impl AppFactory {
    /// Render and return the app's Luau API definition.
    pub fn script_api(&self) -> Result<String> {
        let canopy = self.build()?;
        Ok(canopy.script_api()?.to_string())
    }

    /// Bootstrap at requested dimensions, validated before factory invocation.
    pub fn bootstrap(&self, request: &BootstrapRequest) -> Result<BootstrapResponse> {
        let screen = request.screen.unwrap_or_default();
        screen.validate()?;
        let mut metadata = ExecutionMetadata::fresh(self.metadata(), screen);
        let canopy = build_headless(self, screen, None, &mut metadata)?;
        Ok(bootstrap_for_canopy(&canopy, metadata)?)
    }

    /// Evaluate a Luau script against a fresh headless app.
    pub fn evaluate(&self, request: &ScriptEvalRequest) -> EvalReport {
        self.evaluate_with(request, |canopy, request| canopy.eval(request))
    }

    /// Evaluate on a Tokio blocking worker, cancelling when its caller leaves.
    pub(crate) fn evaluate_cancellable(
        &self,
        request: &ScriptEvalRequest,
        cancelled: oneshot::Receiver<()>,
    ) -> EvalReport {
        self.evaluate_with(request, |canopy, request| {
            canopy.eval_with_cancellation(request, async {
                let _closed = cancelled.await;
            })
        })
    }

    /// Share setup and reporting across drivers. The turn that ends the
    /// evaluation publishes the state that the script left, and a frame that
    /// fails there is the error of the report.
    fn evaluate_with(
        &self,
        request: &ScriptEvalRequest,
        eval: impl FnOnce(&mut Canopy, EvalRequest) -> CanopyResult<EvalOutcome>,
    ) -> EvalReport {
        let screen = request.screen.unwrap_or_default();
        let mut metadata = ExecutionMetadata::fresh(self.metadata(), screen);
        let outcome = (|| {
            if let Err(error) = screen.validate() {
                return EvalReport::error_only(
                    ScriptErrorType::Invalid,
                    error.to_string(),
                    ScriptTiming::default(),
                );
            }
            let total_start = Instant::now();
            let mut canopy = match build_headless(self, screen, Some(request), &mut metadata) {
                Ok(canopy) => canopy,
                Err(error) => {
                    return EvalReport::error_only(
                        ScriptErrorType::Build,
                        error.report(),
                        ScriptTiming::default(),
                    );
                }
            };
            let build_ms = elapsed_ms(total_start);
            let exec_start = Instant::now();
            let completion = eval(&mut canopy, eval_request(request));
            let timing = ScriptTiming {
                build_ms,
                exec_ms: elapsed_ms(exec_start),
                total_ms: elapsed_ms(total_start),
            };
            match completion {
                Ok(completion) => outcome_from(completion, timing),
                Err(error) => canopy_failure(&error, timing),
            }
        })();
        outcome.with_metadata(metadata)
    }
}

/// Build a bootstrap payload from a finalized app.
pub fn bootstrap_for_canopy(
    canopy: &Canopy,
    mut metadata: ExecutionMetadata,
) -> CanopyResult<BootstrapResponse> {
    let api = canopy.script_api()?.to_string();
    metadata.api_digest = Some(stable_digest(&api));
    let overview = query_script_api(api, &ScriptApiQuery::default())
        .map_err(|error| CanopyError::Invalid(error.to_string()))?;
    let focus_commands = bootstrap_commands(canopy, CommandTarget::Focus)?;
    let default_commands = bootstrap_commands(canopy, CommandTarget::From(canopy.root_id()))?;
    Ok(BootstrapResponse {
        metadata,
        guide: format!("{BOOTSTRAP_GUIDE} Call script_api for declarations."),
        api_sources: overview.entries,
        fixtures: canopy.fixture_infos(),
        default_commands,
        focus_commands,
        journal: bootstrap_journal(canopy),
    })
}

/// Build one request-scoped catalog from a finalized app declaration.
pub fn script_api_catalog(api: String) -> result::Result<ScriptApiCatalog, ScriptApiError> {
    ScriptApiCatalog::new(
        ScriptApiGuide {
            introduction: "Discover the generated Canopy API before you automate an app. `canopy` and app-owned command tables are globals; do not call require().".to_owned(),
            tasks: vec![
                ScriptApiTask {
                    name: "Inspect the app".to_owned(),
                    instruction: "Request canopy.screen_text, canopy.snapshot, or canopy.route_trace.".to_owned(),
                },
                ScriptApiTask {
                    name: "Run commands".to_owned(),
                    instruction: "Request canopy.commands or one app-owned command path.".to_owned(),
                },
                ScriptApiTask {
                    name: "Use fixtures".to_owned(),
                    instruction: "Call canopy.fixtures() and apply a named fixture before evaluation.".to_owned(),
                },
            ],
        },
        vec![ScriptApiSource {
            id: "canopy".to_owned(),
            description: "Generated globals for the active Canopy application.".to_owned(),
            load: ScriptApiLoad::Global {
                roots: vec!["canopy".to_owned()],
            },
            availability: ScriptApiAvailability::Ready,
            declaration: Some(api),
            example: Some("return canopy.screen_text()".to_owned()),
        }],
    )
}

/// Resolve one query against a generated declaration.
pub fn query_script_api(
    api: String,
    query: &ScriptApiQuery,
) -> result::Result<ScriptApiResponse, ScriptApiError> {
    script_api_catalog(api)?.query_ready(query)
}

/// Return the availability of each command that a script can call.
fn bootstrap_commands(
    canopy: &Canopy,
    target: CommandTarget,
) -> CanopyResult<Vec<BootstrapCommand>> {
    Ok(canopy
        .command_availability(target)?
        .into_iter()
        .filter(|availability| !availability.spec.hidden)
        .map(|availability| {
            let (status, disabled_reason) = match &availability.status {
                Some(status) => {
                    let reason = match status {
                        CommandStatus::Disabled(reason) => Some(reason.clone()),
                        CommandStatus::Enabled => None,
                    };
                    (Some(status.label().to_string()), reason)
                }
                None => (None, None),
            };
            BootstrapCommand {
                name: availability.spec.name.to_string(),
                owner: availability.spec.owner.to_string(),
                available: availability.resolution.is_some(),
                status,
                disabled_reason,
                missing_requirements: availability
                    .missing_requirements
                    .into_iter()
                    .map(|requirement| requirement.name().to_string())
                    .collect(),
            }
        })
        .collect())
}

/// Return compact journal records.
fn bootstrap_journal(canopy: &Canopy) -> Vec<BootstrapJournalEntry> {
    canopy
        .script_journal()
        .iter()
        .rev()
        .take(20)
        .rev()
        .map(|entry| BootstrapJournalEntry {
            id: entry.id,
            origin: entry.origin.to_string(),
            ok: entry.ok,
            log_count: entry.logs.len(),
            assertion_count: entry.assertions.len(),
            duration_ms: entry.duration_ms,
        })
        .collect()
}

/// Stable FNV-1a digest for short API identity tokens.
pub fn stable_digest(text: &str) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Check a live request without changing fixtures, screen, or application
/// state.
fn validate_live_request(
    request: &ScriptEvalRequest,
    metadata: &ExecutionMetadata,
) -> CanopyResult<()> {
    if request.fixture.is_some() {
        return Err(CanopyError::Invalid(
            "live sessions do not support eval(fixture=...); use apply_fixture instead".into(),
        ));
    }
    if request.frame_mode.is_some() {
        return Err(CanopyError::Invalid(
            "a live terminal selects its own frame mode".into(),
        ));
    }
    if request.audit_frames == Some(true) {
        return Err(CanopyError::Invalid(
            "frame clearance checks require a headless evaluation".into(),
        ));
    }
    validate_live_screen(request.screen, metadata)
}

/// Validate live dimensions as a compatibility check; never resize the live
/// app.
pub fn validate_live_screen(
    screen: Option<ScreenSize>,
    metadata: &ExecutionMetadata,
) -> CanopyResult<()> {
    if let Some(screen) = screen {
        screen
            .validate()
            .map_err(|error| CanopyError::Invalid(error.to_string()))?;
        if Some(screen) != metadata.screen {
            return Err(CanopyError::Invalid(
                "requested screen differs from live screen".into(),
            ));
        }
    }
    Ok(())
}

/// Evaluate on the live driver, awaiting completion without borrowing the UI.
pub async fn evaluate_live_request(
    automation: AutomationHandle,
    request: ScriptEvalRequest,
    context: LiveContext,
) -> EvalReport {
    let metadata_handle = automation.clone();
    let observed_context = context.clone();
    let metadata = match spawn_blocking(move || {
        metadata_handle.request(move |canopy| observed_context.metadata(canopy))
    })
    .await
    .map_err(|error| error.to_string())
    .and_then(|result| result.map_err(|error| error.to_string()))
    {
        Ok(metadata) => metadata,
        Err(message) => {
            return EvalReport::error_only(
                ScriptErrorType::Runtime,
                message,
                ScriptTiming::default(),
            )
            .with_metadata(context.unavailable_metadata());
        }
    };
    if let Err(error) = validate_live_request(&request, &metadata) {
        return EvalReport::error_only(
            ScriptErrorType::Invalid,
            error.to_string(),
            ScriptTiming::default(),
        )
        .with_metadata(metadata);
    }
    evaluate_live_request_inner(automation, request)
        .await
        .with_metadata(metadata)
}

/// Submit and await a request whose live execution contract has been validated.
async fn evaluate_live_request_inner(
    automation: AutomationHandle,
    request: ScriptEvalRequest,
) -> EvalReport {
    let start = Instant::now();
    let ticket = match automation.submit_eval(eval_request(&request)) {
        Ok(ticket) => ticket,
        Err(error) => {
            return canopy_failure(&error, live_timing(start));
        }
    };
    match ticket.completion.await {
        Ok(completion) => outcome_from(completion, live_timing(start)),
        Err(error) => EvalReport::error_only(
            ScriptErrorType::Runtime,
            format!("live evaluation completion channel closed: {error}"),
            live_timing(start),
        ),
    }
}

/// Elapsed wall time for transport timing metadata.
fn elapsed_ms(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Timing for live evaluation, where construction belongs to the running app.
fn live_timing(start: Instant) -> ScriptTiming {
    let elapsed = elapsed_ms(start);
    ScriptTiming {
        build_ms: 0,
        exec_ms: elapsed,
        total_ms: elapsed,
    }
}

/// Report one completed evaluation, headless or live.
///
/// A source that failed to typecheck never ran; it reports its diagnostics as
/// a typecheck failure.
fn outcome_from(completion: EvalOutcome, timing: ScriptTiming) -> EvalReport {
    let EvalOutcome {
        id: _,
        result,
        logs,
        assertions,
        shots,
        diagnostics,
        screen,
    } = completion;
    let failure = |error_type, message| ScriptErrorInfo {
        error_type,
        kind: None,
        command: None,
        owner: None,
        message,
        traceback: None,
        screen: None,
    };
    let outcome = match result {
        // A value without a JSON form is a runtime failure.
        Ok(value) => value
            .to_external_json_value()
            .map_err(|error| failure(ScriptErrorType::Runtime, error.to_string())),
        Err(_) if diagnostics.iter().any(ScriptCheckDiagnostic::is_error) => Err(failure(
            ScriptErrorType::Typecheck,
            "script failed Luau type checking".into(),
        )),
        Err(error) => Err(ScriptErrorInfo {
            screen,
            ..canopy_error_info(&error)
        }),
    };
    EvalReport {
        metadata: ExecutionMetadata::default(),
        outcome,
        logs,
        assertions,
        shots,
        diagnostics,
        timing,
    }
}

/// Build and initially render a fresh headless app for one script request.
fn build_headless(
    factory: &AppFactory,
    screen: ScreenSize,
    request: Option<&ScriptEvalRequest>,
    metadata: &mut ExecutionMetadata,
) -> Result<Canopy> {
    let mut canopy = factory.build()?;
    metadata.api_digest = Some(stable_digest(canopy.script_api()?));
    canopy.set_frame_mode(request.and_then(|r| r.frame_mode).unwrap_or_default());
    canopy.set_frame_audit(request.and_then(|r| r.audit_frames).unwrap_or(false));
    if let Some(graphics) = request.and_then(|r| r.graphics) {
        canopy.set_graphics(graphics);
        let mut features = canopy.frame_features();
        features.pitch = graphics
            .cell_pixels
            .filter(|&(width, height)| width > 0 && height > 0);
        canopy.set_frame_features(features);
    }
    canopy.set_screen_size(screen.into())?;
    if let Some(fixture) = request.and_then(|r| r.fixture.as_deref()) {
        canopy.apply_fixture(fixture)?;
        metadata.fixture = Some(fixture.to_owned());
    }
    canopy.render(&mut NopBackend::new())?;
    Ok(canopy)
}

/// Build the runtime request for a script request's source and timeout.
fn eval_request(request: &ScriptEvalRequest) -> EvalRequest {
    let eval = EvalRequest::new(request.source.clone());
    match request.timeout() {
        Some(timeout) => eval.timeout(timeout),
        None => eval,
    }
}

/// Build a failed outcome from a canopy error that left no output.
fn canopy_failure(error: &CanopyError, timing: ScriptTiming) -> EvalReport {
    EvalReport {
        metadata: ExecutionMetadata::default(),
        outcome: Err(canopy_error_info(error)),
        logs: Vec::new(),
        assertions: Vec::new(),
        shots: Vec::new(),
        diagnostics: Vec::new(),
        timing,
    }
}

/// Preserve structured fields from shared driver errors without cloning the
/// error.
///
/// The kind comes from [`CanopyError::script_kind`], the mapping Luau error
/// payloads use, so a script and its report agree on the category.
fn canopy_error_info(error: &CanopyError) -> ScriptErrorInfo {
    let kind = error.script_kind();
    let error_type = match kind {
        ScriptErrorKind::Timeout => ScriptErrorType::Timeout,
        ScriptErrorKind::ScriptCancelled => ScriptErrorType::Cancelled,
        _ => ScriptErrorType::Runtime,
    };
    let (command, owner, message, traceback) = match error {
        CanopyError::ScriptStructured {
            command,
            owner,
            message,
            traceback,
            ..
        } => (
            command.clone(),
            owner.clone(),
            message.clone(),
            traceback.clone(),
        ),
        _ => (None, None, error.to_string(), None),
    };
    ScriptErrorInfo {
        error_type,
        kind: Some(kind),
        command,
        owner,
        message,
        traceback,
        screen: None,
    }
}

#[cfg(test)]
mod tests {
    use canopy::{
        CanopyBuilder, Register, Setup, ViewContext, Widget, derive_commands,
        error::Result as CanopyResult,
        geom::{Line, Size},
        layout::Layout,
        render::{Render, RenderLimits, ScreenCapture},
        runtime::TurnInput,
        script::Fixture,
        testing::contracts,
        tree::FocusDirection,
    };

    use super::*;
    use crate::ResetPolicy;

    #[test]
    fn stable_digest_matches_fnv1a_vectors() {
        assert_eq!(stable_digest(""), "cbf29ce484222325");
        assert_eq!(stable_digest("a"), "af63dc4c8601ec8c");
        assert_eq!(stable_digest("foobar"), "85944171f73967e8");
    }

    #[test]
    fn a_failure_shows_its_traceback_first_and_its_screen_last() {
        let report = EvalReport {
            metadata: ExecutionMetadata::default(),
            outcome: Err(ScriptErrorInfo {
                error_type: ScriptErrorType::Timeout,
                kind: Some(ScriptErrorKind::Timeout),
                command: None,
                owner: None,
                message: "too slow".to_owned(),
                traceback: Some("canopy:2 function wait".into()),
                screen: Some("  menu   \n        \n one     \n         ".to_owned()),
            }),
            logs: vec!["step 1".to_owned()],
            assertions: Vec::new(),
            shots: Vec::new(),
            diagnostics: Vec::new(),
            timing: ScriptTiming::default(),
        };
        assert_eq!(
            report.failure_text(),
            "too slow\ncanopy:2 function wait\nlog: step 1\nthe screen:\n  menu\n\n one"
        );
    }

    struct ScriptTarget {
        value: i32,
    }

    #[derive_commands]
    impl ScriptTarget {
        fn new() -> Self {
            Self { value: 0 }
        }

        #[command]
        fn set(&mut self, value: i32) {
            self.value = value;
        }

        #[command]
        fn get(&self) -> i32 {
            self.value
        }

        #[command]
        fn choose(&mut self, direction: FocusDirection, count: Option<i32>) -> i32 {
            let direction_value = match direction {
                FocusDirection::Next => 1,
                FocusDirection::Prev => 2,
                FocusDirection::Up => 3,
                FocusDirection::Down => 4,
                FocusDirection::Left => 5,
                FocusDirection::Right => 6,
            };
            self.value = direction_value + count.unwrap_or_default();
            self.value
        }

        /// Only Rust calls this.
        #[command(hidden)]
        fn answered(&mut self) {
            self.value = 0;
        }
    }

    impl Widget for ScriptTarget {
        fn layout(&self) -> Layout {
            Layout::fill()
        }

        fn render(&mut self, rndr: &mut Render, _ctx: &dyn ViewContext) -> CanopyResult<()> {
            if self.value < 0 {
                return Err(CanopyError::Invalid("no drawing below zero".into()));
            }
            rndr.text("", Line::new(0, 0, 9), "on target")?;
            Ok(())
        }
    }

    impl Register for ScriptTarget {
        fn register(setup: &mut Setup) -> CanopyResult<()> {
            setup.add_commands::<Self>()
        }
    }

    fn test_app() -> crate::Result<Canopy> {
        CanopyBuilder::new()
            .configure(|setup| {
                ScriptTarget::register(setup)?;
                setup.register_default_bindings("script_target", r#"canopy.log("defaults")"#)?;
                setup.register_fixture(Fixture::new(
                    "seeded",
                    "Set script_target to a known value",
                    |canopy| canopy.eval_script("script_target.set(31)").map(|_| ()),
                ))
            })
            .assemble(|canopy| {
                canopy.replace_root(ScriptTarget::new())?;
                Ok(())
            })
            .build()
            .map_err(Into::into)
    }

    fn test_factory_with(metadata: crate::AppMetadata) -> AppFactory {
        AppFactory::new(metadata, test_app)
    }

    fn test_factory() -> AppFactory {
        test_factory_with(crate::AppMetadata::test())
    }

    #[test]
    fn headless_frame_mode_is_per_evaluation() {
        let factory = test_factory();
        for (frame_mode, expected) in [
            (Some(FrameMode::Precise), "precise"),
            (Some(FrameMode::Gutters), "gutters"),
            (Some(FrameMode::Glyphs), "glyphs"),
            (None, "precise"),
        ] {
            let request = ScriptEvalRequest {
                frame_mode,
                screen: Some(ScreenSize {
                    width: 20,
                    height: 5,
                }),
                ..ScriptEvalRequest::new(
                    "local frame = assert(canopy.snapshot()) return frame.frame_mode",
                )
            };
            let report = factory.evaluate(&request);
            assert_eq!(
                report.value(),
                Some(&JsonValue::from(expected)),
                "{report:?}"
            );
        }
    }

    #[test]
    fn headless_edges_share_the_capture_pitch() -> crate::Result<()> {
        let factory = test_factory();
        let screen = ScreenSize {
            width: 12,
            height: 3,
        };
        let mut metadata = ExecutionMetadata::fresh(factory.metadata(), screen);
        for (pitch, expected) in [
            (Some((9, 18)), Some((9, 18))),
            (Some((18, 36)), Some((18, 36))),
            (Some((0, 18)), None),
        ] {
            let request = ScriptEvalRequest {
                frame_mode: Some(FrameMode::Precise),
                graphics: Some(GraphicsCapabilities {
                    kitty_placeholders: false,
                    cell_pixels: pitch,
                }),
                ..ScriptEvalRequest::new("")
            };
            let canopy = build_headless(&factory, screen, Some(&request), &mut metadata)?;
            assert_eq!(canopy.frame_features().pitch, expected);
        }
        Ok(())
    }

    #[test]
    fn headless_metadata_preserves_reset_contract_and_independent_sessions() {
        let factory = test_factory_with(crate::AppMetadata {
            app: "persistent-test".into(),
            reset: ResetPolicy::External,
        });
        let factory = factory;
        let mut request = ScriptEvalRequest {
            screen: Some(ScreenSize {
                width: 24,
                height: 5,
            }),
            ..ScriptEvalRequest::new("return script_target.get()")
        };
        let first = factory.evaluate(&request);
        let second = factory.evaluate(&request);
        assert!(first.success() && second.success());
        assert_ne!(first.metadata.instance_id, second.metadata.instance_id);
        assert_eq!(first.metadata.app, "persistent-test");
        assert_eq!(first.metadata.reset, ResetPolicy::External);
        assert_eq!(first.metadata.screen, request.screen);
        assert!(first.metadata.api_digest.is_some());
        request.fixture = Some("seeded".into());
        let seeded = factory.evaluate(&request).metadata;
        assert_eq!(seeded.reset, ResetPolicy::External);
        assert_eq!(seeded.fixture.as_deref(), Some("seeded"));
        let isolated = test_factory_with(crate::AppMetadata {
            app: "isolated-test".into(),
            reset: ResetPolicy::Isolated,
        });
        assert_eq!(
            isolated.evaluate(&request).metadata.reset,
            ResetPolicy::Isolated
        );
    }

    #[test]
    fn regression_a_script_that_breaks_the_frame_keeps_its_report() {
        let request = ScriptEvalRequest::new(r#"canopy.log("before") script_target.set(-1)"#);
        let report = test_factory().evaluate(&request);
        let error = report.error().expect("the frame fails");
        assert!(error.message.contains("no drawing below zero"), "{error:?}");
        assert_eq!(report.logs, ["before"]);
    }

    #[test]
    fn an_invalid_screen_never_constructs_the_factory() {
        let factory = app_factory(|| panic!("invalid screen constructed app"));
        for screen in [
            ScreenSize {
                width: 0,
                height: 1,
            },
            ScreenSize {
                width: 2049,
                height: 1,
            },
            ScreenSize {
                width: 2048,
                height: 2048,
            },
        ] {
            assert!(
                factory
                    .bootstrap(&BootstrapRequest {
                        screen: Some(screen)
                    })
                    .is_err()
            );
            let outcome = factory.evaluate(&ScriptEvalRequest {
                screen: Some(screen),
                ..ScriptEvalRequest::new("return 1")
            });
            assert!(!outcome.success());
            assert_eq!(outcome.metadata.screen, Some(screen));
            assert_eq!(outcome.metadata.api_digest, None);
        }
    }

    #[test]
    fn app_viewport_limits_are_checked_before_fixture_mutation() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let changes = Arc::new(AtomicUsize::new(0));
        let factory_changes = changes.clone();
        let factory = app_factory(move || {
            let changes = factory_changes.clone();
            CanopyBuilder::new()
                .configure(move |setup| {
                    setup.set_render_limits(RenderLimits::new(10, 10, 100));
                    setup.register_fixture(Fixture::new(
                        "mutate",
                        "Count fixture changes",
                        move |_| {
                            changes.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        },
                    ))
                })
                .build()
                .map_err(Into::into)
        });
        let outcome = factory.evaluate(&ScriptEvalRequest {
            fixture: Some("mutate".into()),
            screen: Some(ScreenSize {
                width: 20,
                height: 5,
            }),
            ..ScriptEvalRequest::new("return 1")
        });
        assert!(!outcome.success());
        assert_eq!(changes.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn direct_live_context_retains_identity_and_rejects_resize() -> crate::Result<()> {
        let mut canopy = test_factory().build()?;
        canopy.set_screen_size(Size::new(20, 5))?;
        canopy.render(&mut NopBackend::new())?;
        let context = LiveContext::new(crate::AppMetadata {
            app: "live-test".into(),
            reset: ResetPolicy::Isolated,
        });
        let copy = context.clone();
        let first = context.metadata(&canopy)?;
        let second = copy.metadata(&canopy)?;
        assert_eq!(first.instance_id, second.instance_id);
        assert_eq!(first.execution, crate::ExecutionMode::LiveSession);
        assert_eq!(first.reset, ResetPolicy::External);
        let mut request = ScriptEvalRequest::new("script_target.set(99)");
        request.screen = Some(ScreenSize {
            width: 30,
            height: 5,
        });
        assert!(validate_live_request(&request, &first).is_err());
        assert_eq!(canopy.snapshot().unwrap().size(), Size::new(20, 5));
        request.screen = None;
        assert!(validate_live_request(&request, &first).is_ok());
        request.frame_mode = Some(FrameMode::Precise);
        assert!(validate_live_request(&request, &first).is_err());
        Ok(())
    }

    #[test]
    fn shared_trace_through_headless_factory() -> crate::Result<()> {
        let factory = AppFactory::new(
            crate::AppMetadata {
                app: "contract".into(),
                reset: ResetPolicy::Isolated,
            },
            || Ok(contracts::app()?),
        );
        let result = factory.evaluate(&ScriptEvalRequest {
            screen: Some(ScreenSize {
                width: 12,
                height: 3,
            }),
            ..ScriptEvalRequest::new(contracts::SCRIPT)
        });
        assert!(result.success(), "{result:?}");
        assert_eq!(
            result.value(),
            Some(
                &contracts::expected()
                    .to_external_json_value()
                    .expect("the expected value is JSON")
            )
        );
        Ok(())
    }

    #[test]
    fn bootstrap_declares_script_default() -> crate::Result<()> {
        let factory = test_factory();
        let bootstrap = factory.bootstrap(&BootstrapRequest::default())?;
        assert!(
            bootstrap
                .default_commands
                .iter()
                .any(|command| command.name == "get" && command.available)
        );
        let names: Vec<_> = bootstrap
            .default_commands
            .iter()
            .chain(&bootstrap.focus_commands)
            .map(|command| command.name.as_str())
            .collect();
        assert!(names.contains(&"choose") && !names.contains(&"answered"));

        let json = serde_json::to_value(&bootstrap).unwrap();
        let decoded: BootstrapResponse = serde_json::from_value(json).unwrap();
        assert_eq!(decoded, bootstrap);
        Ok(())
    }

    #[test]
    fn script_api_lists_commands() -> crate::Result<()> {
        let factory = test_factory();
        let api = factory.script_api()?;
        assert!(api.contains("declare script_target"));
        assert!(api.contains("set: (value: number) -> ()"));
        assert!(api.contains("-- seeded: Set script_target to a known value"));
        assert!(api.contains("default_bindings: () -> ()"));
        assert!(api.contains("api: () -> string"));
        assert!(
            api.contains("choose: (direction: FocusDirection, count: number?) -> number"),
            "{api}"
        );
        Ok(())
    }

    #[test]
    fn script_api_generated_tail_matches_snapshot() -> crate::Result<()> {
        let factory = test_factory();
        let api = factory.script_api()?;
        let marker = "export type FocusDirection";
        let (_, tail) = api
            .split_once(marker)
            .expect("script API should contain the generated owner module");
        let actual = format!("{marker}{tail}");
        let expected = r#"export type FocusDirection = "next" | "prev" | "up" | "down" | "left" | "right"

declare script_target: {
    choose: (direction: FocusDirection, count: number?) -> number,
    --- Bind the default keys of this owner.
    default_bindings: () -> (),
    get: () -> number,
    set: (value: number) -> (),
}

--- Command constructors, grouped by owner. Each constructor checks its arguments and returns a
--- CommandCall, which `canopy.run` runs now and a binding runs later.
declare command: {
    script_target: {
        choose: (direction: FocusDirection, count: number?) -> CommandCall & {
            read result: number,
        },
        get: () -> CommandCall & {
            read result: number,
        },
        set: (value: number) -> CommandCall & {
            read result: nil,
        },
    },
}

-- ===== Fixtures =====
-- seeded: Set script_target to a known value"#;

        assert_eq!(actual.trim_end(), expected);
        Ok(())
    }

    #[test]
    fn a_capture_returns_the_frame_as_styled_text() {
        let factory = test_factory();
        let request = ScriptEvalRequest {
            screen: Some(ScreenSize {
                width: 12,
                height: 3,
            }),
            ..ScriptEvalRequest::new("return canopy.capture()")
        };
        let outcome = factory.evaluate(&request);
        assert!(outcome.success(), "{:?}", outcome.error());
        let capture: ScreenCapture =
            serde_json::from_value(outcome.value().cloned().expect("value")).expect("capture");
        assert_eq!((capture.width, capture.height), (12, 3));
        assert_eq!(capture.rows.len(), 3);
        assert!(!capture.styles.is_empty());
    }

    #[test]
    fn evaluate_returns_value_and_logs() {
        let factory = test_factory();
        let outcome = factory.evaluate(&ScriptEvalRequest::new(
            r#"
                canopy.log("hello")
                script_target.set(7)
                return script_target.get()
            "#
            .to_string(),
        ));
        assert!(outcome.success());
        assert_eq!(outcome.state(), ScriptTaskState::Completed);
        assert_eq!(outcome.logs, vec!["hello"]);
        assert_eq!(outcome.value(), Some(&JsonValue::from(7)));
    }

    #[test]
    fn evaluate_returns_node_handles_as_external_tokens() {
        let factory = test_factory();
        let outcome = factory.evaluate(&ScriptEvalRequest::new(
            "local root = canopy.root()\nprint(root)\nreturn root".to_string(),
        ));

        assert!(outcome.success());
        let value = outcome.value().cloned().expect("node token");
        assert_eq!(value["type"], JsonValue::String("NodeId".to_string()));
        assert!(value["token"].is_string());
        assert_eq!(outcome.logs, vec![value["token"].as_str().unwrap()]);
    }

    #[test]
    fn evaluate_applies_fixtures_and_optional_args() {
        let factory = test_factory();
        let outcome = factory.evaluate(&ScriptEvalRequest {
            fixture: Some("seeded".to_string()),
            ..ScriptEvalRequest::new(
                r#"
                canopy.assert(script_target.get() == 31, "fixture should run before eval")
                return canopy.run(command.script_target.choose("right"))
            "#
                .to_string(),
            )
        });

        assert!(outcome.success());
        assert_eq!(outcome.state(), ScriptTaskState::Completed);
        assert_eq!(outcome.value(), Some(&JsonValue::from(6)));
    }

    #[test]
    fn a_failed_setup_reports_its_cause() {
        let factory = app_factory(|| Err(crate::Error::app("no database")));
        let report = factory.evaluate(&ScriptEvalRequest::new("return 1"));
        let error = report.error().expect("the app did not build");
        assert_eq!(error.error_type, ScriptErrorType::Build);
        assert_eq!(error.message, "app setup failed: no database");
    }

    #[test]
    fn evaluate_reports_cooperative_timeout() {
        let factory = test_factory();
        let outcome = factory.evaluate(&ScriptEvalRequest {
            timeout_ms: Some(1),
            ..ScriptEvalRequest::new("while true do end")
        });

        assert!(!outcome.success());
        assert_eq!(outcome.state(), ScriptTaskState::TimedOut);
        assert_eq!(
            outcome.error().map(|error| error.error_type),
            Some(ScriptErrorType::Timeout)
        );
    }

    #[test]
    fn a_wait_that_times_out_reports_its_line_and_the_screen() -> serde_json::Result<()> {
        // The limit also covers the start of the app and the compilation, and
        // the script must reach its wait on a loaded host.
        let report = test_factory().evaluate(&ScriptEvalRequest {
            timeout_ms: Some(500),
            ..ScriptEvalRequest::new("canopy.wait_for(function() return false end)")
        });
        let report = serde_json::to_value(report)?;
        assert_eq!(
            report["error"]["message"],
            "script evaluation exceeded 500ms, waiting at canopy:1"
        );
        let screen = report["error"]["screen"].as_str().unwrap_or_default();
        assert_eq!(screen.lines().next().map(str::trim), Some("on target"));

        // Any other failure says what is wrong itself.
        let failed = test_factory().evaluate(&ScriptEvalRequest::new("error('no')"));
        let failed = serde_json::to_value(failed)?;
        assert_eq!(failed["error"].get("screen"), None);
        Ok(())
    }

    #[test]
    fn evaluate_reports_typecheck_errors() {
        let factory = test_factory();
        let outcome = factory.evaluate(&ScriptEvalRequest::new(
            r#"script_target.set("bad")"#.to_string(),
        ));
        assert!(!outcome.success());
        assert_eq!(outcome.state(), ScriptTaskState::Failed);
        assert_eq!(
            outcome.error().map(|error| error.error_type),
            Some(ScriptErrorType::Typecheck)
        );
        assert!(!outcome.diagnostics.is_empty());
    }

    #[test]
    fn evaluate_reports_structured_command_errors() {
        // The commands of the target are registered, but no node takes them.
        let factory = app_factory(|| {
            CanopyBuilder::new()
                .configure(ScriptTarget::register)
                .build()
                .map_err(Into::into)
        });
        let outcome = factory.evaluate(&ScriptEvalRequest::new(
            "canopy.run(command.script_target.get())",
        ));

        assert!(!outcome.success());
        assert_eq!(outcome.state(), ScriptTaskState::Failed);
        let error = outcome.error().expect("structured error");
        assert_eq!(error.error_type, ScriptErrorType::Runtime);
        assert_eq!(error.kind, Some(ScriptErrorKind::NoTarget));
        assert_eq!(error.command.as_deref(), Some("script_target::get"));
        assert_eq!(error.owner.as_deref(), Some("script_target"));
    }

    #[test]
    fn evaluation_reports_json_conversion_errors() -> crate::Result<()> {
        let outcome = test_factory().evaluate(&ScriptEvalRequest::new("return function() end"));

        assert!(!outcome.success());
        assert_eq!(outcome.state(), ScriptTaskState::Failed);
        assert_eq!(outcome.value(), None);
        assert_eq!(
            outcome.error().map(|error| error.error_type),
            Some(ScriptErrorType::Runtime)
        );
        Ok(())
    }

    #[test]
    fn live_requests_reject_the_fixture_parameter() -> crate::Result<()> {
        let canopy = test_factory().build()?;
        let metadata = LiveContext::new(crate::AppMetadata::test()).metadata(&canopy)?;
        let request = ScriptEvalRequest {
            fixture: Some("seeded".to_string()),
            ..ScriptEvalRequest::new("return script_target.get()")
        };
        assert!(validate_live_request(&request, &metadata).is_err());
        Ok(())
    }

    #[test]
    fn live_evaluation_observes_an_applied_fixture() -> crate::Result<()> {
        let mut canopy = test_factory().build()?;
        canopy.apply_fixture("seeded")?;
        let completion = canopy.eval(EvalRequest::new("return script_target.get()"))?;
        let outcome = outcome_from(completion, ScriptTiming::default());

        assert!(outcome.success());
        assert_eq!(outcome.state(), ScriptTaskState::Completed);
        assert_eq!(outcome.value(), Some(&JsonValue::from(31)));
        Ok(())
    }

    #[test]
    fn a_cancelled_evaluation_has_its_own_state_and_keeps_its_output() -> crate::Result<()> {
        let mut canopy = test_factory().build()?;
        canopy.set_screen_size(Size::new(8, 2))?;
        canopy.render(&mut NopBackend::new())?;
        let request = EvalRequest::new(
            r#"
            canopy.log("before cancellation")
            canopy.shot("before")
            canopy.wait_for(function() return false end)
            "#,
        );
        let started = canopy
            .turn(TurnInput::StartEval(request))
            .map_err(CanopyError::from)?;
        let id = started.started.expect("the evaluation starts");
        let mut cancelled = canopy
            .turn(TurnInput::CancelEval(id))
            .map_err(CanopyError::from)?;
        let outcome = outcome_from(cancelled.completed.remove(0), ScriptTiming::default());
        assert_eq!(outcome.state(), ScriptTaskState::Cancelled);
        assert_eq!(outcome.logs, vec!["before cancellation"]);
        assert_eq!(outcome.shots.len(), 1);
        assert_eq!(outcome.shots[0].id, "before");
        assert_eq!(
            outcome.error().unwrap().kind,
            Some(ScriptErrorKind::ScriptCancelled)
        );
        Ok(())
    }

    #[test]
    fn reports_classify_errors_by_their_script_kind() {
        let cases = [
            (
                CanopyError::ScriptBusy("busy".into()),
                ScriptErrorType::Runtime,
                ScriptErrorKind::ScriptBusy,
            ),
            (
                CanopyError::ScriptTimeout {
                    timeout_ms: 5,
                    waited_at: None,
                },
                ScriptErrorType::Timeout,
                ScriptErrorKind::Timeout,
            ),
            (
                CanopyError::ScriptStructured {
                    kind: ScriptErrorKind::ScriptCancelled,
                    command: None,
                    owner: None,
                    message: "eval failed: cancelled".into(),
                    traceback: None,
                },
                ScriptErrorType::Cancelled,
                ScriptErrorKind::ScriptCancelled,
            ),
            (
                CanopyError::NotFound("widget".into()),
                ScriptErrorType::Runtime,
                ScriptErrorKind::NotFound,
            ),
        ];
        for (error, error_type, kind) in cases {
            let info = canopy_error_info(&error);
            assert_eq!(info.error_type, error_type, "{error}");
            assert_eq!(info.kind, Some(kind), "{error}");
            assert_eq!(info.kind, Some(error.script_kind()), "{error}");
        }
    }
}
#[cfg(test)]
mod report_tests {
    use canopy::{
        render::{CaptureRun, CaptureStyle, ScreenCapture},
        style::AttrSet,
    };
    use serde_json::json;

    use super::*;
    use crate::{ExecutionMode, ResetPolicy};

    /// A shot of one cell, without a title.
    fn shot() -> ScriptShot {
        ScriptShot {
            id: "home".into(),
            title: None,
            caption: Some("The home screen".into()),
            capture: ScreenCapture {
                width: 1,
                height: 1,
                styles: vec![CaptureStyle {
                    fg: [255, 255, 255],
                    bg: [0, 0, 0],
                    attrs: AttrSet::default(),
                }],
                rows: vec![vec![CaptureRun {
                    text: "x".into(),
                    style: 0,
                    cells: 1,
                }]],
                graphics: Vec::new(),
                borders: Vec::new(),
            },
        }
    }

    /// A report that ends with `outcome`.
    fn report(outcome: result::Result<JsonValue, ScriptErrorInfo>) -> EvalReport {
        EvalReport {
            metadata: ExecutionMetadata::default(),
            outcome,
            logs: vec!["log".into()],
            assertions: Vec::new(),
            shots: vec![shot()],
            diagnostics: Vec::new(),
            timing: ScriptTiming::default(),
        }
    }

    /// A failure of `error_type`.
    fn failed(error_type: ScriptErrorType) -> result::Result<JsonValue, ScriptErrorInfo> {
        Err(ScriptErrorInfo {
            error_type,
            kind: None,
            command: None,
            owner: None,
            message: "failed".into(),
            traceback: None,
            screen: None,
        })
    }

    #[test]
    fn a_report_keeps_its_json_form_and_round_trips() -> serde_json::Result<()> {
        let schema = serde_json::to_value(schemars::schema_for!(EvalReport))?;
        let properties: Vec<&String> = schema["properties"]
            .as_object()
            .expect("the schema lists its properties")
            .keys()
            .collect();
        assert_eq!(
            properties,
            [
                "assertions",
                "diagnostics",
                "error",
                "logs",
                "metadata",
                "shots",
                "state",
                "success",
                "timing",
                "value"
            ]
        );
        assert_eq!(
            schema["required"],
            json!(["metadata", "success", "state", "timing"])
        );
        assert_eq!(schema["title"], "EvalReport");
        assert_eq!(
            schema["description"],
            "Structured response for the `script_eval` tool and smoke runner."
        );
        let cases = [
            (
                Ok(json!(7)),
                json!({"success": true, "state": "completed", "value": 7}),
            ),
            (
                Ok(JsonValue::Null),
                json!({"success": true, "state": "completed", "value": null}),
            ),
            (
                failed(ScriptErrorType::Runtime),
                json!({"success": false, "state": "failed", "error": {"type": "runtime"}}),
            ),
            (
                failed(ScriptErrorType::Timeout),
                json!({"success": false, "state": "timed_out", "error": {"type": "timeout"}}),
            ),
            (
                failed(ScriptErrorType::Cancelled),
                json!({"success": false, "state": "cancelled", "error": {"type": "cancelled"}}),
            ),
        ];
        for (outcome, expected) in cases {
            let report = report(outcome);
            let encoded = serde_json::to_value(&report)?;
            for key in encoded.as_object().expect("an object").keys() {
                assert!(properties.contains(&key), "{key} is not in the schema");
            }
            for (key, value) in expected.as_object().expect("an object") {
                match value {
                    JsonValue::Object(fields) => {
                        for (field, value) in fields {
                            assert_eq!(&encoded[key][field], value, "{key}.{field}");
                        }
                    }
                    value => assert_eq!(&encoded[key], value, "{key}"),
                }
            }
            assert_eq!(
                encoded.get("value").is_some(),
                expected.get("value").is_some(),
                "{encoded}"
            );
            assert_eq!(encoded.get("error").is_some(), !report.success());
            let decoded: EvalReport = serde_json::from_value(encoded)?;
            assert_eq!(decoded, report);
        }
        Ok(())
    }

    #[test]
    fn a_success_without_a_value_reads_as_null() -> serde_json::Result<()> {
        let mut encoded = serde_json::to_value(report(Ok(json!(7))))?;
        encoded.as_object_mut().expect("an object").remove("value");
        let decoded: EvalReport = serde_json::from_value(encoded)?;
        assert_eq!(decoded.outcome, Ok(JsonValue::Null));
        Ok(())
    }

    #[test]
    fn the_wire_form_matches_its_golden_text() -> serde_json::Result<()> {
        let metadata = ExecutionMetadata {
            app: "app".into(),
            execution: ExecutionMode::LiveSession,
            instance_id: "session".into(),
            screen: Some(ScreenSize {
                width: 80,
                height: 24,
            }),
            reset: ResetPolicy::External,
            fixture: None,
            api_digest: Some("digest".into()),
        };
        let timing = ScriptTiming {
            build_ms: 1,
            exec_ms: 2,
            total_ms: 3,
        };
        let success = EvalReport {
            metadata: metadata.clone(),
            outcome: Ok(json!({"rows": 2})),
            logs: Vec::new(),
            assertions: Vec::new(),
            shots: Vec::new(),
            diagnostics: Vec::new(),
            timing: timing.clone(),
        };
        let failure = EvalReport {
            metadata,
            outcome: Err(ScriptErrorInfo {
                error_type: ScriptErrorType::Runtime,
                kind: Some(ScriptErrorKind::UnknownCommand),
                command: Some("list.next".into()),
                owner: Some("list".into()),
                message: "no such command".into(),
                traceback: None,
                screen: None,
            }),
            logs: vec!["before".into()],
            assertions: Vec::new(),
            shots: vec![shot()],
            diagnostics: Vec::new(),
            timing,
        };
        let metadata_text = concat!(
            r#""metadata":{"app":"app","execution":"live-session","#,
            r#""instance_id":"session","screen":{"width":80,"height":24},"#,
            r#""reset":"external","fixture":null,"api_digest":"digest"}"#,
        );
        let timing_text = r#""timing":{"build_ms":1,"exec_ms":2,"total_ms":3}"#;
        let golden = [
            (
                success,
                format!(
                    r#"{{{metadata_text},"success":true,"state":"completed","value":{{"rows":2}},{timing_text}}}"#
                ),
            ),
            (
                failure,
                format!(
                    concat!(
                        r#"{{{metadata_text},"success":false,"state":"failed","logs":["before"],"#,
                        r#""shots":[{{"id":"home","caption":"The home screen","capture":{{"width":1,"#,
                        r##""height":1,"styles":[{{"fg":"#ffffff","bg":"#000000"}}],"##,
                        r#""rows":[[{{"text":"x","style":0,"cells":1}}]]}}}}],"#,
                        r#"{timing_text},"error":{{"type":"runtime","kind":"unknown_command","#,
                        r#""command":"list.next","owner":"list","message":"no such command"}}}}"#,
                    ),
                    metadata_text = metadata_text,
                    timing_text = timing_text,
                ),
            ),
        ];
        for (report, text) in golden {
            assert_eq!(serde_json::to_string(&report)?, text);
            assert_eq!(serde_json::from_str::<EvalReport>(&text)?, report);
        }
        Ok(())
    }

    #[test]
    fn an_inconsistent_report_does_not_parse() -> serde_json::Result<()> {
        let mut encoded = serde_json::to_value(report(failed(ScriptErrorType::Timeout)))?;
        encoded["state"] = json!("failed");
        assert!(serde_json::from_value::<EvalReport>(encoded.clone()).is_err());
        encoded["state"] = json!("completed");
        encoded["success"] = json!(true);
        assert!(serde_json::from_value::<EvalReport>(encoded.clone()).is_err());
        encoded.as_object_mut().expect("an object").remove("error");
        encoded["success"] = json!(false);
        assert!(serde_json::from_value::<EvalReport>(encoded).is_err());
        Ok(())
    }
}
