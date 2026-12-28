use std::{
    any::{Any, TypeId, type_name},
    iter,
    ops::{Deref, DerefMut},
    result::Result as StdResult,
    sync::{Arc, mpsc::Receiver},
    time::Instant,
};

use super::{
    commands,
    frame_session::{FramePreference, FrameRequest, FrameSession},
    help::{AvailableBinding, BindingSnapshot},
    id::{NodeId, TypedId, WidgetStamp},
    style::effects::Effect,
    view::View,
    world::{Core, WidgetOperation, scroll::RevealTarget},
};
use crate::{
    ChangeOutcome,
    commands::{
        ArgValue, CommandAvailability, CommandCall, CommandError, CommandStatus, CommandTarget,
    },
    desktop::Clip,
    error::{Error, Result},
    geom::{Point, Rect, Size},
    icon::{IconProvider, IconStyle},
    input::{
        BindingTarget, Event, ModalOptions, ModalToken,
        key::Key,
        mouse::{FrameFeatures, MouseEvent, TrackHit},
    },
    layout::{FrameMode, Layout, LayoutOverride},
    path::{Path, PathFilter},
    render::{Glyphs, GraphicsCapabilities},
    runtime::{
        FrameCell, NodeWakeHandle, NoticeId, NoticeLog, NoticePost, PollLifetime, wake_channel,
    },
    status::StatusItem,
    style::themes::Palette,
    tree::NodeIdentity,
    widget::{Child, Widget},
};

/// A typed key for a keyed child.
///
/// This trait associates a string key with a specific widget type, providing
/// compile-time type safety for keyed child access.
///
/// Use the [`crate::slot!`] macro to define keys:
///
/// ```
/// use canopy::{Widget, slot, tree::ChildSlot};
///
/// pub struct Modal;
/// impl Widget for Modal {}
///
/// slot!(ModalSlot: Modal);
/// assert_eq!(ModalSlot::KEY, "ModalSlot");
/// ```
pub trait ChildSlot {
    /// The widget type associated with this key.
    type Widget: Widget + 'static;
    /// The string key used for storage.
    const KEY: &'static str;
}

/// Define a typed key for a keyed child.
///
/// # Examples
///
/// ```
/// use canopy::{Widget, slot, tree::ChildSlot};
///
/// slot!(Editor);
/// impl Widget for Editor {}
///
/// pub struct Modal;
/// impl Widget for Modal {}
/// slot!(pub ModalSlot: Modal);
///
/// assert_eq!(Editor::KEY, "Editor");
/// assert_eq!(ModalSlot::KEY, "ModalSlot");
/// ```
#[macro_export]
macro_rules! slot {
    ($vis:vis $name:ident) => {
        /// Typed key for a keyed child slot.
        #[derive(Debug, Clone, Copy)]
        $vis struct $name;

        impl $crate::tree::ChildSlot for $name {
            type Widget = $name;
            const KEY: &'static str = ::std::stringify!($name);
        }
    };
    ($vis:vis $name:ident : $widget:ty) => {
        /// Typed key for a keyed child slot.
        #[derive(Debug, Clone, Copy)]
        $vis struct $name;

        impl $crate::tree::ChildSlot for $name {
            type Widget = $widget;
            const KEY: &'static str = ::std::stringify!($name);
        }
    };
}

/// The access to the runtime that every context gives this module.
///
/// The module is private, so no other crate can implement a context. Each
/// method returns a [`NodeCtx`], whose fields are private too, because a caller
/// can reach a method of a trait object without an import.
mod sealed {
    use super::{CoreContext, CoreViewContext};

    /// Read access to the runtime, bound to one node.
    pub trait ViewContext {
        /// Borrow this context as the concrete read-only one.
        fn reborrow(&self) -> CoreViewContext<'_>;
    }

    /// Mutable access to the runtime, bound to one node.
    pub trait Context: ViewContext {
        /// Borrow this context as the concrete mutable one.
        fn reborrow_mut(&mut self) -> CoreContext<'_>;
    }
}

/// Read-only context that Canopy gives a widget, such as during render, a
/// read-only command, or a poll.
///
/// The methods belong to `dyn ViewContext`, so a caller needs no import to use
/// them. Applications consume contexts supplied by Canopy and cannot implement
/// this trait themselves.
pub trait ViewContext: sealed::ViewContext {}

