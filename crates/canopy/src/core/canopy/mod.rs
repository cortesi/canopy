#![expect(
    clippy::multiple_inherent_impl,
    reason = "Canopy methods are split by facade, scripting, rendering, routing, turn, and \
              testing concerns."
)]

use std::{
    collections::BTreeMap,
    sync::{Arc, mpsc},
    thread::{self, ThreadId},
    time::Duration,
};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use ruau::vm::Scope;

use super::{
    frame_session::{FrameRequest, FrameSession},
    inputmap,
    notice::{Notice, NoticeLog, NoticePost, NoticeSource},
    poll::{Clock, Poller, SystemClock},
    snapshot::FrameSnapshot,
    termbuf::{RenderLimits, TermBuf},
    world::CoreOwner,
};

mod audit;
mod builder;
pub use builder::{CanopyBuilder, ScriptTrust};
#[cfg(test)]
mod callback_tests;
mod motion;
pub use motion::MotionSettings;
#[cfg(test)]
mod leave_tests;
#[cfg(test)]
mod motion_tests;
#[cfg(test)]
mod observe_tests;
#[cfg(test)]
mod pointer_tests;
mod rendering;
#[cfg(test)]
mod rendering_tests;
mod routing;
pub use routing::{RouteTraceEntry, RouteTraceKind};
mod scripting;
use scripting::{ScriptJournal, ScriptState};
pub use scripting::{ScriptJournalEntry, ScriptOrigin};
mod setup;
pub use setup::{Register, Setup};
#[cfg(test)]
mod post_tests;
#[cfg(test)]
mod snapshot_tests;
mod sync;
#[cfg(any(test, feature = "testing"))]
mod testing;
#[cfg(test)]
mod tests;
mod turn;
pub use turn::{
    EvalId, EvalOutcome, EvalRequest, EvalTicket, FrameId, TurnError, TurnInput, TurnOutcome,
    TurnSelector,
};
#[cfg(test)]
mod turn_cleanup_tests;
use crate::{
    NodeId, TypedId, commands,
    commands::ScriptEnum,
    core::{
        Core,
        cursor::{CursorLookPatch, CursorLooks, CursorRules},
        dump::dump,
    },
    desktop::DesktopLog,
    error,
    error::Result,
    geom::{Point, PointI32, Size},
    icon::{IconProvider, IconStyle},
    input::{
        Event,
        key::Key,
        mouse::{FrameFeatures, ScrollTrack},
    },
    layout::FrameMode,
    render::{Glyphs, GraphicsCapabilities},
    runtime::FrameCellTrace,
    style::{
        StyleMap, WidgetStyles,
        themes::{self, Palette},
    },
    widget::Widget,
};

/// Input and wake notifications carried by an application adapter channel.
#[derive(Debug, Clone)]
pub enum AdapterEvent {
    /// Route widget-facing input.
    Input(Event),
    /// Service queued runtime work.
    Wake,
}

/// Hook run against the root context after runtime state it follows changes.
type Hook = fn(&mut dyn crate::Context) -> Result<()>;

/// Hook that takes a Ctrl+C before the terminal adapter exits on it. It runs
/// against the root context and returns whether it took the interrupt.
pub type InterruptHook = fn(&mut dyn crate::Context) -> Result<bool>;

/// What the key that reaches an action depends on. The hooks of the bindings
/// run when it changes.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct BindingState {
    /// Change counter of the bindings and the mode stack.
    generation: u64,
    /// The focused node, where a key starts its route.
    focus: Option<NodeId>,
    /// The open modal, which ends the route.
    modal: Option<NodeId>,
}

/// Named hooks that follow one piece of runtime state, which `S` stamps: a
/// change counter, or the state itself.
#[derive(Default)]
struct Hooks<S = u64> {
    /// Hooks keyed by name. They run in name order.
    hooks: BTreeMap<&'static str, Hook>,
    /// Stamp of the state that the hooks last saw.
    synced: S,
}

impl<S: Copy + PartialEq> Hooks<S> {
    /// Register a hook, replacing any hook with the same name.
    fn insert(&mut self, name: &'static str, hook: Hook) {
        self.hooks.insert(name, hook);
    }

    /// Return whether the state changed since the hooks last ran.
    fn pending(&self, state: S) -> bool {
        !self.hooks.is_empty() && self.synced != state
    }

    /// Mark `state` seen and return the hooks to run for it.
    fn take_due(&mut self, state: S) -> Vec<Hook> {
        if !self.pending(state) {
            return Vec::new();
        }
        self.synced = state;
        self.hooks.values().copied().collect()
    }
}

