#![expect(
    clippy::multiple_inherent_impl,
    reason = "Core methods are split by arena, layout, and dispatch concerns."
)]

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    num::NonZeroU64,
    rc::Rc,
    sync::Arc,
};

use self::focus::DeferredFocusRepair;
use super::{
    desktop::DesktopState,
    frame_session::FramePolicy,
    frame_trace::TraceState,
    inputmap::InputMap,
    notice::NoticeLog,
    poll::{Clock, SystemClock},
    wake::WakeRegistry,
    widget_access::{WidgetCellGuard, WidgetMutGuard, WidgetReadGuard},
};
use crate::{
    ChangeOutcome, Context, NodeId, NodeName,
    commands::CommandSet,
    core::{context::CoreContext, id::NodeArena, node::Node, path::Path},
    error::{Error, NodeOperationError, NodeOperationKind, Result},
    icon::{IconProvider, IconStyle},
    input::{
        Event,
        mouse::{FrameFeatures, ScrollTrack, TrackHit},
    },
    layout::{FrameMode, Layout},
    render::{Glyphs, GraphicsCapabilities},
    style::themes::Palette,
    widget::Widget,
};

#[cfg(test)]
mod change_tests;
/// Dispatch boundaries, deferred removals and modal closes, and wake handles.
mod completion;
#[cfg(test)]
pub use completion::MAX_POSTED_CALLS;
/// Event dispatch and bubbling helpers.
mod dispatch;
/// Focus and mouse-capture management.
mod focus;
/// Layout traversal, measurement, and hit-testing.
pub mod layout_driver;
/// Open modals, their input admission, and retirement.
pub mod modal;
/// Observation of node sizes.
pub mod resize;
/// Guards for the core state that a call holds for its length.
mod scope;
/// Viewport scroll mutation and default input actions.
pub mod scroll;
/// Scoped application identity and index invariants.
mod semantic;
/// Widgets and node builders shared by the world test modules.
#[cfg(test)]
pub mod test_support;
#[cfg(test)]
mod tests;
/// Visible scrollbar intervals and precise pointer routing.
mod tracks;
/// Arena mutation, structural invariants, and path helpers.
mod tree;

#[expect(
    clippy::redundant_pub_crate,
    reason = "The guards are crate-private, so their impls stay out of the public API."
)]
pub(crate) use scope::CoreOwner;

