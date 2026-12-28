#![expect(
    clippy::multiple_inherent_impl,
    reason = "LuauHost methods are split by compilation and detached invocation concerns."
)]

use std::{
    cell::{RefCell, RefMut},
    collections::{BTreeSet, HashMap},
    fmt,
    future::{Future, poll_fn},
    mem,
    ptr::NonNull,
    rc::Rc,
    result::Result as StdResult,
    sync::{Arc, Mutex},
    time::Duration,
};

use ruau::{
    bytecode::{BytecodeChunk, CompileOptions},
    session::{BlockingRuntime, BlockingRuntimeError, FunctionHandle, RootHandle, Runtime},
    source::{ModuleId, Source, SourceProvider},
    surface::{CheckOptions, PrepareGraphError, PrepareOptions, PreparedGraph, Surface, VmConfig},
    typecheck::{DiagnosticView, ModuleDiagnosticView, Severity},
    vm::{
        Ambient, CallOptions, Cancel, Limits, RuntimeCapabilities, Scope, SinkQuota, StashedClosure,
    },
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use super::{
    canopy::{
        AutomationCallback, AutomationHandle, EvalId, EvalOutcome, EvalRequest, EvalTicket,
        ScriptJournalEntry, ScriptOrigin, ScriptTrust,
    },
    fixture::{Fixture, FixtureInfo},
};
use crate::{
    Canopy, ChangeOutcome, NodeId, commands,
    commands::{ArgValue, CommandSet, TypeNames},
    core::{
        Core,
        context::{CoreContext, CoreViewContext, FocusScope},
        inputmap,
    },
    error,
    error::Result,
    geom::RectI32,
    input::{key, mouse},
    path::PathFilter,
    render::ScreenCapture,
};

mod base_api;
/// Guards and the bridge between a running script scope and the live `Canopy`.
mod bridge;
/// Render Luau definition files from the current command set.
mod defs;
/// Command dispatch and call-into-Luau helpers.
mod dispatch;
/// Conversions between Luau host errors and canopy errors.
mod errors;
/// Frame diagnostics for native and glyph modes.
mod frames;
/// Detached script invocations and borrowed VM segments.
mod invocation;
/// Luau module roots and their on-disk sources.
mod modules;
/// Builders that turn live canopy state into script-visible records.
mod records;
/// The places on the screen that scripts name.
mod screen;
/// Conversions between Luau values and command argument values.
mod value;

pub(crate) use base_api::Wait;
use base_api::{build_base_module, build_command_module, build_owner_modules};
use bridge::*;
pub(crate) use bridge::{in_live_scope, validate_node_handle};
use dispatch::*;
pub(crate) use errors::script_timeout;
use errors::*;
pub(crate) use invocation::{SCRIPT_GAS_LIMIT, ScriptInvocation};
pub(crate) use modules::{ScriptModuleRoots, ScriptModuleSource};
use screen::*;
use value::*;

/// One runtime bridge for synchronous script and headless driver entry points.
static BLOCKING_RUNTIME: BlockingRuntime = BlockingRuntime::new("canopy-script");

/// What an error calls a stored closure when it has no place in it to name.
const FUNCTION_LABEL: &str = "a function of a script";

/// Drive a borrowed future only where blocking is supported by the caller.
pub(crate) fn block_on<T>(future: impl Future<Output = Result<T>>) -> Result<T> {
    BLOCKING_RUNTIME.block_on(future).map_err(|error| match error {
        BlockingRuntimeError::AsyncContext => error::Error::Invalid(
            "synchronous script execution cannot block this Tokio context; construct and run the application on a blocking worker".into(),
        ),
        BlockingRuntimeError::Build(message) => error::Error::Driver(message),
    })?
}

/// Script identifier.
pub(crate) type ScriptId = u64;

/// Stable handle for a stored Luau closure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LuauFunctionId(u64);

impl LuauFunctionId {
    /// Construct an identifier that no live closure owns.
    #[cfg(test)]
    pub(crate) fn for_test(id: u64) -> Self {
        Self(id)
    }
}

/// Recorded assertion outcome for a script evaluation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScriptAssertion {
    /// Whether the assertion passed.
    pub passed: bool,
    /// Assertion message or fallback description.
    pub message: String,
}

/// One screen that `canopy.shot` recorded for a screenshot gallery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScriptShot {
    /// Identity of the shot, which its reader checks.
    pub id: String,
    /// Title. The identity serves without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// What the shot shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    /// The screen.
    pub capture: ScreenCapture,
}

/// What scripts recorded: the output of one evaluation, or of the scripts and
/// callbacks that the application runs on its own.
#[derive(Debug, Default)]
pub(crate) struct ScriptOutput {
    /// Lines from `canopy.log` and `print`.
    pub logs: Vec<String>,
    /// Outcomes of `canopy.assert`.
    pub assertions: Vec<ScriptAssertion>,
    /// Shots of an evaluation, whose report returns them. `None` in the output
    /// of the application, where no reader would take one.
    pub shots: Option<Vec<ScriptShot>>,
}

/// Severity of a checked Luau source diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScriptCheckSeverity {
    /// The diagnostic fails script evaluation.
    Error,
    /// The diagnostic does not fail script evaluation.
    Warning,
}