impl dyn ViewContext + '_ {
    /// Return the runtime that the context reads.
    ///
    /// Read the focus from `Self::focused_node` and not from here: a context
    /// that answers for a route reports the focus of that route.
    pub(crate) fn core(&self) -> &Core {
        self.reborrow().core
    }

    /// The node that the context serves: the widget being rendered, or the
    /// one whose event, command, or poll runs.
    pub fn node_id(&self) -> NodeId {
        self.reborrow().node_id
    }

    /// Return the time of the driver clock. A test that installs a
    /// [`ManualClock`](crate::testing::ManualClock) moves it.
    pub fn now(&self) -> Instant {
        self.core().clock.now()
    }

    /// Return how many inputs ended: keys, pastes, presses of a mouse button,
    /// and wheel steps. Other mouse events, such as a move of the pointer, do
    /// not count, and neither does the input that is being handled.
    ///
    /// A widget that handles one key of a sequence and waits for the next
    /// keeps this count plus one. A count above that number means that the
    /// next input went to a binding or to another widget, so the wait is over.
    pub fn input_count(&self) -> u64 {
        self.core().input_count
    }

    /// Return whether cells move: the motion settings allow motion, and the
    /// adapter shows it. Headless runs and the test harness return false
    /// unless the test turns motion on with
    /// [`Canopy::set_motion_live`](crate::Canopy::set_motion_live). A widget
    /// that animates by itself shows its state at rest when this is false.
    ///
    /// A widget whose poll asks this and gets false is polled again when motion
    /// turns on, so an animation that a poll drives needs no wake of its own to
    /// start then.
    pub fn motion_active(&self) -> bool {
        let core = self.core();
        core.motion_read.set(true);
        core.motion_active
    }

    /// Return the block mosaic characters that the application set, which
    /// sizes can depend on.
    pub fn glyphs(&self) -> Glyphs {
        self.core().glyphs
    }

    /// How the session lays out frames and scroll tracks. A widget with
    /// custom glyphs can request a local fallback through its layout.
    pub fn frame_mode(&self) -> FrameMode {
        self.core().frame_mode
    }

    /// Return the active frame policy and the latest host measurements.
    /// A request made during this turn takes effect before the next paint.
    pub fn frame_session(&self) -> FrameSession {
        let core = self.core();
        core.frame_policy.session(core)
    }

    /// Color policy and exact cell pitch of the active host.
    pub fn frame_features(&self) -> FrameFeatures {
        self.core().frame_features
    }

    /// Return the native terminal graphics capabilities discovered at startup.
    pub fn graphics(&self) -> GraphicsCapabilities {
        self.core().graphics
    }

    /// Return whether the terminal verified a fast local Kitty transfer medium
    /// (`t=s` shared memory or `t=t` temporary file) rather than remote wire
    /// chunks.
    pub fn kitty_local_transfer(&self) -> bool {
        self.core().kitty_local_transfer
    }

    /// Return the active session-wide icon rasterization defaults.
    pub fn icon_style(&self) -> IconStyle {
        self.core().icon_style
    }

    /// Return whether native image icons are enabled for this session.
    pub fn icons_enabled(&self) -> bool {
        self.core().icons_enabled
    }

    /// Return whether native image icons will actively render (Kitty `U=1`
    /// placeholders supported, icons enabled, and an icon provider installed).
    pub fn icons_active(&self) -> bool {
        let core = self.core();
        core.graphics.kitty_placeholders && core.icons_enabled && core.has_icon_provider
    }

    /// The root node of the tree.
    pub fn root_id(&self) -> NodeId {
        self.core().root
    }

    /// View information for the current node.
    pub fn view(&self) -> View {
        self.view_of(self.node_id()).unwrap_or_default()
    }

    /// View information for a specific node.
    pub fn view_of(&self, node: impl Into<NodeId>) -> Option<View> {
        self.core().nodes.get(node.into()).map(|n| n.view)
    }

    /// Layout configuration for a specific node.
    pub fn layout_of(&self, node: impl Into<NodeId>) -> Option<Layout> {
        self.core().nodes.get(node.into()).map(|n| n.layout)
    }

    /// Return what applying `op` to `node` would change, without mutating
    /// the tree.
    ///
    /// This mirrors `Context::scroll_node`, including the change a
    /// cancelled pending reveal produces. It returns `None` when the node is
    /// missing. [`Widget::accepts_intent`](crate::Widget::accepts_intent)
    /// uses this to answer for a scrollable target.
    pub fn scroll_outcome(&self, node: impl Into<NodeId>, op: ScrollOp) -> Option<ChangeOutcome> {
        self.core().scroll_outcome(node.into(), op)
    }

    /// Read a widget without extracting its slot or marking it changed.
    pub fn with_widget_dyn<R>(
        &self,
        node: impl Into<NodeId>,
        f: impl FnOnce(&dyn Widget) -> Result<R>,
    ) -> Result<R> {
        self.core().with_widget(
            node.into(),
            WidgetOperation::access("read widget"),
            |widget, _| f(widget),
        )?
    }

    /// Return the status items that the widget of `node` shows, as
    /// [`Widget::status`] reports them with a context of that node.
    pub fn status_of(&self, node: impl Into<NodeId>) -> Result<Vec<StatusItem>> {
        let node = node.into();
        let view = CoreViewContext {
            node_id: node,
            ..self.reborrow()
        };
        self.core()
            .with_widget(node, WidgetOperation::access("read status"), |widget, _| {
                widget.status(&view)
            })
    }

    /// Inspect a command call for display. A call without a target resolves
    /// from the current node. Registry and target resolution failures are
    /// returned as disabled reasons; eligibility hook failures remain errors.
    pub fn command_status(&self, call: &CommandCall) -> Result<CommandStatus> {
        commands::command_status(self.core(), self.node_id(), call)
    }

    /// Return the availability of every registered command, hidden ones
    /// included, for a call with no arguments that searches from `target`.
    ///
    /// This runs the eligibility hook of each command that has a target. A hook
    /// that fails, or that must read a widget whose callback runs now, fails
    /// the call.
    pub fn command_availability(&self, target: CommandTarget) -> Result<Vec<CommandAvailability>> {
        commands::CommandResolver::for_target(self.core(), target).availability()
    }

    /// Widget type identifier for a specific node.
    pub fn type_id_of(&self, node: impl Into<NodeId>) -> Option<TypeId> {
        self.core().nodes.get(node.into()).map(|n| n.widget_type)
    }

    /// Resolve an identity in an explicit live subtree scope.
    pub fn find_identity(&self, scope: impl Into<NodeId>, key: &str) -> Result<Option<NodeId>> {
        self.core().find_identity(scope.into(), key)
    }

    /// Return a node's independently assigned identity.
    pub fn identity(&self, node: impl Into<NodeId>) -> Option<NodeIdentity> {
        self.core()
            .nodes
            .get(node.into())
            .and_then(|entry| entry.identity.clone())
    }

    /// Stamp `node` with the widget it holds now, so later work can tell
    /// whether that widget is still there.
    pub fn widget_stamp(&self, node: impl Into<NodeId>) -> Result<WidgetStamp> {
        self.core().widget_stamp(node.into())
    }

    /// Children of a specific node in tree order.
    pub fn children_of(&self, node: impl Into<NodeId>) -> Vec<NodeId> {
        self.core()
            .nodes
            .get(node.into())
            .map(|n| n.children.clone())
            .unwrap_or_default()
    }

    /// Does the current node have focus?
    pub fn is_focused(&self) -> bool {
        self.focused_node() == Some(self.node_id())
    }

    /// Return a key that reaches `target` from the focus this context
    /// reports, if any.
    ///
    /// Discovery follows the same route as key dispatch, so a key another
    /// binding or a widget shadows is not offered. In a hook that answers for
    /// the focus of a route, such as `Widget::accepts_key`, the route starts at
    /// that focus, as `Self::focused_node` reports.
    pub fn key_for(&self, target: &BindingTarget) -> Option<Key> {
        // A context with a focus of its own answers for that focus, so the key
        // it names is one that reaches the target on that route.
        self.core()
            .key_for(self.focused_node(), target)
            .ok()
            .flatten()
    }

    /// Return the key whose binding offers an intent, while the widget answers
    /// for that intent in `Widget::accepts_intent`.
    ///
    /// A widget that reads some keys itself, such as the letters of its rows,
    /// declines an intent that one of them offers. The same intent on another
    /// key still reaches it, so it follows the bindings as they are now.
    ///
    /// It is `None` for a mouse input, for a key of an open menu, because no
    /// widget gets that key, and outside `Widget::accepts_intent`.
    pub fn offered_key(&self) -> Option<Key> {
        self.reborrow().offered_key
    }

    /// Return the currently focused node, including one not yet laid out.
    pub fn focused_node(&self) -> Option<NodeId> {
        let this = self.reborrow();
        this.focus_override.or(this.core.focus)
    }

    /// Return the node that has the focus when the open modals admit `node`:
    /// the focus now, or the node that the focus returns to when the modal
    /// that refuses `node` closes. `None` when nothing has, or gets back, the
    /// focus.
    ///
    /// A composite that gets the focus back is returned itself, because it
    /// names its child only when the modal closes. A node that left the tree or
    /// is hidden is replaced by its nearest ancestor that is there and shows.
    /// To ask whether a region gets the focus back, call `Self::keeps_focus`.
    pub fn returning_focus(&self, node: impl Into<NodeId>) -> Option<NodeId> {
        self.core()
            .returning_focus(node.into(), self.focused_node())
    }

    /// Does the current node hold mouse capture?
    pub fn has_mouse_capture(&self) -> bool {
        self.core().mouse_capture == Some(self.node_id())
    }

    /// Return whether the focus is at `node` or below it, or comes back there
    /// when the open modal closes.
    ///
    /// Without a modal, this is `Self::is_on_focus_path`. Under one, a pane
    /// that opened the modal keeps the focus, and a region that only holds the
    /// modal does not. A widget that moves the keys inside its own region asks
    /// this first, so that it does not take them from another region.
    pub fn keeps_focus(&self, node: impl Into<NodeId>) -> bool {
        let node = node.into();
        self.returning_focus(node)
            .is_some_and(|focus| self.is_within(focus, node))
    }

    /// Return whether the focus is at `node` or below it now.
    ///
    /// The focus of an open modal is in the modal. So this is false for the
    /// pane that gets the focus back, and true for a region that holds the
    /// modal. To look through the modal, call `Self::keeps_focus`.
    pub fn is_on_focus_path(&self, node: impl Into<NodeId>) -> bool {
        self.focused_within(node).is_some()
    }

    /// Return the focused node when it lies in the subtree rooted at `root`,
    /// `root` included.
    pub fn focused_within(&self, root: impl Into<NodeId>) -> Option<NodeId> {
        let root = root.into();
        self.focused_node()
            .filter(|focus| self.is_within(*focus, root))
    }

    /// Return whether `node` is `root` or lies in the subtree below it.
    pub fn is_within(&self, node: impl Into<NodeId>, root: impl Into<NodeId>) -> bool {
        self.core().is_ancestor_or_self(root.into(), node.into())
    }

    /// Return the parent of a node, or `None` if it is the root or not found.
    pub fn parent_of(&self, node: impl Into<NodeId>) -> Option<NodeId> {
        self.core().nodes.get(node.into()).and_then(|n| n.parent)
    }

    /// Return whether a node exists and is attached to the root tree.
    pub fn is_attached(&self, node: impl Into<NodeId>) -> bool {
        self.core().is_attached_to_root(node.into())
    }

    /// Whether a modal is open. A modal whose close is queued reads closed
    /// at once, though its scope stays until the dispatch that closes it
    /// ends; a failure that discards the close gives back an open modal.
    pub fn modal_is_open(&self, token: ModalToken) -> bool {
        self.core().modal_is_open(token)
    }

    /// Whether a modal's scope is gone: closed, hidden, retired with an older
    /// modal, or retired with its owner. A modal whose close is queued is not
    /// retired yet.
    pub fn modal_retired(&self, token: ModalToken) -> bool {
        self.core().modal_retired(token)
    }

    /// Whether the top modal admits `node`, so it can receive input and own
    /// a new modal. Every node is admitted while no modal is open.
    pub fn modal_admits(&self, node: impl Into<NodeId>) -> bool {
        self.core().modal_admits(node.into())
    }

    /// Return the owner for an overlay modal that the current node opens now:
    /// the current node, or, when an open modal refuses it, that modal.
    ///
    /// The overlay then closes with the modal that it covers. A modal whose
    /// close is queued does not count, so an overlay that must wait for that
    /// close fails to open with [`Error::ModalClosing`].
    pub fn overlay_owner(&self) -> NodeId {
        self.core().overlay_modal_owner(self.node_id())
    }

    /// Return the notice log, which also answers which notices show: each as
    /// a toast in its time.
    pub fn notice_log(&self) -> &NoticeLog {
        &self.core().notices
    }

    /// Return the path for a node relative to a root.
    pub fn path_of(&self, root: impl Into<NodeId>, node: impl Into<NodeId>) -> Path {
        self.core().path_of(root.into(), node.into())
    }

    /// Return a keyed child relative to a specific parent node.
    pub fn child_slot_of(&self, parent: impl Into<NodeId>, key: &str) -> Option<NodeId> {
        self.core().child_slot(parent.into(), key)
    }

    /// Find all nodes whose paths match the filter, relative to the current
    /// node.
    ///
    /// The filter is normalized to match full paths. An invalid filter returns
    /// the parse error.
    pub fn find_nodes(&self, path_filter: &str) -> Result<Vec<NodeId>> {
        let filter = PathFilter::normalized(path_filter)?;
        Ok(matching_nodes(self, &filter).collect())
    }

    /// Read a runtime-checked widget node.
    ///
    /// This is the read path: it borrows the widget in place and does not
    /// invalidate layout or paint. Use `Context::with_widget_mut` to
    /// change a widget. A node of another widget type fails with
    /// [`Error::NodeTypeMismatch`].
    pub fn with_widget<W: Widget + 'static, R>(
        &self,
        node: impl Into<NodeId>,
        f: impl FnOnce(&W) -> Result<R>,
    ) -> Result<R> {
        let node = node.into();
        checked_typed_id::<W>(self, node)?;
        self.with_widget_dyn(node, |widget| {
            let widget = (widget as &dyn Any)
                .downcast_ref::<W>()
                .ok_or_else(|| type_mismatch::<W>(node))?;
            f(widget)
        })
    }

    /// Validate an untyped node ID and return its typed form.
    pub fn typed_id<W: Widget + 'static>(&self, node: impl Into<NodeId>) -> Result<TypedId<W>> {
        checked_typed_id(self, node.into())
    }

    /// Iterate the widgets of type `W` below `root` in pre-order. `root`
    /// itself is not included.
    pub fn descendants<W: Widget + 'static>(
        &self,
        root: impl Into<NodeId>,
    ) -> impl Iterator<Item = TypedId<W>> + '_ {
        preorder_from(self, root.into())
            .skip(1)
            .filter(|id| self.type_id_of(*id) == Some(TypeId::of::<W>()))
            .map(TypedId::new)
    }

    /// Return the unique widget of type `W` below `root`. More than one match
    /// is an error.
    pub fn unique_descendant<W: Widget + 'static>(
        &self,
        root: impl Into<NodeId>,
    ) -> Result<Option<TypedId<W>>> {
        let mut found = self.descendants::<W>(root);
        let first = found.next();
        if found.next().is_some() {
            return Err(Error::MultipleMatches);
        }
        Ok(first)
    }
}

