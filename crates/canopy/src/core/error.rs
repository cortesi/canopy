use std::{error::Error as StdError, fmt, io, result::Result as StdResult};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    NodeId, commands::CommandError, geom, input::KeyDispatchDivergence,
    layout::LayoutValidationError,
};

/// Result type for canopy operations.
pub type Result<T> = StdResult<T, Error>;

/// A parse failure, with its source position when known.
#[derive(PartialEq, Eq, Debug, Clone)]
pub struct ParseError {
    /// Parse error message.
    pub message: String,
    /// One-based source line, when known.
    pub line: Option<usize>,
    /// One-based source column, when known.
    pub column: Option<usize>,
}

impl ParseError {
    /// Construct a parse error from a message.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            line: None,
            column: None,
        }
    }

    /// Construct a parse error with optional line and column information.
    pub fn with_position(
        message: impl Into<String>,
        line: Option<usize>,
        column: Option<usize>,
    ) -> Self {
        Self {
            message: message.into(),
            line,
            column,
        }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)?;
        match (self.line, self.column) {
            (Some(line), Some(column)) => write!(f, " (line {line}, column {column})"),
            (Some(line), None) => write!(f, " (line {line})"),
            (None, Some(column)) => write!(f, " (column {column})"),
            (None, None) => Ok(()),
        }
    }
}

impl StdError for ParseError {}

/// Phase in which a node-bound widget operation failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeOperationKind {
    /// Widget access or lifecycle callback.
    Access,
    /// Widget measurement or layout.
    Layout,
    /// Widget rendering.
    Render,
}

impl fmt::Display for NodeOperationKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Access => "widget access",
            Self::Layout => "layout",
            Self::Render => "render",
        })
    }
}

/// A widget operation that failed on a node.
///
/// The text holds that of the source, so the chain of causes goes on below the
/// source and names each cause once.
#[derive(Debug)]
pub struct NodeOperationError {
    /// Operation phase.
    pub kind: NodeOperationKind,
    /// Stable operation name.
    pub operation: &'static str,
    /// Node being operated on.
    pub node: NodeId,
    /// Node path at the time of failure.
    pub path: String,
    /// Original typed failure.
    pub source: Error,
}

impl fmt::Display for NodeOperationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            kind,
            operation,
            path,
            source,
            ..
        } = self;
        write!(f, "{kind} {operation} at {path}: {source}")
    }
}

impl StdError for NodeOperationError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.source.source()
    }
}

