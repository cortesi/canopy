#[cfg(test)]
use std::mem;
use std::{cmp::Ordering, collections::HashSet, fmt, hash::Hash};

use crate::{
    NodeId,
    commands::CommandCall,
    core::world::modal::ModalBindings,
    error::{Error, Result},
    input::{key::Key, mouse::Mouse},
    path::{Path, PathFilter, PathMatch},
    script::LuauFunctionId,
};

mod intent;
mod table;
pub use intent::{Intent, IntentCatalog, IntentName, IntentSpec, NavIntent};
pub use table::KeyTable;

/// Default mode name.
const DEFAULT_MODE: &str = "";

/// Path of a global binding that names none. It is anchored at both ends and
/// matches every route, whatever the root widget is called.
const GLOBAL_PATH: &str = "/**/";

/// Reject an empty mode name, which would name the default mode.
fn check_mode_name(mode: &str) -> Result<()> {
    if mode.is_empty() {
        return Err(Error::Invalid(
            "a mode must have a name; the default mode has none".to_string(),
        ));
    }
    Ok(())
}

/// Monotonic identifier for a binding, which also gives the order in which
/// bindings were made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BindingId(u64);

impl BindingId {
    /// Return the numeric binding identifier.
    pub fn as_u64(self) -> u64 {
        self.0
    }

    /// Reconstruct a binding identifier from its numeric form.
    pub fn from_u64(id: u64) -> Self {
        Self(id)
    }
}

/// Stable name for one framework-owned binding group.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FrameworkBindingGroup(&'static str);

impl FrameworkBindingGroup {
    /// Construct a framework binding group.
    pub const fn new(name: &'static str) -> Self {
        Self(name)
    }

    /// Return the diagnostic group name.
    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

impl fmt::Display for FrameworkBindingGroup {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

/// Resolution tier for one binding.
///
/// Variant order is resolution order: the framework group an open modal
/// admits, then the global tier, then active modes newest first, then the
/// default tier. Only framework-tier records belong to the framework; every
/// other tier holds application bindings that script APIs can change.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum BindingTier {
    /// Framework-owned bindings that only a modal admits.
    Framework(FrameworkBindingGroup),
    /// Highest-priority application tier, which every modal admits.
    Global,
    /// Named application mode.
    Mode(String),
    /// Default application tier.
    Default,
}

impl BindingTier {
    /// Return the named mode, if this is a mode tier.
    pub fn mode(&self) -> Option<&str> {
        match self {
            Self::Mode(mode) => Some(mode),
            Self::Framework(_) | Self::Global | Self::Default => None,
        }
    }

    /// Return the framework group, if this is the framework tier.
    pub fn framework_group(&self) -> Option<FrameworkBindingGroup> {
        match self {
            Self::Framework(group) => Some(*group),
            Self::Global | Self::Mode(_) | Self::Default => None,
        }
    }

    /// Return whether this tier holds framework-owned bindings.
    pub fn is_framework(&self) -> bool {
        matches!(self, Self::Framework(_))
    }

    /// Return a stable scripting and diagnostic label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Framework(_) => "framework",
            Self::Global => "global",
            Self::Mode(_) => "mode",
            Self::Default => "default",
        }
    }
}

/// Options shared by native and scripted application bindings.
#[derive(Clone, Debug)]
pub struct BindingOptions {
    /// Optional validated path selector. Omission matches the current route,
    /// and every route for a global binding.
    pub path: Option<PathFilter>,
    /// Resolution tier. Scripts install application tiers only; the
    /// framework tier is registered during setup.
    pub tier: BindingTier,
    /// Required user-facing description.
    pub description: String,
    /// Whether shortcut help displays the binding. Routing is unaffected.
    pub show_in_help: bool,
    /// Optional diagnostic source.
    pub source: Option<String>,
    /// Phase that sets when the binding runs relative to the widget.
    ///
    /// `None` means the phase was omitted at registration. Commands and
    /// callbacks then default to `after_widget`. An intent always runs
    /// before the widget, so an explicit `after_widget` on one is an error.
    pub phase: Option<BindingPhase>,
}

impl BindingOptions {
    /// Options for a binding in `tier`, shown in help, with no path, phase,
    /// or source.
    pub fn new(tier: BindingTier, description: impl Into<String>) -> Self {
        Self {
            path: None,
            tier,
            description: description.into(),
            show_in_help: true,
            source: None,
            phase: None,
        }
    }

    /// Match only routes that `path` selects.
    #[must_use]
    pub fn with_path(mut self, path: PathFilter) -> Self {
        self.path = Some(path);
        self
    }

    /// Run in `phase` relative to the widget.
    #[must_use]
    pub fn with_phase(mut self, phase: BindingPhase) -> Self {
        self.phase = Some(phase);
        self
    }

    /// Leave the binding out of shortcut help. Routing is unaffected.
    #[must_use]
    pub fn hidden(mut self) -> Self {
        self.show_in_help = false;
        self
    }

    /// Return the text of the path filter that the binding takes, which is
    /// [`GLOBAL_PATH`] for a global binding without a path.
    pub(crate) fn path_filter(&self) -> &str {
        match &self.path {
            Some(path) => path.as_str(),
            None if self.tier == BindingTier::Global => GLOBAL_PATH,
            None => "",
        }
    }
}

/// Action executed by a binding.
#[derive(Clone, Debug, PartialEq)]
pub enum BindingAction {
    /// Stored Luau callback.
    Script(LuauFunctionId),
    /// Rust command call.
    Command(CommandCall),
    /// Operation the route offers to widgets on the way up.
    Intent(Intent),
    /// Open a menu: push the named mode as a transient mode, which waits for
    /// one key. A binding that opens a menu leads to another choice rather
    /// than acting, so help marks it apart from the bindings that act.
    Menu(String),
}

impl From<CommandCall> for BindingAction {
    fn from(call: CommandCall) -> Self {
        Self::Command(call)
    }
}

impl From<Intent> for BindingAction {
    fn from(intent: Intent) -> Self {
        Self::Intent(intent)
    }
}

