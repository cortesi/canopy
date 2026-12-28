//! The records that the `canopy` table returns to scripts and takes from them.
//!
//! Each struct is one Luau type, whose declaration and fields its derive
//! writes, so the declared type and the values agree. A struct has the name of
//! its Luau type, which is often the name of the runtime type that it shows.
//! The runtime types carry their module here to tell the two apart.

use std::{result::Result as StdResult, time::Duration};

use ruau::{declaration::Type, vm::Scope};

use super::{ArgValue, Canopy, CoreViewContext, NodeId, Result, commands, error, inputmap};
use crate::{
    ScriptEnum, ScriptRecord,
    commands::{CommandError, CommandParamKind, CommandRequirement},
    desktop, geom,
    input::{self, BindingActionKind, BindingId, BindingPhase, InputSpec},
    layout::{CaptionPlacement, FrameMode, ScrollAxis},
    render::{MotionSettings, ScreenCapture, cursor},
    runtime::{self, NoticeLevel, NoticePost, NoticeSource},
    script::{self, ScriptShot},
    style::Color,
    tree::NodeIdentity,
};

/// Convert each item into the record that shows it.
fn list<'a, T: 'a, R: From<&'a T>>(items: impl IntoIterator<Item = &'a T>) -> Vec<R> {
    items.into_iter().map(R::from).collect()
}

/// A cell of the screen or of a canvas.
#[derive(ScriptRecord)]
pub(super) struct Point {
    /// Cells from the left edge.
    x: u32,
    /// Cells from the top edge.
    y: u32,
}

impl From<geom::Point> for Point {
    fn from(point: geom::Point) -> Self {
        Self {
            x: point.x,
            y: point.y,
        }
    }
}

/// A size in cells.
#[derive(ScriptRecord)]
pub(super) struct Size {
    /// Width in cells.
    w: u32,
    /// Height in cells.
    h: u32,
}

impl From<geom::Size> for Size {
    fn from(size: geom::Size) -> Self {
        Self {
            w: size.w,
            h: size.h,
        }
    }
}

/// A rectangle of cells.
#[derive(ScriptRecord)]
pub(super) struct Rect {
    /// Left edge in cells from the origin.
    x: i32,
    /// Top edge in cells from the origin.
    y: i32,
    /// Width in cells.
    w: u32,
    /// Height in cells.
    h: u32,
}

impl From<geom::RectI32> for Rect {
    fn from(rect: geom::RectI32) -> Self {
        Self {
            x: rect.tl.x,
            y: rect.tl.y,
            w: rect.w,
            h: rect.h,
        }
    }
}

impl From<geom::Rect> for Rect {
    fn from(rect: geom::Rect) -> Self {
        Self {
            x: i32::try_from(rect.tl.x).unwrap_or(i32::MAX),
            y: i32::try_from(rect.tl.y).unwrap_or(i32::MAX),
            w: rect.w,
            h: rect.h,
        }
    }
}

/// How a bound command finds its node.
#[derive(Clone, Copy, PartialEq, ScriptEnum)]
pub(super) enum CommandTargetKind {
    /// The nodes of the route.
    Route,
    /// One node, which must own the command.
    Exact,
    /// The subtree of one node, then its ancestors.
    From,
    /// The focus when the command runs.
    Focus,
}

/// Where a bound command looks for its node.
#[derive(ScriptRecord)]
pub(super) struct CommandTargetInfo {
    /// How the command finds its node. `route` searches from the node where
    /// the binding acts, `exact` takes `node` itself, `from` searches from
    /// `node`, and `focus` searches from the focus when the command runs.
    kind: CommandTargetKind,
    /// The named node, present when the kind is exact or from.
    node: Option<NodeId>,
}

impl From<Option<commands::CommandTarget>> for CommandTargetInfo {
    fn from(target: Option<commands::CommandTarget>) -> Self {
        let (kind, node) = match target {
            None => (CommandTargetKind::Route, None),
            Some(commands::CommandTarget::Exact(node)) => (CommandTargetKind::Exact, Some(node)),
            Some(commands::CommandTarget::From(node)) => (CommandTargetKind::From, Some(node)),
            Some(commands::CommandTarget::Focus) => (CommandTargetKind::Focus, None),
        };
        Self { kind, node }
    }
}

/// The command that a binding runs.
#[derive(ScriptRecord)]
pub(super) struct BoundCommand {
    /// Full name of the command, such as `list::select_by`.
    id: String,
    /// The bound arguments: an array of positional arguments, or a table of
    /// named ones.
    arguments: ArgValue,
    /// Where the command looks for its node.
    target: CommandTargetInfo,
}

impl From<&commands::CommandCall> for BoundCommand {
    fn from(call: &commands::CommandCall) -> Self {
        Self {
            id: call.id.0.to_string(),
            arguments: match &call.args {
                commands::CommandArgs::Positional(values) => ArgValue::Array(values.clone()),
                commands::CommandArgs::Named(fields) => ArgValue::Map(fields.clone()),
            },
            target: call.target.into(),
        }
    }
}

/// Whether a command can run now.
#[derive(Clone, Copy, PartialEq, ScriptEnum)]
pub(super) enum CommandStatus {
    /// It can run.
    Enabled,
    /// It cannot run.
    Disabled,
}

impl From<&commands::CommandStatus> for CommandStatus {
    fn from(status: &commands::CommandStatus) -> Self {
        match status {
            commands::CommandStatus::Enabled => Self::Enabled,
            commands::CommandStatus::Disabled(_) => Self::Disabled,
        }
    }
}

/// Return why a command cannot run now.
fn disabled_reason(status: &commands::CommandStatus) -> Option<String> {
    match status {
        commands::CommandStatus::Enabled => None,
        commands::CommandStatus::Disabled(reason) => Some(reason.clone()),
    }
}