/// Define the structured script error categories and their protocol labels.
macro_rules! script_error_kinds {
    ($( $(#[$meta:meta])* $variant:ident => $label:literal ),* $(,)?) => {
        /// Stable category for a structured script or command failure.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
        pub enum ScriptErrorKind {
            $(
                $(#[$meta])*
                #[serde(rename = $label)]
                $variant,
            )*
        }

        impl ScriptErrorKind {
            /// Return the stable protocol label for this category.
            pub const fn label(self) -> &'static str {
                match self {
                    $( Self::$variant => $label, )*
                }
            }
        }
    };
}

script_error_kinds! {
    /// Cooperative execution timeout.
    Timeout => "timeout",
    /// Node lookup failed.
    NodeNotFound => "node_not_found",
    /// A node exists but is detached.
    NodeDetached => "node_detached",
    /// A value or widget type did not match.
    TypeMismatch => "type_mismatch",
    /// A requested value was not found.
    NotFound => "not_found",
    /// Invalid input or operation.
    Invalid => "invalid",
    /// Operation requires an unwound widget callback boundary.
    InvalidPhase => "invalid_phase",
    /// Unclassified Canopy failure.
    Canopy => "canopy_error",
    /// The runtime, its terminal, or its painting failed.
    Internal => "internal",
    /// Unknown command identifier.
    UnknownCommand => "unknown_command",
    /// Conflicting command definition.
    ConflictingCommand => "conflicting_command",
    /// Invalid command definition.
    InvalidCommand => "invalid_command",
    /// No command target was found.
    NoTarget => "no_target",
    /// An exact node does not own the command.
    WrongOwner => "wrong_owner",
    /// The widget type of the node registered no commands.
    UnregisteredType => "unregistered_type",
    /// The command is currently disabled.
    DisabledCommand => "command_disabled",
    /// A command node handle is stale.
    InvalidNode => "node_invalid",
    /// Positional argument count mismatch.
    ArityMismatch => "arity_mismatch",
    /// Required named argument is missing.
    MissingNamedArgument => "missing_named_arg",
    /// An unknown named argument was supplied.
    UnknownNamedArgument => "unknown_named_arg",
    /// Argument conversion failed.
    Conversion => "conversion",
    /// An injected value is missing.
    MissingInjected => "missing_injected",
    /// The routed target has the wrong widget type.
    TargetTypeMismatch => "target_type_mismatch",
    /// Command implementation returned an error.
    CommandExecution => "command_exec",
    /// Another top-level script evaluation is active.
    ScriptBusy => "script_busy",
    /// Script evaluation was explicitly cancelled.
    ScriptCancelled => "script_cancelled",
    /// Application code returned its own error.
    App => "app",
}

impl fmt::Display for ScriptErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Core error type.
#[derive(Error, Debug)]
pub enum Error {
    /// Evaluation explicitly cancelled by its caller.
    #[error("script evaluation cancelled")]
    ScriptCancelled,
    /// Another runtime turn or top-level script evaluation is active.
    #[error("script busy: {0}")]
    ScriptBusy(String),
    /// A render target exceeds its configured width limit.
    #[error("render target width {requested} exceeds limit {limit}")]
    RenderWidthLimit {
        /// Requested target width.
        requested: u32,
        /// Configured maximum width.
        limit: u32,
    },
    /// A render target exceeds its configured height limit.
    #[error("render target height {requested} exceeds limit {limit}")]
    RenderHeightLimit {
        /// Requested target height.
        requested: u32,
        /// Configured maximum height.
        limit: u32,
    },
    /// Render-target dimensions cannot be represented as a cell count.
    #[error("render target {width}x{height} cell count overflows usize")]
    RenderCellCountOverflow {
        /// Requested target width.
        width: u32,
        /// Requested target height.
        height: u32,
    },
    /// A render target exceeds its configured total-cell limit.
    #[error("render target cell count {requested} exceeds limit {limit}")]
    RenderCellLimit {
        /// Requested target cell count.
        requested: usize,
        /// Configured maximum cell count.
        limit: usize,
    },
    /// Render-target backing storage could not be reserved.
    #[error("could not allocate render target with {cells} cells")]
    RenderAllocation {
        /// Requested target cell count.
        cells: usize,
    },
    /// A single-cell drawing API received a character with an invalid width.
    #[error("single-cell drawing character {ch:?} has terminal width {width}")]
    InvalidCellCharacter {
        /// Rejected character.
        ch: char,
        /// Computed terminal width.
        width: usize,
    },
    /// Geometry failure.
    #[error(transparent)]
    Geometry(#[from] geom::Error),
    /// Invalid layout configuration.
    #[error(transparent)]
    InvalidLayout(#[from] LayoutValidationError),
    /// Terminal I/O failure. The text holds that of the I/O error, which is
    /// therefore no source of its own.
    #[error("terminal I/O failed: {0}")]
    TerminalIo(io::Error),
    /// Turn driver failure: a closed channel, a failed backend, or a runtime
    /// that could not start.
    #[error("driver: {0}")]
    Driver(String),
    /// Broken invariant of canopy or of a widget, which no input explains.
    ///
    /// It ends the run from every callback, also from a command, because the
    /// state that it reports is wrong. A failure that a user or a system can
    /// cause is [`Error::Invalid`], [`Error::NotFound`], or [`Error::app`].
    #[error("internal: {0}")]
    Internal(String),
    /// Re-entrant widget borrow attempt.
    #[error("re-entrant widget borrow")]
    ReentrantWidgetBorrow(NodeId),
    /// A removal or replacement reached a widget whose callback is running.
    #[error(
        "the widget is running a callback, so it cannot be removed or replaced now: \
         a handler ends its own subtree with Context::remove_after_dispatch, and \
         a widget notifies its host with Context::post"
    )]
    WidgetRunning(NodeId),
    /// A modal opened on the subtree or region of a modal whose close is
    /// queued. The close commits when the dispatch that queued it ends.
    #[error("the modal is closing: open it again after the dispatch that closes it")]
    ModalClosing,
    /// Node-bound widget operation failure with its original source.
    #[error(transparent)]
    NodeOperation(Box<NodeOperationError>),
    /// Refused input or operation. From a command, a handler, or a poll it is
    /// a notice that shows the message alone; see [`Error::is_notice`].
    #[error("invalid: {0}")]
    Invalid(String),
    /// The thing that the text names was not found, such as "fixture `x`". From
    /// a command, a handler, or a poll it is a notice; see
    /// [`Error::is_notice`].
    #[error("not found: {0}")]
    NotFound(String),
    /// A live node stores a different widget type than requested.
    #[error("node does not store {expected}")]
    NodeTypeMismatch {
        /// Node whose widget type was checked.
        node: NodeId,
        /// Requested widget type.
        expected: &'static str,
    },
    /// A query matched multiple nodes.
    #[error("multiple matches")]
    MultipleMatches,
    /// Duplicate child key under the same parent.
    #[error("duplicate child key: {0}")]
    DuplicateSlot(String),
    /// Duplicate child under the same parent.
    #[error("duplicate child under one parent")]
    DuplicateChild {
        /// Parent node.
        parent: NodeId,
        /// Child node.
        child: NodeId,
    },
    /// Child is already attached to a parent.
    #[error("node is already attached")]
    AlreadyAttached(NodeId),
    /// Attaching would create a parent/child cycle.
    #[error("attaching the node would create a cycle")]
    WouldCreateCycle {
        /// Parent node involved in the cycle.
        parent: NodeId,
        /// Child node involved in the cycle.
        child: NodeId,
    },
    /// Operation attempted before a mutable widget callback returned.
    #[error("{operation} is not allowed during a widget mutation callback")]
    InvalidPhase {
        /// Operation requiring an unwound callback boundary.
        operation: &'static str,
    },
    /// Structural mutation attempted while a failed edit is unwinding.
    #[error("tree edit {operation} is not allowed during rollback")]
    TreeEditDuringRollback {
        /// Requested tree operation.
        operation: &'static str,
    },
    /// Command dispatch failure.
    #[error(transparent)]
    Command(#[from] CommandError),
    /// A checked key dispatch diverged from its prospective analysis.
    #[error("checked key dispatch diverged from the analyzed route")]
    KeyDispatchDivergence(Box<KeyDispatchDivergence>),

    /// Parsing failure, or the errors that a check of a script found.
    #[error(transparent)]
    Parse(#[from] ParseError),

    /// Script execution failure with stable host category fields. Its text is
    /// the message, with the traceback on the next lines.
    #[error(
        "{message}{}",
        .traceback.as_ref().map(|calls| format!("\n{calls}")).unwrap_or_default()
    )]
    ScriptStructured {
        /// Stable script-visible category.
        kind: ScriptErrorKind,
        /// Command id when the error came from command dispatch.
        command: Option<String>,
        /// Owner name when the error came from node-target resolution.
        owner: Option<String>,
        /// What failed. The failure of a script that ran starts with its
        /// place, as `source:line: reason`.
        message: String,
        /// Calls that led to the failure of a script that ran, one on each
        /// line, the innermost first.
        traceback: Option<Box<str>>,
    },

    /// Script execution exceeded its cooperative timeout.
    #[error(
        "script evaluation exceeded {timeout_ms}ms{}",
        .waited_at.as_ref().map(|at| format!(", waiting at {at}")).unwrap_or_default()
    )]
    ScriptTimeout {
        /// Requested timeout in milliseconds.
        timeout_ms: u64,
        /// Call of `canopy.wait_for` that did not return, as `source:line`,
        /// with the calls that led to it. It is absent for a script that ran
        /// out of time while it ran.
        waited_at: Option<String>,
    },

    /// Node not found in the arena.
    #[error("node not found")]
    NodeNotFound(NodeId),
    /// Node exists but is not attached to the root tree.
    #[error("node is detached")]
    NodeDetached(NodeId),
    /// An application's own failure, returned unwrapped from app code.
    ///
    /// Commands, widget handlers, and polls return I/O and domain errors this
    /// way. It is a notice from each of them; see [`Error::is_notice`].
    #[error(transparent)]
    App(Box<dyn StdError + Send + Sync>),
}