impl From<NavIntent> for BindingAction {
    fn from(nav: NavIntent) -> Self {
        Self::Intent(nav.into())
    }
}

/// Class of target a binding record owns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingActionKind {
    /// Stored Luau callback.
    Script,
    /// Rust command call.
    Command,
    /// Operation offered to widgets on the route.
    Intent,
    /// Transient mode that waits for one key.
    Menu,
}

impl BindingActionKind {
    /// Return the kind of one binding target.
    #[must_use]
    pub(crate) fn of(target: &BindingAction) -> Self {
        match target {
            BindingAction::Script(_) => Self::Script,
            BindingAction::Command(_) => Self::Command,
            BindingAction::Intent(_) => Self::Intent,
            BindingAction::Menu(_) => Self::Menu,
        }
    }

    /// Return a stable target-kind label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Script => "script",
            Self::Command => "command",
            Self::Intent => "intent",
            Self::Menu => "menu",
        }
    }
}

impl BindingAction {
    /// Return a stable target-kind label.
    pub fn label(&self) -> &'static str {
        BindingActionKind::of(self).label()
    }

    /// Return the intent, when this action is one.
    #[must_use]
    pub fn intent(&self) -> Option<Intent> {
        match self {
            Self::Intent(intent) => Some(*intent),
            Self::Script(_) | Self::Command(_) | Self::Menu(_) => None,
        }
    }
}

/// One complete binding record used by routing and introspection.
#[derive(Clone, Debug)]
pub struct BindingRecord {
    /// Stable binding identifier.
    pub id: BindingId,
    /// Normalized input selector.
    pub input: InputSpec,
    /// Resolution tier.
    pub tier: BindingTier,
    /// Required user-facing description.
    pub description: String,
    /// Whether shortcut help displays the binding. Routing is unaffected.
    pub show_in_help: bool,
    /// Optional diagnostic source.
    pub source: Option<String>,
    /// Phase that sets when the binding runs relative to the widget. A widget
    /// action is always `BeforeWidget`: the route offers it before the node's
    /// raw key handler.
    pub phase: BindingPhase,
    /// What the binding runs.
    pub action: BindingAction,
    /// Compiled path matcher and its original filter.
    path_matcher: PathFilter,
}

impl BindingRecord {
    /// Copy the parts of this record that routing needs to act on it.
    pub(crate) fn resolved(&self) -> ResolvedBinding {
        let target = match &self.action {
            BindingAction::Intent(intent) => {
                return ResolvedBinding::Offer {
                    id: self.id,
                    intent: *intent,
                };
            }
            BindingAction::Script(function) => RunTarget::Script(*function),
            BindingAction::Command(call) => RunTarget::Command(call.clone()),
            BindingAction::Menu(mode) => RunTarget::Menu(mode.clone()),
        };
        ResolvedBinding::Run(RunBinding {
            id: self.id,
            phase: self.phase,
            description: self.description.clone(),
            target,
        })
    }

    /// Return the original path filter.
    pub fn path_filter(&self) -> &str {
        self.path_matcher.as_str()
    }

    /// Return the path match for one route path.
    pub(crate) fn path_match(&self, path: &Path) -> Option<PathMatch> {
        self.path_matcher.check_match(path)
    }
}

/// Binding phase relative to widget input handling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BindingPhase {
    /// Execute before the focused widget.
    BeforeWidget,
    /// Execute only after the widget ignores the input.
    #[default]
    AfterWidget,
}

impl BindingPhase {
    /// Return a stable scripting and diagnostic label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::BeforeWidget => "before_widget",
            Self::AfterWidget => "after_widget",
        }
    }

    /// Parse a scripting label into a binding phase.
    pub fn from_label(value: &str) -> Option<Self> {
        match value {
            "before_widget" => Some(Self::BeforeWidget),
            "after_widget" => Some(Self::AfterWidget),
            _ => None,
        }
    }
}

/// Owned copy of a winning binding, kept while routing acts on it.
///
/// Resolution borrows records. Routing copies the winner here, because acting
/// on it can change the registry. The route offers an intent to the
/// node's widget, and runs a command or callback, so each carries only what
/// that needs.
#[derive(Clone, Debug)]
pub enum ResolvedBinding {
    /// An intent the route offers before the node's raw key handler.
    Offer {
        /// Binding identifier.
        id: BindingId,
        /// Offered intent.
        intent: Intent,
    },
    /// A command or callback that runs at its phase.
    Run(RunBinding),
}

/// A resolved command or callback binding.
#[derive(Clone, Debug)]
pub struct RunBinding {
    /// Binding identifier.
    pub id: BindingId,
    /// Routing phase.
    pub phase: BindingPhase,
    /// User-facing description.
    pub description: String,
    /// What the binding runs.
    pub target: RunTarget,
}

/// What a running binding executes.
#[derive(Clone, Debug)]
pub enum RunTarget {
    /// Stored Luau callback.
    Script(LuauFunctionId),
    /// Rust command call.
    Command(CommandCall),
    /// Transient mode to push.
    Menu(String),
}

/// Why the registry admits, blocks, or shadows one record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistryStatus {
    /// The record is the effective winner.
    Effective,
    /// No record has this identifier.
    Missing,
    /// The active framework group does not admit this record.
    BlockedByFrameworkGroup(FrameworkBindingGroup),
    /// The open modal, which has no framework group, does not admit this
    /// record.
    BlockedByModal,
    /// The record's framework group is not active.
    InactiveFrameworkGroup(FrameworkBindingGroup),
    /// The record's named mode is not active.
    InactiveMode(String),
    /// A transient mode ends resolution before this record.
    BlockedByTransient(String),
    /// The record's path never matches the route.
    PathMismatch,
    /// No route path admits the record in the active tiers.
    NotEligible,
    /// An earlier route node shadows the record.
    ShadowedAtEarlierRoute {
        /// Binding that wins earlier on the route.
        winner: BindingId,
    },
    /// A higher-priority tier shadows the record.
    ShadowedByTier {
        /// Binding that wins in the higher tier.
        winner: BindingId,
    },
    /// A more specific path shadows the record.
    ShadowedByMoreSpecificPath {
        /// Binding that wins through path specificity.
        winner: BindingId,
    },
    /// A later insertion shadows the record.
    ShadowedByInsertion {
        /// Binding that wins through insertion order.
        winner: BindingId,
    },
}