// The default is a command that no widget type registers.
/// Whether a command has a node, may run on it, and has the input it needs.
///
/// The search for the node starts where the call would start it. For
/// `canopy.commands` that is its target, or the script origin without one. For
/// a binding it is the target that the bound call names, or else the node of
/// the focus route at which the binding wins.
#[derive(Default, ScriptRecord)]
pub(super) struct CommandStatusInfo {
    /// True when a node takes the command.
    available: bool,
    /// The node that takes the command.
    target: Option<NodeId>,
    /// Whether the target node lets the command run now. Absent without a
    /// target.
    status: Option<CommandStatus>,
    /// Why the command cannot run now, present when the status is disabled.
    disabled_reason: Option<String>,
    /// Input that the command needs and that no current event provides.
    missing_requirements: Vec<CommandRequirement>,
}

impl From<&commands::CommandAvailability> for CommandStatusInfo {
    fn from(availability: &commands::CommandAvailability) -> Self {
        let target = availability.resolution.map(|found| found.target());
        let status = availability.status.as_ref();
        Self {
            available: target.is_some(),
            target,
            status: status.map(Into::into),
            disabled_reason: status.and_then(disabled_reason),
            missing_requirements: availability.missing_requirements.clone(),
        }
    }
}

/// One parameter of a command.
#[derive(ScriptRecord)]
pub(super) struct CommandParamInfo {
    /// Parameter name.
    name: String,
    /// Whether the parameter is injected or user-supplied.
    kind: CommandParamKind,
    /// Injected context kind. Optional parameters do not require its presence.
    requirement: Option<CommandRequirement>,
    /// Rust type name from command metadata.
    rust_type: String,
    /// Luau type rendered for this parameter.
    luau_type: String,
    /// Documentation of the parameter.
    doc: Option<String>,
    /// True when the caller may omit the parameter.
    optional: bool,
}

impl From<&commands::CommandParamSpec> for CommandParamInfo {
    fn from(param: &commands::CommandParamSpec) -> Self {
        Self {
            name: param.name.to_string(),
            kind: param.kind,
            requirement: param.requirement.and_then(|requirement| requirement()),
            rust_type: param.ty.rust.to_string(),
            luau_type: param.ty.luau_ty().render(),
            doc: param.ty.doc.map(str::to_string),
            optional: param.optional,
        }
    }
}

/// One registered command, and whether it can run now.
#[derive(ScriptRecord)]
pub(super) struct CommandInfo {
    /// Command name relative to its owner table.
    name: String,
    /// Widget owner name.
    owner: String,
    /// Name that its author gave the command for a person, if any. The command
    /// palette offers a command that no key runs only with a label.
    label: Option<String>,
    /// Heading that a list of commands puts the command under.
    group: String,
    /// Documentation of the command.
    doc: Option<String>,
    /// Parameter metadata in declaration order.
    params: Vec<CommandParamInfo>,
    /// Luau return type rendered for this command.
    ret: String,
    /// Documentation of the returned value.
    ret_doc: Option<String>,
    /// Whether the command can run now.
    availability: CommandStatusInfo,
}

impl From<&commands::CommandAvailability> for CommandInfo {
    fn from(availability: &commands::CommandAvailability) -> Self {
        let spec = availability.spec;
        let (ret, ret_doc) = match spec.ret {
            commands::CommandReturnSpec::Unit => ("()".to_string(), None),
            commands::CommandReturnSpec::Value(ty) => (ty.luau_ty().render(), ty.doc),
        };
        Self {
            name: spec.name.to_string(),
            owner: spec.owner.to_string(),
            label: spec.label.map(str::to_string),
            group: spec.group.to_string(),
            doc: spec.doc.map(str::to_string),
            params: list(spec.params),
            ret,
            ret_doc: ret_doc.map(str::to_string),
            availability: availability.into(),
        }
    }
}

/// The tier in which a binding resolves.
#[derive(Clone, Copy, PartialEq, ScriptEnum)]
pub(super) enum BindingTier {
    /// Framework bindings, which only a modal admits.
    Framework,
    /// Application bindings of every mode.
    Global,
    /// Application bindings of one mode.
    Mode,
    /// Application bindings outside every mode.
    Default,
}

impl From<&input::BindingTier> for BindingTier {
    fn from(tier: &input::BindingTier) -> Self {
        match tier {
            input::BindingTier::Framework(_) => Self::Framework,
            input::BindingTier::Global => Self::Global,
            input::BindingTier::Mode(_) => Self::Mode,
            input::BindingTier::Default => Self::Default,
        }
    }
}

/// The input that a binding takes.
#[derive(Clone, Copy, PartialEq, ScriptEnum)]
pub(super) enum InputType {
    /// A key.
    Key,
    /// A mouse input.
    Mouse,
}

impl From<&InputSpec> for InputType {
    fn from(spec: &InputSpec) -> Self {
        match spec {
            InputSpec::Key(_) => Self::Key,
            InputSpec::Mouse(_) => Self::Mouse,
        }
    }
}

/// One registered binding.
#[derive(ScriptRecord)]
pub(super) struct BindingInfo {
    /// Stable numeric binding identifier.
    id: u64,
    /// Normalized key or mouse spec string.
    input: String,
    /// Kind of input that `input` names.
    input_type: InputType,
    /// Resolution tier, in resolution order: framework, global, mode, then
    /// default.
    tier: BindingTier,
    /// Framework group, when the tier is framework.
    group: Option<String>,
    /// Named mode, when the tier is mode.
    mode: Option<String>,
    /// Path filter string used when matching the focused path.
    path: String,
    /// Phase relative to widget input handling. An intent is before_widget.
    phase: BindingPhase,
    /// The bound command, present when the action is a command.
    command: Option<BoundCommand>,
    /// Required user-facing description.
    description: String,
    /// Whether shortcut help displays this binding. Routing is unaffected.
    show_in_help: bool,
    /// Diagnostic source for application bindings.
    source: Option<String>,
    /// Kind of action the binding runs. `menu` opens a menu.
    action: BindingActionKind,
    /// Intent name, present when the action is an intent.
    intent: Option<String>,
    /// Mode the binding opens, present when the action is a menu.
    menu: Option<String>,
}