/// Walk a subtree in pre-order, root first, children in declaration order.
fn preorder_from(ctx: &dyn ViewContext, root: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    let mut stack = vec![root];
    iter::from_fn(move || {
        let id = stack.pop()?;
        for child in ctx.children_of(id).into_iter().rev() {
            stack.push(child);
        }
        Some(id)
    })
}

/// Walk the current node's subtree, yielding nodes whose path matches the
/// filter.
pub fn matching_nodes<'a>(
    ctx: &'a dyn ViewContext,
    path_filter: &'a PathFilter,
) -> impl Iterator<Item = NodeId> + 'a {
    let root = ctx.node_id();
    preorder_from(ctx, root)
        .filter(move |id| path_filter.check_match(&ctx.path_of(root, *id)).is_some())
}

/// Return the widget of `node` as its concrete type `W`.
fn downcast_widget<W: Widget + 'static>(widget: &mut dyn Widget, node: NodeId) -> Result<&mut W> {
    (widget as &mut dyn Any)
        .downcast_mut::<W>()
        .ok_or_else(|| type_mismatch::<W>(node))
}

/// Validate one raw node ID against a requested widget type.
fn checked_typed_id<W: Widget + 'static>(
    ctx: &dyn ViewContext,
    node: NodeId,
) -> Result<TypedId<W>> {
    let actual = ctx.type_id_of(node).ok_or(Error::NodeNotFound(node))?;
    if actual != TypeId::of::<W>() {
        return Err(type_mismatch::<W>(node));
    }
    Ok(TypedId::new(node))
}

/// Name what a search for a widget of the type `W` did not find.
pub fn no_widget<W: Widget + 'static>() -> String {
    format!("a widget of the type `{}`", type_name::<W>())
}

/// Report a widget of another type as a type mismatch.
fn type_mismatch<W: Widget + 'static>(node: NodeId) -> Error {
    Error::NodeTypeMismatch {
        node,
        expected: type_name::<W>(),
    }
}

/// What became of a call to a widget that may be busy, from
/// `Context::with_widget_mut_or_post`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// The call ran at once.
    Ran,
    /// The widget was busy, and the call runs as the outermost dispatch
    /// completes.
    Posted,
    /// The stamp had expired, so the call did not run.
    Expired,
}

/// Subtree used by a focus traversal operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusScope {
    /// The current widget's subtree.
    Current,
    /// The complete widget tree.
    Root,
    /// A subtree rooted at an explicit node.
    Node(NodeId),
}

/// Direction for focus movement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, crate::ScriptEnum)]
pub enum FocusDirection {
    /// Move to the next focusable node.
    Next,
    /// Move to the previous focusable node.
    Prev,
    /// Move focus up.
    Up,
    /// Move focus down.
    Down,
    /// Move focus left.
    Left,
    /// Move focus right.
    Right,
}

/// Direction of a line or page scroll.
#[derive(Debug, Clone, Copy, PartialEq, Eq, crate::ScriptEnum)]
pub enum ScrollDirection {
    /// Toward the top of the canvas.
    Up,
    /// Toward the bottom of the canvas.
    Down,
    /// Toward the left edge of the canvas.
    Left,
    /// Toward the right edge of the canvas.
    Right,
}

impl ScrollDirection {
    /// Move `scroll` `amount` cells in this direction, saturating at the
    /// offset range.
    fn step(self, scroll: Point, amount: u32) -> Point {
        let Point { x, y } = scroll;
        match self {
            Self::Up => Point {
                x,
                y: y.saturating_sub(amount),
            },
            Self::Down => Point {
                x,
                y: y.saturating_add(amount),
            },
            Self::Left => Point {
                x: x.saturating_sub(amount),
                y,
            },
            Self::Right => Point {
                x: x.saturating_add(amount),
                y,
            },
        }
    }
}

/// One scroll of a view. Every operation clamps the result to the canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollOp {
    /// Scroll to an absolute offset.
    To(Point),
    /// Scroll by a signed offset.
    By(i32, i32),
    /// Scroll a number of lines in a direction.
    Lines(ScrollDirection, u32),
    /// Scroll a number of pages in a direction. A page is the view extent on
    /// that axis less one line, so consecutive pages keep one line of
    /// overlap.
    Pages(ScrollDirection, u32),
    /// Scroll to the top of the canvas, and keep the horizontal offset.
    Top,
    /// Scroll to the bottom of the canvas, and keep the horizontal offset.
    Bottom,
}

impl ScrollOp {
    /// Page vertically by a signed count: negative moves up, positive moves
    /// down, and zero stays put.
    pub fn pages(delta: i32) -> Self {
        let direction = if delta < 0 {
            ScrollDirection::Up
        } else {
            ScrollDirection::Down
        };
        Self::Pages(direction, delta.unsigned_abs())
    }

    /// Return the unclamped offset this operation targets from `scroll` in a
    /// view of `size`.
    pub(crate) fn target(self, scroll: Point, size: Size) -> Point {
        match self {
            Self::To(point) => point,
            Self::By(x, y) => scroll.translate(x.into(), y.into()),
            Self::Lines(direction, count) => direction.step(scroll, count),
            Self::Pages(direction, count) => {
                let extent = match direction {
                    ScrollDirection::Up | ScrollDirection::Down => size.h,
                    ScrollDirection::Left | ScrollDirection::Right => size.w,
                };
                let page = extent.saturating_sub(1).max(1);
                direction.step(scroll, page.saturating_mul(count))
            }
            Self::Top => Point { x: scroll.x, y: 0 },
            Self::Bottom => Point {
                x: scroll.x,
                y: u32::MAX,
            },
        }
    }
}

/// How a reveal places a rectangle inside a viewport.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RevealAlign {
    /// Make the smallest move that shows the rectangle. A viewport that
    /// already lies inside a larger rectangle stays where it is.
    #[default]
    Nearest,
    /// Center each axis on which the rectangle is shorter than the viewport,
    /// and use `Nearest` on the others.
    Center,
    /// Place the rectangle's start `context` cells past the viewport origin,
    /// reducing context to keep a fitting rectangle visible in the settled
    /// viewport, and clamping to the scrollable range. Only the vertical axis
    /// offsets; the horizontal axis uses `Nearest`.
    Top(u32),
}

impl FocusScope {
    /// Resolve this scope against a node-bound context.
    fn resolve(self, context: &dyn ViewContext) -> NodeId {
        match self {
            Self::Current => context.node_id(),
            Self::Root => context.root_id(),
            Self::Node(node) => node,
        }
    }
}

/// Mutable context available to widgets during event handling.
///
/// The methods belong to `dyn Context`, which also has every method of
/// [`ViewContext`], so a caller needs no import to use them. Applications
/// consume contexts supplied by Canopy and cannot implement this trait
/// themselves.
pub trait Context: ViewContext + sealed::Context {}