impl Error {
    /// Wrap an application's own failure, as [`Self::App`].
    ///
    /// A caller converts a foreign error with `.map_err(Error::app)`.
    pub fn app(error: impl Into<Box<dyn StdError + Send + Sync>>) -> Self {
        Self::App(error.into())
    }

    /// Return the stable script-visible category of this error.
    ///
    /// Luau error payloads and automation reports both classify through this
    /// one mapping.
    pub fn script_kind(&self) -> ScriptErrorKind {
        match self {
            Self::ScriptCancelled => ScriptErrorKind::ScriptCancelled,
            Self::ScriptBusy(_) => ScriptErrorKind::ScriptBusy,
            Self::ScriptTimeout { .. } => ScriptErrorKind::Timeout,
            Self::ScriptStructured { kind, .. } => *kind,
            Self::Command(error) => error.script_kind(),
            Self::NodeOperation(failure) => failure.source.script_kind(),
            Self::NodeNotFound(_) => ScriptErrorKind::NodeNotFound,
            Self::NodeDetached(_) => ScriptErrorKind::NodeDetached,
            Self::NodeTypeMismatch { .. } => ScriptErrorKind::TypeMismatch,
            Self::NotFound(_) => ScriptErrorKind::NotFound,
            Self::Invalid(_) => ScriptErrorKind::Invalid,
            Self::InvalidPhase { .. } => ScriptErrorKind::InvalidPhase,
            Self::App(_) => ScriptErrorKind::App,
            Self::RenderWidthLimit { .. }
            | Self::RenderHeightLimit { .. }
            | Self::RenderCellCountOverflow { .. }
            | Self::RenderCellLimit { .. }
            | Self::RenderAllocation { .. }
            | Self::InvalidCellCharacter { .. }
            | Self::Geometry(_)
            | Self::TerminalIo(_)
            | Self::Driver(_)
            | Self::Internal(_) => ScriptErrorKind::Internal,
            Self::InvalidLayout(_)
            | Self::ReentrantWidgetBorrow(_)
            | Self::WidgetRunning(_)
            | Self::ModalClosing
            | Self::MultipleMatches
            | Self::DuplicateSlot(_)
            | Self::DuplicateChild { .. }
            | Self::AlreadyAttached(_)
            | Self::WouldCreateCycle { .. }
            | Self::TreeEditDuringRollback { .. }
            | Self::KeyDispatchDivergence(_)
            | Self::Parse(_) => ScriptErrorKind::Canopy,
        }
    }