impl From<&inputmap::BindingRecord> for BindingInfo {
    fn from(binding: &inputmap::BindingRecord) -> Self {
        let action = &binding.action;
        Self {
            id: binding.id.as_u64(),
            input: binding.input.to_string(),
            input_type: (&binding.input).into(),
            tier: (&binding.tier).into(),
            group: binding
                .tier
                .framework_group()
                .map(|group| group.to_string()),
            mode: binding.tier.mode().map(str::to_string),
            path: binding.path_filter().to_string(),
            phase: binding.phase,
            command: match action {
                input::BindingAction::Command(call) => Some(call.into()),
                _ => None,
            },
            description: binding.description.clone(),
            show_in_help: binding.show_in_help,
            source: binding.source.clone(),
            action: BindingActionKind::of(action),
            intent: action.intent().map(|intent| intent.to_string()),
            menu: match action {
                input::BindingAction::Menu(mode) => Some(mode.clone()),
                _ => None,
            },
        }
    }
}

/// One binding that is effective in a context.
#[derive(ScriptRecord)]
pub(super) struct AvailableBinding {
    /// Stable numeric binding identifier.
    id: u64,
    /// Normalized key spec, or mouse spec in mouse_bindings.
    input: String,
    /// The bound command, present when the action is a command.
    command: Option<BoundCommand>,
    /// Whether the bound command can run now, present when `command` is.
    availability: Option<CommandStatusInfo>,
    /// Required user-facing description.
    description: String,
    /// Whether shortcut help displays this binding. Discovery still includes
    /// it.
    show_in_help: bool,
    /// Resolution tier, in resolution order: framework, global, mode, then
    /// default.
    tier: BindingTier,
    /// Framework group, when the tier is framework.
    group: Option<String>,
    /// Named mode, when the tier is mode.
    mode: Option<String>,
    /// Path filter string used when matching the focused path.
    path: String,
    /// Route path at which this binding wins.
    route_path: String,
    /// Kind of action the binding runs. `menu` opens a menu.
    action: BindingActionKind,
    /// Intent name, present when the action is an intent.
    intent: Option<String>,
    /// Menu name, present when the action opens a menu.
    menu: Option<String>,
    /// Phase relative to widget input handling. An intent is before_widget.
    phase: BindingPhase,
    /// Diagnostic source when available.
    source: Option<String>,
}

impl<I: ToString> From<&input::AvailableBinding<I>> for AvailableBinding {
    fn from(binding: &input::AvailableBinding<I>) -> Self {
        let command = binding.command.as_ref();
        Self {
            id: binding.id.as_u64(),
            input: binding.input.to_string(),
            command: command.map(|command| (&command.call).into()),
            availability: command.map(|command| {
                command
                    .availability
                    .as_ref()
                    .map_or_else(CommandStatusInfo::default, Into::into)
            }),
            description: binding.description.clone(),
            show_in_help: binding.show_in_help,
            tier: (&binding.tier).into(),
            group: binding
                .tier
                .framework_group()
                .map(|group| group.to_string()),
            mode: binding.tier.mode().map(str::to_string),
            path: binding.path_filter.clone(),
            route_path: binding.route_path.to_string(),
            action: binding.action,
            intent: binding.intent.map(|intent| intent.to_string()),
            menu: binding.menu.clone(),
            phase: binding.phase,
            source: binding.source.clone(),
        }
    }
}

/// The effective bindings of one focus context.
#[derive(ScriptRecord)]
pub(super) struct BindingSnapshot {
    /// Node that the context focuses.
    focus: NodeId,
    /// Path from root to focus.
    focus_path: String,
    /// Active modes in resolution order.
    active_modes: Vec<String>,
    /// Open menu, which takes the next key. It is absent while a framework
    /// modal suspends it.
    menu: Option<String>,
    /// First framework group the open modal admits. It is absent without a
    /// modal, and in a modal that admits no group, which takes only the
    /// bindings of the application. So `nil` does not say that no modal is
    /// open.
    framework_group: Option<String>,
    /// Effective key bindings, each with a route to the node where it acts.
    bindings: Vec<AvailableBinding>,
    /// Effective mouse bindings for the context, routed from the requested node
    /// rather than from the pointer.
    mouse_bindings: Vec<AvailableBinding>,
}

impl From<&input::BindingSnapshot> for BindingSnapshot {
    fn from(snapshot: &input::BindingSnapshot) -> Self {
        Self {
            focus: snapshot.focus,
            focus_path: snapshot.focus_path.to_string(),
            active_modes: snapshot.active_modes.clone(),
            menu: snapshot.menu.clone(),
            framework_group: snapshot.framework_group.map(|group| group.to_string()),
            bindings: list(&snapshot.bindings),
            mouse_bindings: list(&snapshot.mouse_bindings),
        }
    }
}

/// What acts on a key.
#[derive(Clone, Copy, PartialEq, ScriptEnum)]
pub(super) enum KeyOutcome {
    /// A binding on the route runs.
    Binding,
    /// A binding of the open menu runs.
    Menu,
    /// A widget consumes the key.
    Widget,
    /// The open menu closes, because it does not bind the key.
    MenuDismiss,
    /// Nothing handles the key.
    Unhandled,
}

/// What a checked key must do.
#[derive(ScriptRecord)]
pub(super) struct KeyExpectation {
    /// What must act on the key.
    kind: KeyOutcome,
    /// The widget that consumes the key. Required when kind is widget, and an
    /// error with another kind.
    node: Option<NodeId>,
    /// The binding that runs. Required when kind is binding or menu, and an
    /// error with another kind.
    binding: Option<u64>,
}