impl dyn Context + '_ {
    /// Return the runtime that the context changes.
    pub(crate) fn core_mut(&mut self) -> &mut Core {
        self.reborrow_mut().core
    }

    /// Request glyphs or restore automatic selection on a live terminal.
    /// The last request in a turn wins. Automatic selection always respects
    /// startup flags and the latest probe. For a preview use
    /// [`Self::set_frame_preview`] instead.
    pub fn set_frame_preference(&mut self, preference: FramePreference) -> Result<()> {
        let core = self.core_mut();
        if core.frame_policy.host.is_none() {
            return Err(Error::Invalid(
                "frame preferences require a live terminal".into(),
            ));
        }
        core.frame_policy.pending =
            (preference != core.frame_policy.preference).then_some(FrameRequest::Live(preference));
        Ok(())
    }

    /// Simulate a frame mode for the next paint. A live terminal rejects
    /// previews because they could enable unsupported operations.
    pub fn set_frame_preview(&mut self, mode: FrameMode) -> Result<()> {
        let core = self.core_mut();
        if core.frame_policy.host.is_some() {
            return Err(Error::Invalid(
                "frame previews require a headless host".into(),
            ));
        }
        core.frame_policy.pending =
            (mode != core.frame_mode).then_some(FrameRequest::Preview(mode));
        Ok(())
    }

    /// Assign a unique identity within a containing subtree scope.
    pub fn set_identity(
        &mut self,
        node: impl Into<NodeId>,
        scope: impl Into<NodeId>,
        key: &str,
    ) -> Result<()> {
        self.core_mut().set_identity(node.into(), scope.into(), key)
    }

    /// Remove the identity of a live node.
    pub fn clear_identity(&mut self, node: impl Into<NodeId>) -> Result<()> {
        self.core_mut().clear_identity(node.into())
    }

    /// Focus an attached node now.
    ///
    /// Fails and changes nothing while a modal refuses the node, as when a
    /// script or a timer runs under an open dialog. A caller that cannot rule
    /// that out calls [`Self::focus_when_admitted`]. This takes the node as it
    /// is, and asks neither whether it
    /// [takes the focus](crate::Widget::accept_focus) nor for its
    /// [`Widget::focus_target`](crate::Widget::focus_target). A node that
    /// declines the focus holds it until the next layout, which passes it to
    /// that target, or else to the next node that takes it.
    pub fn set_focus(&mut self, node: impl Into<NodeId>) -> Result<ChangeOutcome> {
        self.core_mut().set_focus(node.into())
    }

    /// Give `node` the focus, now or as soon as the open modals admit it.
    ///
    /// While a modal refuses the node, this replaces the node that takes the
    /// focus when that modal closes. A later call replaces an earlier one.
    /// `node` may be a composite, which passes the focus to its
    /// [`Widget::focus_target`](crate::Widget::focus_target) before the next
    /// input. Under a modal it is asked when the modal closes, so it answers
    /// for the state of that moment. When the node has left the tree by then,
    /// or nothing in it takes focus, its nearest ancestor that can takes its
    /// place.
    ///
    /// The close may be queued already. A dispatch that fails drops its queued
    /// close but keeps the new target, so call this after what can fail. Fails
    /// and changes nothing when `node` is missing or detached.
    pub fn focus_when_admitted(&mut self, node: impl Into<NodeId>) -> Result<()> {
        self.core_mut().focus_when_admitted(node.into())
    }

    /// Move focus in a direction within an explicit scope. Focus stays where
    /// it is when the scope has no node to move it to.
    pub fn focus_move(
        &mut self,
        scope: FocusScope,
        direction: FocusDirection,
    ) -> Result<ChangeOutcome> {
        let root = scope.resolve(self);
        self.core_mut().focus_move(root, direction)
    }

    /// Focus the first focusable node within an explicit scope.
    pub fn focus_first(&mut self, scope: FocusScope) -> Result<ChangeOutcome> {
        let root = scope.resolve(self);
        self.core_mut().focus_first(root)
    }

    /// Capture mouse events for the current node.
    pub fn capture_mouse(&mut self) -> Result<ChangeOutcome> {
        let this = self.reborrow_mut();
        this.core.capture_mouse(this.node_id)
    }

    /// Release mouse capture if held by the current node.
    pub fn release_mouse(&mut self) -> Result<ChangeOutcome> {
        let this = self.reborrow_mut();
        this.core.release_mouse(this.node_id)
    }

    /// Return effective key bindings for a node or the current focus.
    pub fn available_bindings(&self, node: Option<NodeId>) -> Result<BindingSnapshot> {
        self.core().available_bindings(node)
    }

    /// Return the key bindings `menu` would offer from a node or the current
    /// focus, if it opened now.
    ///
    /// The result is what the menu's panel would list. A menu that could not
    /// open now offers nothing.
    pub fn menu_bindings(
        &self,
        node: Option<NodeId>,
        menu: &str,
    ) -> Result<Vec<AvailableBinding<Key>>> {
        self.core().menu_bindings(node, menu)
    }

    /// Return the menu that waits for its key, absent while an open modal
    /// suspends menus.
    pub fn menu(&self) -> Option<String> {
        self.core().open_menu_name().map(str::to_string)
    }

    /// Open a modal that owns focus, input admission, and visual effects.
    ///
    /// While the close of a modal is queued, an open fails, because that close
    /// would also end the new modal. The error is [`Error::ModalClosing`] when
    /// the same open can succeed after the close commits.
    pub fn open_modal(&mut self, options: ModalOptions) -> Result<ModalToken> {
        self.core_mut().open_modal(options)
    }

    /// Close this scope and its nested scopes after active callbacks return.
    ///
    /// The modal reads closed at once. Opening it again before the close
    /// commits fails with [`Error::ModalClosing`].
    pub fn close_modal(&mut self, token: ModalToken) -> Result<()> {
        self.core_mut().close_modal_after_dispatch(token)
    }

    /// Wake `handle` once when the scope of `token` ends for any reason: a
    /// close, a hidden modal, retirement with an older modal, or removal of
    /// its owner. A scope that is already gone wakes it at once.
    ///
    /// The wake follows the commit of the removal, after the dispatch that
    /// closes the modal, so a close that a failure discards wakes nothing.
    /// The owner reads `ViewContext::modal_retired` in its poll.
    pub fn wake_on_modal_close(&mut self, token: ModalToken, handle: NodeWakeHandle) -> Result<()> {
        self.core_mut().wake_on_modal_close(token, handle)
    }

    /// Scroll this node's view.
    ///
    /// Scrolling moves the view at once. It supersedes older reveal requests
    /// for this view, even when the offset does not change.
    pub fn scroll(&mut self, op: ScrollOp) -> ChangeOutcome {
        let this = self.reborrow_mut();
        this.core.scroll(this.node_id, op)
    }

    /// Scroll an attached node's view.
    ///
    /// Owners of scrollbars use this to move the node they display. The
    /// offset is clamped as `Context::scroll` clamps it. Returns an error
    /// when the node is missing or detached.
    pub fn scroll_node(&mut self, node: impl Into<NodeId>, op: ScrollOp) -> Result<ChangeOutcome> {
        self.core_mut().scroll_node(node.into(), op)
    }

    /// Reveal a rectangle of this node's canvas once layout settles.
    ///
    /// The request replaces this node's pending area or anchor request. It
    /// waits while the node is hidden, detached, zero-sized, or outside the
    /// active modal region, and a later scroll or reveal of this view
    /// supersedes it. Empty areas do nothing. Returns whether the pending
    /// request changed.
    pub fn reveal_area(&mut self, area: Rect, align: RevealAlign) -> ChangeOutcome {
        let this = self.reborrow_mut();
        this.core
            .reveal_in(this.node_id, RevealTarget::Area(area), align)
    }

    /// Reveal this node's logical anchor once layout settles.
    ///
    /// Layout asks [`Widget::reveal_anchor`] for the anchor using the final
    /// content size, so changes made in the same turn count. Otherwise this
    /// behaves as `Context::reveal_area`.
    pub fn reveal_anchor(&mut self, align: RevealAlign) -> ChangeOutcome {
        let this = self.reborrow_mut();
        this.core
            .reveal_in(this.node_id, RevealTarget::Anchor, align)
    }

    /// Reveal a node's outer rectangle in its ancestor views once layout
    /// settles.
    ///
    /// Each view from the node's parent out to the active modal region or the
    /// root shows what the view inside it left visible. A later scroll or
    /// reveal of a shared view wins there without affecting other views. The
    /// request waits while the node is hidden, detached, or outside the modal
    /// region. Returns an error when the node does not exist.
    pub fn reveal_node(
        &mut self,
        node: impl Into<NodeId>,
        align: RevealAlign,
    ) -> Result<ChangeOutcome> {
        self.core_mut().reveal_node(node.into(), align)
    }

    /// Reveal one rectangle of a node in its ancestor views once layout
    /// settles.
    ///
    /// `area` is in the node's outer coordinates, from its top left, and the
    /// part outside the node does not count. Otherwise this behaves as
    /// `Context::reveal_node`, so a node can show one part of itself, such
    /// as a row, in the views around it. Empty areas do nothing.
    pub fn reveal_node_area(
        &mut self,
        node: impl Into<NodeId>,
        area: Rect,
        align: RevealAlign,
    ) -> Result<ChangeOutcome> {
        self.core_mut().reveal_node_area(node.into(), area, align)
    }

    /// Replace persistent parent constraints without replacing widget layout
    /// fields.
    pub fn set_layout_override(
        &mut self,
        node: impl Into<NodeId>,
        overrides: LayoutOverride,
    ) -> Result<()> {
        self.core_mut().set_layout_override(node.into(), overrides)
    }

    /// Keep the content of `node` above `floor` while `floor` shows, or
    /// clear the floor with `None`.
    ///
    /// After each layout, the bottom padding of `node` grows to cover the
    /// rows from the top edge of `floor` to the bottom of `node`, so content
    /// that a column aligns to the end rests just above the floor. The
    /// padding never shrinks below the widget's own. A floor that is
    /// detached, hidden, or empty sets no padding, and the floor follows
    /// every change of its view. Use it for an overlay, such as a stack of
    /// toasts, that must not cover a band of the application, such as an
    /// editor at the bottom of the window. The floor's place must not depend
    /// on `node`.
    pub fn set_layout_floor(
        &mut self,
        node: impl Into<NodeId>,
        floor: Option<NodeId>,
    ) -> Result<()> {
        self.core_mut().set_layout_floor(node.into(), floor)
    }

    /// Place the content of `node` against `anchor`, or stop with `None`.
    ///
    /// After each layout, the content box of `node` becomes a rectangle by the
    /// anchor: as large as the content needs, at least as wide as the anchor,
    /// and never past the box that `node` has without the anchor. It lies below
    /// the anchor when it fits there or when there is at least as much room as
    /// above, and otherwise above it. It starts at the left edge of the anchor,
    /// and moves left when it would pass the right edge. A side with too little
    /// room cuts its height, and the content then scrolls.
    ///
    /// The content is centered while the anchor is hidden, detached, removed,
    /// or out of view, and while it leaves no row above or below it. Only the
    /// part of the anchor that shows counts.
    ///
    /// `node` must cover the area that the content may use, as an overlay does.
    /// The anchor's place must not depend on `node`, and the anchor must not
    /// lie in the content of another anchored node that lays out in the same
    /// pass.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NodeNotFound`] when `node` does not exist. The anchor
    /// is not checked, since it may attach later.
    pub fn set_layout_anchor(
        &mut self,
        node: impl Into<NodeId>,
        anchor: Option<NodeId>,
    ) -> Result<()> {
        self.core_mut().set_layout_anchor(node.into(), anchor)
    }

    /// Create a new widget node detached from the tree. The node takes the
    /// widget's own name, and no layer.
    pub fn create_detached_boxed(&mut self, widget: Box<dyn Widget>) -> Result<NodeId> {
        self.core_mut().create_node(widget, None, None)
    }

    /// Run immediate mutations with structural rollback on error.
    ///
    /// Rollback restores arena metadata, topology, slots, layouts, views,
    /// lifecycle flags, scoped identities, modals, root, focus, mouse capture,
    /// focus recovery hints, exit requests, and the pending theme switch.
    /// Each failed nested edit restores its own structural checkpoint.
    ///
    /// Widget cells are shared with the checkpoint: widget-owned mutations
    /// survive. Binding registration and external effects also survive and
    /// require explicit compensation. Cleanup hooks must be safe to repeat.
    /// This is not a widget state or database transaction.
    pub fn edit_structure<R>(
        &mut self,
        edit: impl FnOnce(&mut dyn Context) -> Result<R>,
    ) -> Result<R> {
        let node_id = self.node_id();
        self.core_mut().with_tree_edit("context tree edit", |core| {
            edit(&mut CoreContext::new(core, node_id))
        })
    }

    /// Execute a closure with mutable access to a widget and its node-bound
    /// context.
    pub fn with_widget_dyn_mut<R>(
        &mut self,
        node: impl Into<NodeId>,
        f: impl FnOnce(&mut dyn Widget, &mut dyn Context) -> Result<R>,
    ) -> Result<R> {
        self.core_mut().with_widget_ctx(node.into(), f)?
    }

    /// Dispatch a command call. A call without a target resolves from the
    /// current node.
    ///
    /// The command runs now, inside this callback, so it cannot remove or
    /// replace the widget whose callback is running. A widget that notifies
    /// its host uses `Context::post` instead.
    pub fn dispatch(&mut self, call: &CommandCall) -> StdResult<ArgValue, CommandError> {
        let this = self.reborrow_mut();
        commands::dispatch(this.core, this.node_id, call)
    }

    /// Return the scrollbar hit that started this mouse route. A captured
    /// drag keeps using its original target and offset outside the track.
    pub fn track_hit(&self) -> Option<TrackHit> {
        self.core()
            .track_hit
            .filter(|hit| hit.track.owner == self.node_id())
    }

    /// Return the event being handled, for injection.
    pub fn current_event(&self) -> Option<&Event> {
        self.core().current_event()
    }

    /// Return the event being handled when it is a mouse event, for
    /// injection.
    pub fn current_mouse_event(&self) -> Option<MouseEvent> {
        match self.current_event()? {
            Event::Mouse(mouse) => Some(*mouse),
            _ => None,
        }
    }

    /// Attach a detached child to a parent.
    pub fn attach(&mut self, parent: impl Into<NodeId>, child: impl Into<NodeId>) -> Result<()> {
        self.core_mut().attach(parent.into(), child.into())
    }

    /// Attach a detached child to a parent using a unique key.
    pub fn attach_slot(
        &mut self,
        parent: impl Into<NodeId>,
        key: &str,
        child: impl Into<NodeId>,
    ) -> Result<()> {
        self.core_mut()
            .attach_slot(parent.into(), key, child.into())
    }

    /// Detach a child from its parent.
    pub fn detach(&mut self, child: impl Into<NodeId>) -> Result<()> {
        self.core_mut().detach(child.into())
    }

    /// Remove a node and all descendants from the arena.
    ///
    /// Fails while a callback of a widget in the subtree runs, as when a
    /// command removes its own node or an ancestor. Such a command asks for the
    /// removal with `Self::remove_after_dispatch`, or posts a call with
    /// `Self::post` to a host outside the subtree, which then removes it.
    pub fn remove_subtree(&mut self, node: impl Into<NodeId>) -> Result<()> {
        self.core_mut().remove_subtree(node.into())
    }

    /// Remove the current incarnation of `node` after the outer dispatch
    /// succeeds. Failed dispatches discard their requests. Missing or
    /// replaced targets are harmless. Lifecycle hooks run after active widget
    /// cells are restored. The shared batch accepts at most 1024 requests.
    /// Overflow returns an error without running removals or discarding
    /// previously accepted requests.
    pub fn remove_after_dispatch(&mut self, node: impl Into<NodeId>) -> Result<()> {
        self.core_mut().remove_after_dispatch(node.into())
    }

    /// Run `call` when the outermost dispatch completes, after every callback
    /// that led to this one has returned.
    ///
    /// A widget notifies its host this way, so the host's command can read,
    /// change, or remove the widget that posted it. Delivery is synchronous:
    /// it happens as the outermost dispatch boundary completes, not on a later
    /// turn. A call without a target resolves from the current node.
    ///
    /// The target resolves now, as `Context::dispatch` would resolve it, and
    /// the arguments are checked now, so a malformed call, an unknown command,
    /// or a missing owner fails here. The call keeps the event in scope for its
    /// injections, and it runs on exactly the node it resolved to. That node
    /// is borrowed while its command runs, so the command cannot remove its own
    /// node or an ancestor: use `Context::remove_after_dispatch` for that.
    ///
    /// A failed dispatch discards the calls it posted. A target that is gone or
    /// replaced when the call would run drops the call. A node argument has no
    /// such protection, and a removed one fails delivery. The first failure
    /// stops the drain and discards the requests behind it; it undoes neither
    /// widget state nor outside effects. From input, a failure that is a notice
    /// shows as one. One dispatch runs at most 1,024 posted calls.
    pub fn post(&mut self, call: &CommandCall) -> Result<()> {
        let this = self.reborrow_mut();
        this.core.post(this.node_id, call)
    }

    /// Post a notice to the notice log.
    ///
    /// The notice joins the completion queue beside posted calls and modal
    /// closes, so a dispatch that fails drops the notices it queued. The queue
    /// drains in order and does not roll back: a notice that it applied stays
    /// when a later posted call fails, so queue an outcome after the work it
    /// reports. Outside a dispatch the notice posts at once. Every notice
    /// shows as a toast for its duration, which its level sets unless the
    /// post names another.
    ///
    /// # Errors
    ///
    /// The queue refuses work while the tree removes a node, so a
    /// `pre_remove` or `on_unmount` hook cannot post a notice.
    pub fn notify(&mut self, post: NoticePost) -> Result<()> {
        self.core_mut().notify_after_dispatch(post)
    }

    /// Put `clip` on the clipboard, at once.
    ///
    /// A copy is not part of the tree, so a dispatch that fails later does not
    /// undo it. It posts no notice. Where it goes depends on the run; see
    /// [`desktop`](crate::desktop). A lifecycle hook can copy too.
    ///
    /// # Errors
    ///
    /// Fails when the desktop does not take the copy, and for an image whose
    /// bytes do not match its size.
    pub fn copy(&mut self, clip: impl Into<Clip>) -> Result<()> {
        self.core_mut().desktop.copy(clip.into())
    }

    /// Open `url` in the user's browser or mail program, at once.
    ///
    /// Like a copy, it is not undone and posts no notice, and where it goes
    /// depends on the run.
    ///
    /// The stock service hands the URL to `open` on macOS and to `xdg-open` on
    /// other systems, and does not wait for it. The browser gets no part of the
    /// terminal, so a text browser cannot open there. When the program then
    /// reports a failure, the runtime posts an error notice.
    ///
    /// # Errors
    ///
    /// Fails when the desktop does not take the URL. The stock service takes
    /// `http`, `https`, and `mailto` URLs that hold no white space, and fails
    /// when it cannot start the program.
    pub fn open_url(&mut self, url: &str) -> Result<()> {
        self.core_mut().desktop.open_url(url)
    }

    /// End the toast of `id` before its time, as a click on it does. The log
    /// keeps the notice. Returns whether the toast showed.
    pub fn end_toast(&mut self, id: NoticeId) -> bool {
        let now = self.now();
        self.core_mut().notices.end_toast(id, now)
    }

    /// Capture a thread-safe wake handle for this widget's work lifetime.
    /// Attachment handles require this node to be attached when acquired.
    pub fn wake_handle(&self, lifetime: PollLifetime) -> Result<NodeWakeHandle> {
        self.core().wake_handle(self.node_id(), lifetime)
    }

    /// Request one cell in screen coordinates. A successful publication
    /// sends a detached copy before waking this widget to poll it. The
    /// receiver disconnects if another request replaces this one.
    pub fn watch_frame_cell(&mut self, point: Point) -> Result<Receiver<Arc<FrameCell>>> {
        let wake = self.wake_handle(PollLifetime::Node)?;
        let (sender, receiver) = wake_channel(wake, 1);
        let core = self.core_mut();
        let screen = core.nodes[core.root].view.outer;
        core.trace
            .request(point, Size::new(screen.w, screen.h), Some(sender))?;
        core.invalidate(crate::Invalidation::Paint);
        Ok(receiver)
    }

    /// Poll this widget once, soon, without waiting for its poll interval.
    /// Requests coalesce until the poll runs.
    pub fn request_poll(&mut self) -> Result<()> {
        self.wake_handle(PollLifetime::Node)?.wake()?;
        Ok(())
    }

    /// Poll this widget soon whenever the scroll offset of `node` changes.
    ///
    /// Any change counts: a wheel or key default action, a command, a call
    /// such as `Self::scroll_node`, a reveal, or a layout that clamps the
    /// offset. A scroll that moves nothing does not poll. Polls coalesce as
    /// for `Self::request_poll`, and the poll reads the new offset from
    /// `ViewContext::view_of`.
    ///
    /// A layout limits the offset when the canvas gets smaller, as when text
    /// wraps onto fewer lines in a wider view, or when the view gets larger.
    /// The new offset does not say that this happened. A widget that must tell
    /// it from a scroll keeps the last offset, and passes it to
    /// [`View::clamp_scroll`] of the new view. If the result is the new offset,
    /// the layout can account for the change. Otherwise a scroll or a reveal
    /// moved the node, or two layouts did: a poll that `Self::observe_layout`
    /// asks for can change the canvas or the view again in the same frame.
    ///
    /// The observation ends when either node is removed, or when this
    /// node's widget is replaced. Observing the same node again has no
    /// effect. Fails when `node` does not exist.
    pub fn observe_scroll(&mut self, node: impl Into<NodeId>) -> Result<()> {
        let this = self.reborrow_mut();
        this.core.observe_scroll(this.node_id, node.into())
    }

    /// Poll this widget after a layout that changes the size of `node`, before
    /// the frame paints, so the frame shows what the poll does with the size.
    ///
    /// The size is that of the node's outer rectangle and of its content, and
    /// the poll reads it from `ViewContext::view_of`. A move, a scroll, and a
    /// change of the canvas do not count. The layout that changes the size can
    /// also limit the scroll offset of `node` before the poll, which
    /// `Self::observe_scroll` describes. The first layout after this call
    /// always counts. A hidden node has an empty size. A detached node has no
    /// layout, so nothing counts until it is attached.
    ///
    /// The poll runs once in a frame, however many nodes changed, and may
    /// change the layout, which then runs once more. A size that this second
    /// layout changes polls in the next frame, so a poll that never settles
    /// repaints without end. The result of the poll sets the interval of the
    /// widget, as that of each poll does.
    ///
    /// The observation ends when either node is removed, or when this
    /// node's widget is replaced. Observing the same node again has no
    /// effect. Fails when `node` does not exist.
    pub fn observe_layout(&mut self, node: impl Into<NodeId>) -> Result<()> {
        let this = self.reborrow_mut();
        this.core.observe_layout(this.node_id, node.into())
    }

    /// Replace the children list for a parent node.
    ///
    /// The list reorders the current children and may add new ones. Omitting
    /// a current child is an error: detach or remove it first.
    pub fn set_children(&mut self, parent: impl Into<NodeId>, children: Vec<NodeId>) -> Result<()> {
        self.core_mut().set_children(parent.into(), children)
    }

    /// Set a node's visibility.
    ///
    /// Hiding a node closes an open modal inside it, because a modal that
    /// nobody sees would still take every key. The modal does not open again
    /// with the node.
    pub fn set_hidden(&mut self, node: impl Into<NodeId>, hidden: bool) -> Result<ChangeOutcome> {
        self.core_mut().set_hidden(node.into(), hidden)
    }

    /// Request a cooperative shutdown with the provided status code.
    pub fn exit(&mut self, code: i32) {
        self.core_mut().request_exit(code);
    }

    /// Hold the keymap `mode` for this node, and make it the newest held
    /// mode. A mode that is already held moves to the top. A widget uses this
    /// to give keys a meaning in one state only: a key that the newest mode
    /// does not bind falls through to the older modes, then to the default
    /// bindings, then to the widgets.
    ///
    /// The mode is active while one of its holders is on the focus path. The
    /// root's context holds a mode everywhere, as `canopy.enter_mode` does.
    /// A removed node drops its holds.
    ///
    /// # Errors
    ///
    /// Fails for an empty name, and for the name of a menu that waits for its
    /// key. A failed call changes nothing.
    pub fn enter_mode(&mut self, mode: &str) -> Result<()> {
        let this = self.reborrow_mut();
        this.core.enter_mode(mode, this.node_id)
    }

    /// Make this node the owner of the overlay node `overlay`, a child of
    /// the root or a descendant of this node. When this node is removed, or
    /// its widget replaced, the overlay node is removed too. The root owns
    /// nothing, since it is never removed.
    ///
    /// An overlay paints on its own surface, so the text behind it shows
    /// through the top and bottom rules of its frame. A descendant keeps its
    /// place in the input route of this node.
    ///
    /// # Errors
    ///
    /// Fails when either node does not exist.
    pub fn own_overlay(&mut self, overlay: impl Into<NodeId>) -> Result<()> {
        let this = self.reborrow_mut();
        if this.node_id == this.core.root {
            return Ok(());
        }
        this.core.set_overlay_owner(overlay.into(), this.node_id)
    }

    /// Drop this node's hold on the keymap `mode`. The mode stays held while
    /// another node holds it. Leaving a mode that this node does not hold
    /// changes nothing.
    ///
    /// # Errors
    ///
    /// Fails for an empty name, and for the name of a menu that waits for
    /// its key.
    pub fn leave_mode(&mut self, mode: &str) -> Result<()> {
        let this = self.reborrow_mut();
        this.core.leave_mode(mode, this.node_id)
    }

    /// Set the style effect that `key` owns on `node` and its descendants, or
    /// remove it with `None`.
    ///
    /// Each owner of an effect names a key of its own, such as
    /// `root.mode_help`, and does not change the effects of the other keys.
    /// Effects apply in the order in which their keys were first set. A key
    /// set again after its removal goes last. The dim of an open modal applies
    /// after them. A new effect restarts its animation, so do not set an
    /// effect again that did not change. Fails when `node` does not exist.
    pub fn set_effect(
        &mut self,
        node: impl Into<NodeId>,
        key: &'static str,
        effect: Option<Effect>,
    ) -> Result<()> {
        self.core_mut().set_effect(node.into(), key, effect)
    }

    /// Switch to the theme `palette` before the next render, reapplying every
    /// widget style rule set.
    pub fn set_theme(&mut self, palette: Palette) {
        let core = self.core_mut();
        core.pending_theme = Some(palette);
        core.invalidate(crate::Invalidation::Paint);
    }

    /// Set the block mosaic characters that the terminal draws well. Sizes
    /// can depend on them, so a change lays the frame out again.
    pub fn set_glyphs(&mut self, glyphs: Glyphs) {
        let core = self.core_mut();
        if core.glyphs != glyphs {
            core.glyphs = glyphs;
            core.invalidate(crate::Invalidation::Layout);
        }
    }

    /// Update the session-wide icon rasterization defaults and repaint if
    /// changed.
    pub fn set_icon_style(&mut self, style: IconStyle) {
        let core = self.core_mut();
        if core.icon_style != style {
            core.icon_style = style;
            core.invalidate(crate::Invalidation::Paint);
        }
    }

    /// Enable or disable native image icons independently of Kitty graphics,
    /// re-laying out if changed.
    pub fn set_icons_enabled(&mut self, enabled: bool) {
        let core = self.core_mut();
        if core.icons_enabled != enabled {
            core.icons_enabled = enabled;
            core.invalidate(crate::Invalidation::Layout);
        }
    }

    /// Replace or clear the active native image icon provider before the next
    /// frame, re-laying out the tree.
    pub fn set_icon_provider(&mut self, provider: Option<Box<dyn IconProvider>>) {
        let core = self.core_mut();
        core.has_icon_provider = provider.is_some();
        core.pending_icon_provider = Some(provider);
        core.invalidate(crate::Invalidation::Layout);
    }

    /// Dispatch a command call to exactly `node`, replacing the call's target.
    pub fn dispatch_exact(
        &mut self,
        node: impl Into<NodeId>,
        call: &CommandCall,
    ) -> StdResult<ArgValue, CommandError> {
        self.dispatch(&call.clone().with_target(CommandTarget::Exact(node.into())))
    }

    /// Execute a closure with mutable access to a runtime-checked widget node.
    ///
    /// The call invalidates layout, because the closure may change what the
    /// widget measures or draws. Use `ViewContext::with_widget` to read
    /// a widget. A node of another widget type fails with
    /// [`Error::NodeTypeMismatch`].
    pub fn with_widget_mut<W, R>(
        &mut self,
        node: impl Into<NodeId>,
        f: impl FnOnce(&mut W, &mut dyn Context) -> Result<R>,
    ) -> Result<R>
    where
        W: Widget + 'static,
    {
        let node = node.into();
        checked_typed_id::<W>(self, node)?;
        self.with_widget_dyn_mut(node, |widget, ctx| f(downcast_widget(widget, node)?, ctx))
    }

    /// Change a widget with a closure that needs no context and cannot fail.
    ///
    /// This is `Self::with_widget_mut` for a setter. It invalidates layout
    /// as that call does, and fails only when the node is missing or holds
    /// another widget type.
    pub fn update<W, R>(
        &mut self,
        node: impl Into<NodeId>,
        f: impl FnOnce(&mut W) -> R,
    ) -> Result<R>
    where
        W: Widget + 'static,
    {
        self.with_widget_mut(node, |widget: &mut W, _| Ok(f(widget)))
    }

    /// Run `f` on the widget of `widget`: now if the widget is free, or as
    /// the outermost dispatch completes if a callback on the stack holds it.
    ///
    /// A stamp that has expired, because its node is gone or holds another
    /// widget, runs nothing and returns [`Delivery::Expired`]. A live widget of
    /// another type fails with [`Error::NodeTypeMismatch`]. A call that runs
    /// now returns its error to the caller.
    ///
    /// A deferred call follows the rules of `Self::post`: it runs in the
    /// event that was in scope, a failed dispatch discards it, a widget that
    /// is gone or replaced when it would run drops it, and it counts toward
    /// the posted call limit. Its failure stops the drain. Input and polls
    /// show that failure as a notice, and other callers get it back.
    pub fn with_widget_mut_or_post<W>(
        &mut self,
        widget: WidgetStamp,
        f: impl FnOnce(&mut W, &mut dyn Context) -> Result<()> + 'static,
    ) -> Result<Delivery>
    where
        W: Widget + 'static,
    {
        let node = widget.node();
        if self.widget_stamp(node).ok() != Some(widget) {
            return Ok(Delivery::Expired);
        }
        checked_typed_id::<W>(self, node)?;
        let this = self.reborrow_mut();
        this.core.call_widget(
            this.node_id,
            widget,
            Box::new(move |widget, ctx| f(downcast_widget(widget, node)?, ctx)),
        )
    }

    /// Create a widget node detached from the tree.
    pub fn create_detached<W: Widget + 'static>(
        &mut self,
        child: impl Into<Child<W>>,
    ) -> Result<TypedId<W>> {
        let Child {
            widget,
            name,
            layer,
        } = child.into();
        self.core_mut()
            .create_node(widget.into(), name, layer)
            .map(TypedId::new)
    }

    /// Add `child` to the overlay layer, hidden, and return it.
    ///
    /// The overlay layer is the root's children, which a root such as
    /// `Root` stacks over the application. A modal there may open over any
    /// owner the current top modal admits, even when the owner is itself a
    /// modal, such as a question over a picker. A widget that opens its modal
    /// over whatever is open takes the owner from
    /// `ViewContext::overlay_owner`. Opening the modal shows the node, and
    /// closing it hides the node again.
    ///
    /// The calling node owns the overlay node, as `Context::own_overlay`
    /// describes, so it need not remove the node itself.
    pub fn add_modal<W: Widget + 'static>(
        &mut self,
        child: impl Into<Child<W>>,
    ) -> Result<TypedId<W>> {
        let root = self.root_id();
        let node = self.add_child(root, child)?;
        self.set_hidden(node, true)?;
        self.own_overlay(node)?;
        Ok(node)
    }

    /// Put `child` inside a new detached `wrapper` node and return the
    /// wrapper.
    ///
    /// The child keeps its identity: it is detached from its current parent
    /// and reattached under the wrapper, which the caller then attaches.
    pub fn wrap_node<W: Widget + 'static>(
        &mut self,
        child: impl Into<NodeId>,
        wrapper: impl Into<Child<W>>,
    ) -> Result<TypedId<W>> {
        let (child, wrapper) = (child.into(), wrapper.into());
        self.edit_structure(|ctx| {
            let wrapper = ctx.create_detached(wrapper)?;
            ctx.detach(child)?;
            ctx.attach(wrapper, child)?;
            Ok(wrapper)
        })
    }

    /// Add `child` under `parent` and return the new typed node ID.
    ///
    /// `child` is a widget, or a [`Child`] with the name and the layer that
    /// the parent gives it.
    pub fn add_child<W: Widget + 'static>(
        &mut self,
        parent: impl Into<NodeId>,
        child: impl Into<Child<W>>,
    ) -> Result<TypedId<W>> {
        add_attached(self, parent.into(), None, child.into())
    }

    /// Return the typed keyed child `K` of `parent`. A missing slot is a
    /// [`Error::NotFound`] that names `K::KEY`.
    pub fn get_slot<K: ChildSlot>(&self, parent: impl Into<NodeId>) -> Result<TypedId<K::Widget>> {
        let node = self
            .child_slot_of(parent.into(), K::KEY)
            .ok_or_else(|| Error::NotFound(format!("a child in the slot `{}`", K::KEY)))?;
        checked_typed_id(self, node)
    }

    /// Add `child` as the keyed child `K` of `parent` and return its typed
    /// node ID.
    pub fn add_slot<K: ChildSlot>(
        &mut self,
        parent: impl Into<NodeId>,
        child: impl Into<Child<K::Widget>>,
    ) -> Result<TypedId<K::Widget>> {
        add_attached(self, parent.into(), Some(K::KEY), child.into())
    }

    /// Execute a closure with the typed keyed child `K` of `parent`.
    pub fn with_slot<K: ChildSlot, R>(
        &mut self,
        parent: impl Into<NodeId>,
        f: impl FnOnce(&mut K::Widget, &mut dyn Context) -> Result<R>,
    ) -> Result<R> {
        let node = self.get_slot::<K>(parent)?;
        self.with_widget_mut(node, f)
    }

    /// Execute a closure with the unique descendant of type `W`.
    pub fn with_unique_descendant<W: Widget + 'static, R>(
        &mut self,
        f: impl FnOnce(&mut W, &mut dyn Context) -> Result<R>,
    ) -> Result<R> {
        let node = self
            .unique_descendant::<W>(self.node_id())?
            .ok_or_else(|| Error::NotFound(no_widget::<W>()))?;
        self.with_widget_mut(node, f)
    }
}