    /// Return whether this failure is a notice, which the runtime reports
    /// while the application keeps running, rather than the end of the run.
    ///
    /// A refused request and an application's own failure are notices, and a
    /// broken invariant, a failure of the terminal, of layout, or of painting,
    /// a timeout, and a cancellation are fatal. A failure inside a command or
    /// a widget access takes the class of its source.
    ///
    /// The runtime asks this for the failure of an input binding, a widget
    /// handler, or a poll. A failure of a mount, a frame hook, layout, or
    /// render ends the run without this question, and a script call raises
    /// every failure as a script error.
    pub fn is_notice(&self) -> bool {
        match self {
            Self::App(_)
            | Self::Invalid(_)
            | Self::NotFound(_)
            | Self::Parse(_)
            | Self::NodeNotFound(_)
            | Self::NodeDetached(_)
            | Self::NodeTypeMismatch { .. }
            | Self::MultipleMatches
            | Self::DuplicateSlot(_)
            | Self::DuplicateChild { .. }
            | Self::AlreadyAttached(_)
            | Self::WouldCreateCycle { .. }
            | Self::InvalidPhase { .. }
            | Self::TreeEditDuringRollback { .. }
            | Self::ReentrantWidgetBorrow(_)
            | Self::WidgetRunning(_)
            | Self::ModalClosing
            // A callback gets this one only from a call that sets a layout.
            | Self::InvalidLayout(_) => true,
            Self::Command(error) => error.source_error().is_none_or(Self::is_notice),
            Self::NodeOperation(failure) => match failure.kind {
                NodeOperationKind::Access => failure.source.is_notice(),
                NodeOperationKind::Layout | NodeOperationKind::Render => false,
            },
            Self::ScriptStructured { kind, .. } => !matches!(
                kind,
                ScriptErrorKind::Timeout
                    | ScriptErrorKind::ScriptCancelled
                    | ScriptErrorKind::ScriptBusy
                    | ScriptErrorKind::Internal
            ),
            Self::Internal(_)
            | Self::Geometry(_)
            | Self::RenderWidthLimit { .. }
            | Self::RenderHeightLimit { .. }
            | Self::RenderCellCountOverflow { .. }
            | Self::RenderCellLimit { .. }
            | Self::RenderAllocation { .. }
            | Self::InvalidCellCharacter { .. }
            | Self::TerminalIo(_)
            | Self::Driver(_)
            | Self::KeyDispatchDivergence(_)
            | Self::ScriptCancelled
            | Self::ScriptBusy(_)
            | Self::ScriptTimeout { .. } => false,
        }
    }