/// Structured Luau typecheck diagnostic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScriptCheckDiagnostic {
    /// Diagnostic source name, when the diagnostic belongs to a named source.
    pub source: Option<String>,
    /// Diagnostic severity.
    pub severity: ScriptCheckSeverity,
    /// One-based line number, or zero when the diagnostic is not source-bound.
    pub line: usize,
    /// One-based column number, or zero when the diagnostic is not
    /// source-bound.
    pub column: usize,
    /// Human-readable diagnostic message.
    pub message: String,
}

impl ScriptCheckDiagnostic {
    /// Return true if this diagnostic should fail script evaluation.
    pub fn is_error(&self) -> bool {
        self.severity == ScriptCheckSeverity::Error
    }
}

impl fmt::Display for ScriptCheckDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(source) = &self.source {
            write!(
                f,
                "{source}:{}:{}: {}",
                self.line, self.column, self.message
            )
        } else {
            write!(f, "{}:{}: {}", self.line, self.column, self.message)
        }
    }
}

/// Stable result returned by Luau typechecking APIs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptCheckResult {
    /// Diagnostics emitted by the checker.
    diagnostics: Vec<ScriptCheckDiagnostic>,
}

impl ScriptCheckResult {
    /// Construct a result from checker diagnostics.
    pub(crate) fn from_diagnostics(diagnostics: Vec<ScriptCheckDiagnostic>) -> Self {
        Self { diagnostics }
    }

    /// Return all diagnostics.
    pub fn diagnostics(&self) -> &[ScriptCheckDiagnostic] {
        &self.diagnostics
    }

    /// Return true when the result contains failing diagnostics.
    pub fn has_errors(&self) -> bool {
        self.diagnostics.iter().any(ScriptCheckDiagnostic::is_error)
    }

    /// Render the failing diagnostics one per line.
    pub fn format_diagnostics(&self) -> String {
        self.diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.is_error())
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// How far a cached script has come toward the retained runtime.
enum ScriptLoad {
    /// Only the source is known: the surface was not finalized when it
    /// compiled, or a source change cleared its graph.
    Source,
    /// The source is checked against the finalized surface.
    Prepared(PreparedGraph),
    /// The checked graph is loaded into the retained runtime as a root.
    Loaded(PreparedGraph, RootHandle),
}

/// Cached compiled script and its retained root once the host is finalized.
struct Script {
    /// Source executed at runtime, including identity and diagnostic metadata.
    runtime_source: Source,
    /// How far the script has come toward the retained runtime.
    load: ScriptLoad,
    /// Whether the script is an evaluation, which runs once.
    evaluation: bool,
}

impl Script {
    /// Return the script's checked graph, once it has one.
    fn prepared(&self) -> Option<PreparedGraph> {
        match &self.load {
            ScriptLoad::Prepared(prepared) | ScriptLoad::Loaded(prepared, _) => {
                Some(prepared.clone())
            }
            ScriptLoad::Source => None,
        }
    }
}

/// Compiled script cache.
#[derive(Default)]
struct ScriptCache {
    /// Cached compiled scripts.
    scripts: HashMap<ScriptId, Script>,
    /// Next script identifier.
    next_script_id: ScriptId,
}

impl ScriptCache {
    /// Construct an empty cache with one-based script ids.
    fn new() -> Self {
        Self {
            next_script_id: 1,
            ..Self::default()
        }
    }

    /// Insert a compiled script and return its id.
    fn insert(
        &mut self,
        runtime_source: Source,
        prepared: Option<PreparedGraph>,
    ) -> Result<ScriptId> {
        let id = self.next_script_id;
        self.next_script_id = self.next_script_id.checked_add(1).ok_or_else(|| {
            error::Error::Internal("script identifier space exhausted".to_string())
        })?;
        let load = prepared.map_or(ScriptLoad::Source, ScriptLoad::Prepared);
        self.scripts.insert(
            id,
            Script {
                runtime_source,
                load,
                evaluation: false,
            },
        );
        Ok(id)
    }

    /// Mark a script as an evaluation, which leaves the cache as it starts.
    fn set_evaluation(&mut self, id: ScriptId) {
        if let Some(script) = self.scripts.get_mut(&id) {
            script.evaluation = true;
        }
    }

    /// Remove a script that is an evaluation. Return whether it was one.
    fn remove_evaluation(&mut self, id: ScriptId) -> bool {
        let evaluation = self
            .scripts
            .get(&id)
            .is_some_and(|script| script.evaluation);
        if evaluation {
            self.scripts.remove(&id);
        }
        evaluation
    }

    /// Return true when the cache holds a script.
    fn contains(&self, id: ScriptId) -> bool {
        self.scripts.contains_key(&id)
    }

    /// Return the retained root for a script, if it is loaded.
    fn root(&self, id: ScriptId) -> Option<RootHandle> {
        match &self.scripts.get(&id)?.load {
            ScriptLoad::Loaded(_, root) => Some(root.clone()),
            ScriptLoad::Source | ScriptLoad::Prepared(_) => None,
        }
    }

    /// Return the prepared graph for a script.
    fn prepared(&self, id: ScriptId) -> Option<PreparedGraph> {
        self.scripts.get(&id)?.prepared()
    }

    /// Record that a script's checked graph loaded as `root`.
    fn set_loaded(&mut self, id: ScriptId, prepared: PreparedGraph, root: RootHandle) {
        if let Some(script) = self.scripts.get_mut(&id) {
            script.load = ScriptLoad::Loaded(prepared, root);
        }
    }

    /// Clear every graph and loaded root after source invalidation.
    fn clear_roots(&mut self) {
        for script in self.scripts.values_mut() {
            script.load = ScriptLoad::Source;
        }
    }