/// A mutable context reads as a read-only one, so `dyn Context` has every
/// method of `dyn ViewContext`.
impl<'a> Deref for dyn Context + 'a {
    type Target = dyn ViewContext + 'a;

    fn deref(&self) -> &Self::Target {
        self
    }
}

/// Create `child` and attach it under `parent`, keyed when `key` is given.
/// A failed attach removes the new node again.
fn add_attached<W: Widget + 'static>(
    ctx: &mut dyn Context,
    parent: NodeId,
    key: Option<&str>,
    child: Child<W>,
) -> Result<TypedId<W>> {
    ctx.edit_structure(|ctx| {
        let child = ctx.create_detached(child)?;
        match key {
            Some(key) => ctx.attach_slot(parent, key, child)?,
            None => ctx.attach(parent, child)?,
        }
        Ok(child)
    })
}

/// Context bound to a specific node, over a shared or exclusive borrow of the
/// core.
pub struct NodeCtx<C> {
    /// Core state reference.
    core: C,
    /// Node bound to this context.
    node_id: NodeId,
    /// Focus this context reports instead of the live focus.
    ///
    /// Key selection uses this, so the queries of a widget on a hypothetical
    /// route answer as if the start of that route held the keyboard.
    focus_override: Option<NodeId>,
    /// Key whose binding offers the intent that the widget answers for.
    offered_key: Option<Key>,
}