impl RegistryStatus {
    /// Return the stable human diagnostic label.
    pub(crate) fn label(&self) -> String {
        match self {
            Self::Effective => "effective".to_string(),
            Self::Missing => "missing".to_string(),
            Self::BlockedByFrameworkGroup(group) => format!("blocked by framework group {group}"),
            Self::BlockedByModal => "blocked by the open modal".to_string(),
            Self::InactiveFrameworkGroup(group) => format!("inactive framework group {group}"),
            Self::InactiveMode(mode) => format!("inactive mode {mode}"),
            Self::BlockedByTransient(mode) => format!("blocked by transient mode {mode}"),
            Self::PathMismatch => "path does not match route".to_string(),
            Self::NotEligible => "not eligible in the active tiers".to_string(),
            Self::ShadowedAtEarlierRoute { .. } => "shadowed at an earlier route node".to_string(),
            Self::ShadowedByTier { .. } => "shadowed by a higher-priority tier".to_string(),
            Self::ShadowedByMoreSpecificPath { .. } => {
                "shadowed by a more specific path".to_string()
            }
            Self::ShadowedByInsertion { .. } => "shadowed by later insertion".to_string(),
        }
    }
}

/// Bindings that a change applies to, by tier and path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BindingSelector {
    /// Tier to match. `None` matches the bindings outside every mode, which
    /// are in the global and the default tier.
    pub tier: Option<BindingTier>,
    /// Exact text of the path filter to match. `None` matches every path.
    pub path: Option<String>,
}

impl BindingSelector {
    /// Return whether the selector matches `record`.
    pub fn matches(&self, record: &BindingRecord) -> bool {
        let tier = match &self.tier {
            Some(tier) => record.tier == *tier,
            None => matches!(record.tier, BindingTier::Global | BindingTier::Default),
        };
        tier && self
            .path
            .as_deref()
            .is_none_or(|path| record.path_filter() == path)
    }
}

/// Input event used for bindings.
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub enum InputSpec {
    /// Mouse input.
    Mouse(Mouse),
    /// Keyboard input.
    Key(Key),
}

impl InputSpec {
    /// Normalize key variants for matching.
    #[must_use]
    pub fn normalize(self) -> Self {
        match self {
            Self::Mouse(mouse) => Self::Mouse(mouse),
            Self::Key(key) => Self::Key(key.normalize()),
        }
    }
}

impl From<Key> for InputSpec {
    fn from(key: Key) -> Self {
        Self::Key(key)
    }
}

impl From<char> for InputSpec {
    fn from(key: char) -> Self {
        Self::Key(key.into())
    }
}

impl From<Mouse> for InputSpec {
    fn from(mouse: Mouse) -> Self {
        Self::Mouse(mouse)
    }
}

impl fmt::Display for InputSpec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Key(key) => write!(formatter, "{key}"),
            Self::Mouse(mouse) => write!(formatter, "{mouse}"),
        }
    }
}

/// The active application modes, and the menu that waits for one key.
///
/// The menu is always the newest entry, above every mode.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModeStack {
    /// Active modes in push order.
    modes: Vec<String>,
    /// Menu that waits for its key.
    menu: Option<String>,
}

impl ModeStack {
    /// Return the menu that waits for its key.
    fn menu(&self) -> Option<&str> {
        self.menu.as_deref()
    }

    /// Return whether `name` names an active mode, not counting the menu.
    fn has_mode(&self, name: &str) -> bool {
        self.modes.iter().any(|mode| mode == name)
    }

    /// Return whether `name` names an active mode or the menu.
    fn contains(&self, name: &str) -> bool {
        self.menu() == Some(name) || self.has_mode(name)
    }

    /// Return the newest entry: the menu, or else the newest mode.
    fn newest(&self) -> Option<&str> {
        self.menu()
            .or_else(|| self.modes.last().map(String::as_str))
    }

    /// Return the entries in resolution order, newest first.
    fn resolution_order(&self) -> impl Iterator<Item = &str> {
        self.menu()
            .into_iter()
            .chain(self.modes.iter().rev().map(String::as_str))
    }

    /// Make `modes`, oldest first, the active modes. The menu stays newer.
    /// Return whether the stack changed.
    fn set_modes(&mut self, modes: Vec<String>) -> bool {
        if self.modes == modes {
            return false;
        }
        self.modes = modes;
        true
    }

    /// Open `menu`, replacing any menu that waits.
    fn open_menu(&mut self, menu: &str) {
        self.menu = Some(menu.to_string());
    }

    /// Close the waiting menu. Return whether one waited.
    fn close_menu(&mut self) -> bool {
        self.menu.take().is_some()
    }

    /// Remove every mode and the menu.
    fn clear(&mut self) {
        self.modes.clear();
        self.menu = None;
    }
}

/// What holds a keymap mode: the root, which holds a mode everywhere, or a
/// node, which holds it while it is on the focus path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeHolder {
    /// The root, for a script and for the root's own context.
    Root,
    /// A node below the root.
    Node(NodeId),
}

/// One held mode and the holders that hold it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ModeHold {
    /// The mode.
    mode: String,
    /// Its holders, in the order they entered it.
    holders: Vec<ModeHolder>,
}

/// Application-owned state restored after a failed startup script.
#[derive(Clone, Debug)]
pub struct ApplicationBindingSnapshot {
    /// Application records captured at the start of an attempt.
    records: Vec<BindingRecord>,
    /// Application mode stack captured at the start of an attempt.
    mode_stack: ModeStack,
    /// Held modes captured at the start of an attempt.
    holds: Vec<ModeHold>,
}