    /// Return what an error calls a script when it has no place in it to name.
    fn label(&self, id: ScriptId) -> String {
        match self.scripts.get(&id) {
            Some(script) => format!("the script `{}`", script.runtime_source.id()),
            None => "a script".to_string(),
        }
    }

    /// Return the source executed for a script.
    fn runtime_source(&self, id: ScriptId) -> Option<Source> {
        self.scripts
            .get(&id)
            .map(|script| script.runtime_source.clone())
    }
}

/// Stored Luau closure state before and after promotion into the retained
/// runtime. The stash pins the closure in the VM registry; dropping it queues
/// the release for the VM's next step.
#[derive(Clone)]
enum StoredFunctionTarget {
    /// Stash created during the currently active VM invocation.
    Pending(StashedClosure),
    /// Generational retained-runtime handle.
    Retained(FunctionHandle),
}

/// Stored Luau closure registry.
#[derive(Default)]
struct ClosureRegistry {
    /// Stored Luau closures keyed by stable id.
    functions: HashMap<LuauFunctionId, StoredFunctionTarget>,
    /// Next stored function identifier.
    next_function_id: u64,
    /// Retained handles queued for release after the current VM invocation.
    released: Vec<FunctionHandle>,
}

impl ClosureRegistry {
    /// Construct an empty registry with one-based function ids.
    fn new() -> Self {
        Self {
            next_function_id: 1,
            ..Self::default()
        }
    }

    /// Insert a stashed closure and return its stable function id.
    fn insert(&mut self, stashed: StashedClosure) -> Result<LuauFunctionId> {
        let id = LuauFunctionId(self.next_function_id);
        self.next_function_id = self.next_function_id.checked_add(1).ok_or_else(|| {
            error::Error::Internal("closure identifier space exhausted".to_string())
        })?;
        self.functions
            .insert(id, StoredFunctionTarget::Pending(stashed));
        Ok(id)
    }

    /// Return a stored function target.
    fn target(&self, id: LuauFunctionId) -> Option<StoredFunctionTarget> {
        self.functions.get(&id).cloned()
    }

    /// Remove a stored function and queue its retained handle for release.
    fn remove(&mut self, id: LuauFunctionId) {
        if let Some(StoredFunctionTarget::Retained(handle)) = self.functions.remove(&id) {
            self.released.push(handle);
        }
    }

    /// Promote pending stashes and release removed handles between VM
    /// invocations.
    fn synchronize(&mut self, runtime: &mut Runtime) {
        for handle in self.released.drain(..) {
            // A stale handle is the only failure: a source change released it.
            let _stale = runtime.release(&handle);
        }
        for target in self.functions.values_mut() {
            if let StoredFunctionTarget::Pending(stash) = target {
                *target = StoredFunctionTarget::Retained(runtime.retain(stash.clone()));
            }
        }
    }

    /// Forget every callback after a source generation change.
    fn clear(&mut self) {
        self.functions.clear();
        self.released.clear();
    }
}

/// The audited surfaces of a finalized command API.
#[derive(Clone)]
struct Surfaces {
    /// Surface used for checks and VM construction.
    script: Surface,
    /// Surface with the startup-root global obligations.
    startup: Surface,
}

/// Where the host is in finalization.
///
/// The phases run once, in order. The retained runtime is built as the host
/// becomes `Ready`, and lives in its own cell, apart from this state, so a
/// live VM scope can hold it while callbacks read the host.
#[derive(Default)]
enum HostPhase {
    /// The command surface is still open to registration.
    #[default]
    Open,
    /// The surfaces are audited, and the runtime is not yet built.
    Staged(Surfaces),
    /// The runtime is built and scripts load into it.
    Ready(Surfaces),
}

impl HostPhase {
    /// Return the audited surfaces, once staged.
    fn surfaces(&self) -> Option<&Surfaces> {
        match self {
            Self::Open => None,
            Self::Staged(surfaces) | Self::Ready(surfaces) => Some(surfaces),
        }
    }
}

/// Shared mutable host state.
#[derive(Default)]
struct LuauState {
    /// Compiled script cache.
    scripts: ScriptCache,
    /// Stored closure registry.
    closures: ClosureRegistry,
    /// Output that scripts now write: that of the application, or that of an
    /// evaluation while one of its segments runs.
    output: ScriptOutput,
    /// Where the host is in finalization.
    phase: HostPhase,
    /// Whether a top-level async eval is currently driving the retained VM.
    active_eval: bool,
    /// Time limit of the active evaluation, which a call that the limit stops
    /// names, also one nested in the evaluation.
    eval_timeout: Option<Duration>,
    /// Hooks to run once, between the layout and the paint of the next frame.
    on_start_hooks: Vec<LuauFunctionId>,
    /// Injected abort failures, and a count of aborts that released VM work.
    #[cfg(test)]
    aborts: AbortProbe,
}

/// Test probe of invocation aborts.
#[cfg(test)]
#[derive(Default)]
struct AbortProbe {
    /// Whether the next abort fails before it touches the VM.
    fail_next: bool,
    /// Count of aborts that released an invocation's VM work.
    released: usize,
}

impl LuauState {
    /// Construct empty script host state.
    fn new() -> Self {
        Self {
            scripts: ScriptCache::new(),
            closures: ClosureRegistry::new(),
            ..Self::default()
        }
    }