/// Application runtime state and renderer coordination.
pub struct Canopy {
    /// Core state.
    pub(super) core: Core,
    /// The poller is responsible for tracking nodes that have pending poll
    /// events.
    poller: Poller,
    /// Frame geometry and the buffers the frame pipeline owns.
    frame: FrameState,
    /// The script host and the sources, callbacks, and registrations it runs.
    pub(crate) script: ScriptState,
    /// Bounded history of script evaluations.
    journal: ScriptJournal,
    /// Hooks run before a frame after the mode stack changes.
    mode_hooks: Hooks,
    /// Hooks run when a binding, the mode stack, the focus, or the open modal
    /// changes.
    binding_hooks: Hooks<BindingState>,
    /// Hooks run after the notice log changes.
    notice_hooks: Hooks,
    /// Trace for the most recent key or mouse routing pass.
    route_trace: Vec<RouteTraceEntry>,
    /// The node under the pointer at the last mouse event and its ancestors,
    /// from the node up to the root, and the location of that event. They
    /// get `Leave` when the pointer moves on.
    pointer: Option<(Vec<NodeId>, PointI32)>,
    /// Adapter-independent runtime progress.
    driver: turn::Driver,

    /// Event sender channel.
    event_tx: UnboundedSender<AdapterEvent>,
    /// Event receiver channel.
    pub(crate) event_rx: Option<UnboundedReceiver<AdapterEvent>>,
    /// Cross-thread automation callback sender.
    automation_tx: mpsc::SyncSender<turn::AutomationMessage>,
    /// Cross-thread automation callback receiver.
    automation_rx: mpsc::Receiver<turn::AutomationMessage>,
    /// Thread that exclusively owns this application instance.
    ui_thread: ThreadId,

    /// Style map used for rendering.
    style: StyleMap,
    /// Palette of the active theme.
    palette: Palette,
    /// Rule sets reapplied from the palette whenever the theme changes.
    widget_styles: Vec<WidgetStyles>,
    /// Look of each cursor role.
    cursor_looks: CursorLooks,
    /// Cursor look rule sets reapplied whenever the theme changes.
    cursor_rules: Vec<CursorRules>,
    /// Cursor look replacements applied over every theme.
    cursor_patches: Vec<(String, CursorLookPatch)>,
    /// Motion at emission.
    motion: motion::MotionState,
    /// Hook that takes Ctrl+C before the terminal adapter exits on it.
    interrupt_hook: Option<InterruptHook>,
    /// Optional provider supplying rasterized Kitty image icons.
    icon_provider: Option<Box<dyn IconProvider>>,
    /// Progress that automation observes through a terminal.
    terminal_sync: sync::TerminalSync,
}

/// Frame geometry and the buffers the frame pipeline owns.
#[derive(Default)]
struct FrameState {
    /// Root window size.
    screen_size: Option<Size>,
    /// Limits for the materialized visible render target.
    render_limits: RenderLimits,
    /// Last successfully prepared immutable snapshot, which owns its buffer.
    snapshot: Option<Arc<FrameSnapshot>>,
    /// Last successfully emitted terminal frame, invalidated by output failure.
    emitted_buf: Option<Arc<TermBuf>>,
    /// Backend type and instance that received the last complete frame.
    emitted_to: Option<(&'static str, usize)>,
    /// A retired frame buffer that no one shares, which the next render
    /// paints over instead of allocating.
    spare_buf: Option<TermBuf>,
}

impl FrameState {
    /// Keep `buffer` for the next render, if nothing else holds it.
    fn retire(&mut self, buffer: Arc<TermBuf>) {
        if let Ok(buffer) = Arc::try_unwrap(buffer) {
            self.spare_buf = Some(buffer);
        }
    }
}

/// Callback marshalled onto the UI thread for live automation.
pub type AutomationCallback = Box<dyn FnOnce(&mut Canopy) + Send + 'static>;

/// Maximum queued automation callbacks before producers receive backpressure.
const AUTOMATION_QUEUE_CAPACITY: usize = 256;
/// Maximum automation callbacks serviced during one event-loop turn.
const AUTOMATION_SERVICE_BUDGET: usize = 64;

/// Handle for submitting automation work to a live canopy runloop.
#[derive(Clone)]
pub struct AutomationHandle {
    /// Sender for queued UI-thread callbacks.
    callback_tx: mpsc::SyncSender<turn::AutomationMessage>,
    /// Sender for wake events so the runloop notices queued work.
    wake_tx: UnboundedSender<AdapterEvent>,
    /// Thread that owns the associated Canopy instance.
    ui_thread: ThreadId,
}

impl AutomationHandle {
    /// Queue a callback to run on the UI thread.
    pub fn submit(&self, callback: AutomationCallback) -> Result<()> {
        self.submit_message(turn::AutomationMessage::Callback(callback))
    }