impl KeyExpectation {
    /// Return the expectation. Fail for a record without the field that its
    /// kind takes, and for one with a field that it does not.
    pub(super) fn read(&self) -> StdResult<input::KeyExpectation, CommandError> {
        use input::KeyExpectation as Expected;

        let binding = self.binding.map(BindingId::from_u64);
        let takes = match (self.kind, self.node, binding) {
            (KeyOutcome::Widget, Some(node), None) => return Ok(Expected::Widget(node)),
            (KeyOutcome::Binding, None, Some(id)) => return Ok(Expected::Binding(id)),
            (KeyOutcome::Menu, None, Some(id)) => return Ok(Expected::Menu(id)),
            (KeyOutcome::MenuDismiss, None, None) => return Ok(Expected::MenuDismiss),
            (KeyOutcome::Unhandled, None, None) => return Ok(Expected::Unhandled),
            (KeyOutcome::Widget, ..) => "`node` and no other field",
            (KeyOutcome::Binding | KeyOutcome::Menu, ..) => "`binding` and no other field",
            (KeyOutcome::MenuDismiss | KeyOutcome::Unhandled, ..) => "no other field",
        };
        Err(CommandError::conversion(format!(
            "the kind `{}` takes {takes}",
            self.kind.name()
        )))
    }
}

/// The binding that one step of a key route selects.
#[derive(ScriptRecord)]
pub(super) struct StepBinding {
    /// Stable numeric binding identifier.
    id: u64,
    /// Kind of action the binding runs. `menu` opens a menu.
    action: BindingActionKind,
    /// Phase relative to widget input handling. An intent is before_widget.
    phase: BindingPhase,
}

impl From<&input::StepBinding> for StepBinding {
    fn from(binding: &input::StepBinding) -> Self {
        Self {
            id: binding.id.as_u64(),
            action: binding.kind,
            phase: binding.phase,
        }
    }
}

/// One node that a key route examines.
#[derive(ScriptRecord)]
pub(super) struct KeyRouteStep {
    /// Examined node.
    node: NodeId,
    /// Route path of the node.
    path: String,
    /// Binding selected at this node, when one exists.
    binding: Option<StepBinding>,
    /// Whether the node's widget accepts the key.
    accepts: bool,
}

impl From<&input::KeyRouteStep> for KeyRouteStep {
    fn from(step: &input::KeyRouteStep) -> Self {
        Self {
            node: step.node,
            path: step.path.to_string(),
            binding: step.binding.as_ref().map(Into::into),
            accepts: step.accepts,
        }
    }
}

/// What would act first on a key.
#[derive(ScriptRecord)]
pub(super) struct KeyRouteOutcome {
    /// What acts on the key.
    kind: KeyOutcome,
    /// Winning binding, when kind is binding or menu.
    binding: Option<u64>,
    /// Node where the binding acts, or the consuming widget.
    node: Option<NodeId>,
    /// Route path of node.
    path: Option<String>,
    /// Kind of action the winning binding runs. `menu` opens a menu.
    action: Option<BindingActionKind>,
    /// Phase of the winning binding.
    phase: Option<BindingPhase>,
}

impl From<&input::RouteOutcome> for KeyRouteOutcome {
    fn from(outcome: &input::RouteOutcome) -> Self {
        let (kind, place) = match outcome {
            input::RouteOutcome::Binding(winner) => {
                (KeyOutcome::Binding, Some((winner.node, &winner.path)))
            }
            input::RouteOutcome::Menu(winner) => {
                (KeyOutcome::Menu, Some((winner.node, &winner.path)))
            }
            input::RouteOutcome::Widget { node, path } => (KeyOutcome::Widget, Some((*node, path))),
            input::RouteOutcome::MenuDismiss => (KeyOutcome::MenuDismiss, None),
            input::RouteOutcome::Unhandled => (KeyOutcome::Unhandled, None),
        };
        let winner = outcome.winner();
        Self {
            kind,
            binding: winner.map(|winner| winner.binding.as_u64()),
            node: place.map(|(node, _)| node),
            path: place.map(|(_, path)| path.to_string()),
            action: winner.map(|winner| winner.kind),
            phase: winner.map(|winner| winner.phase),
        }
    }
}

/// Where one key would go.
#[derive(ScriptRecord)]
pub(super) struct KeyRouteExplanation {
    /// Normalized key spec.
    key: String,
    /// Node the route starts from.
    focus: NodeId,
    /// Path from root to focus.
    focus_path: String,
    /// Examined nodes from the focus to the root, up to the outcome.
    steps: Vec<KeyRouteStep>,
    /// What would act first.
    outcome: KeyRouteOutcome,
}

impl From<&input::KeyRouteExplanation> for KeyRouteExplanation {
    fn from(explanation: &input::KeyRouteExplanation) -> Self {
        Self {
            key: explanation.key.to_string(),
            focus: explanation.focus,
            focus_path: explanation.focus_path.to_string(),
            steps: list(&explanation.steps),
            outcome: (&explanation.outcome).into(),
        }
    }
}

/// How a cursor changes over time.
#[derive(Clone, Copy, PartialEq, ScriptEnum)]
pub(super) enum CursorMotion {
    /// It always shows.
    Steady,
    /// It shows and hides.
    Blink,
    /// It fades out and back.
    Pulse,
}

impl From<cursor::CursorMotion> for CursorMotion {
    fn from(motion: cursor::CursorMotion) -> Self {
        match motion {
            cursor::CursorMotion::Steady => Self::Steady,
            cursor::CursorMotion::Blink { .. } => Self::Blink,
            cursor::CursorMotion::Pulse { .. } => Self::Pulse,
        }
    }
}