    /// Mark a staged script API as ready, once its runtime is built.
    fn publish(&mut self) {
        if let HostPhase::Staged(surfaces) = mem::take(&mut self.phase) {
            self.phase = HostPhase::Ready(surfaces);
        }
    }
}

/// Luau host state shared by the canopy runtime.
#[derive(Clone)]
pub(crate) struct LuauHost {
    /// Retained Ruau runtime, built by `finalize()`.
    runtime: Rc<RefCell<Option<Runtime>>>,
    /// Shared mutable host state.
    state: Rc<RefCell<LuauState>>,
}

impl fmt::Debug for LuauHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LuauHost").finish_non_exhaustive()
    }
}

/// Builder-level execution ceilings for the retained VM. Gas bounds runaway
/// scripts even without an explicit timeout; the memory cap bounds script
/// allocations. Wall-clock timeouts are layered per invocation via `Cancel`.
fn default_vm_limits() -> Limits {
    Limits {
        gas: Some(SCRIPT_GAS_LIMIT),
        max_memory_bytes: Some(256 * 1024 * 1024),
        ..Limits::unlimited()
    }
}

/// Per-invocation `print` output quota: enough for any reasonable diagnostic
/// run, small enough that a print loop cannot grow the log without bound.
const PRINT_QUOTA: SinkQuota = SinkQuota {
    max_bytes: Some(256 * 1024),
    max_calls: Some(4096),
};

/// Per-invocation limit override: builder defaults, plus a wall-clock watchdog
/// when the caller requested a timeout.
fn invocation_limits(timeout: Option<Duration>) -> Limits {
    Limits {
        cancel: timeout.map(Cancel::after),
        ..Limits::unlimited()
    }
}

/// Build per-invocation options and capture script output for host diagnostics.
fn invocation_options(print_lines: &Arc<Mutex<Vec<String>>>) -> CallOptions {
    let sink_lines = Arc::clone(print_lines);
    CallOptions::new()
        .limits(invocation_limits(None))
        .print_sink_with_quota(
            Box::new(move |bytes: &[u8]| {
                let line = String::from_utf8_lossy(bytes).trim_end().to_string();
                tracing::info!("{line}");
                if let Ok(mut lines) = sink_lines.lock() {
                    lines.push(line);
                }
            }),
            PRINT_QUOTA,
        )
}

/// Replace source text while retaining module identity and diagnostic metadata.
fn source_with_text(source: &Source, text: String) -> Source {
    Source::text(source.id().clone(), text).with_metadata(source.metadata().clone())
}

/// Return the text of a script source, or an error for one that is not UTF-8.
fn source_text(source: &Source) -> Result<&str> {
    source.as_str().ok_or_else(|| {
        error::Error::Invalid(format!(
            "script source {} is not valid UTF-8",
            source.display_name()
        ))
    })
}

/// Runtime source for a startup script: evaluate the root, then call its
/// obligated setup entry point from the same chunk environment.
fn startup_runtime_source(source: &str) -> String {
    let mut runtime = String::with_capacity(source.len() + "\nsetup()\n".len());
    runtime.push_str(source);
    if !runtime.ends_with('\n') {
        runtime.push('\n');
    }
    runtime.push_str("setup()\n");
    runtime
}

/// Compile Luau source under the canopy profile before the surface is
/// finalized.
fn compile_chunk(source: &str) -> Result<BytecodeChunk> {
    RuntimeCapabilities::default()
        .compile_source(source.as_bytes(), &CompileOptions::new())
        .map_err(|err| compile_error_to_canopy(&err))
}

/// Convert one Ruau diagnostic to Canopy's stable script shape.
pub(crate) fn diagnostic_to_script(
    source: Option<String>,
    diagnostic: DiagnosticView<'_>,
) -> ScriptCheckDiagnostic {
    let (line, column) = diagnostic
        .primary_location
        .begin
        .line_column()
        .unwrap_or_default();
    ScriptCheckDiagnostic {
        source,
        severity: match diagnostic.severity {
            Severity::Error => ScriptCheckSeverity::Error,
            Severity::Warning | Severity::Info => ScriptCheckSeverity::Warning,
        },
        line,
        column,
        message: diagnostic.message,
    }
}

/// Convert one module-qualified diagnostic through the shared Canopy adapter.
fn module_diagnostic_to_script(diagnostic: ModuleDiagnosticView<'_>) -> ScriptCheckDiagnostic {
    diagnostic_to_script(
        Some(diagnostic.display_name.to_owned()),
        diagnostic.diagnostic,
    )
}

/// Check a named source and convert its diagnostics through the Canopy
/// adapter.
fn check_source_with_surface(surface: &Surface, source: &Source) -> ScriptCheckResult {
    let source_name = source.display_name().to_string();
    let checked = surface.check(source, CheckOptions::default());
    ScriptCheckResult {
        diagnostics: checked
            .diagnostics()
            .views()
            .map(|diagnostic| diagnostic_to_script(Some(source_name.clone()), diagnostic))
            .collect(),
    }
}

/// Most script output lines, or assertions, one buffer retains. Each call
/// already has its own print quota; this bounds what accumulates across the
/// binding callbacks of a long-running app, whose buffer nothing drains. The
/// oldest half goes once it fills.
const SCRIPT_OUTPUT_LIMIT: usize = 16_384;

/// Most shots that one evaluation holds, which bounds the captures that its
/// report carries.
const SHOT_LIMIT: usize = 256;