/// Registry for application bindings, framework controls, and active modes.
#[derive(Clone, Debug)]
pub struct InputMap {
    /// Flat application and framework binding records.
    records: Vec<BindingRecord>,
    /// Bindable intents the application registered.
    intents: IntentCatalog,
    /// Active application modes and the waiting menu. The modes are the
    /// held modes that have a live holder.
    mode_stack: ModeStack,
    /// Held modes, oldest first.
    holds: Vec<ModeHold>,
    /// The focus path, root first, which decides the live holders.
    focus_path: Vec<NodeId>,
    /// Number of mode stack updates, so observers can tell when to resync.
    mode_generation: u64,
    /// Number of binding record updates, so observers can tell when to resync.
    binding_generation: u64,
    /// Admission imposed by the active modal.
    modal_bindings: Option<ModalBindings>,
    /// Path enclosing the top modal's owner, which a scoped modal reads to
    /// keep out bindings scoped to a region around the owner.
    modal_enclosing: Option<Path>,
    /// Next binding identifier.
    next_id: u64,
}

impl Default for InputMap {
    fn default() -> Self {
        Self::new()
    }
}

impl InputMap {
    /// Construct an empty binding registry.
    pub fn new() -> Self {
        Self {
            records: Vec::new(),
            intents: IntentCatalog::default(),
            mode_stack: ModeStack::default(),
            holds: Vec::new(),
            focus_path: Vec::new(),
            mode_generation: 0,
            binding_generation: 0,
            modal_bindings: None,
            modal_enclosing: None,
            next_id: 1,
        }
    }

    /// Register one bindable intent for this application.
    pub(crate) fn register_intent(&mut self, spec: IntentSpec) -> Result<()> {
        self.intents.register(spec)
    }

    /// Return the registered intents in name order.
    #[must_use]
    pub(crate) fn intents(&self) -> &IntentCatalog {
        &self.intents
    }

    /// Install one binding, and return its identifier with the application
    /// bindings it replaced.
    ///
    /// The tier in `options` decides the semantics. An application tier
    /// replaces any binding with the same tier, input, and path. The framework
    /// tier is idempotent: the same record again returns the existing
    /// identifier, and a different record for the same group, input, and path
    /// is an error. Framework bindings take no script target, because nothing
    /// releases them.
    pub fn bind(
        &mut self,
        input: InputSpec,
        options: BindingOptions,
        target: BindingAction,
    ) -> Result<(BindingId, Vec<(BindingId, BindingAction)>)> {
        if matches!(&target, BindingAction::Menu(mode) if mode.is_empty()) {
            return Err(Error::Invalid("a menu must name its mode".to_string()));
        }
        if let BindingAction::Intent(intent) = target
            && self.intents.resolve(intent.name()) != Some(intent)
        {
            return Err(Error::Invalid(format!(
                "intent `{intent}` is not registered in this application"
            )));
        }
        // An intent is offered before the node's raw key handler.
        let phase = match target {
            BindingAction::Intent(_) => BindingPhase::BeforeWidget,
            BindingAction::Script(_) | BindingAction::Command(_) | BindingAction::Menu(_) => {
                options.phase.unwrap_or_default()
            }
        };
        let input = input.normalize();
        if let Some(group) = options.tier.framework_group() {
            validate_record(input, &options, target.intent())?;
            if matches!(target, BindingAction::Script(_)) {
                return Err(Error::Invalid(
                    "framework bindings take a command or an intent".to_string(),
                ));
            }
            let path_filter = options.path_filter();
            if let Some(existing) = self.records.iter().find(|record| {
                record.tier == options.tier
                    && record.input == input
                    && record.path_filter() == path_filter
            }) {
                if existing.description == options.description
                    && existing.show_in_help == options.show_in_help
                    && existing.phase == phase
                    && existing.source == options.source
                    && existing.action == target
                {
                    return Ok((existing.id, Vec::new()));
                }
                return Err(Error::Invalid(format!(
                    "conflicting framework binding for {group}, {input}, and {path_filter}"
                )));
            }
        } else {
            validate_application_binding(input, &options, target.intent())?;
        }
        let path_matcher = match &options.path {
            Some(path) => path.clone(),
            None => PathFilter::new(options.path_filter())?,
        };
        // The identifier is allocated before anything is replaced, so
        // exhaustion leaves the registry as it was.
        let id = self.allocate_binding_id()?;
        let removed = if options.tier.is_framework() {
            Vec::new()
        } else {
            self.unbind_input(
                input,
                &BindingSelector {
                    tier: Some(options.tier.clone()),
                    path: Some(path_matcher.as_str().to_string()),
                },
            )
        };
        self.touch_bindings();
        self.records.push(BindingRecord {
            id,
            input,
            tier: options.tier,
            description: options.description,
            show_in_help: options.show_in_help,
            source: options.source,
            phase,
            action: target,
            path_matcher,
        });
        Ok((id, removed))
    }

    /// Remove the application bindings that `ids` name, and return them.
    ///
    /// An identifier without a binding is ignored. A framework binding is an
    /// error, and then nothing is removed.
    pub fn unbind(&mut self, ids: &[BindingId]) -> Result<Vec<(BindingId, BindingAction)>> {
        if let Some(record) = self
            .records
            .iter()
            .find(|record| record.tier.is_framework() && ids.contains(&record.id))
        {
            return Err(Error::Invalid(format!(
                "binding {} is framework-owned",
                record.id.as_u64()
            )));
        }
        Ok(self.remove_application_records(|record| ids.contains(&record.id)))
    }

    /// Remove the application bindings of `input` that `selector` matches, and
    /// return them.
    pub fn unbind_input(
        &mut self,
        input: InputSpec,
        selector: &BindingSelector,
    ) -> Vec<(BindingId, BindingAction)> {
        let input = input.normalize();
        self.remove_application_records(|record| record.input == input && selector.matches(record))
    }

