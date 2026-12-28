//! Conversions between Luau host errors and canopy errors.

use std::time::Duration;

use ruau::{
    bytecode::CompileError,
    session::LifecycleError,
    surface::PrepareGraphError,
    vm::{
        ExecError, MarshaledScriptError, RuntimeError, RuntimeErrorKind, Scope, ScriptError,
        ScriptErrorField, ValueSnapshot, VmErrorInfo,
    },
};

use super::{
    ScriptCheckDiagnostic, ScriptCheckResult, arg_value_text, commands, error,
    marshaled_to_arg_value, module_diagnostic_to_script,
};
use crate::core::text;

/// The widest text of a table that a script throws, in columns.
const MAX_THROWN_WIDTH: usize = 200;

/// Convert a Ruau compile error to Canopy's parse error shape.
pub(super) fn compile_error_to_canopy(err: &CompileError) -> error::Error {
    let begin = err.location().map(|location| location.begin);
    error::Error::Parse(error::ParseError::with_position(
        err.message(),
        begin.map(|position| position.line as usize + 1),
        begin.map(|position| position.column as usize + 1),
    ))
}

/// Return the structured diagnostics a graph preparation failure carries.
pub(super) fn prepare_graph_diagnostics(error: &PrepareGraphError) -> Vec<ScriptCheckDiagnostic> {
    error
        .diagnostics()
        .map(|diagnostics| {
            diagnostics
                .views()
                .map(module_diagnostic_to_script)
                .collect()
        })
        .unwrap_or_default()
}

/// Convert a graph preparation failure into the canopy error it reports.
pub(super) fn prepare_graph_error_to_canopy(error: &PrepareGraphError) -> error::Error {
    if let Some(diagnostics) = error.diagnostics()
        && diagnostics.has_errors()
    {
        let result = ScriptCheckResult::from_diagnostics(prepare_graph_diagnostics(error));
        return error::Error::Parse(error::ParseError::new(result.format_diagnostics()));
    }
    if let Some(error) = error.compile_error() {
        return compile_error_to_canopy(error);
    }
    error::Error::script(format!("preparing script graph failed: {error}"))
}

/// Convert a canopy error into a structured Ruau runtime error.
impl From<error::Error> for RuntimeError {
    fn from(error: error::Error) -> Self {
        let payload = CanopyErrorPayload::from(&error);
        let mut fields = vec![ScriptErrorField::new("kind", payload.kind.label())];
        if let Some(command) = payload.command.clone() {
            fields.push(ScriptErrorField::new("command", command));
        }
        if let Some(owner) = payload.owner.clone() {
            fields.push(ScriptErrorField::new("owner", owner));
        }
        Self::structured(payload.message.clone(), fields).with_payload(payload)
    }
}

/// A script value of the wrong type: the error Rust sees as
/// [`error::ScriptErrorKind::TypeMismatch`], whose fields name both types for
/// Luau.
pub(super) fn type_mismatch(expected: &'static str, got: &'static str) -> RuntimeError {
    let payload = CanopyErrorPayload::new(
        error::ScriptErrorKind::TypeMismatch,
        format!("expected {expected}, got {got}"),
    );
    RuntimeError::structured(
        payload.message.clone(),
        [
            ScriptErrorField::new("kind", payload.kind.label()),
            ScriptErrorField::new("expected", expected),
            ScriptErrorField::new("got", got),
        ],
    )
    .with_payload(payload)
}

/// Normalized cloneable canopy error payload carried through Ruau errors.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CanopyErrorPayload {
    /// Stable script-visible category.
    kind: error::ScriptErrorKind,
    /// Timeout duration for script timeout errors.
    timeout_ms: Option<u64>,
    /// Where the script waited, for a wait that timed out.
    waited_at: Option<String>,
    /// Command id when the error came from command dispatch.
    command: Option<String>,
    /// Owner name when the error came from node-target resolution.
    owner: Option<String>,
    /// Human-readable error message.
    message: String,
    /// Traceback of the script that failed, when a script inside the one that
    /// raised this error did.
    traceback: Option<Box<str>>,
}