/// Append `item`, dropping the oldest half of `buffer` once it is full.
fn push_bounded<T>(buffer: &mut Vec<T>, item: T) {
    if buffer.len() >= SCRIPT_OUTPUT_LIMIT {
        buffer.drain(..SCRIPT_OUTPUT_LIMIT / 2);
    }
    buffer.push(item);
}

/// Why compiling a source failed.
enum CompileFailure<E> {
    /// Graph preparation, including typechecking, failed.
    Prepare(E),
    /// Any other failure.
    Other(error::Error),
}

/// Return the Luau-safe global name for a command owner.
fn luau_global_owner_name(owner: &str) -> String {
    const KEYWORDS: &[&str] = &[
        "and", "break", "continue", "do", "else", "elseif", "end", "export", "false", "for",
        "function", "if", "in", "local", "nil", "not", "or", "repeat", "return", "then", "true",
        "type", "until", "while",
    ];
    if KEYWORDS.contains(&owner) {
        format!("{owner}_cmd")
    } else {
        owner.to_string()
    }
}

impl LuauHost {
    /// Construct a new Luau host. The runtime is built by `finalize()`, once
    /// the full command surface is known.
    pub fn new() -> Self {
        Self {
            runtime: Rc::new(RefCell::new(None)),
            state: Rc::new(RefCell::new(LuauState::new())),
        }
    }

    /// Return true if the API has been finalized.
    pub fn is_finalized(&self) -> bool {
        matches!(self.state.borrow().phase, HostPhase::Ready(_))
    }

    /// Return the finalized script surface.
    pub(crate) fn surface(&self) -> Option<Surface> {
        self.state
            .borrow()
            .phase
            .surfaces()
            .map(|surfaces| surfaces.script.clone())
    }

    /// Return the audited surfaces, or an error that `action` needs
    /// `finalize_api()` first.
    fn staged_surfaces(&self, action: &str) -> Result<Surfaces> {
        self.state
            .borrow()
            .phase
            .surfaces()
            .cloned()
            .ok_or_else(|| error::Error::Invalid(format!("cannot {action} before finalize_api()")))
    }

    /// Mark the retained runtime as busy with a top-level async evaluation.
    fn begin_active_eval(&self) -> Result<ActiveEvalGuard> {
        self.ensure_eval_idle()?;
        let mut state = self.state.borrow_mut();
        state.active_eval = true;
        Ok(ActiveEvalGuard {
            state: Rc::clone(&self.state),
        })
    }

    /// Type-check a named Luau source against the finalized canopy API.
    pub fn check_script(&self, source_name: &str, source: &str) -> Result<ScriptCheckResult> {
        let surfaces = self.staged_surfaces("type-check scripts")?;
        let source = Source::text(ModuleId::new(source_name), source);
        Ok(check_source_with_surface(&surfaces.script, &source))
    }

    /// Type-check a named startup script against its runtime module identity
    /// and enforce the startup-script obligation.
    fn typecheck_startup_source(&self, source: &Source) -> Result<()> {
        let surfaces = self.staged_surfaces("type-check startup scripts")?;
        let result = check_source_with_surface(&surfaces.startup, source);
        if !result.has_errors() {
            Ok(())
        } else {
            Err(error::Error::Parse(error::ParseError::new(
                result.format_diagnostics(),
            )))
        }
    }

    /// Append a log line to the current evaluation state.
    fn push_log(&self, message: String) {
        push_bounded(&mut self.state.borrow_mut().output.logs, message);
    }

    /// Append an assertion result to the current evaluation state.
    fn push_assertion(&self, passed: bool, message: String) {
        push_bounded(
            &mut self.state.borrow_mut().output.assertions,
            ScriptAssertion { passed, message },
        );
    }

    /// Fail when the running script can record no shot: outside an
    /// evaluation, and once the evaluation holds [`SHOT_LIMIT`] of them.
    fn ensure_shot_room(&self) -> Result<()> {
        let refusal = match &self.state.borrow().output.shots {
            None => "a shot needs an evaluation".to_string(),
            Some(shots) if shots.len() >= SHOT_LIMIT => {
                format!("an evaluation holds at most {SHOT_LIMIT} shots")
            }
            Some(_) => return Ok(()),
        };
        Err(error::Error::Invalid(refusal))
    }

    /// Append a shot to the evaluation that runs, on the terms of
    /// [`Self::ensure_shot_room`].
    fn push_shot(&self, shot: ScriptShot) -> Result<()> {
        self.ensure_shot_room()?;
        if let Some(shots) = &mut self.state.borrow_mut().output.shots {
            shots.push(shot);
        }
        Ok(())
    }

    /// Drain deferred `on_start` hooks in registration order.
    pub fn drain_on_start_hooks(&self) -> Vec<LuauFunctionId> {
        mem::take(&mut self.state.borrow_mut().on_start_hooks)
    }

    /// Snapshot deferred startup hooks without consuming them.
    pub(crate) fn on_start_hooks(&self) -> Vec<LuauFunctionId> {
        self.state.borrow().on_start_hooks.clone()
    }

    /// Set the queue of deferred startup hooks.
    pub(crate) fn set_on_start_hooks(&self, hooks: Vec<LuauFunctionId>) {
        self.state.borrow_mut().on_start_hooks = hooks;
    }

    /// Return true when deferred `on_start` hooks are pending.
    pub fn has_on_start_hooks(&self) -> bool {
        !self.state.borrow().on_start_hooks.is_empty()
    }

    /// Take the logs collected outside a top-level evaluation.
    #[cfg(any(test, feature = "testing"))]
    pub fn take_logs(&self) -> Vec<String> {
        mem::take(&mut self.state.borrow_mut().output.logs)
    }