/// Core state for the arena, layout engine, and focus.
pub struct Core {
    /// Changes awaiting frame publication.
    pub(crate) changes: crate::ChangeSet,
    /// Single pending cell observation and its last result.
    pub(crate) trace: TraceState,
    /// Collect additional glyph and overlay metadata for clearance tests.
    pub(crate) frame_audit: bool,
    /// Node storage arena.
    pub(crate) nodes: NodeArena<Node>,
    /// The measurement cache of layout passes, kept empty between passes
    /// so each pass reuses its allocation.
    measure_cache: layout_driver::MeasureCache,
    /// Application keys unique within explicit arena scopes.
    semantic_keys: HashMap<(NodeId, String), NodeId>,
    /// Open modals, innermost last.
    modals: modal::ModalStack,
    /// Root node ID.
    pub(crate) root: NodeId,
    /// Currently focused node.
    pub(crate) focus: Option<NodeId>,
    /// Exit code requested by a widget or command, if any.
    pub(crate) exit_requested: Option<i32>,
    /// Theme to switch to before the next render.
    pub(crate) pending_theme: Option<Palette>,
    /// Color policy and pitch for the active terminal.
    pub(crate) frame_features: FrameFeatures,
    /// Terminal measurements and the application's independent mode choice.
    pub(crate) frame_policy: FramePolicy,
    /// A press or wheel being routed to a scrollbar.
    pub(crate) track_hit: Option<TrackHit>,
    /// Original geometry held for a scrollbar drag.
    pub(crate) captured_track: Option<ScrollTrack>,
    /// Node that captures mouse events regardless of cursor position.
    pub(crate) mouse_capture: Option<NodeId>,
    /// Focus repair waiting for mutable callbacks to return their widget
    /// cells.
    deferred_focus_repair: Option<DeferredFocusRepair>,
    /// Active tree edit and its rollback state.
    tree_edit: Option<TreeEditJournal>,
    /// Monotonic widget and attachment generation source, outside rollback.
    next_generation: u64,
    /// Last call-order stamp given to a scroll or reveal, outside rollback.
    scroll_stamp: u64,
    /// Whether a layout ran since the last read of the resized nodes.
    layout_unobserved: bool,
    /// Widget cells currently extracted by mutation callbacks.
    pub(crate) callback_depth: usize,
    /// Completion-boundary removal queue and dispatch nesting.
    completion: completion::CompletionBatch,
    /// Cross-thread work handles synchronized with committed structural state.
    pub(crate) wake_registry: WakeRegistry,
    /// The lifecycle cleanup that runs, which limits the work it may start.
    cleanup: scope::Cleanup,
    /// Registered command specs.
    pub(crate) commands: CommandSet,
    /// Application and framework input bindings.
    pub(crate) input_map: InputMap,
    /// Events in scope for command injection, innermost last.
    event_scope: Vec<Event>,
    /// Inputs that ended, as `ViewContext::input_count` counts them. An edit
    /// that rolls back does not take one back.
    pub(crate) input_count: u64,
    /// Recoverable failures and the one the application shows.
    pub(crate) notices: NoticeLog,
    /// Where copies and URLs go. A copy is no part of the tree, so it stays
    /// when an edit rolls back.
    pub(crate) desktop: DesktopState,
    /// Driver clock that widgets read through `ViewContext::now`.
    pub(crate) clock: Arc<dyn Clock>,
    /// Whether cells move: the motion settings allow it, and the adapter
    /// shows it.
    pub(crate) motion_active: bool,
    /// Whether a widget asked for `motion_active` since the last poll began.
    pub(crate) motion_read: Cell<bool>,
    /// The block mosaic characters that the terminal draws well.
    pub(crate) glyphs: Glyphs,
    /// How the session lays out frames and scroll tracks.
    pub(crate) frame_mode: FrameMode,
    /// Native terminal graphics capabilities for the active session.
    pub(crate) graphics: GraphicsCapabilities,
    /// Whether the connected terminal verified a fast local Kitty upload
    /// medium (`t=s` shared memory or `t=t` temp file).
    pub(crate) kitty_local_transfer: bool,
    /// Session-wide defaults for native image icon rasterization.
    pub(crate) icon_style: IconStyle,
    /// Whether native image icons are enabled independently of Kitty graphics.
    pub(crate) icons_enabled: bool,
    /// Whether an [`IconProvider`] is currently installed (or queued).
    pub(crate) has_icon_provider: bool,
    /// Replacement icon provider queued by a widget for the next frame.
    pub(crate) pending_icon_provider: Option<Option<Box<dyn IconProvider>>>,
}

/// Journal for one outermost tree edit and all nested edits it performs.
struct TreeEditJournal {
    /// Core-owned state from before the edit began.
    before: TreeStateSnapshot,
    /// Widgets whose mount hooks completed during the edit.
    mounted: Vec<MountedWidget>,
    /// Mounted widgets already unmounted by a later nested edit.
    unmounted: HashSet<usize>,
}

/// A successfully mounted widget retained for reverse-order cleanup.
struct MountedWidget {
    /// Node that owned the widget when its mount completed.
    node_id: NodeId,
    /// Stable widget cell identity across node snapshots and replacement.
    widget: Rc<RefCell<Option<Box<dyn Widget>>>>,
}

/// Stable node and widget identities for one removal lifecycle.
struct RemovalPlan {
    /// Root whose lifecycle initiated the plan.
    root: NodeId,
    /// Nodes in deterministic pre-order with their original widget cells.
    pre_order: Vec<RemovalEntry>,
    /// Nodes in deterministic post-order.
    post_order: Vec<NodeId>,
}

/// One node expected to survive unchanged until a removal plan commits.
struct RemovalEntry {
    /// Planned node.
    node_id: NodeId,
    /// Widget slot validated before lifecycle hooks run.
    widget: Rc<RefCell<Option<Box<dyn Widget>>>>,
}