    /// Enqueue a typed driver message and wake its adapter.
    fn submit_message(&self, message: turn::AutomationMessage) -> Result<()> {
        self.callback_tx
            .try_send(message)
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => {
                    error::Error::Driver("automation callback queue is full".into())
                }
                mpsc::TrySendError::Disconnected(_) => {
                    error::Error::Driver("automation callback channel closed".into())
                }
            })?;
        self.wake_tx
            .unbounded_send(AdapterEvent::Wake)
            .map_err(|_| error::Error::Driver("event loop wake channel closed".into()))?;
        Ok(())
    }

    /// Execute a closure on the UI thread and wait for its result.
    pub fn request<R, F>(&self, callback: F) -> Result<R>
    where
        R: Send + 'static,
        F: FnOnce(&mut Canopy) -> Result<R> + Send + 'static,
    {
        if thread::current().id() == self.ui_thread {
            return Err(error::Error::Driver(
                "synchronous automation request from the UI thread".into(),
            ));
        }
        let (tx, rx) = mpsc::channel();
        self.submit(Box::new(move |canopy| {
            let _ignored = tx.send(callback(canopy));
        }))?;
        rx.recv().map_err(|_| {
            error::Error::Driver("the UI thread dropped the automation request".into())
        })?
    }
}

impl Canopy {
    /// Construct an empty Canopy instance for the consuming builder.
    fn empty() -> Self {
        let (tx, rx) = unbounded();
        let (automation_tx, automation_rx) = mpsc::sync_channel(AUTOMATION_QUEUE_CAPACITY);
        let mut core = Core::new();
        core.invalidate(crate::Invalidation::Paint);
        // The poller and the core share one clock, so advancing it moves both
        // the deadlines and the time that widgets read.
        let clock: Arc<dyn Clock> = Arc::new(SystemClock::default());
        core.clock = Arc::clone(&clock);
        Self {
            poller: Poller::with_clock(clock),
            driver: turn::Driver::new(tx.clone()),
            event_tx: tx,
            event_rx: Some(rx),
            automation_tx,
            automation_rx,
            ui_thread: thread::current().id(),
            route_trace: Vec::new(),
            pointer: None,
            frame: FrameState::default(),
            script: ScriptState::default(),
            journal: ScriptJournal::default(),
            mode_hooks: Hooks::default(),
            binding_hooks: Hooks::default(),
            notice_hooks: Hooks::default(),
            style: themes::default_dark().style_map(),
            palette: themes::default_dark(),
            widget_styles: Vec::new(),
            cursor_looks: CursorLooks::for_palette(&themes::default_dark()),
            cursor_rules: Vec::new(),
            cursor_patches: Vec::new(),
            motion: motion::MotionState::default(),
            interrupt_hook: None,
            icon_provider: None,
            terminal_sync: sync::TerminalSync::default(),
            core,
        }
    }

    /// Move the driver clock forward by `duration`, and wake the driver, so
    /// deadlines within it fall due at once: toasts end, polls run, and
    /// timed states settle. Scripts reach it as `canopy.advance`.
    pub fn advance_clock(&mut self, duration: Duration) -> Result<()> {
        self.core.clock.advance(duration)?;
        let _receiver_closed = self.event_tx.unbounded_send(AdapterEvent::Wake);
        Ok(())
    }

    /// Return a handle for submitting automation work to this app's UI thread.
    pub fn automation_handle(&self) -> AutomationHandle {
        AutomationHandle {
            callback_tx: self.automation_tx.clone(),
            wake_tx: self.event_tx.clone(),
            ui_thread: self.ui_thread,
        }
    }

    /// Return the root node ID.
    pub fn root_id(&self) -> NodeId {
        self.core.root
    }

    /// Replace the root widget while preserving its stable node ID.
    ///
    /// The replacement runs inside a dispatch boundary, so calls that the new
    /// widgets post as they mount run before this returns.
    pub fn replace_root<W>(&mut self, widget: W) -> Result<TypedId<W>>
    where
        W: Widget + 'static,
    {
        let root = self.root_id();
        // The tree edit invalidates layout, which repaints.
        self.with_dispatch_boundary(|canopy| canopy.core.replace_subtree(root, widget))?;
        Ok(TypedId::new(root))
    }

    /// Return the active style map.
    pub fn style(&self) -> &StyleMap {
        &self.style
    }