/// Mutating context bound to a specific node.
pub type CoreContext<'a> = NodeCtx<&'a mut Core>;

/// Read-only context bound to a specific node.
pub type CoreViewContext<'a> = NodeCtx<&'a Core>;

impl<C> NodeCtx<C> {
    /// Create a new context for a node.
    pub fn new(core: C, node_id: NodeId) -> Self {
        Self {
            core,
            node_id,
            focus_override: None,
            offered_key: None,
        }
    }

    /// Create a read-only context that reports `focus` as the focused node.
    ///
    /// Selection asks widgets through this, so that one whose answer depends
    /// on the focus answers for the route focus rather than the live focus.
    pub(crate) fn with_focus(core: C, node_id: NodeId, focus: NodeId) -> Self {
        Self {
            core,
            node_id,
            focus_override: Some(focus),
            offered_key: None,
        }
    }

    /// Report `key` as the key whose binding offers the intent in question.
    pub(crate) fn offering(self, key: Option<Key>) -> Self {
        Self {
            offered_key: key,
            ..self
        }
    }
}

impl<C: Deref<Target = Core>> sealed::ViewContext for NodeCtx<C> {
    fn reborrow(&self) -> CoreViewContext<'_> {
        NodeCtx {
            core: &self.core,
            node_id: self.node_id,
            focus_override: self.focus_override,
            offered_key: self.offered_key,
        }
    }
}