impl From<&error::Error> for CanopyErrorPayload {
    fn from(err: &error::Error) -> Self {
        if let error::Error::Command(err) = err {
            return Self::from(err);
        }
        let payload = Self::new(err.script_kind(), err.to_string());
        match err {
            error::Error::ScriptTimeout {
                timeout_ms,
                waited_at,
            } => Self {
                timeout_ms: Some(*timeout_ms),
                waited_at: waited_at.clone(),
                ..payload
            },
            error::Error::NodeNotFound(node) | error::Error::NodeDetached(node) => {
                payload.with_owner(format!("{node:?}"))
            }
            error::Error::ScriptStructured {
                command,
                owner,
                message,
                traceback,
                ..
            } => Self {
                command: command.clone(),
                owner: owner.clone(),
                message: message.clone(),
                traceback: traceback.clone(),
                ..payload
            },
            _ => payload,
        }
    }
}

impl From<&commands::CommandError> for CanopyErrorPayload {
    fn from(err: &commands::CommandError) -> Self {
        let payload = Self::new(err.script_kind(), err.to_string());
        match err {
            commands::CommandError::UnknownCommand { id }
            | commands::CommandError::ConflictingCommand { id }
            | commands::CommandError::InvalidCommand { id, .. }
            | commands::CommandError::Disabled { id, .. } => payload.with_command(id.clone()),
            commands::CommandError::NoTarget { id, owner }
            | commands::CommandError::UnregisteredType { id, owner, .. } => {
                payload.with_command(id.clone()).with_owner(owner.clone())
            }
            commands::CommandError::InvalidNode { id } => payload.with_owner(format!("{id:?}")),
            commands::CommandError::WrongOwner { id, expected, .. } => payload
                .with_command(id.clone())
                .with_owner(expected.clone()),
            _ => payload,
        }
    }
}

impl CanopyErrorPayload {
    /// Builds a payload without command routing context.
    pub(super) fn new(kind: error::ScriptErrorKind, message: String) -> Self {
        Self {
            kind,
            timeout_ms: None,
            waited_at: None,
            command: None,
            owner: None,
            message,
            traceback: None,
        }
    }

    /// Attaches a command id.
    pub(super) fn with_command(mut self, command: String) -> Self {
        self.command = Some(command);
        self
    }

    /// Attaches an owner name.
    pub(super) fn with_owner(mut self, owner: String) -> Self {
        self.owner = Some(owner);
        self
    }

    /// Convert this host payload into the core error of `error`, which carries
    /// it. `label` names what ran, for a failure that has no place in a script.
    fn to_canopy_error(&self, error: &impl VmErrorInfo, label: &str) -> error::Error {
        if let Some(timeout_ms) = self.timeout_ms {
            return error::Error::ScriptTimeout {
                timeout_ms,
                waited_at: self.waited_at.clone(),
            };
        }
        // The calls of an inner script come before those that led to it.
        let calls: Vec<_> = [self.traceback.as_deref(), error.traceback()]
            .into_iter()
            .flatten()
            .map(str::trim_end)
            .filter(|calls| !calls.is_empty())
            .collect();
        error::Error::ScriptStructured {
            kind: self.kind,
            command: self.command.clone(),
            owner: self.owner.clone(),
            message: failure_text(error, label, &self.message),
            traceback: (!calls.is_empty()).then(|| calls.join("\n").into()),
        }
    }
}

/// Return the text of a failure: `source:line: message`.
///
/// The place is that of the innermost frame with a line. Luau puts one in front
/// of a text itself, for a fault of the script and for `error("text")`, which
/// can name the place of a caller, so a text that starts with a place in the
/// source of a frame stays as it is. A failure without a frame says which
/// `label` failed.
fn failure_text(error: &impl VmErrorInfo, label: &str, message: &str) -> String {
    let frames = error.frames();
    let place = frames
        .iter()
        .find_map(|frame| Some((frame.chunk_name(), frame.line?)));
    match place {
        Some(_)
            if frames
                .iter()
                .any(|frame| starts_in(message, frame.chunk_name())) =>
        {
            message.to_string()
        }
        Some((source, line)) => format!("{source}:{line}: {message}"),
        None => format!("{label} failed: {message}"),
    }
}