    /// Mutate the active style map before the next render.
    ///
    /// A theme switch rebuilds the map, discarding these edits; rules that
    /// must survive one belong in `Setup::widget_styles`.
    pub fn style_mut(&mut self) -> &mut StyleMap {
        self.core.invalidate(crate::Invalidation::Paint);
        &mut self.style
    }

    /// Return the palette of the active theme.
    pub fn palette(&self) -> &Palette {
        &self.palette
    }

    /// Return the block mosaic characters that the terminal draws well.
    pub fn glyphs(&self) -> Glyphs {
        self.core.glyphs
    }

    /// Set the block mosaic characters that the terminal draws well. Sizes
    /// can depend on them, so a change lays the frame out again.
    pub fn set_glyphs(&mut self, glyphs: Glyphs) {
        if self.core.glyphs != glyphs {
            self.core.glyphs = glyphs;
            self.core.invalidate(crate::Invalidation::Layout);
        }
    }

    /// How this session lays out frames and scroll tracks.
    pub fn frame_mode(&self) -> FrameMode {
        self.core.frame_mode
    }

    /// Return the current frame selection without probing or painting.
    pub fn frame_session(&self) -> FrameSession {
        self.core.frame_policy.session(&self.core)
    }

    /// Replace live measurements while retaining the application's choice.
    /// A new terminal or font can invalidate the screen even on the same grid.
    pub(crate) fn install_frame_session(&mut self, host: FrameSession) -> Result<()> {
        self.core.clear_mouse_capture()?;
        self.core.frame_policy.host = Some(host);
        self.set_frame_features(FrameFeatures {
            color: host.color,
            pitch: host.pitch,
        });
        self.apply_frame_mode(self.frame_session().mode);
        self.set_graphics(host.graphics);
        self.set_kitty_local_transfer(host.kitty_local_temp_file || host.kitty_shared_memory);
        self.invalidate_output();
        self.core.invalidate(crate::Invalidation::Paint);
        Ok(())
    }

    /// Commit the final request for this turn. Report whether existing
    /// layout must be recomputed before rendering the new mode.
    fn apply_frame_request(&mut self) -> Result<bool> {
        let Some(request) = self.core.frame_policy.pending.take() else {
            return Ok(false);
        };
        let mode = match request {
            FrameRequest::Live(preference) => {
                self.core.frame_policy.preference = preference;
                // The preference remains visible even on a glyph-only host.
                self.core.invalidate(crate::Invalidation::Paint);
                self.frame_session().mode
            }
            FrameRequest::Preview(mode) if self.core.frame_policy.host.is_none() => mode,
            FrameRequest::Preview(_) => return Ok(false),
        };
        if mode != self.core.frame_mode {
            self.core.clear_mouse_capture()?;
            self.apply_frame_mode(mode);
            return Ok(true);
        }
        Ok(false)
    }

    /// Select the frame geometry of a headless host. A live terminal keeps
    /// its negotiated mode and accepts preferences through the context.
    pub fn set_frame_mode(&mut self, mode: FrameMode) {
        if self.core.frame_policy.host.is_none() {
            self.apply_frame_mode(mode);
        }
    }

    /// A new mode changes intrinsic sizes and the meaning of previously
    /// emitted cells. Rewriting every cell also clears obsolete rules.
    fn apply_frame_mode(&mut self, mode: FrameMode) {
        if self.core.frame_mode != mode {
            self.core.cancel_track_capture();
            self.core.frame_mode = mode;
            self.invalidate_output();
            self.core.invalidate(crate::Invalidation::Layout);
        }
    }

    /// Color policy and exact cell pitch of the active host.
    pub fn frame_features(&self) -> FrameFeatures {
        self.core.frame_features
    }

    /// Change the host's frame features. A different pitch ends any
    /// scrollbar gesture based on the old geometry.
    pub fn set_frame_features(&mut self, features: FrameFeatures) {
        if self.core.frame_features != features {
            self.core.cancel_track_capture();
            self.core.frame_features = features;
            self.invalidate_output();
            self.core.invalidate(crate::Invalidation::Layout);
        }
    }

    /// Visible scrollbar intervals in the current layout, in paint order.
    pub fn scroll_tracks(&self) -> Result<Vec<ScrollTrack>> {
        self.core.scroll_tracks()
    }

    /// Return the native terminal graphics capabilities for this session.
    pub fn graphics(&self) -> GraphicsCapabilities {
        self.core.graphics
    }

    /// Set the native terminal graphics capabilities for this session. Image
    /// geometry and paint paths depend on them, so a change triggers layout.
    pub fn set_graphics(&mut self, graphics: GraphicsCapabilities) {
        if self.core.graphics != graphics {
            self.core.graphics = graphics;
            self.core.invalidate(crate::Invalidation::Layout);
        }
    }