    /// Remove all application bindings and reset application modes.
    pub fn clear_application(&mut self) -> Vec<(BindingId, BindingAction)> {
        let removed = self.remove_application_records(|_| true);
        self.mode_stack.clear();
        self.holds.clear();
        self.touch_modes();
        removed
    }

    /// Drop selected application records and report their targets in registry
    /// order.
    fn remove_application_records(
        &mut self,
        selected: impl Fn(&BindingRecord) -> bool,
    ) -> Vec<(BindingId, BindingAction)> {
        let mut removed = Vec::new();
        self.records.retain(|record| {
            if record.tier.is_framework() || !selected(record) {
                return true;
            }
            removed.push((record.id, record.action.clone()));
            false
        });
        if !removed.is_empty() {
            self.touch_bindings();
        }
        removed
    }

    /// Return every record in insertion order.
    pub fn bindings(&self) -> &[BindingRecord] {
        &self.records
    }

    /// Return one binding record by ID.
    pub(crate) fn binding(&self, id: BindingId) -> Option<&BindingRecord> {
        self.records.iter().find(|record| record.id == id)
    }

    /// Resolve one input at one route node.
    ///
    /// This is the structural winner. It ignores widget acceptance, so an
    /// action candidate that no widget consumes still resolves here. Route
    /// selection uses [`Core::select_key_binding`] instead.
    pub fn resolve_match(&self, path: &Path, input: InputSpec) -> Option<&BindingRecord> {
        self.candidates(path, input)
            .into_iter()
            .next()
            .map(|candidate| candidate.record)
    }