/// Return whether `text` starts with a place in `source`, such as
/// `init.luau:6:`.
fn starts_in(text: &str, source: &str) -> bool {
    let after = text
        .strip_prefix(source)
        .and_then(|rest| rest.strip_prefix(':'));
    after
        .and_then(|rest| rest.split_once(':'))
        .is_some_and(|(line, _)| line.parse::<u32>().is_ok())
}

/// Convert any VM error surface into a canopy error.
///
/// Timeouts win, then a structured canopy payload, then the caller's message.
/// `label` names what ran, for a failure that has no place in a script.
fn vm_error_to_canopy<E: VmErrorInfo>(
    error: &E,
    label: &str,
    timeout: Option<Duration>,
    message: impl FnOnce() -> String,
) -> error::Error {
    if let Some(timeout_error) = timeout_error(error.kind(), timeout) {
        return timeout_error;
    }
    if let Some(payload) = error.payload_ref::<CanopyErrorPayload>() {
        return payload.to_canopy_error(error, label);
    }
    CanopyErrorPayload::new(error::ScriptErrorKind::Canopy, message()).to_canopy_error(error, label)
}

/// Return the text of a value that a script threw.
///
/// A table shows its fields as script text, up to [`MAX_THROWN_WIDTH`]. A table
/// that is empty, or that holds a value without such a text, such as a
/// function, shows as `table`.
fn thrown_text(value: &ValueSnapshot) -> String {
    let has_fields = value.as_table().is_ok_and(|fields| !fields.is_empty());
    let fields = has_fields.then(|| marshaled_to_arg_value(value).ok());
    fields.flatten().map_or_else(
        || value.display_lua(),
        |fields| text::truncate_end(&arg_value_text(&fields), MAX_THROWN_WIDTH).into_owned(),
    )
}

/// Convert a caught script error into a canopy error.
pub(super) fn script_error_to_canopy<'s>(
    scope: &Scope<'s>,
    error: &ScriptError<'s>,
    label: &str,
    timeout: Option<Duration>,
) -> error::Error {
    vm_error_to_canopy(error, label, timeout, || {
        scope.marshal(error.value()).map_or_else(
            |_| error.value().display(scope),
            |value| thrown_text(&value),
        )
    })
}

/// Convert a fatal VM error into a canopy error.
pub(super) fn runtime_error_to_canopy(
    error: &RuntimeError,
    label: &str,
    timeout: Option<Duration>,
) -> error::Error {
    vm_error_to_canopy(error, label, timeout, || error.to_string())
}

/// Convert an async owned-entry execution error into a canopy error.
fn exec_error_to_canopy(error: &ExecError, label: &str, timeout: Option<Duration>) -> error::Error {
    match error {
        ExecError::Script(error) => marshaled_script_error_to_canopy(error, label, timeout),
        ExecError::Stopped(_) => script_timeout(timeout),
        ExecError::PanicPoison => error::Error::script(format!(
            "{label} failed: script VM is poisoned and refuses further work"
        )),
        ExecError::Entry { message } => error::Error::script(format!("{label} failed: {message}")),
        ExecError::Marshal { message } => error::Error::script(format!(
            "{label} failed: marshaling script result failed: {message}"
        )),
    }
}