    /// Return whether the active terminal verified a fast local Kitty transfer
    /// medium (`t=s` or `t=t`).
    pub fn kitty_local_transfer(&self) -> bool {
        self.core.kitty_local_transfer
    }

    /// Record whether the active terminal verified a fast local Kitty transfer
    /// medium (`t=s` or `t=t`).
    pub fn set_kitty_local_transfer(&mut self, local_fast: bool) {
        self.core.kitty_local_transfer = local_fast;
    }

    /// Return the session-wide icon rasterization defaults.
    pub fn icon_style(&self) -> IconStyle {
        self.core.icon_style
    }

    /// Update the session-wide icon rasterization defaults and repaint if
    /// changed.
    pub fn set_icon_style(&mut self, style: IconStyle) {
        if self.core.icon_style != style {
            self.core.icon_style = style;
            self.core.invalidate(crate::Invalidation::Paint);
        }
    }

    /// Return whether native image icons are enabled for this session.
    pub fn icons_enabled(&self) -> bool {
        self.core.icons_enabled
    }

    /// Enable or disable native image icons independently of Kitty graphics.
    pub fn set_icons_enabled(&mut self, enabled: bool) {
        if self.core.icons_enabled != enabled {
            self.core.icons_enabled = enabled;
            self.core.invalidate(crate::Invalidation::Layout);
        }
    }

    /// Return whether native image icons are currently active.
    pub fn icons_active(&self) -> bool {
        self.core.graphics.kitty_placeholders
            && self.core.icons_enabled
            && self.core.has_icon_provider
    }

    /// Install, replace, or clear the native image icon provider.
    pub fn set_icon_provider(&mut self, provider: Option<Box<dyn IconProvider>>) {
        self.core.has_icon_provider = provider.is_some();
        self.core.pending_icon_provider = None;
        self.icon_provider = provider;
        self.core.invalidate(crate::Invalidation::Layout);
    }

    /// Switch to the theme `palette`, reapplying every widget style rule set.
    pub fn set_theme(&mut self, palette: Palette) {
        // An earlier theme that waits for the next frame gives way.
        self.core.pending_theme = None;
        self.palette = palette;
        let mut style = palette.style_map();
        for rules in &self.widget_styles {
            rules(&palette, style.rules());
        }
        self.style = style;
        self.rebuild_cursor_looks();
        self.core.invalidate(crate::Invalidation::Paint);
    }

    /// Offer a Ctrl+C to the interrupt hook, as the terminal adapter does, and
    /// return whether the hook took it. Without a hook, or when the hook
    /// fails, the interrupt is declined, so Ctrl+C still exits.
    pub fn take_interrupt(&mut self) -> bool {
        let Some(hook) = self.interrupt_hook else {
            return false;
        };
        self.with_root_context(hook).unwrap_or(false)
    }

    /// Return the look of each cursor role.
    pub fn cursor_looks(&self) -> &CursorLooks {
        &self.cursor_looks
    }

    /// Replace parts of a cursor role's look, in this theme and every later
    /// one.
    pub fn set_cursor_look(&mut self, role: &str, patch: CursorLookPatch) {
        self.cursor_looks.patch(role, patch);
        self.cursor_patches.push((role.to_owned(), patch));
        self.core.invalidate(crate::Invalidation::Paint);
    }

    /// Apply cursor look rules to the current looks, and again after every
    /// theme switch.
    pub(crate) fn add_cursor_rules(&mut self, rules: CursorRules) {
        self.cursor_rules.push(rules);
        self.rebuild_cursor_looks();
        self.core.invalidate(crate::Invalidation::Paint);
    }

    /// Rebuild the cursor looks from the palette, the rules, and the
    /// replacements, in that order.
    fn rebuild_cursor_looks(&mut self) {
        let mut looks = CursorLooks::for_palette(&self.palette);
        for rules in &self.cursor_rules {
            rules(&self.palette, &mut looks);
        }
        for (role, patch) in &self.cursor_patches {
            looks.patch(role, *patch);
        }
        self.cursor_looks = looks;
    }

    /// Apply `rules` to the current map, and again after every theme switch.
    pub(crate) fn add_widget_styles(&mut self, rules: WidgetStyles) {
        rules(&self.palette, self.style.rules());
        self.widget_styles.push(rules);
        self.core.invalidate(crate::Invalidation::Paint);
    }

    /// Borrow the buffer of the last published frame, if any.
    pub(crate) fn published_buf(&self) -> Option<&TermBuf> {
        self.frame
            .snapshot
            .as_ref()
            .map(|snapshot| &*snapshot.buffer)
    }