impl CursorMotion {
    /// Return the motion with the times of its default.
    fn timed(self) -> cursor::CursorMotion {
        match self {
            Self::Steady => cursor::CursorMotion::Steady,
            Self::Blink => cursor::CursorMotion::BLINK,
            Self::Pulse => cursor::CursorMotion::PULSE,
        }
    }
}

/// The look of a cursor role. `set_cursor_look` replaces the parts that are
/// set, and `cursor_look` returns a look with every part set.
#[derive(ScriptRecord)]
pub(super) struct CursorLook {
    /// Shape of the cursor.
    shape: Option<cursor::CursorShape>,
    /// Cursor color as #rrggbb.
    color: Option<String>,
    /// How the cursor changes over time.
    motion: Option<CursorMotion>,
}

impl From<cursor::CursorLook> for CursorLook {
    fn from(look: cursor::CursorLook) -> Self {
        Self {
            shape: Some(look.shape),
            color: Some(look.color.to_hex()),
            motion: Some(look.motion.into()),
        }
    }
}

impl CursorLook {
    /// Return the parts to replace. Fail for a color that is not `#rrggbb`.
    pub(super) fn patch(&self) -> StdResult<cursor::CursorLookPatch, CommandError> {
        let color = self.color.as_ref().map(|text| {
            Color::from_hex(text).ok_or_else(|| {
                CommandError::conversion(format!("a color is #rrggbb, got `{text}`")).at("color")
            })
        });
        Ok(cursor::CursorLookPatch {
            shape: self.shape,
            color: color.transpose()?,
            motion: self.motion.map(CursorMotion::timed),
        })
    }
}

/// One cursor that the frame painted.
#[derive(ScriptRecord)]
pub(super) struct CursorInfo {
    /// Node that declared the cursor.
    node: NodeId,
    /// Screen column of the cursor.
    x: u32,
    /// Screen row of the cursor.
    y: u32,
    /// Cursor role, such as cursor/vi/insert.
    role: String,
    /// Shape of the cursor.
    shape: cursor::CursorShape,
    /// Painted cursor color as #rrggbb.
    color: String,
    /// How the cursor changes over time.
    motion: CursorMotion,
    /// True for the cursor of the deepest focused node that declared one.
    primary: bool,
}

impl From<&cursor::CursorSnapshot> for CursorInfo {
    fn from(cursor: &cursor::CursorSnapshot) -> Self {
        Self {
            node: cursor.node,
            x: cursor.location.x,
            y: cursor.location.y,
            role: cursor.role.clone(),
            shape: cursor.look.shape,
            color: cursor.look.color.to_hex(),
            motion: cursor.look.motion.into(),
            primary: cursor.primary,
        }
    }
}

/// The motion settings. `set_motion` replaces the settings that are set, and
/// `motion` returns every setting.
#[derive(ScriptRecord)]
pub(super) struct MotionOptions {
    /// Whether cells move. False keeps every cell at rest.
    enabled: Option<bool>,
    /// Most samples a second of continuous motion, at least 1.
    max_fps: Option<f64>,
    /// Milliseconds without input after which repeating motion rests.
    idle_ms: Option<f64>,
    /// Milliseconds without input after which the cursor stops blinking.
    blink_ms: Option<f64>,
}

impl From<MotionSettings> for MotionOptions {
    fn from(settings: MotionSettings) -> Self {
        let ms = |time: Duration| time.as_nanos() as f64 / 1e6;
        Self {
            enabled: Some(settings.enabled),
            max_fps: Some(settings.max_fps.max(1).into()),
            idle_ms: Some(ms(settings.idle_pause)),
            blink_ms: Some(ms(settings.blink_pause)),
        }
    }
}

impl MotionOptions {
    /// Return `settings` with the given settings replaced. Fail for a rate
    /// under one sample a second, and for a negative time.
    pub(super) fn replace(
        &self,
        mut settings: MotionSettings,
    ) -> StdResult<MotionSettings, CommandError> {
        if let Some(enabled) = self.enabled {
            settings.enabled = enabled;
        }
        if let Some(rate) = self.max_fps {
            if rate < 1.0 {
                let message = format!("a rate is at least 1 sample a second, got {rate}");
                return Err(CommandError::conversion(message).at("max_fps"));
            }
            settings.max_fps = rate.min(f64::from(u32::MAX)) as u32;
        }
        if let Some(ms) = self.idle_ms {
            settings.idle_pause = time(ms, 1000.0).map_err(|error| error.at("idle_ms"))?;
        }
        if let Some(ms) = self.blink_ms {
            settings.blink_pause = time(ms, 1000.0).map_err(|error| error.at("blink_ms"))?;
        }
        Ok(settings)
    }
}

/// Read a time in a unit of which `units` make a second. A time too long for a
/// duration becomes the longest one.
fn time(value: f64, units: f64) -> StdResult<Duration, CommandError> {
    if value < 0.0 {
        let message = format!("a time is 0 or more, got {value}");
        return Err(CommandError::conversion(message));
    }
    Ok(Duration::try_from_secs_f64(value / units).unwrap_or(Duration::MAX))
}

/// One entry of the notice log.
#[derive(ScriptRecord)]
pub(super) struct Notice {
    /// Identity of this log entry.
    id: u64,
    /// Human-readable message.
    message: String,
    /// How the notice reads; a worse level shows longer as a toast.
    level: NoticeLevel,
    /// How many posts this entry holds: 1 for a notice posted once.
    repeats: u32,
    /// Whether the notice shows now, as a toast in its time.
    live: bool,
    /// Stable failure category of a caught failure, as script error payloads
    /// report it.
    kind: Option<String>,
    /// Where a caught failure arose: a binding, a widget handler, or a poll.
    source: Option<NoticeSource>,
    /// Node the binding, handler, or poll of a caught failure ran on, when
    /// known.
    node: Option<NodeId>,
}