    /// Return log lines collected during the most recent evaluation.
    pub fn logs(&self) -> Vec<String> {
        self.state.borrow().output.logs.clone()
    }

    /// Return assertions collected during the most recent evaluation.
    pub fn assertions(&self) -> Vec<ScriptAssertion> {
        self.state.borrow().output.assertions.clone()
    }

    /// Return current (log, assertion) counts for journal baselines.
    pub(crate) fn diagnostics_counts(&self) -> (usize, usize) {
        let output = &self.state.borrow().output;
        (output.logs.len(), output.assertions.len())
    }

    /// Audit and stage the command and startup surfaces without publishing a
    /// runtime.
    ///
    /// Returns the rendered Luau definition file for the installed modules.
    pub(crate) fn prepare_finalize(
        &self,
        commands: &CommandSet,
        default_binding_owners: &BTreeSet<String>,
        module_source: Option<Arc<dyn SourceProvider>>,
        fixtures: &[FixtureInfo],
        intents: &inputmap::IntentCatalog,
    ) -> Result<String> {
        if !matches!(self.state.borrow().phase, HostPhase::Open) {
            return Err(error::Error::Invalid(
                "Luau API finalization is already active or complete".into(),
            ));
        }
        let mut names = TypeNames::new();
        let mut modules = vec![build_base_module(&mut names, intents)?];
        defs::claim_type_names(&mut names, commands)?;
        modules.extend(build_owner_modules(
            &mut names,
            commands,
            default_binding_owners,
        )?);
        modules.push(build_command_module(&mut names, commands)?);
        let definitions = defs::render_definitions(&modules, fixtures);

        let mut builder = Surface::builder();
        if let Some(source) = module_source {
            builder = builder.module_source(source);
        }
        for module in modules {
            builder = builder.module(module);
        }
        let startup_builder = builder.clone();
        let surface = builder.build().map_err(|err| {
            error::Error::script(format!("building script surface failed: {err}"))
        })?;
        // Every startup script root must define `setup()`, the built-in
        // startup obligation.
        let startup_surface = startup_builder
            .require_global("setup", "() -> ()")
            .build()
            .map_err(|err| {
                error::Error::script(format!("building startup script checker failed: {err}"))
            })?;
        self.state.borrow_mut().phase = HostPhase::Staged(Surfaces {
            script: surface,
            startup: startup_surface,
        });
        Ok(definitions)
    }

    /// Build and publish the retained runtime after every other preparation
    /// step succeeds.
    pub(crate) fn publish_finalize(&self) -> Result<()> {
        let surface = match &self.state.borrow().phase {
            HostPhase::Open => {
                return Err(error::Error::Invalid(
                    "Luau API surface is not prepared".into(),
                ));
            }
            HostPhase::Staged(surfaces) => surfaces.script.clone(),
            HostPhase::Ready(_) => {
                return Err(error::Error::Invalid("Luau API already finalized".into()));
            }
        };
        let mut runtime = Runtime::new(
            surface.clone(),
            &VmConfig::untrusted(Ambient::production(), default_vm_limits()),
        )
        .map_err(|err| error::Error::script(format!("building script VM failed: {err}")))?;

        let mut pending = self
            .state
            .borrow()
            .scripts
            .scripts
            .iter()
            .map(|(id, script)| (*id, script.runtime_source.clone(), script.prepared()))
            .collect::<Vec<_>>();
        pending.sort_by_key(|(id, _, _)| *id);
        let mut loaded = Vec::with_capacity(pending.len());
        for (id, source, prepared) in pending {
            let prepared = match prepared {
                Some(prepared) => prepared,
                None => surface
                    .prepare_graph_ready(source, PrepareOptions::new())
                    .map_err(|error| prepare_graph_error_to_canopy(&error))?,
            };
            let root = runtime.load_prepared(None, &prepared).map_err(|error| {
                retained_runtime_error_to_canopy(&error, "loading prepared script", None)
            })?;
            loaded.push((id, prepared, root));
        }
        *self.runtime.borrow_mut() = Some(runtime);
        {
            let mut state = self.state.borrow_mut();
            for (id, prepared, root) in loaded {
                state.scripts.set_loaded(id, prepared, root);
            }
            state.publish();
        }
        Ok(())
    }

    /// Compile a script and return its id.
    pub fn compile(&self, source: &str) -> Result<ScriptId> {
        self.compile_source(&Source::text(ModuleId::new(b"canopy".to_vec()), source))
    }

    /// Compile an evaluation's source, for one run: the start of its invocation
    /// releases it. A typecheck failure returns its diagnostics beside the
    /// error, so a caller can report both without checking the source a second
    /// time.
    pub(crate) fn compile_eval(
        &self,
        source: &str,
    ) -> StdResult<ScriptId, (error::Error, Vec<ScriptCheckDiagnostic>)> {
        let source = Source::text(ModuleId::new(b"canopy".to_vec()), source);
        let sid = self
            .compile_source_with(&source, &mut |error| {
                (
                    prepare_graph_error_to_canopy(error),
                    prepare_graph_diagnostics(error),
                )
            })
            .map_err(|error| match error {
                CompileFailure::Prepare(failure) => failure,
                CompileFailure::Other(error) => (error, Vec::new()),
            })?;
        self.state.borrow_mut().scripts.set_evaluation(sid);
        Ok(sid)
    }