    /// Schedule a single cell observation on the next paint, even when idle.
    /// Coordinates are zero-based physical screen cells. A new request
    /// supersedes the old one.
    pub fn trace_frame_cell(&mut self, point: Point) -> Result<u64> {
        let size = self.frame.screen_size.unwrap_or_default();
        let request = self.core.trace.request(point, size, None)?;
        self.core.invalidate(crate::Invalidation::Paint);
        Ok(request)
    }

    /// Read a request without preparing a frame. A dirty or superseded
    /// publication returns [`FrameCellTrace::Stale`].
    pub fn frame_cell(&self, request: u64) -> FrameCellTrace {
        self.core
            .trace
            .read(request, self.core.changes.is_pending())
    }

    /// Read the last publication without running widget hooks or refreshing
    /// state.
    pub fn snapshot(&self) -> Option<Arc<FrameSnapshot>> {
        self.frame.snapshot.clone()
    }

    /// Prepare pending changes after widget mutation callbacks have returned.
    ///
    /// This is the synchronous boundary for native callers that need snapshots
    /// or geometry before the next driver turn. `turn(TurnInput::Prepare)` also
    /// services queued automation and advances the driver lifecycle. A script
    /// host call passes its live `scope`.
    pub(crate) fn prepare(&mut self, scope: Option<&Scope<'_>>) -> Result<()> {
        if self.core.callback_depth != 0 {
            return Err(error::Error::InvalidPhase {
                operation: "prepare",
            });
        }
        self.prepare_frame(false, scope)
    }

    /// Run a closure against the root context.
    pub fn with_root_context<R>(
        &mut self,
        f: impl FnOnce(&mut dyn crate::Context) -> Result<R>,
    ) -> Result<R> {
        self.with_context(self.core.root, f)
    }

    /// Run a closure against a mutable context bound to a node.
    pub fn with_context<R>(
        &mut self,
        node: impl Into<NodeId>,
        f: impl FnOnce(&mut dyn crate::Context) -> Result<R>,
    ) -> Result<R> {
        let node = node.into();
        self.core.nodes.require(node)?;
        self.with_dispatch_boundary(|canopy| {
            canopy.core.invalidate(crate::Invalidation::Layout);
            let mut context = crate::core::context::CoreContext::new(&mut canopy.core, node);
            f(&mut context)
        })
    }