/// Return the retained notices, oldest first.
pub(super) fn notices(canopy: &Canopy) -> Vec<Notice> {
    let log = canopy.notice_log();
    let now = canopy.core.clock.now();
    log.entries()
        .iter()
        .map(|notice| Notice {
            id: notice.id.get(),
            message: notice.message.clone(),
            level: notice.level,
            repeats: notice.repeats,
            live: log.is_live(notice, now),
            kind: notice
                .failure
                .map(|failure| failure.kind.label().to_string()),
            source: notice.failure.map(|failure| failure.source),
            node: notice.failure.and_then(|failure| failure.node),
        })
        .collect()
}

/// How `canopy.notify` shows a notice.
#[derive(Default, ScriptRecord)]
pub(super) struct NotifyOptions {
    /// How the notice reads and shows. Defaults to info.
    level: Option<NoticeLevel>,
    /// Seconds a toast shows. Without one, the level sets it: two for info,
    /// four for a warning, and six for an error.
    duration: Option<f64>,
}

impl NotifyOptions {
    /// Return the notice that shows `message`. Fail for a negative duration.
    pub(super) fn post(&self, message: String) -> StdResult<NoticePost, CommandError> {
        let post = NoticePost::new(self.level.unwrap_or(NoticeLevel::Info), message);
        Ok(match self.duration {
            Some(seconds) => {
                post.with_duration(time(seconds, 1.0).map_err(|error| error.at("duration"))?)
            }
            None => post,
        })
    }
}

/// What `canopy.shot` records with a capture.
#[derive(Default, ScriptRecord)]
pub(super) struct ShotOptions {
    /// Title. The `id` serves without one.
    title: Option<String>,
    /// What the shot shows.
    caption: Option<String>,
}

impl ShotOptions {
    /// Return the shot `id` of `capture`.
    pub(super) fn shot(self, id: String, capture: ScreenCapture) -> ScriptShot {
        ScriptShot {
            id,
            title: self.title,
            caption: self.caption,
            capture,
        }
    }
}

/// The copies and URLs that no desktop took.
#[derive(ScriptRecord)]
pub(super) struct DesktopLog {
    /// Copies, oldest first. Images appear as `image WxH` and files as `file`.
    copied: Vec<String>,
    /// Each opened URL, oldest first.
    opened: Vec<String>,
}

impl From<&desktop::DesktopLog> for DesktopLog {
    fn from(log: &desktop::DesktopLog) -> Self {
        let copied = log.copied.iter().map(|clip| match clip {
            desktop::Clip::Text(text) => text.clone(),
            desktop::Clip::File(_) => "file".to_owned(),
            desktop::Clip::Image { width, height, .. } => format!("image {width}x{height}"),
        });
        Self {
            copied: copied.collect(),
            opened: log.opened.clone(),
        }
    }
}

/// One assertion of a script.
#[derive(ScriptRecord)]
pub(super) struct ScriptAssertionInfo {
    /// Whether the assertion passed.
    passed: bool,
    /// Message of the assertion.
    message: String,
}

impl From<&script::ScriptAssertion> for ScriptAssertionInfo {
    fn from(assertion: &script::ScriptAssertion) -> Self {
        Self {
            passed: assertion.passed,
            message: assertion.message.clone(),
        }
    }
}

/// One script evaluation.
#[derive(ScriptRecord)]
pub(super) struct ScriptJournalEntry {
    /// Monotonic journal id.
    id: u64,
    /// Script origin such as eval, config, or startup.
    origin: String,
    /// Evaluated source text.
    source: String,
    /// True when evaluation completed successfully.
    ok: bool,
    /// Error message when evaluation failed.
    error: Option<String>,
    /// Lines that the script logged.
    logs: Vec<String>,
    /// Assertions of the script.
    assertions: Vec<ScriptAssertionInfo>,
    /// Wall-clock duration in milliseconds.
    duration_ms: u64,
}

impl From<&script::ScriptJournalEntry> for ScriptJournalEntry {
    fn from(entry: &script::ScriptJournalEntry) -> Self {
        Self {
            id: entry.id,
            origin: entry.origin.to_string(),
            source: entry.source.clone(),
            ok: entry.ok,
            error: entry.error.clone(),
            logs: entry.logs.clone(),
            assertions: list(&entry.assertions),
            duration_ms: entry.duration_ms,
        }
    }
}

/// Whether a widget can activate now.
#[derive(ScriptRecord)]
pub(super) struct SemanticActionStatus {
    /// Whether the activation command can run now.
    kind: CommandStatus,
    /// Why it cannot run now, present when the kind is disabled.
    reason: Option<String>,
}

impl From<&commands::CommandStatus> for SemanticActionStatus {
    fn from(status: &commands::CommandStatus) -> Self {
        Self {
            kind: status.into(),
            reason: disabled_reason(status),
        }
    }
}

/// One pane. All rectangles start at the owning widget's outer origin.
#[derive(ScriptRecord)]
pub(super) struct FrameInfo {
    /// Effective layout after local fallback.
    mode: FrameMode,
    /// Placement after fitting the title to the available sides and height.
    caption_placement: CaptionPlacement,
    /// Frame including its sides and padding.
    outer: Rect,
    /// Body inside the reservations and padding.
    content: Rect,
    /// Header band, empty when absent.
    header: Rect,
    /// Footer band, empty when absent.
    footer: Rect,
    /// Cells that support the vertical track, empty when absent.
    vertical: Rect,
    /// Cells that support the horizontal track, empty when absent.
    horizontal: Rect,
    /// Node inside this frame, if any.
    target: Option<NodeId>,
    /// Full header title before fitting.
    header_start: String,
    /// Full label at the end of the header.
    header_end: String,
    /// Full footer title before fitting.
    footer_start: String,
    /// Full label at the end of the footer.
    footer_end: String,
}