    /// Compile a source while preserving its module identity and diagnostic
    /// metadata.
    pub(crate) fn compile_source(&self, source: &Source) -> Result<ScriptId> {
        self.compile_source_with(source, &mut prepare_graph_error_to_canopy)
            .map_err(|error| match error {
                CompileFailure::Prepare(error) | CompileFailure::Other(error) => error,
            })
    }

    /// Compile a source, mapping a graph preparation failure with `prepare`.
    fn compile_source_with<E>(
        &self,
        source: &Source,
        prepare: &mut dyn FnMut(&PrepareGraphError) -> E,
    ) -> StdResult<ScriptId, CompileFailure<E>> {
        self.ensure_eval_idle().map_err(CompileFailure::Other)?;
        // The surface checks each script in strict mode, so the source goes in
        // as it is, and each reported position is the caller's.
        let text = source_text(source).map_err(CompileFailure::Other)?;
        let prepared = if let Some(surface) = self.surface() {
            Some(
                surface
                    .prepare_graph_ready(source.clone(), PrepareOptions::new())
                    .map_err(|error| CompileFailure::Prepare(prepare(&error)))?,
            )
        } else {
            // Compiling before finalization proves the source is well formed;
            // the retained runtime recompiles it from the prepared
            // graph.
            compile_chunk(text).map_err(CompileFailure::Other)?;
            None
        };
        self.keep_script(source.clone(), prepared)
            .map_err(CompileFailure::Other)
    }

    /// Keep a compiled script, and load it into a finalized runtime. A script
    /// that does not load leaves the cache, because no caller has its id.
    fn keep_script(&self, source: Source, prepared: Option<PreparedGraph>) -> Result<ScriptId> {
        let sid = self.state.borrow_mut().scripts.insert(source, prepared)?;
        if self.is_finalized()
            && let Err(error) = self.load_script(sid)
        {
            self.state.borrow_mut().scripts.scripts.remove(&sid);
            return Err(error);
        }
        Ok(sid)
    }

    /// Compile a startup script after enforcing its typed entry-point contract.
    pub fn compile_startup_named(
        &self,
        source: &str,
        module_name: impl AsRef<[u8]>,
    ) -> Result<ScriptId> {
        self.compile_startup_source(&Source::text(
            ModuleId::new(module_name.as_ref().to_vec()),
            source,
        ))
    }

    /// Compile a startup source while preserving its mounted identity and
    /// metadata.
    pub(crate) fn compile_startup_source(&self, source: &Source) -> Result<ScriptId> {
        self.ensure_eval_idle()?;
        let original = source_text(source)?;
        self.typecheck_startup_source(source)?;
        let runtime_source = source_with_text(source, startup_runtime_source(original));
        let prepared = self
            .staged_surfaces("compile startup scripts")?
            .script
            .prepare_graph_ready(runtime_source.clone(), PrepareOptions::new())
            .map_err(|error| prepare_graph_error_to_canopy(&error))?;
        self.keep_script(runtime_source, Some(prepared))
    }

    /// Drop cached roots and closure references after a source change.
    fn clear_script_root_caches(&self) {
        let mut state = self.state.borrow_mut();
        state.scripts.clear_roots();
        state.closures.clear();
    }

    /// Load a compiled script into the retained runtime.
    fn load_script(&self, sid: ScriptId) -> Result<RootHandle> {
        let (source, prepared) = {
            let state = self.state.borrow();
            (
                state.scripts.runtime_source(sid),
                state.scripts.prepared(sid),
            )
        };
        let source =
            source.ok_or_else(|| error::Error::script(format!("script {sid} not found")))?;
        let mut runtime_cell = self.runtime.try_borrow_mut().map_err(|_| {
            error::Error::script("cannot load a script while the script VM is executing")
        })?;
        let runtime = runtime_cell.as_mut().ok_or_else(|| {
            error::Error::Invalid("cannot load scripts before finalize_api()".to_string())
        })?;
        if runtime.invalidate_if_source_changed().is_some() {
            self.clear_script_root_caches();
        }
        let prepared = match prepared {
            Some(prepared) => prepared,
            None => runtime
                .surface()
                .prepare_graph_ready(source, PrepareOptions::new())
                .map_err(|error| prepare_graph_error_to_canopy(&error))?,
        };
        let root = runtime.load_prepared(None, &prepared).map_err(|error| {
            retained_runtime_error_to_canopy(&error, "loading prepared script", None)
        })?;
        let mut state = self.state.borrow_mut();
        state.scripts.set_loaded(sid, prepared, root.clone());
        Ok(root)
    }

    /// Return the loaded root for a script, reloading after source
    /// invalidation.
    fn loaded_root(&self, sid: ScriptId) -> Result<RootHandle> {
        let invalidated = self
            .runtime_mut("cannot inspect scripts while the script VM is executing")
            .ok()
            .and_then(|mut runtime| Runtime::invalidate_if_source_changed(&mut runtime))
            .is_some();
        if invalidated {
            self.clear_script_root_caches();
        }
        if let Some(root) = self.state.borrow().scripts.root(sid) {
            return Ok(root);
        }
        if !self.state.borrow().scripts.contains(sid) {
            return Err(error::Error::script(format!("script {sid} not found")));
        }
        self.load_script(sid)
    }