    /// Run work inside a completion boundary so queued teardown drains only
    /// after the outermost callback returns.
    pub(crate) fn with_dispatch_boundary<R>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<R>,
    ) -> Result<R> {
        let mut scope = self.enter_dispatch();
        let result = f(&mut scope);
        let completion = scope.finish(result.is_ok());
        result.and_then(|value| completion.map(|()| value))
    }

    /// Run work inside a completion boundary, and report a notice-class
    /// failure of its drain as a notice.
    ///
    /// Input and lifecycle work use this where their boundary can be the
    /// outermost one. A handler's own failure is the caller's to report, and
    /// it returns unchanged. The drain runs after the handlers have returned,
    /// so its failure, typically a posted call's, would otherwise escape the
    /// code that turns handler failures into notices. The notice names the
    /// node whose posted call failed and the kind of handler that posted it,
    /// or `node` and `source` when no posted call failed.
    pub(crate) fn with_notice_boundary<R>(
        &mut self,
        source: NoticeSource,
        node: Option<NodeId>,
        f: impl FnOnce(&mut Self) -> Result<R>,
    ) -> Result<R> {
        let mut scope = self.enter_dispatch();
        let result = f(&mut scope);
        let completion = scope.finish_drain(result.is_ok());
        let value = result?;
        if let Err(error) = completion {
            let (node, source) = match error.post {
                Some(post) => (Some(post.origin), post.source.unwrap_or(source)),
                None => (node, source),
            };
            self.notice_or_fail(error.source, source, node)?;
        }
        Ok(value)
    }

    /// Run a closure against an immutable view of the root context.
    pub fn with_root_view<R>(&self, f: impl FnOnce(&dyn crate::ViewContext) -> R) -> R {
        let context = crate::core::context::CoreViewContext::new(&self.core, self.core.root);
        f(&context)
    }

    /// Remove the application bindings that `ids` name, and return how many
    /// there were.
    ///
    /// The identifier of a framework binding is an error, and then nothing is
    /// removed.
    pub(crate) fn unbind(&mut self, ids: &[inputmap::BindingId]) -> Result<usize> {
        let removed = self.core.input_map.unbind(ids)?;
        Ok(self.release_removed_bindings(removed))
    }

    /// Remove the application bindings of an input that `selector` matches,
    /// and return how many there were.
    pub(crate) fn unbind_input(
        &mut self,
        input: inputmap::InputSpec,
        selector: &inputmap::BindingSelector,
    ) -> usize {
        let removed = self.core.input_map.unbind_input(input, selector);
        self.release_removed_bindings(removed)
    }

    /// Remove every application binding and clear the mode stack.
    ///
    /// Framework bindings stay registered. Returns the count removed.
    pub(crate) fn clear_bindings(&mut self) -> usize {
        let removed = self.core.input_map.clear_application();
        self.release_removed_bindings(removed)
    }

    /// Return the newest active mode, or `None` when no mode is active.
    pub fn mode(&self) -> Option<&str> {
        self.core.input_map.mode()
    }

    /// Make `mode` the newest active mode, held for the root, so it is
    /// active wherever the focus is. A mode that is already active moves to
    /// the top. A menu that waits for its key stays newer, and the mode is
    /// the newest once the menu takes its key.
    ///
    /// An empty name is an error, and so is the name of the waiting menu. A
    /// failed call changes nothing.
    pub fn enter_mode(&mut self, mode: &str) -> Result<()> {
        self.core
            .input_map
            .enter_mode(mode, inputmap::ModeHolder::Root)
    }

    /// Drop the root's hold on `mode`, which removes it wherever it is in the
    /// stack unless a widget also holds it.
    ///
    /// Leaving a mode that the root does not hold changes nothing. An empty
    /// name is an error, and so is the name of a menu that waits for its
    /// key.
    pub fn leave_mode(&mut self, mode: &str) -> Result<()> {
        self.core
            .input_map
            .leave_mode(mode, inputmap::ModeHolder::Root)
    }

    /// Return the active modes, newest first. The default mode is not listed.
    pub fn active_modes(&self) -> Vec<&str> {
        self.core.input_map.active_modes()
    }

    /// Return the state that the hooks of the bindings follow.
    fn binding_state(&self) -> BindingState {
        BindingState {
            generation: self.core.input_map.input_generation(),
            focus: self.core.focus,
            modal: self.core.modal_region(),
        }
    }

    /// Return whether the mode stack, what the keys reach, or the notice log
    /// changed since their hooks last ran.
    pub(super) fn state_hooks_pending(&self) -> bool {
        self.mode_hooks
            .pending(self.core.input_map.mode_generation())
            || self.binding_hooks.pending(self.binding_state())
            || self.notice_hooks.pending(self.core.notices.generation())
    }

    /// Run the mode, binding, and notice hooks once for the current state.
    ///
    /// Every due hook runs, and the first failure is the result.
    pub(super) fn run_state_hooks(&mut self) -> Result<()> {
        let mut hooks = self
            .mode_hooks
            .take_due(self.core.input_map.mode_generation());
        hooks.extend(self.binding_hooks.take_due(self.binding_state()));
        hooks.extend(self.notice_hooks.take_due(self.core.notices.generation()));
        // Each due hook runs once for its generation, even after another
        // fails; the first failure is the result, and none runs again until
        // its state changes.
        let mut result = Ok(());
        for hook in hooks {
            let ran = self.with_root_context(hook);
            if result.is_ok() {
                result = ran;
            }
        }
        result
    }

    /// Return the notice log's entries, oldest first.
    ///
    /// The log keeps the newest 100 notices of every level. A failure from an
    /// input binding, a widget handler, or a poll that
    /// [`Error::is_notice`](crate::error::Error::is_notice) classifies as a
    /// notice is recorded here as an error while the application keeps
    /// running, and shows as a toast. A widget posts other notices with
    /// `Context::notify`.
    pub fn notices(&self) -> &[Notice] {
        self.core.notices.entries()
    }

    /// Return the notice log, which also answers which notices show.
    pub fn notice_log(&self) -> &NoticeLog {
        &self.core.notices
    }

    /// Return the copies and URLs that no desktop took: those of a test, a
    /// headless run, and a run in a hosted terminal. The log keeps the newest
    /// 100 of each. It stays empty while the stock service acts, and with a
    /// service from `Setup::set_desktop`.
    pub fn desktop_log(&self) -> &DesktopLog {
        self.core.desktop.log()
    }

    /// Record that a person's terminal draws this instance, so copies and URLs
    /// go to the desktop of that person rather than to the log.
    pub(crate) fn attach_desktop(&mut self) {
        let app = self.automation_handle();
        self.core.desktop.attach(app);
    }

    /// Take the text of the last copy, if it is to go to the terminal and has
    /// not yet.
    pub(crate) fn take_terminal_copy(&mut self) -> Option<String> {
        self.core.desktop.take_terminal_copy()
    }

    /// Post a notice now, as a script does.
    pub fn notify(&mut self, post: NoticePost) {
        let now = self.core.clock.now();
        self.core.notices.post(post, None, now);
    }

    /// Record a notice-class failure, or return any other failure.
    fn notice_or_fail(
        &mut self,
        error: error::Error,
        source: NoticeSource,
        node: Option<NodeId>,
    ) -> Result<()> {
        if !error.is_notice() {
            return Err(error);
        }
        let now = self.core.clock.now();
        self.core.notices.record_failure(&error, source, node, now);
        Ok(())
    }

    /// Return the most recent key or mouse route trace.
    pub fn route_trace(&self) -> &[RouteTraceEntry] {
        &self.route_trace
    }

    /// Return command availability using an explicit target policy.
    pub fn command_availability(
        &self,
        target: commands::CommandTarget,
    ) -> Result<Vec<commands::CommandAvailability>> {
        commands::CommandResolver::for_target(&self.core, target).availability()
    }

    /// Return the effective key bindings for a node or the current focus.
    pub fn available_bindings(
        &self,
        focus: Option<NodeId>,
    ) -> Result<super::help::BindingSnapshot> {
        self.core.available_bindings(focus)
    }

    /// Return the key bindings `menu` would offer from a node or the
    /// current focus, if it opened now.
    pub fn menu_bindings(
        &self,
        focus: Option<NodeId>,
        menu: &str,
    ) -> Result<Vec<super::help::AvailableBinding<Key>>> {
        self.core.menu_bindings(focus, menu)
    }

    /// Explain where `key` would go for a node or the current focus.
    ///
    /// The result is exact for the current state, because dispatch asks the
    /// same resolver and the same widgets. It is advisory: dispatch asks them
    /// again, and the state can change first. Use [`Canopy::route_trace`] for
    /// what actually happened.
    pub fn explain_key(
        &self,
        focus: Option<NodeId>,
        key: Key,
    ) -> Result<super::keyroute::KeyRouteExplanation> {
        self.core.explain_key(focus, key)
    }

    /// Build a diagnostic dump with tree, focus, and binding details.
    pub(crate) fn diagnostic_dump(&self, target: NodeId) -> String {
        let mut out = String::new();
        let mode = self.core.input_map.mode().unwrap_or("(none)");
        let target = if self.core.nodes.contains_key(target) {
            target
        } else {
            self.core.root
        };
        let focus_path = self.core.focus_path(self.core.root);
        let target_path = self.core.path_of(self.core.root, target);

        out.push_str("Canopy diagnostics\n");
        out.push_str(&format!("focus: {:?}\n", self.core.focus));
        out.push_str(&format!("focus path: {focus_path}\n"));
        out.push_str(&format!("target: {target:?}\n"));
        out.push_str(&format!("target path: {target_path}\n"));
        out.push_str(&format!("mode: {mode}\n"));
        let group = self
            .core
            .input_map
            .active_framework_group()
            .map_or("(none)", inputmap::FrameworkBindingGroup::as_str);
        out.push_str(&format!("framework group: {group}\n"));

        let mut bindings = self.core.input_map.bindings().iter().collect::<Vec<_>>();
        bindings.sort_by(|left, right| {
            left.input
                .to_string()
                .cmp(&right.input.to_string())
                .then_with(|| left.id.cmp(&right.id))
        });
        if bindings.is_empty() {
            out.push_str("bindings: (none)\n");
        } else {
            out.push_str("bindings:\n");
            for binding in bindings {
                let verdict = self.core.binding_verdict(binding.id, target);
                out.push_str(&format!(
                    "  [{:?}] tier={:?} {} {} -> {} ({})\n",
                    binding.id,
                    binding.tier,
                    binding.input,
                    binding.path_filter(),
                    binding.description,
                    verdict.label(),
                ));
            }
        }

        if self.route_trace.is_empty() {
            out.push_str("route trace: (none)\n");
        } else {
            out.push_str("route trace:\n");
            for entry in &self.route_trace {
                out.push_str(&format!(
                    "  {} node={:?} path={} {}\n",
                    entry.kind.name(),
                    entry.node,
                    entry.path,
                    entry.detail
                ));
            }
        }

        out.push_str("\nnode tree:\n");
        match dump(&self.core) {
            Ok(tree) => {
                out.push_str(&tree);
                if !tree.ends_with('\n') {
                    out.push('\n');
                }
            }
            Err(err) => {
                out.push_str(&format!("failed to dump node tree: {err}\n"));
            }
        }

        out
    }
}