    /// Return ranked binding candidates at one route node, best first.
    ///
    /// The order is the framework groups an open modal admits, then the
    /// global tier, the newest active modes, and the default tier. A menu
    /// opened inside a scoped modal goes before the groups. A modal admits
    /// every global binding, and from the other application tiers only what
    /// [`Self::admits_record`] says. Within a tier, path specificity and
    /// insertion order rank the candidates. A transient mode ends the walk,
    /// so nothing older follows it, unless a framework modal suspends it.
    pub(crate) fn candidates(&self, path: &Path, input: InputSpec) -> Vec<BindingCandidate<'_>> {
        self.candidates_in(&self.mode_stack, path, input)
    }

    /// Return ranked binding candidates at one route node, as
    /// [`Self::candidates`] does, with `stack` in place of the active modes.
    pub(crate) fn candidates_in(
        &self,
        stack: &ModeStack,
        path: &Path,
        input: InputSpec,
    ) -> Vec<BindingCandidate<'_>> {
        let lookup = Lookup {
            stack,
            path,
            input: input.normalize(),
        };
        let lookup = &lookup;
        let mut out = Vec::new();
        match &self.modal_bindings {
            Some(modal) => {
                // A menu opened inside a scoped modal takes its keys first,
                // since the user opened it to choose from it.
                let menu = modal.scoped && stack.menu().is_some();
                if menu {
                    self.extend_application_tiers(&mut out, lookup, true);
                }
                for group in &modal.groups {
                    self.extend_tier(&mut out, lookup, |tier| {
                        tier.framework_group() == Some(*group)
                    });
                }
                if !menu {
                    self.extend_application_tiers(&mut out, lookup, modal.scoped);
                }
            }
            None => self.extend_application_tiers(&mut out, lookup, true),
        }
        out
    }

    /// Append the application tiers in resolution order.
    ///
    /// `transient_ends` is false while a framework modal suspends transient
    /// modes, so a waiting mode does not cut off the tiers below it.
    fn extend_application_tiers<'a>(
        &'a self,
        out: &mut Vec<BindingCandidate<'a>>,
        lookup: &Lookup<'_>,
        transient_ends: bool,
    ) {
        self.extend_tier(out, lookup, |tier| *tier == BindingTier::Global);
        if let Some(menu) = lookup.stack.menu() {
            self.extend_tier(out, lookup, |tier| tier.mode() == Some(menu));
            if transient_ends {
                // A transient mode ends the walk, so older modes and the
                // default tier stay out of reach.
                return;
            }
        }
        for mode in lookup.stack.modes.iter().rev() {
            self.extend_tier(out, lookup, |tier| tier.mode() == Some(mode.as_str()));
        }
        self.extend_tier(out, lookup, |tier| *tier == BindingTier::Default);
    }

    /// Append the candidates of one tier, best first. `in_tier` selects the
    /// tier's records.
    ///
    /// The tier's candidates are ranked in place at the end of `out`, so a
    /// query allocates nothing per tier.
    fn extend_tier<'a>(
        &'a self,
        out: &mut Vec<BindingCandidate<'a>>,
        lookup: &Lookup<'_>,
        in_tier: impl Fn(&BindingTier) -> bool,
    ) {
        let start = out.len();
        out.extend(
            self.records
                .iter()
                .filter(|record| record.input == lookup.input && in_tier(&record.tier))
                .filter(|record| self.admits_record_in(lookup.stack, record))
                .filter_map(|record| {
                    record
                        .path_matcher
                        .check_match(lookup.path)
                        .map(|path_match| BindingCandidate { record, path_match })
                }),
        );
        out[start..].sort_by(|left, right| compare_candidates(*left, *right).reverse());
    }

    /// Return whether the active modal admission admits one record.
    ///
    /// A modal admits its groups, every global binding, and application
    /// bindings to its listed intents. A scoped modal also admits the
    /// application bindings scoped inside its owner, and the bindings of a
    /// transient mode. Global bindings reach every modal, as they reach past
    /// a transient mode, so a key such as help works everywhere. Admission
    /// ignores route position and widget state. Route selection and
    /// `candidate_keys` share this predicate.
    pub(crate) fn admits_record(&self, record: &BindingRecord) -> bool {
        self.admits_record_in(&self.mode_stack, record)
    }

    /// Return whether the active modal admission admits one record, with
    /// `stack` in place of the active modes.
    fn admits_record_in(&self, stack: &ModeStack, record: &BindingRecord) -> bool {
        let Some(modal) = &self.modal_bindings else {
            return !record.tier.is_framework();
        };
        match &record.tier {
            BindingTier::Framework(group) => modal.groups.contains(group),
            BindingTier::Global => true,
            BindingTier::Mode(mode) if modal.scoped && stack.menu() == Some(mode.as_str()) => true,
            BindingTier::Mode(_) | BindingTier::Default => {
                record
                    .action
                    .intent()
                    .is_some_and(|intent| modal.intents.contains(&intent))
                    || (modal.scoped && self.scoped_inside_owner(record))
            }
        }
    }

    /// Whether `record` names a path that does not also match the path
    /// enclosing the owner of the open modal.
    fn scoped_inside_owner(&self, record: &BindingRecord) -> bool {
        !record.path_matcher.as_str().is_empty()
            && !self
                .modal_enclosing
                .as_ref()
                .is_some_and(|enclosing| record.path_matcher.check_match(enclosing).is_some())
    }

    /// Return normalized key inputs the active modal admission admits.
    ///
    /// The result is a safe superset for discovery. It includes dormant action
    /// keys and does not decide which binding wins.
    pub(crate) fn candidate_keys(&self) -> Vec<Key> {
        self.candidate_inputs(|record| self.admits_record(record), key_of)
    }

    /// Return the mode stack that opening `menu` now would make, or `None`
    /// when the menu could not open.
    ///
    /// The probe replaces any menu that waits, as key routing closes one menu
    /// before a binding opens the next. A modal that suspends menus admits no
    /// menu, and a name that is also an active mode never opens as a menu.
    pub(crate) fn menu_stack(&self, menu: &str) -> Option<ModeStack> {
        if menu.is_empty() || self.modal_suspends_menus() || self.is_held(menu) {
            return None;
        }
        let mut stack = self.mode_stack.clone();
        stack.open_menu(menu);
        Some(stack)
    }

    /// Return the distinct normalized keys that `menu`'s own records bind,
    /// sorted by label.
    ///
    /// Only these keys can reach a binding of the menu, so menu discovery
    /// probes them alone.
    pub(crate) fn menu_keys(&self, menu: &str) -> Vec<Key> {
        self.candidate_inputs(|record| record.tier.mode() == Some(menu), key_of)
    }

    /// Return normalized mouse inputs the active modal admission admits.
    pub(crate) fn eligible_mouse_inputs(&self) -> Vec<Mouse> {
        self.candidate_inputs(
            |record| self.admits_record(record),
            |input| match input {
                InputSpec::Mouse(mouse) => Some(mouse),
                InputSpec::Key(_) => None,
            },
        )
    }

    /// Return the distinct normalized inputs that `select` keeps from the
    /// records that `admits` accepts.
    ///
    /// The order is by label alone, for stable presentation. Precedence between
    /// records belongs to the resolver, which ranks one winner per input.
    fn candidate_inputs<I: Eq + Hash + ToString>(
        &self,
        admits: impl Fn(&BindingRecord) -> bool,
        select: impl Fn(InputSpec) -> Option<I>,
    ) -> Vec<I> {
        let mut inputs = HashSet::new();
        for record in &self.records {
            if admits(record)
                && let Some(input) = select(record.input.normalize())
            {
                inputs.insert(input);
            }
        }
        let mut inputs = inputs.into_iter().collect::<Vec<_>>();
        inputs.sort_by_key(ToString::to_string);
        inputs
    }

    /// Return why the registry admits, blocks, or shadows one record.
    pub(crate) fn registry_status(&self, id: BindingId, route: &[Path]) -> RegistryStatus {
        let Some(record) = self.binding(id) else {
            return RegistryStatus::Missing;
        };
        if self.modal_bindings.is_some() && !self.admits_record(record) {
            return self.active_framework_group().map_or(
                RegistryStatus::BlockedByModal,
                RegistryStatus::BlockedByFrameworkGroup,
            );
        }
        match &record.tier {
            BindingTier::Framework(group) if self.modal_bindings.is_none() => {
                return RegistryStatus::InactiveFrameworkGroup(*group);
            }
            BindingTier::Mode(mode) if !self.mode_stack.contains(mode) => {
                return RegistryStatus::InactiveMode(mode.clone());
            }
            BindingTier::Framework(_)
            | BindingTier::Global
            | BindingTier::Mode(_)
            | BindingTier::Default => {}
        }
        // A modal that suspends the menu leaves it no key to take.
        if !self.modal_suspends_menus()
            && let Some(mode) = self.transient_blocker(&record.tier)
        {
            return RegistryStatus::BlockedByTransient(mode.to_string());
        }

        let record_route = route
            .iter()
            .position(|path| record.path_matcher.check_match(path).is_some());
        let Some(record_route) = record_route else {
            return RegistryStatus::PathMismatch;
        };
        let winner = route.iter().enumerate().find_map(|(index, path)| {
            self.resolve_match(path, record.input)
                .map(|winner| (index, winner))
        });
        let Some((winner_route, winner)) = winner else {
            return RegistryStatus::NotEligible;
        };
        if winner.id == id {
            return RegistryStatus::Effective;
        }
        if winner_route < record_route {
            return RegistryStatus::ShadowedAtEarlierRoute { winner: winner.id };
        }
        if winner.tier != record.tier {
            return RegistryStatus::ShadowedByTier { winner: winner.id };
        }
        let path = &route[winner_route];
        let record_match = record
            .path_matcher
            .check_match(path)
            .expect("record must match its first route node");
        let winner_match = winner
            .path_matcher
            .check_match(path)
            .expect("winner must match its route node");
        if winner_match.score() > record_match.score() {
            RegistryStatus::ShadowedByMoreSpecificPath { winner: winner.id }
        } else {
            RegistryStatus::ShadowedByInsertion { winner: winner.id }
        }
    }

    /// Apply or remove the admission owned by the top modal.
    pub(crate) fn set_modal_bindings(&mut self, bindings: Option<ModalBindings>) {
        self.modal_bindings = bindings;
    }

    /// Set the path enclosing the top modal's owner.
    pub(crate) fn set_modal_enclosing(&mut self, enclosing: Option<Path>) {
        self.modal_enclosing = enclosing;
    }

    /// Return the first framework group the top modal admits, which names
    /// the modal.
    pub fn active_framework_group(&self) -> Option<FrameworkBindingGroup> {
        self.modal_bindings.as_ref()?.groups.first().copied()
    }

    /// Whether the open modal suspends transient modes. A framework modal
    /// admits no menu's keys, while a scoped modal admits the keys of a menu
    /// opened inside it.
    pub(crate) fn modal_suspends_menus(&self) -> bool {
        self.modal_bindings
            .as_ref()
            .is_some_and(|modal| !modal.scoped)
    }

    /// Hold `mode` for `holder`, and make it the newest held mode. A mode
    /// that is already held moves to the top, and keeps its other holders.
    /// The mode is active while one of its holders is live: the root, or a
    /// node on the focus path.
    ///
    /// A menu that waits for its key stays the newest entry: the mode enters
    /// under it, and is the newest mode once the menu takes its key. An empty
    /// name is an error, and so is the name of the waiting menu, because one
    /// name never names both a mode and a menu. A failed call changes nothing.
    pub(crate) fn enter_mode(&mut self, mode: &str, holder: ModeHolder) -> Result<()> {
        check_mode_name(mode)?;
        if self.transient_mode() == Some(mode) {
            return Err(Error::Invalid(format!(
                "mode {mode} cannot enter while menu {mode} waits for its key"
            )));
        }
        let mut hold = match self.holds.iter().position(|hold| hold.mode == mode) {
            Some(index) => self.holds.remove(index),
            None => ModeHold {
                mode: mode.to_string(),
                holders: Vec::new(),
            },
        };
        if !hold.holders.contains(&holder) {
            hold.holders.push(holder);
        }
        self.holds.push(hold);
        self.derive_modes();
        Ok(())
    }

    /// Drop the hold of `holder` on `mode`. The mode stays held while it has
    /// another holder. Leaving a mode that `holder` does not hold changes
    /// nothing.
    ///
    /// An empty name is an error, and so is the name of a menu that waits for
    /// its key: the menu closes when its key arrives.
    pub(crate) fn leave_mode(&mut self, mode: &str, holder: ModeHolder) -> Result<()> {
        check_mode_name(mode)?;
        if self.transient_mode() == Some(mode) {
            return Err(Error::Invalid(format!(
                "menu {mode} waits for its key, so it cannot be left"
            )));
        }
        if let Some(hold) = self.holds.iter_mut().find(|hold| hold.mode == mode) {
            hold.holders.retain(|held| *held != holder);
        }
        self.holds.retain(|hold| !hold.holders.is_empty());
        self.derive_modes();
        Ok(())
    }

    /// Take `focus_path`, root first, as the path that decides the live
    /// holders, and drop the holds of nodes that `exists` no longer finds.
    pub(crate) fn sync_mode_holders(
        &mut self,
        focus_path: Vec<NodeId>,
        exists: impl Fn(NodeId) -> bool,
    ) {
        for hold in &mut self.holds {
            hold.holders.retain(|holder| match holder {
                ModeHolder::Root => true,
                ModeHolder::Node(node) => exists(*node),
            });
        }
        self.holds.retain(|hold| !hold.holders.is_empty());
        self.focus_path = focus_path;
        self.derive_modes();
    }

    /// Return whether any holder holds `mode`, live or not.
    fn is_held(&self, mode: &str) -> bool {
        self.holds.iter().any(|hold| hold.mode == mode)
    }

    /// Make the held modes with a live holder the active modes.
    fn derive_modes(&mut self) {
        let modes = self
            .holds
            .iter()
            .filter(|hold| {
                hold.holders.iter().any(|holder| match holder {
                    ModeHolder::Root => true,
                    ModeHolder::Node(node) => self.focus_path.contains(node),
                })
            })
            .map(|hold| hold.mode.clone())
            .collect();
        if self.mode_stack.set_modes(modes) {
            self.touch_modes();
        }
    }

    /// Open `mode` as a menu that waits for one key.
    ///
    /// Keys the menu does not bind never fall through to older modes or the
    /// default tier. Key routing closes the menu before it runs the binding.
    /// A mode that is already active cannot open as a menu, because one name
    /// never names both. A waiting menu must close before another opens.
    pub(crate) fn open_menu(&mut self, mode: &str) -> Result<()> {
        check_mode_name(mode)?;
        if let Some(menu) = self.transient_mode() {
            return Err(Error::Invalid(format!(
                "menu {mode} cannot open while menu {menu} waits for its key"
            )));
        }
        if self.is_held(mode) {
            return Err(Error::Invalid(format!(
                "menu {mode} cannot open while {mode} is a held mode"
            )));
        }
        self.mode_stack.open_menu(mode);
        self.touch_modes();
        Ok(())
    }

    /// Close the menu that waits for a key, if one does.
    pub(crate) fn close_menu(&mut self) {
        if self.mode_stack.close_menu() {
            self.touch_modes();
        }
    }

    /// Return the newest active mode.
    pub fn mode(&self) -> &str {
        self.mode_stack.newest().unwrap_or(DEFAULT_MODE)
    }

    /// Return the newest active mode when it is transient.
    pub fn transient_mode(&self) -> Option<&str> {
        self.mode_stack.menu()
    }

    /// Return active non-default modes in resolution order.
    pub fn active_modes(&self) -> Vec<&str> {
        self.mode_stack.resolution_order().collect()
    }

    /// Return the number of mode stack updates so far.
    pub(crate) fn mode_generation(&self) -> u64 {
        self.mode_generation
    }

    /// Record a mode stack update.
    fn touch_modes(&mut self) {
        self.mode_generation = self.mode_generation.wrapping_add(1);
    }

    /// Return a count that changes whenever a binding or the mode stack does.
    pub(crate) fn input_generation(&self) -> u64 {
        self.mode_generation.wrapping_add(self.binding_generation)
    }

    /// Record a binding record update.
    fn touch_bindings(&mut self) {
        self.binding_generation = self.binding_generation.wrapping_add(1);
    }

    /// Return the transient mode that keeps resolution from reaching `tier`.
    ///
    /// The menu is the newest entry, so it blocks the default tier and every
    /// active mode, but not its own tier.
    fn transient_blocker(&self, tier: &BindingTier) -> Option<&str> {
        let menu = self.mode_stack.menu()?;
        match tier {
            BindingTier::Default => Some(menu),
            BindingTier::Mode(mode) if self.mode_stack.has_mode(mode) => Some(menu),
            BindingTier::Mode(_) | BindingTier::Framework(_) | BindingTier::Global => None,
        }
    }

    /// Snapshot only application-owned registry state.
    pub(crate) fn snapshot_application(&self) -> ApplicationBindingSnapshot {
        ApplicationBindingSnapshot {
            records: self
                .records
                .iter()
                .filter(|record| !record.tier.is_framework())
                .cloned()
                .collect(),
            mode_stack: self.mode_stack.clone(),
            holds: self.holds.clone(),
        }
    }

    /// Restore application records without changing framework state.
    pub(crate) fn restore_application(&mut self, snapshot: ApplicationBindingSnapshot) {
        self.records.retain(|record| record.tier.is_framework());
        self.records.extend(snapshot.records);
        self.records.sort_by_key(|record| record.id);
        self.mode_stack = snapshot.mode_stack;
        self.holds = snapshot.holds;
        self.derive_modes();
        self.touch_modes();
        self.touch_bindings();
    }

    /// Return script targets added after an application snapshot was captured.
    pub(crate) fn targets_not_in(
        &self,
        baseline: &ApplicationBindingSnapshot,
    ) -> Vec<LuauFunctionId> {
        let baseline: HashSet<BindingId> =
            baseline.records.iter().map(|record| record.id).collect();
        self.records
            .iter()
            .filter(|record| !record.tier.is_framework())
            .filter(|record| !baseline.contains(&record.id))
            .filter_map(|record| match record.action {
                BindingAction::Script(target) => Some(target),
                BindingAction::Command(_) | BindingAction::Intent(_) | BindingAction::Menu(_) => {
                    None
                }
            })
            .collect()
    }

    /// Replace the next binding identifier for deterministic exhaustion tests.
    #[cfg(test)]
    pub(crate) fn replace_next_id(&mut self, next_id: u64) -> u64 {
        mem::replace(&mut self.next_id, next_id)
    }

    /// Allocate one binding ID without mutating the registry on exhaustion.
    fn allocate_binding_id(&mut self) -> Result<BindingId> {
        let id = BindingId(self.next_id);
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| Error::Internal("binding identifier space exhausted".to_string()))?;
        Ok(id)
    }
}