impl<C: Deref<Target = Core>> ViewContext for NodeCtx<C> {}

impl sealed::Context for CoreContext<'_> {
    fn reborrow_mut(&mut self) -> CoreContext<'_> {
        NodeCtx {
            core: self.core,
            node_id: self.node_id,
            focus_override: self.focus_override,
            offered_key: self.offered_key,
        }
    }
}

impl Context for CoreContext<'_> {}

/// Code of the crate that holds a concrete context calls the methods of the
/// trait object on it.
impl<'a> Deref for CoreViewContext<'a> {
    type Target = dyn ViewContext + 'a;

    fn deref(&self) -> &Self::Target {
        self
    }
}

/// Code of the crate that holds a concrete context calls the methods of the
/// trait object on it.
///
/// `cc.set_hidden(cc.node_id(), true)` does not compile on a concrete context,
/// because [`DerefMut`] borrows it before the arguments are read. Bind it as
/// `&mut dyn Context` first.
impl<'a> Deref for CoreContext<'a> {
    type Target = dyn Context + 'a;

    fn deref(&self) -> &Self::Target {
        self
    }
}

impl DerefMut for CoreContext<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self
    }
}

#[cfg(test)]
mod tests {
    use crate::{NodeName, Widget, error::Result, status::StatusItem, tree::ChildSlot};