    /// Execute a compiled script and return its value.
    pub fn execute(
        &self,
        canopy: &mut Canopy,
        node_id: impl Into<NodeId>,
        sid: ScriptId,
    ) -> Result<ArgValue> {
        let node_id = node_id.into();
        let incarnation = canopy.core.nodes.get(node_id).ok_or_else(|| {
            error::Error::script_structured(
                error::ScriptErrorKind::InvalidNode,
                "script origin no longer exists",
            )
            .with_owner(format!("{node_id:?}"))
        })?;
        let mut invocation = self.start_invocation(node_id, incarnation.incarnation, sid)?;
        let mut gas = SCRIPT_GAS_LIMIT;
        let future = poll_fn(|cx| {
            let step = self.poll_invocation(canopy, &mut invocation, cx, gas, None);
            gas = gas.saturating_sub(step.gas_spent);
            step.poll
        });
        let outcome = block_on(future);
        self.set_output(invocation.take_output());
        outcome
    }

    /// Execute a compiled script inside an existing VM scope.
    fn execute_in_scope(
        &self,
        scope: &Scope<'_>,
        node_id: impl Into<NodeId>,
        sid: ScriptId,
    ) -> Result<()> {
        let root = self.state.borrow().scripts.root(sid).ok_or_else(|| {
            error::Error::script(format!(
                "script {sid} is not loaded for reentrant execution"
            ))
        })?;
        let label = self.state.borrow().scripts.label(sid);
        self.run_target_in_scope(scope, node_id.into(), &CallTarget::Root(root), &label)
    }

    /// Borrow the finalized retained runtime, reporting `busy` when a scope is
    /// live.
    fn runtime_mut(&self, busy: &str) -> Result<RefMut<'_, Runtime>> {
        let runtime = self
            .runtime
            .try_borrow_mut()
            .map_err(|_| error::Error::script(busy.to_string()))?;
        RefMut::filter_map(runtime, Option::as_mut).map_err(|_| {
            error::Error::Invalid("cannot execute scripts before finalize_api()".to_string())
        })
    }

    /// Run a stored callback through a fresh limited scope step.
    fn run_target(
        &self,
        canopy: &mut Canopy,
        node_id: NodeId,
        target: StoredFunctionTarget,
        label: &str,
    ) -> Result<()> {
        let mut runtime = self.runtime_mut("script VM re-entered without a live scope")?;
        let target = CallTarget::Stored(target);
        let print_lines = Arc::new(Mutex::new(Vec::new()));
        let options = invocation_options(&print_lines);
        let mut outcome: Option<Result<()>> = None;
        let step = runtime.step_with_context(canopy, &options, |scope| {
            outcome = Some(self.run_target_in_scope(scope, node_id, &target, label));
            Ok(())
        });
        self.synchronize_closures(&mut runtime);
        self.push_print_lines(&print_lines);
        match step {
            Ok(()) => outcome.unwrap_or_else(|| {
                Err(error::Error::script(format!("{label} produced no result")))
            }),
            Err(error) => Err(retained_runtime_error_to_canopy(&error, label, None)),
        }
    }

    /// Run a script callable inside an existing live scope, and drop the value
    /// that it returns.
    fn run_target_in_scope<'s>(
        &self,
        scope: &Scope<'s>,
        node_id: NodeId,
        target: &CallTarget,
        label: &str,
    ) -> Result<()> {
        let _guard = ScriptOriginGuard::push(scope, node_id)
            .map_err(|err| runtime_error_to_canopy(&err, label, None))?;
        let function = target.resolve(scope, label)?;
        let timeout = self.state.borrow().eval_timeout;
        call_in_scope(scope, function, label, timeout)
    }

    /// Promote and release callback handles between retained-runtime
    /// invocations.
    fn synchronize_closures(&self, runtime: &mut Runtime) {
        self.state.borrow_mut().closures.synchronize(runtime);
    }

    /// Push lines captured from `print` into the diagnostics buffer.
    fn push_print_lines(&self, print_lines: &Mutex<Vec<String>>) {
        if let Ok(mut lines) = print_lines.lock() {
            for line in lines.drain(..) {
                self.push_log(line);
            }
        }
    }

    /// Store a stashed Luau closure and return a stable host-side id.
    fn store_function(&self, stashed: StashedClosure) -> Result<LuauFunctionId> {
        self.state.borrow_mut().closures.insert(stashed)
    }

    /// Release a stored function reference. The underlying registry pin is
    /// released on the VM's next step.
    pub fn release_function(&self, id: LuauFunctionId) {
        self.state.borrow_mut().closures.remove(id);
    }

    /// Return the target of a stored function.
    fn function_target(&self, id: LuauFunctionId) -> Result<StoredFunctionTarget> {
        self.state
            .borrow()
            .closures
            .target(id)
            .ok_or_else(|| error::Error::script(format!("Luau function {id:?} not found")))
    }

    /// Execute a stored Luau closure in the current script context.
    pub fn call_function(
        &self,
        canopy: &mut Canopy,
        node_id: NodeId,
        id: LuauFunctionId,
    ) -> Result<()> {
        let target = self.function_target(id)?;
        self.run_target(canopy, node_id, target, FUNCTION_LABEL)
    }

    /// Execute a stored Luau closure inside an existing live scope.
    pub(crate) fn call_function_in_scope(
        &self,
        scope: &Scope<'_>,
        node_id: NodeId,
        id: LuauFunctionId,
    ) -> Result<()> {
        let target = self.function_target(id)?;
        self.run_target_in_scope(scope, node_id, &CallTarget::Stored(target), FUNCTION_LABEL)
    }
}

/// Tests for the Luau scripting host.
#[cfg(test)]
mod tests;