/// Return the key of a key input, and nothing for a mouse input.
fn key_of(input: InputSpec) -> Option<Key> {
    match input {
        InputSpec::Key(key) => Some(key),
        InputSpec::Mouse(_) => None,
    }
}

/// What a candidate query asks: one normalized input at one route path,
/// under one mode stack.
struct Lookup<'q> {
    /// Modes the query resolves under.
    stack: &'q ModeStack,
    /// Route path of the node.
    path: &'q Path,
    /// Normalized input.
    input: InputSpec,
}

/// One ranked binding candidate at one route node.
#[derive(Clone, Copy, Debug)]
pub struct BindingCandidate<'a> {
    /// Candidate record.
    pub(crate) record: &'a BindingRecord,
    /// Path-match score against the route path.
    pub(crate) path_match: PathMatch,
}

/// Compare two candidates by path specificity and insertion order.
fn compare_candidates(left: BindingCandidate<'_>, right: BindingCandidate<'_>) -> Ordering {
    left.path_match
        .score()
        .cmp(&right.path_match.score())
        .then_with(|| left.record.id.cmp(&right.record.id))
}

/// Validate one application binding without installing it.
///
/// `intent` is the intent of an intent target, and `None` for a command or
/// callback target.
pub fn validate_application_binding(
    input: InputSpec,
    options: &BindingOptions,
    intent: Option<Intent>,
) -> Result<()> {
    validate_application_tier(&options.tier, options.path_filter())?;
    validate_record(input, options, intent)
}