/// Core-owned state restored when a tree edit fails.
struct TreeStateSnapshot {
    /// Requests preceding this structural checkpoint.
    removal_checkpoint: usize,
    /// Arena contents and all node metadata.
    nodes: NodeArena<Node>,
    /// Scoped identities captured with arena metadata.
    semantic_keys: HashMap<(NodeId, String), NodeId>,
    /// Modal scopes captured with structural state.
    modals: modal::ModalStack,
    /// Root node ID.
    root: NodeId,
    /// Focus target.
    focus: Option<NodeId>,
    /// Requested process exit.
    exit_requested: Option<i32>,
    /// Pending theme switch.
    pending_theme: Option<Palette>,
    /// Mouse capture target.
    mouse_capture: Option<NodeId>,
    /// Geometry of any active scrollbar gesture.
    captured_track: Option<ScrollTrack>,
    /// Deferred focus repair.
    deferred_focus_repair: Option<DeferredFocusRepair>,
}

/// Widget operation whose failures should carry node context.
#[derive(Clone, Copy)]
pub struct WidgetOperation {
    /// Error category used for reporting.
    kind: NodeOperationKind,
    /// Short operation name.
    name: &'static str,
}

impl WidgetOperation {
    /// Construct a generic widget access operation.
    pub(crate) const fn access(name: &'static str) -> Self {
        Self {
            kind: NodeOperationKind::Access,
            name,
        }
    }

    /// Construct a layout-phase widget operation.
    pub(crate) const fn layout(name: &'static str) -> Self {
        Self {
            kind: NodeOperationKind::Layout,
            name,
        }
    }

    /// Construct a render-phase widget operation.
    pub(crate) const fn render(name: &'static str) -> Self {
        Self {
            kind: NodeOperationKind::Render,
            name,
        }
    }
}

impl Core {
    /// Create a new Core with a default root node.
    pub fn new() -> Self {
        let mut nodes = NodeArena::new();
        let mut root_node = Node::new(Box::new(RootContainer), 1);
        root_node.attachment = Some(NonZeroU64::MIN);
        let root = nodes.insert(root_node);

        Self {
            changes: crate::ChangeSet::default(),
            trace: Default::default(),
            frame_audit: false,
            nodes,
            measure_cache: layout_driver::MeasureCache::default(),
            semantic_keys: HashMap::new(),
            modals: modal::ModalStack::default(),
            root,
            focus: None,
            exit_requested: None,
            pending_theme: None,
            frame_features: FrameFeatures::default(),
            frame_policy: FramePolicy::default(),
            track_hit: None,
            captured_track: None,
            mouse_capture: None,
            deferred_focus_repair: None,
            tree_edit: None,
            next_generation: 2,
            scroll_stamp: 0,
            layout_unobserved: false,
            callback_depth: 0,
            completion: completion::CompletionBatch::default(),
            wake_registry: WakeRegistry::default(),
            cleanup: scope::Cleanup::None,
            commands: CommandSet::default(),
            input_map: InputMap::new(),
            event_scope: Vec::new(),
            input_count: 0,
            notices: NoticeLog::default(),
            desktop: DesktopState::default(),
            clock: Arc::new(SystemClock::default()),
            motion_active: false,
            motion_read: Cell::new(false),
            glyphs: Glyphs::default(),
            frame_mode: FrameMode::default(),
            graphics: GraphicsCapabilities::default(),
            kitty_local_transfer: false,
            icon_style: IconStyle::default(),
            icons_enabled: true,
            has_icon_provider: false,
            pending_icon_provider: None,
        }
    }

    /// Request a cooperative exit with the provided status code.
    pub(crate) fn request_exit(&mut self, code: i32) {
        if self.exit_requested.is_none() {
            self.exit_requested = Some(code);
        }
    }

    /// Return the innermost event in scope for command injection, if any.
    pub(crate) fn current_event(&self) -> Option<&Event> {
        self.event_scope.last()
    }

    /// Put an event in scope for command injection and return the previous
    /// depth. Code outside tests puts an event in scope with
    /// [`CoreOwner::enter_event`].
    #[cfg(test)]
    pub(crate) fn push_event_scope(&mut self, event: &Event) -> usize {
        let depth = self.event_scope.len();
        self.event_scope.push(event.clone());
        depth
    }