/// Convert a retained-runtime state or execution failure into a canopy error.
pub(super) fn retained_runtime_error_to_canopy(
    error: &LifecycleError,
    label: &str,
    timeout: Option<Duration>,
) -> error::Error {
    match error {
        LifecycleError::Exec(error) => exec_error_to_canopy(error, label, timeout),
        LifecycleError::Runtime(error) => runtime_error_to_canopy(error, label, timeout),
        LifecycleError::StaleHandle { .. }
        | LifecycleError::InUse { .. }
        | LifecycleError::Load(_)
        | LifecycleError::PreparedLoad(_)
        | LifecycleError::BindEnvironment(_) => {
            error::Error::script(format!("{label} failed: {error}"))
        }
    }
}

/// Convert an async owned script error into a canopy error.
fn marshaled_script_error_to_canopy(
    error: &MarshaledScriptError,
    label: &str,
    timeout: Option<Duration>,
) -> error::Error {
    vm_error_to_canopy(error, label, timeout, || thrown_text(error.value()))
}

/// Build the cooperative-timeout error for a run that stopped early.
pub fn script_timeout(timeout: Option<Duration>) -> error::Error {
    let timeout_ms = timeout
        .map(|timeout| u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    error::Error::ScriptTimeout {
        timeout_ms,
        waited_at: None,
    }
}

/// Build the cooperative-timeout error for a cancelled or deadlined run.
fn timeout_error(kind: RuntimeErrorKind, timeout: Option<Duration>) -> Option<error::Error> {
    matches!(
        kind,
        RuntimeErrorKind::Cancelled | RuntimeErrorKind::Deadline
    )
    .then(|| script_timeout(timeout))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        commands::CommandError,
        core::{
            error::{NodeOperationError, NodeOperationKind},
            id::testing_node_id,
        },
    };

    #[test]
    fn every_error_reaches_luau_with_its_script_kind() {
        let node = testing_node_id();
        let cases = [
            (error::Error::ScriptCancelled, "script_cancelled"),
            (error::Error::ScriptBusy("busy".into()), "script_busy"),
            (script_timeout(None), "timeout"),
            (error::Error::NodeDetached(node), "node_detached"),
            (
                error::Error::NodeOperation(Box::new(NodeOperationError {
                    kind: NodeOperationKind::Access,
                    operation: "test",
                    node,
                    path: "/root".into(),
                    source: error::Error::NodeNotFound(node),
                })),
                "node_not_found",
            ),
            (
                error::Error::Command(CommandError::UnknownCommand { id: "x::y".into() }),
                "unknown_command",
            ),
            (error::Error::Internal("oops".into()), "internal"),
            (error::Error::ModalClosing, "canopy_error"),
        ];
        for (err, label) in cases {
            let payload = CanopyErrorPayload::from(&err);
            assert_eq!(payload.kind, err.script_kind(), "{err}");
            assert_eq!(payload.kind.label(), label, "{err}");
        }
    }

    #[test]
    fn a_text_starts_in_a_source_only_with_a_line_of_it() {
        for (text, starts) in [
            ("a.luau:6: boom", true),
            ("a.luau:6: b.luau:7: boom", true),
            ("a.luau: boom", false),
            ("a.luau:six: boom", false),
            ("b.luau:6: boom", false),
            ("a.luau:6", false),
        ] {
            assert_eq!(starts_in(text, "a.luau"), starts, "{text}");
        }
    }

    #[test]
    fn payloads_keep_command_and_owner_context() {
        let node = testing_node_id();
        let detached = CanopyErrorPayload::from(&error::Error::NodeDetached(node));
        assert_eq!(detached.owner, Some(format!("{node:?}")));
        let stale = CanopyErrorPayload::from(&error::Error::Command(CommandError::InvalidNode {
            id: node,
        }));
        assert_eq!(stale.owner, detached.owner);
        let missing = CanopyErrorPayload::from(&error::Error::Command(CommandError::NoTarget {
            id: "list::select".into(),
            owner: "list".into(),
        }));
        assert_eq!(missing.kind, error::ScriptErrorKind::NoTarget);
        assert_eq!(missing.command.as_deref(), Some("list::select"));
        assert_eq!(missing.owner.as_deref(), Some("list"));
    }
}