    /// Return the message alone, as a notice shows it. A host that puts one
    /// error in the text of another uses this in place of the error's
    /// `Display`, which starts with a label such as `invalid:` or `internal:`.
    ///
    /// A refusal, a broken invariant, and an application's own failure read as
    /// they were written, without the label and without the command or the
    /// widget access that they passed through. The failure of a script reads
    /// without its traceback. [`Self::NotFound`] keeps its label, because its
    /// text only names a thing. Any other failure keeps its context, such as a
    /// failed layout or render, but for the label of a command's dispatch.
    pub fn message(&self) -> String {
        let mut error = self;
        // The failure below the last dispatch, which names its own context.
        let mut reported: &dyn fmt::Display = self;
        loop {
            match error {
                Self::Internal(message)
                | Self::Invalid(message)
                | Self::ScriptStructured { message, .. } => return message.clone(),
                Self::NotFound(_) => return error.to_string(),
                Self::App(source) => return source.to_string(),
                Self::Command(CommandError::Exec(source)) => {
                    reported = source;
                    match source.downcast_ref::<Self>() {
                        Some(source) => error = source,
                        None => return reported.to_string(),
                    }
                }
                Self::NodeOperation(failure) if failure.kind == NodeOperationKind::Access => {
                    error = &failure.source;
                }
                _ => return reported.to_string(),
            }
        }
    }

    /// Construct a structured script failure.
    pub(crate) fn script_structured(kind: ScriptErrorKind, message: impl Into<String>) -> Self {
        Self::ScriptStructured {
            kind,
            command: None,
            owner: None,
            message: message.into(),
            traceback: None,
        }
    }

    /// Attach an owner name to a structured script failure.
    pub(crate) fn with_owner(mut self, owner: impl Into<String>) -> Self {
        if let Self::ScriptStructured { owner: slot, .. } = &mut self {
            *slot = Some(owner.into());
        }
        self
    }