impl From<&runtime::FrameInfo> for FrameInfo {
    fn from(frame: &runtime::FrameInfo) -> Self {
        let layout = frame.layout;
        Self {
            mode: layout.mode,
            caption_placement: layout.caption_placement,
            outer: layout.outer.into(),
            content: layout.content.into(),
            header: layout.header.into(),
            footer: layout.footer.into(),
            vertical: layout.vertical.into(),
            horizontal: layout.horizontal.into(),
            target: frame.target,
            header_start: frame.header_start.clone(),
            header_end: frame.header_end.clone(),
            footer_start: frame.footer_start.clone(),
            footer_end: frame.footer_end.clone(),
        }
    }
}

/// What a widget reports about itself.
#[derive(ScriptRecord)]
pub(super) struct WidgetSemantics {
    /// Application role of the widget.
    role: Option<String>,
    /// Human-readable label.
    label: Option<String>,
    /// Exposed value.
    value: Option<String>,
    /// Whether the widget is selected, when that applies.
    selected: Option<bool>,
    /// Items under the selection cursor of a collection, each by its
    /// application key, or by its index from 0 if the items have no keys.
    selected_keys: Vec<ArgValue>,
    /// Application keys that a collection has checked, in display order. The
    /// choice of a selector counts as checked.
    checked_keys: Vec<ArgValue>,
    /// Frames in pane order with full captions.
    frames: Vec<FrameInfo>,
    /// Whether the widget can activate now, when it has an activation command.
    activation_status: Option<SemanticActionStatus>,
}

impl From<&runtime::WidgetSemantics> for WidgetSemantics {
    fn from(semantics: &runtime::WidgetSemantics) -> Self {
        Self {
            role: semantics.role.clone(),
            label: semantics.label.clone(),
            value: semantics.value.clone(),
            selected: semantics.selected,
            selected_keys: semantics.selected_keys.clone(),
            checked_keys: semantics.checked_keys.clone(),
            frames: list(&semantics.frames),
            activation_status: semantics.activation_status.as_ref().map(Into::into),
        }
    }
}

/// One visible part of a scrollbar, in screen coordinates.
#[derive(ScriptRecord)]
pub(super) struct ScrollTrack {
    /// Node whose canvas scrolls.
    target: NodeId,
    /// Direction of scrolling.
    axis: ScrollAxis,
    /// Column of a vertical edge or row of a horizontal edge.
    edge: u32,
    /// Full-cell hit area in glyph and gutter layouts.
    gutter: Option<Rect>,
    /// First cell along the axis of the full track.
    start: u32,
    /// Number of cells on the full track.
    len: u32,
    /// First exposed half cell from the top or left of the screen.
    exposed_start: u32,
    /// Exclusive end of the exposed interval in half cells.
    exposed_end: u32,
    /// First thumb cell from the top or left of the screen.
    thumb_start: u32,
    /// Number of cells in the thumb.
    thumb_len: u32,
    /// Steps per cell along the track. Glyph tracks use one.
    thumb_pitch: u32,
    /// Unoccupied steps at the start of the thumb's first cell.
    thumb_lead: u32,
    /// Unoccupied steps at the end of the thumb's last cell.
    thumb_trail: u32,
    /// Whether only the thumb takes a press.
    thumb_only: bool,
}

impl From<&input::mouse::ScrollTrack> for ScrollTrack {
    fn from(track: &input::mouse::ScrollTrack) -> Self {
        Self {
            target: track.target,
            axis: track.axis,
            edge: track.edge,
            gutter: track.gutter.map(Into::into),
            start: track.start,
            len: track.len,
            exposed_start: track.exposed_start,
            exposed_end: track.exposed_end,
            thumb_start: track.thumb_start,
            thumb_len: track.thumb_len,
            thumb_pitch: track.thumb_pitch,
            thumb_lead: track.thumb_lead,
            thumb_trail: track.thumb_trail,
            thumb_only: track.thumb_only,
        }
    }
}

/// One node of a published frame.
#[derive(ScriptRecord)]
pub(super) struct NodeSnapshot {
    /// Handle of the node, which can have left the tree since.
    id: NodeId,
    /// Parent node, or nil at the root and for detached nodes.
    parent: Option<NodeId>,
    /// Direct child nodes in tree order.
    children: Vec<NodeId>,
    /// Node name, which is its segment in paths.
    name: String,
    /// Application key and explicit arena scope, if registered.
    identity: Option<NodeIdentity>,
    /// True when the root tree contains the node.
    attached: bool,
    /// True when the node is attached, and neither it nor an ancestor is hidden
    /// or collapsed.
    displayed: bool,
    /// True when a part of the node is in the viewport and in the content of
    /// each ancestor.
    intersects_viewport: bool,
    /// Outer rectangle on screen, or nil when the node is not displayed.
    rect: Option<Rect>,
    /// Inner content rectangle after padding, or nil when the node is not
    /// displayed.
    content_rect: Option<Rect>,
    /// Viewport origin within the canvas, or nil when the node is not
    /// displayed.
    scroll: Option<Point>,
    /// Total scrollable canvas size, or nil when the node is not displayed.
    canvas: Option<Size>,
    /// True when the node owned focus.
    focused: bool,
    /// Scrollbars owned by this node, split where other nodes cover them.
    tracks: Vec<ScrollTrack>,
    /// What the widget reports about itself.
    semantics: WidgetSemantics,
}

impl From<&runtime::NodeSnapshot> for NodeSnapshot {
    fn from(node: &runtime::NodeSnapshot) -> Self {
        Self {
            id: node.id,
            parent: node.parent,
            children: node.children.clone(),
            name: node.name.to_string(),
            identity: node.identity.clone(),
            attached: node.attached,
            displayed: node.displayed,
            intersects_viewport: node.intersects_viewport,
            rect: node.view.map(|view| view.outer.into()),
            content_rect: node.view.map(|view| view.content.into()),
            scroll: node.view.map(|view| view.scroll.into()),
            canvas: node.view.map(|view| view.canvas.into()),
            focused: node.focused,
            tracks: list(&node.tracks),
            semantics: (&node.semantics).into(),
        }
    }
}