    /// Restore the event scope to a previous depth.
    #[cfg(test)]
    pub(crate) fn pop_event_scope(&mut self, depth: usize) {
        self.event_scope.truncate(depth);
    }

    /// Take a mutable reference to a widget for a single call.
    ///
    /// The widget's cell is empty during the call. Once the outermost call
    /// returns every cell, a focus repair that edits inside the calls deferred
    /// runs.
    pub(crate) fn with_widget_dyn_mut<R>(
        &mut self,
        node_id: NodeId,
        f: impl FnOnce(&mut dyn Widget, &mut Self) -> R,
    ) -> Result<R> {
        let mut guard = WidgetCellGuard::take(self, node_id).map_err(|error| {
            self.widget_operation_error(
                WidgetOperation::access("mutation callback"),
                node_id,
                error,
            )
        })?;
        self.invalidate(crate::Invalidation::Layout);
        if let Some(node) = self.nodes.get_mut(node_id) {
            node.layout_dirty = true;
        }
        let result = {
            let mut scope = self.enter_callback();
            f(guard.widget_mut(), &mut scope)
        };
        drop(guard);
        if self.callback_depth == 0 {
            self.run_deferred_focus_repair()?;
        }
        Ok(result)
    }

    /// Borrow a widget mutably alongside a context bound to the same node.
    pub(crate) fn with_widget_ctx<R>(
        &mut self,
        node_id: NodeId,
        f: impl FnOnce(&mut dyn Widget, &mut dyn Context) -> R,
    ) -> Result<R> {
        self.with_widget_dyn_mut(node_id, |widget, core| {
            f(widget, &mut CoreContext::new(core, node_id))
        })
    }

    /// Borrow a widget immutably for a read-only core query.
    pub(crate) fn with_widget<R>(
        &self,
        node_id: NodeId,
        operation: WidgetOperation,
        f: impl FnOnce(&dyn Widget, &Self) -> R,
    ) -> Result<R> {
        let node = self
            .nodes
            .require(node_id)
            .map_err(|error| self.widget_operation_error(operation, node_id, error))?;
        let guard = WidgetReadGuard::borrow(node_id, node)
            .map_err(|error| self.widget_operation_error(operation, node_id, error))?;
        Ok(f(guard.widget(), self))
    }

    /// Borrow a widget mutably for rendering with a shared Core context.
    pub(crate) fn with_widget_render<R>(
        &self,
        node_id: NodeId,
        f: impl FnOnce(&mut dyn Widget, &Self) -> R,
    ) -> Result<R> {
        let operation = WidgetOperation::render("render access");
        let node = self
            .nodes
            .require(node_id)
            .map_err(|error| self.widget_operation_error(operation, node_id, error))?;
        let mut guard = WidgetMutGuard::borrow(node_id, node)
            .map_err(|error| self.widget_operation_error(operation, node_id, error))?;
        Ok(f(guard.widget_mut(), self))
    }

    /// Attach node and operation context to a widget operation failure.
    pub(crate) fn widget_operation_error(
        &self,
        operation: WidgetOperation,
        node_id: NodeId,
        source: Error,
    ) -> Error {
        Error::NodeOperation(Box::new(NodeOperationError {
            kind: operation.kind,
            operation: operation.name,
            node: node_id,
            path: self.node_path_label(node_id),
            source,
        }))
    }

    /// Return a path label suitable for diagnostics.
    pub(crate) fn node_path_label(&self, node_id: NodeId) -> String {
        if !self.nodes.contains_key(node_id) {
            return "<missing>".into();
        }
        let path = self.path_of(self.root, node_id);
        if path == Path::empty() {
            "<detached>".into()
        } else {
            path.to_string()
        }
    }
}

/// Root widget container used for the implicit root node.
struct RootContainer;

impl Widget for RootContainer {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn name(&self) -> NodeName {
        NodeName::new("root")
    }
}

impl Core {
    /// Record pending work. Flags survive callback and preparation errors.
    pub(crate) fn invalidate(&mut self, invalidation: crate::Invalidation) {
        self.changes.invalidate(invalidation);
    }
}