    /// Construct an unclassified structured script failure.
    pub(crate) fn script(message: impl Into<String>) -> Self {
        Self::script_structured(ScriptErrorKind::Canopy, message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{core::id::testing_node_id, input::KeyExpectation};

    /// Wrap `source` as the failure of a widget operation of `kind`.
    fn operation(kind: NodeOperationKind, source: Error) -> Error {
        Error::NodeOperation(Box::new(NodeOperationError {
            kind,
            operation: "test",
            node: testing_node_id(),
            path: "/root".into(),
            source,
        }))
    }

    /// Wrap `source` as the failure of a command's own code.
    fn command(source: Error) -> Error {
        Error::Command(CommandError::execution(source))
    }

    /// Return one error of each variant that takes its own class, with
    /// whether it is a notice.
    fn classified() -> Vec<(Error, bool)> {
        let node = testing_node_id();
        vec![
            (Error::app("disk full"), true),
            (Error::Invalid("bad".into()), true),
            (Error::NotFound("name".into()), true),
            (Error::Parse(ParseError::new("bad")), true),
            (Error::NodeNotFound(node), true),
            (Error::NodeDetached(node), true),
            (
                Error::NodeTypeMismatch {
                    node,
                    expected: "List",
                },
                true,
            ),
            (Error::MultipleMatches, true),
            (Error::DuplicateSlot("slot".into()), true),
            (
                Error::DuplicateChild {
                    parent: node,
                    child: node,
                },
                true,
            ),
            (Error::AlreadyAttached(node), true),
            (
                Error::WouldCreateCycle {
                    parent: node,
                    child: node,
                },
                true,
            ),
            (Error::InvalidPhase { operation: "test" }, true),
            (Error::TreeEditDuringRollback { operation: "test" }, true),
            (Error::ReentrantWidgetBorrow(node), true),
            (Error::WidgetRunning(node), true),
            (Error::ModalClosing, true),
            (
                Error::InvalidLayout(LayoutValidationError::MinExceedsMax {
                    axis: "width",
                    min: 2,
                    max: 1,
                }),
                true,
            ),
            (Error::script("raised"), true),
            (
                Error::script_structured(ScriptErrorKind::CommandExecution, "failed"),
                true,
            ),
            (
                Error::Command(CommandError::UnknownCommand { id: "x::y".into() }),
                true,
            ),
            (Error::Command(CommandError::TargetTypeMismatch), true),
            (Error::Internal("broken".into()), false),
            (
                Error::Geometry(geom::Error::CoordinateOutOfRange { x: -1, y: 0 }),
                false,
            ),
            (
                Error::RenderWidthLimit {
                    requested: 2,
                    limit: 1,
                },
                false,
            ),
            (
                Error::RenderHeightLimit {
                    requested: 2,
                    limit: 1,
                },
                false,
            ),
            (
                Error::RenderCellCountOverflow {
                    width: 1,
                    height: 1,
                },
                false,
            ),
            (
                Error::RenderCellLimit {
                    requested: 2,
                    limit: 1,
                },
                false,
            ),
            (Error::RenderAllocation { cells: 1 }, false),
            (Error::InvalidCellCharacter { ch: 'x', width: 2 }, false),
            (Error::TerminalIo(io::Error::other("gone")), false),
            (Error::Driver("closed".into()), false),
            (
                Error::KeyDispatchDivergence(Box::new(KeyDispatchDivergence {
                    expected: KeyExpectation::Unhandled,
                    analysis_step: None,
                    actual_accepts: None,
                    actual_binding: None,
                })),
                false,
            ),
            (
                Error::ScriptTimeout {
                    timeout_ms: 1,
                    waited_at: None,
                },
                false,
            ),
            (Error::ScriptCancelled, false),
            (Error::ScriptBusy("busy".into()), false),
            (
                Error::script_structured(ScriptErrorKind::Timeout, "late"),
                false,
            ),
            (
                Error::script_structured(ScriptErrorKind::ScriptCancelled, "stopped"),
                false,
            ),
            (
                Error::script_structured(ScriptErrorKind::ScriptBusy, "busy"),
                false,
            ),
            (
                Error::script_structured(ScriptErrorKind::Internal, "broken"),
                false,
            ),
        ]
    }

    #[test]
    fn a_refusal_is_a_notice_and_a_broken_runtime_is_fatal() {
        for (error, notice) in classified() {
            assert_eq!(error.is_notice(), notice, "{error:?}");
        }
        for (error, notice) in classified() {
            let error = command(error);
            assert_eq!(error.is_notice(), notice, "{error:?}");
        }
        for (error, notice) in classified() {
            let error = operation(NodeOperationKind::Access, error);
            assert_eq!(error.is_notice(), notice, "{error:?}");
        }
        for kind in [NodeOperationKind::Layout, NodeOperationKind::Render] {
            for (error, _) in classified() {
                let error = command(operation(kind, error));
                assert!(!error.is_notice(), "{error:?}");
            }
        }
        // The error of an application is its own failure in each place.
        let foreign = Error::Command(CommandError::execution(io::Error::other("gone")));
        assert!(foreign.is_notice(), "{foreign:?}");
    }

    #[test]
    fn a_broken_runtime_has_its_own_script_kind() {
        for error in [
            Error::Internal("broken".into()),
            Error::Geometry(geom::Error::CoordinateOutOfRange { x: -1, y: 0 }),
            Error::RenderAllocation { cells: 1 },
            Error::InvalidCellCharacter { ch: 'x', width: 2 },
            Error::TerminalIo(io::Error::other("gone")),
            Error::Driver("closed".into()),
        ] {
            assert_eq!(error.script_kind(), ScriptErrorKind::Internal, "{error:?}");
            let nested = operation(NodeOperationKind::Access, command(command(error)));
            assert_eq!(nested.script_kind(), ScriptErrorKind::Internal);
        }
        assert_eq!(ScriptErrorKind::Internal.label(), "internal");
        assert_eq!(
            command(Error::Invalid("bad".into())).script_kind(),
            ScriptErrorKind::CommandExecution
        );
        assert_eq!(Error::app("disk full").script_kind(), ScriptErrorKind::App);
        assert_eq!(Error::app("disk full").to_string(), "disk full");
    }

    #[test]
    fn a_message_has_no_label_and_no_way_that_it_came() {
        let cases = [
            (Error::Internal("broken".into()), "broken"),
            (Error::Invalid("bad".into()), "bad"),
            (Error::app("disk full"), "disk full"),
            // The text of this one names a thing, and the label says what is
            // wrong with it.
            (Error::NotFound("a dialog".into()), "not found: a dialog"),
            // Any other failure has only its label to say what it is.
            (Error::Driver("closed".into()), "driver: closed"),
        ];
        for (error, message) in cases {
            assert_eq!(error.message(), message);
            let nested = operation(NodeOperationKind::Access, command(command(error)));
            assert_eq!(nested.message(), message, "{nested}");
        }
    }

    #[test]
    fn a_message_keeps_the_context_of_a_failed_layout_or_render() {
        for kind in [NodeOperationKind::Layout, NodeOperationKind::Render] {
            let failed = || operation(kind, Error::Invalid("bad".into()));
            assert_eq!(failed().message(), failed().to_string());
            let nested = command(failed());
            assert_eq!(nested.message(), failed().to_string(), "{nested}");
        }
    }

    #[test]
    fn a_text_names_no_node_by_its_id() {
        let node = testing_node_id();
        let commands = [
            CommandError::InvalidNode { id: node },
            CommandError::WrongOwner {
                id: "list::select".into(),
                node,
                expected: "list".into(),
            },
            CommandError::UnregisteredType {
                id: "list::select".into(),
                node,
                owner: "list".into(),
            },
        ];
        let errors = classified().into_iter().map(|(error, _)| error);
        for error in errors.chain(commands.map(Error::Command)) {
            let error = operation(NodeOperationKind::Access, error);
            assert!(!error.to_string().contains("NodeId"), "{error}");
            // The typed error still has the node.
            assert!(format!("{error:?}").contains("NodeId"), "{error:?}");
        }
    }

    #[test]
    fn a_chain_of_causes_names_each_cause_once() {
        /// A failure of an application, over the failure that caused it.
        #[derive(Debug, Error)]
        #[error("the file was not saved")]
        struct Unsaved(#[source] io::Error);

        let unsaved = || Error::app(Unsaved(io::Error::other("disk full")));
        let saved = ["the file was not saved", "disk full"];
        let access = |source| operation(NodeOperationKind::Access, source);
        let accessed = access(unsaved()).to_string();
        for (error, expected) in [
            (unsaved(), saved.to_vec()),
            (command(unsaved()), saved.to_vec()),
            (command(command(unsaved())), saved.to_vec()),
            (access(unsaved()), vec![accessed.as_str(), "disk full"]),
            (
                access(command(unsaved())),
                vec![accessed.as_str(), "disk full"],
            ),
            (command(Error::Invalid("bad".into())), vec!["invalid: bad"]),
            (Error::Parse(ParseError::new("no key")), vec!["no key"]),
            (
                Error::TerminalIo(io::Error::other("gone")),
                vec!["terminal I/O failed: gone"],
            ),
        ] {
            let mut chain = vec![error.to_string()];
            let mut cause = error.source();
            while let Some(error) = cause {
                chain.push(error.to_string());
                cause = error.source();
            }
            assert_eq!(chain, expected, "{error:?}");
        }
        assert!(accessed.ends_with(": the file was not saved"), "{accessed}");
    }

    #[test]
    fn parse_error_preserves_source_position() {
        let error = ParseError::with_position("unexpected token", Some(3), Some(17));

        assert_eq!(error.message, "unexpected token");
        assert_eq!(error.line, Some(3));
        assert_eq!(error.column, Some(17));
        assert_eq!(error.to_string(), "unexpected token (line 3, column 17)");
    }
}