/// Validate the input, description, and phase of one binding in any tier.
fn validate_record(
    input: InputSpec,
    options: &BindingOptions,
    intent: Option<Intent>,
) -> Result<()> {
    validate_description(&options.description)?;
    if intent.is_none() {
        return Ok(());
    }
    if matches!(input, InputSpec::Mouse(_)) {
        return Err(Error::Invalid(
            "intent bindings accept keys only".to_string(),
        ));
    }
    if options.phase == Some(BindingPhase::AfterWidget) {
        return Err(Error::Invalid(
            "intent bindings run before the widget and cannot take after_widget".to_string(),
        ));
    }
    Ok(())
}

/// Validate an application binding tier.
fn validate_application_tier(tier: &BindingTier, path_filter: &str) -> Result<()> {
    match tier {
        BindingTier::Global => {
            if !path_filter.starts_with('/') || !path_filter.ends_with('/') {
                return Err(Error::Invalid(
                    "global bindings require a start- and end-anchored path".to_string(),
                ));
            }
        }
        BindingTier::Mode(mode) if mode.is_empty() => {
            return Err(Error::Invalid(
                "named binding mode cannot be empty".to_string(),
            ));
        }
        BindingTier::Default | BindingTier::Mode(_) => {}
        BindingTier::Framework(_) => {
            return Err(Error::Invalid(
                "application bindings cannot use the framework tier".to_string(),
            ));
        }
    }
    Ok(())
}

/// Validate required user-facing binding text.
fn validate_description(description: &str) -> Result<()> {
    if description.trim().is_empty() {
        Err(Error::Invalid(
            "binding description cannot be empty".to_string(),
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