    slot!(Editor);
    impl Widget for Editor {}

    pub struct Modal;
    impl Widget for Modal {}
    slot!(pub ModalSlot: Modal);

    /// A widget that counts.
    struct Counter(u32);
    impl Widget for Counter {}

    #[test]
    fn a_context_takes_typed_ids_and_owned_closures() -> Result<()> {
        use super::{Context, CoreContext, ViewContext};
        use crate::core::Core;

        fn attached(ctx: &dyn ViewContext) -> usize {
            ctx.descendants::<Counter>(ctx.root_id()).count()
        }
        fn hide_own_node(ctx: &mut dyn Context) -> Result<()> {
            ctx.set_hidden(ctx.node_id(), true).map(|_| ())
        }

        let mut core = Core::new();
        let root = core.root;
        // A concrete context has the methods of the trait object.
        let mut concrete = CoreContext::new(&mut core, root);
        let parent = concrete.create_detached(Counter(0))?;
        concrete.attach(root, parent)?;
        assert_eq!(attached(&concrete), 1);

        let ctx: &mut dyn Context = &mut concrete;
        // An edit takes what its closure owns, and returns the closure's value.
        let widget: Box<dyn Widget> = Box::new(Counter(3));
        let child = ctx.edit_structure(|ctx| {
            let child = ctx.create_detached_boxed(widget)?;
            ctx.attach(parent, child)?;
            Ok(child)
        })?;
        assert!(ctx.is_within(child, parent));
        let child = ctx.typed_id::<Counter>(child)?;
        let found: Vec<_> = ctx.descendants::<Counter>(root).collect();
        assert_eq!(found, [parent, child]);
        assert_eq!(attached(ctx), 2);

        let count = ctx.with_widget_mut(child, |counter: &mut Counter, ctx| {
            counter.0 += 1;
            hide_own_node(ctx)?;
            Ok(counter.0)
        })?;
        assert_eq!(count, 4);
        let read = ctx.with_widget_dyn(child, |widget| Ok(widget.name()))?;
        assert_eq!(read, NodeName::new("counter"));
        hide_own_node(ctx)?;
        assert!(core.nodes[child.into()].hidden);
        assert!(core.nodes[root].hidden);
        Ok(())
    }

    #[test]
    fn a_failed_wrap_leaves_no_wrapper() -> Result<()> {
        use super::CoreContext;
        use crate::core::Core;

        let mut core = Core::new();
        let root = core.root;
        let mut ctx = CoreContext::new(&mut core, root);
        let gone = ctx.create_detached(Counter(0))?;
        ctx.remove_subtree(gone)?;
        let nodes = ctx.core().nodes.len();
        let wrapped = ctx.wrap_node(gone, Counter(1));
        assert!(wrapped.is_err());
        assert_eq!(ctx.core().nodes.len(), nodes);
        Ok(())
    }

    #[test]
    fn a_context_for_another_focus_answers_every_focus_read_for_it() -> Result<()> {
        use super::CoreViewContext;
        use crate::core::Core;

        let mut core = Core::new();
        let root = core.root;
        let live = core.create_detached(Counter(0))?;
        let asked = core.create_detached(Counter(0))?;
        core.set_children(root, vec![live, asked])?;
        core.focus = Some(live);

        let context = CoreViewContext::with_focus(&core, asked, asked);
        assert_eq!(context.focused_node(), Some(asked));
        assert!(context.is_focused());
        assert!(context.is_on_focus_path(root));
        assert!(!context.is_on_focus_path(live));
        assert_eq!(context.focused_within(root), Some(asked));
        assert_eq!(context.focused_within(live), None);
        assert_eq!(context.returning_focus(live), Some(asked));
        Ok(())
    }

    #[test]
    fn a_context_reads_the_glyphs_it_set() {
        use super::CoreContext;
        use crate::{core::Core, render::Glyphs};

        let mut core = Core::new();
        let root = core.root;
        let mut context = CoreContext::new(&mut core, root);
        assert_eq!(context.glyphs(), Glyphs::Full);
        context.set_glyphs(Glyphs::Blocks);
        assert_eq!(context.glyphs(), Glyphs::Blocks);
    }

    /// Reports the node of the context its status is read with.
    struct Reporter;
    impl Widget for Reporter {
        fn status(&self, ctx: &dyn super::ViewContext) -> Vec<StatusItem> {
            vec![StatusItem::new("node").span("", format!("{:?}", ctx.node_id()))]
        }
    }

    #[test]
    fn status_of_reads_a_widget_in_its_own_context() -> Result<()> {
        use super::CoreViewContext;
        use crate::core::Core;

        let mut core = Core::new();
        let root = core.root;
        let reporter = core.create_detached(Reporter)?;
        let view = CoreViewContext::new(&core, root);
        let items = view.status_of(reporter)?;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].spans.text(), format!("{reporter:?}"));
        assert!(view.status_of(root)?.is_empty());

        core.remove_subtree(reporter)?;
        let view = CoreViewContext::new(&core, root);
        assert!(view.status_of(reporter).is_err());
        Ok(())
    }

    #[test]
    fn key_macro_names_the_slot_after_the_key_type() {
        assert_eq!(Editor::KEY, "Editor");
        assert_eq!(ModalSlot::KEY, "ModalSlot");
    }
    #[test]
    fn page_scrolling_preserves_unsigned_offsets_and_clamps() {
        use super::{CoreContext, ScrollDirection, ScrollOp};
        use crate::{
            core::Core,
            geom::{Point, Size},
        };

        let mut core = Core::new();
        let root = core.root;
        for height in [0, 3, i32::MAX as u32 + 1, u32::MAX] {
            let max_y = if height == 0 { 0 } else { u32::MAX - height };
            // A page keeps one line of overlap.
            let page = height.saturating_sub(1).max(1);
            let node = &mut core.nodes[root];
            node.content_size = Size::new(1, height);
            node.canvas = Size::new(10, u32::MAX);
            node.view.content.h = height;
            node.scroll = Point { x: 2, y: 0 };
            node.view.scroll = node.scroll;
            let mut context = CoreContext::new(&mut core, root);
            for step in 1u32..=2 {
                let before = context.view().scroll.y;
                let expected = page.saturating_mul(step).min(max_y);
                assert_eq!(
                    context
                        .scroll(ScrollOp::Pages(ScrollDirection::Down, 1))
                        .changed(),
                    before != expected
                );
                assert_eq!(context.view().scroll, Point { x: 2, y: expected });
            }
            context.scroll(ScrollOp::To(Point { x: 2, y: 0 }));
            let expected = page.saturating_mul(2).min(max_y);
            context.scroll(ScrollOp::Pages(ScrollDirection::Down, 2));
            assert_eq!(context.view().scroll, Point { x: 2, y: expected });
            context.scroll(ScrollOp::To(Point { x: 2, y: max_y }));
            let expected = max_y.saturating_sub(page);
            assert_eq!(
                context
                    .scroll(ScrollOp::Pages(ScrollDirection::Up, 1))
                    .changed(),
                max_y != expected
            );
            assert_eq!(context.view().scroll, Point { x: 2, y: expected });
            context.scroll(ScrollOp::To(Point { x: 2, y: 0 }));
            assert!(
                !context
                    .scroll(ScrollOp::Pages(ScrollDirection::Up, 1))
                    .changed()
            );
        }
    }
}