/// One cell of a published frame.
#[derive(ScriptRecord)]
pub(super) struct ScreenCell {
    /// Screen column of the cell.
    x: u32,
    /// Screen row of the cell.
    y: u32,
    /// Rendered grapheme text for this cell.
    text: String,
    /// Resolved foreground color as #rrggbb.
    fg: String,
    /// Resolved background color as #rrggbb.
    bg: String,
    /// Resolved text attributes such as bold or underline.
    attrs: Vec<String>,
    /// True when this cell continues a wide grapheme.
    continuation: bool,
}

/// The same serialized runs as in a screen capture. The border protocol
/// carries tagged color values, declared by `register_capture`.
struct BorderRuns(ArgValue);

impl commands::CommandType for BorderRuns {
    fn luau_ty() -> Type {
        Type::named("BorderRun").array()
    }
}

impl commands::ToArgValue for BorderRuns {
    fn to_arg_value(self) -> ArgValue {
        self.0
    }
}

impl commands::FromArgValue for BorderRuns {
    fn from_arg_value(value: &ArgValue) -> StdResult<Self, CommandError> {
        let runs = Vec::<ArgValue>::from_arg_value(value)?;
        Ok(Self(ArgValue::Array(runs)))
    }
}

/// The last published frame.
#[derive(ScriptRecord)]
pub(super) struct FrameSnapshot {
    /// Number of the frame, which grows with each frame.
    frame_id: u64,
    /// Frame layout used to paint this publication.
    frame_mode: FrameMode,
    /// Screen size in cells.
    size: Size,
    /// Node that owned focus.
    focus: Option<NodeId>,
    /// Every live node, the detached ones included.
    nodes: Vec<NodeSnapshot>,
    /// Resolved decorations in screen coordinates, separate from the text.
    borders: BorderRuns,
    /// The cells of each row, top to bottom.
    cells: Vec<Vec<ScreenCell>>,
    /// Cursors the frame painted, the primary cursor first.
    cursors: Vec<CursorInfo>,
}

impl TryFrom<&runtime::FrameSnapshot> for FrameSnapshot {
    type Error = error::Error;

    fn try_from(frame: &runtime::FrameSnapshot) -> Result<Self> {
        let size = frame.size();
        let cell = |x, y| {
            let cell = frame.buffer.get(geom::Point { x, y })?;
            Some(ScreenCell {
                x,
                y,
                text: cell.rendered_text(),
                fg: cell.style.fg.to_hex(),
                bg: cell.style.bg.to_hex(),
                attrs: cell.style.attrs.named().map(str::to_string).collect(),
                continuation: cell.continuation,
            })
        };
        Ok(Self {
            frame_id: frame.frame_id.0,
            frame_mode: frame.frame_mode,
            size: size.into(),
            focus: frame.focus,
            nodes: list(&frame.nodes),
            borders: BorderRuns(commands::serde_to_arg_value(frame.buffer.borders())?),
            cells: (0..size.h)
                .map(|y| (0..size.w).filter_map(|x| cell(x, y)).collect())
                .collect(),
            cursors: list(&frame.cursors),
        })
    }
}

/// Summary information for a node in the widget tree.
#[derive(ScriptRecord)]
pub(super) struct NodeInfo {
    /// Stable node handle for use in other API calls.
    id: NodeId,
    /// Node name, which is its segment in paths.
    name: String,
    /// Application key and explicit arena scope, if registered.
    identity: Option<NodeIdentity>,
    /// True when this node currently owns focus.
    focused: bool,
    /// True when this node lies on the path to the focused node.
    on_focus_path: bool,
    /// True when the node's hidden flag is set.
    hidden: bool,
    /// Parent node, or nil at the root and for detached nodes.
    parent: Option<NodeId>,
    /// Direct child nodes in tree order.
    children: Vec<NodeId>,
    /// Outer rectangle on screen, or nil for zero-sized nodes.
    rect: Option<Rect>,
    /// Inner content rectangle after padding, or nil when zero-sized.
    content_rect: Option<Rect>,
    /// Total scrollable canvas size in content coordinates.
    canvas: Size,
    /// Current viewport origin within the canvas.
    scroll: Point,
    /// True when the widget reports that it can accept focus.
    accept_focus: bool,
}

/// Return the record of a live node.
pub(super) fn node_info(canopy: &Canopy, id: NodeId) -> Result<NodeInfo> {
    let core = &canopy.core;
    let node = core.nodes.get(id).ok_or(error::Error::NodeNotFound(id))?;
    let visible = |rect: geom::RectI32| (rect.w > 0 && rect.h > 0).then(|| Rect::from(rect));
    Ok(NodeInfo {
        id,
        name: node.name.to_string(),
        identity: node.identity.clone(),
        focused: core.focus == Some(id),
        on_focus_path: CoreViewContext::new(core, core.root).is_on_focus_path(id),
        hidden: node.hidden,
        parent: node.parent,
        children: node.children.clone(),
        rect: visible(node.view.outer),
        content_rect: visible(node.view.content),
        canvas: node.canvas.into(),
        scroll: node.scroll.into(),
        accept_focus: core.accepts_focus(id),
    })
}

/// Label for a script-declared callback: the caller's script line when the
/// declaration site is known, so binding introspection points at the source.
pub(super) fn script_callback_label(scope: &Scope<'_>) -> String {
    match scope.caller_location(0) {
        Some(location) => format!("script:{}", location.line),
        None => "script".to_string(),
    }
}
