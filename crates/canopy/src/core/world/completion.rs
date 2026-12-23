//! Dispatch boundaries, posted calls, deferred widget calls, deferred removals
//! and modal closes, and wake handles.
//!
//! Work that a callback cannot do while widget cells are out waits in one FIFO
//! batch, and the batch drains when the outermost dispatch boundary succeeds.
//! The drain pops one request at a time, and a posted call's dispatch opens its
//! own checkpoint after the pop, so the batch's length checkpoints stay valid
//! under four invariants:
//!
//! - The drain pops the next request only after the current one, and every edit
//!   nested in it, has finished.
//! - A nested dispatch scope's finish neither drains nor clears the shared
//!   queue.
//! - No drain starts while a tree edit is open, because a tree edit runs inside
//!   a callback or a dispatch boundary.
//! - The drain restores `draining` on every exit.

use std::{collections::VecDeque, result::Result as StdResult};

use super::{Core, CoreOwner, scope};
use crate::{
    Context, NodeId, Widget, WidgetStamp,
    commands::{self, CommandCall, CommandTarget},
    core::{
        context::Delivery,
        notice::{NoticePost, NoticeSource},
        wake::PollOwner,
    },
    error::{Error, Result},
    input::{Event, ModalToken},
    runtime::{NodeWakeHandle, PollLifetime},
};

/// Maximum retained completion requests across one outer dispatch and its
/// nested callbacks.
const MAX_COMPLETION_REQUESTS: usize = 1024;

/// Maximum posted calls one drain runs. A posted command that posts itself
/// again would otherwise never let the drain end.
pub const MAX_POSTED_CALLS: usize = 1024;

/// A call on a widget and its context, which [`Core::call_widget`] runs now or
/// later.
type WidgetCall = Box<dyn FnOnce(&mut dyn Widget, &mut dyn Context) -> Result<()>>;

/// The work of a posted call.
pub(super) enum PostedWork {
    /// A command call, bound to exactly the target.
    Command(CommandCall),
    /// A call on the target widget, which was busy when it was posted.
    Widget(WidgetCall),
}

/// One posted call, resolved when it was posted.
pub(super) struct PostRequest {
    /// Node that posted the call, which a failure's notice names.
    origin: NodeId,
    /// Widget the call resolved to, stamped when posted.
    target: WidgetStamp,
    /// The work to run on the target.
    work: PostedWork,
    /// Event in scope when posted, which the call's injections read.
    event: Option<Event>,
    /// Kind of handler that was running when posted, which a failure's
    /// notice names.
    source: Option<NoticeSource>,
}

/// Where the posted call that stopped a drain came from.
#[derive(Clone, Copy, Debug)]
pub struct PostFailure {
    /// Node that posted the call.
    pub(crate) origin: NodeId,
    /// Kind of handler that posted it, if a known kind was running.
    pub(crate) source: Option<NoticeSource>,
}

/// The failure that stopped a drain.
#[derive(Debug)]
pub struct DrainError {
    /// The failure itself.
    pub(crate) source: Error,
    /// Where the posted call that failed came from, when a posted call
    /// stopped the drain.
    pub(crate) post: Option<PostFailure>,
}

impl From<Error> for DrainError {
    fn from(source: Error) -> Self {
        Self { source, post: None }
    }
}

/// Mutation deferred until the outer callback boundary completes.
pub(super) enum CompletionRequest {
    /// Run a posted call.
    Post(PostRequest),
    /// Remove a widget incarnation.
    Remove(WidgetStamp),
    /// Close a modal and all its descendants.
    CloseModal(ModalToken),
    /// Post a notice to the log.
    Notify(NoticePost),
}

impl PostRequest {
    /// Return where this call came from, for a failure's notice.
    fn failure(&self) -> PostFailure {
        PostFailure {
            origin: self.origin,
            source: self.source,
        }
    }
}

impl CompletionRequest {
    /// Name the deferred work for diagnostics.
    fn label(&self) -> &'static str {
        match self {
            Self::Post(_) => "posted call",
            Self::Remove(_) => "removal",
            Self::CloseModal(_) => "modal close",
            Self::Notify(_) => "notice",
        }
    }
}

/// Pending completion requests and dispatch nesting state.
#[derive(Default)]
pub(super) struct CompletionBatch {
    /// FIFO requests from active dispatches.
    pub(super) requests: VecDeque<CompletionRequest>,
    /// Active explicit dispatch boundaries.
    pub(super) depth: usize,
    /// Whether a drain loop runs, so a boundary that finishes inside it does
    /// not start another.
    pub(super) draining: bool,
    /// Kinds of the running handlers, innermost last.
    pub(super) notice_sources: Vec<NoticeSource>,
}

impl Core {
    /// Test whether scheduled work still belongs to the same live widget or
    /// attachment.
    pub(crate) fn work_stamp_valid(&self, stamp: PollOwner) -> bool {
        self.is_incarnation(stamp.widget)
            && stamp.attachment.is_none_or(|generation| {
                self.nodes[stamp.node()].attachment_id() == Some(generation)
            })
    }

    /// Return the owner of a live node's work for the requested lifetime.
    ///
    /// Attachment-bound work on a detached node has no owner and returns
    /// `None`.
    pub(crate) fn work_stamp(
        &self,
        node: NodeId,
        lifetime: PollLifetime,
    ) -> Result<Option<PollOwner>> {
        let entry = self.nodes.require(node)?;
        let attachment = match (lifetime, entry.attachment_id()) {
            (PollLifetime::Node, _) => None,
            (PollLifetime::Attachment, Some(generation)) => Some(generation),
            (PollLifetime::Attachment, None) => return Ok(None),
        };
        Ok(Some(PollOwner {
            widget: WidgetStamp::new(node, entry.incarnation),
            attachment,
        }))
    }

    /// Stamp a node with its current widget incarnation.
    pub(crate) fn widget_stamp(&self, node: NodeId) -> Result<WidgetStamp> {
        let entry = self.nodes.require(node)?;
        Ok(WidgetStamp::new(node, entry.incarnation))
    }

    /// Capture a wake handle for the requested lifetime of a live node.
    pub(crate) fn wake_handle(
        &self,
        node: NodeId,
        lifetime: PollLifetime,
    ) -> Result<NodeWakeHandle> {
        let stamp = self
            .work_stamp(node, lifetime)?
            .ok_or(Error::NodeDetached(node))?;
        self.wake_registry.handle(stamp)
    }

    /// Poll each widget whose last poll found motion off.
    pub(crate) fn wake_motion_waiters(&self) {
        for (node_id, _) in self.nodes.iter().filter(|(_, node)| node.awaits_motion) {
            // Only a poisoned registry fails a wake, and the application that
            // owns it has already panicked.
            drop(
                self.wake_handle(node_id, PollLifetime::Node)
                    .and_then(|wake| wake.wake()),
            );
        }
    }

    /// Queue removal of this widget incarnation after callbacks return.
    ///
    /// A node that no longer exists needs no removal.
    pub(crate) fn remove_after_dispatch(&mut self, node: NodeId) -> Result<()> {
        let Ok(stamp) = self.widget_stamp(node) else {
            return Ok(());
        };
        self.enqueue_completion(CompletionRequest::Remove(stamp))
    }

    /// Close a modal and its nested scopes after callbacks return, with
    /// the same failure checkpoint as node removal.
    pub(crate) fn close_modal_after_dispatch(&mut self, token: ModalToken) -> Result<()> {
        self.enqueue_completion(CompletionRequest::CloseModal(token))
    }

    /// Post a notice when the outermost dispatch completes, with the same
    /// failure checkpoint as node removal.
    pub(crate) fn notify_after_dispatch(&mut self, post: NoticePost) -> Result<()> {
        self.enqueue_completion(CompletionRequest::Notify(post))
    }

    /// Post `call` from `origin`, to run when the outermost dispatch
    /// completes.
    ///
    /// The target resolves and the arguments are checked now, so a bad call
    /// fails here. The call keeps the event in scope for its injections.
    pub(crate) fn post(&mut self, origin: NodeId, call: &CommandCall) -> Result<()> {
        let target = commands::resolve_posted(self, origin, call)?;
        self.enqueue_completion(CompletionRequest::Post(PostRequest {
            origin,
            target: self.widget_stamp(target)?,
            work: PostedWork::Command(call.clone().with_target(CommandTarget::Exact(target))),
            event: self.current_event().cloned(),
            source: self.completion.notice_sources.last().copied(),
        }))
    }

    /// Run `call` on the widget of `stamp` from `origin`: now if the widget
    /// is free, or as the outermost dispatch completes if it is busy.
    ///
    /// A stamp that has expired runs nothing. A deferred call follows the
    /// rules of a posted call, and keeps the event in scope.
    pub(crate) fn call_widget(
        &mut self,
        origin: NodeId,
        stamp: WidgetStamp,
        call: WidgetCall,
    ) -> Result<Delivery> {
        let node = stamp.node();
        if !self.is_incarnation(stamp) {
            return Ok(Delivery::Expired);
        }
        if !self.widget_busy(node) {
            self.with_widget_ctx(node, |widget, ctx| call(widget, ctx))??;
            return Ok(Delivery::Ran);
        }
        self.enqueue_completion(CompletionRequest::Post(PostRequest {
            origin,
            target: stamp,
            work: PostedWork::Widget(call),
            event: self.current_event().cloned(),
            source: self.completion.notice_sources.last().copied(),
        }))?;
        Ok(Delivery::Posted)
    }

    /// Return whether the widget of `node` is out of its cell, because a
    /// callback on the stack holds it.
    fn widget_busy(&self, node: NodeId) -> bool {
        self.nodes[node]
            .widget
            .try_borrow()
            .map_or(true, |slot| slot.is_none())
    }

    /// Run `hook`, a lifecycle hook, with the batch sealed against new work.
    pub(crate) fn sealed<R>(&mut self, hook: impl FnOnce(&mut Self) -> R) -> R {
        hook(&mut self.enter_hooks())
    }

    /// Return how many requests wait in the batch.
    #[cfg(test)]
    pub(crate) fn queued_completions(&self) -> usize {
        self.completion.requests.len()
    }

    /// Admit a completion request unless lifecycle cleanup forbids new work or
    /// the batch is full, then drain the outer boundary when no dispatch
    /// remains open.
    fn enqueue_completion(&mut self, request: CompletionRequest) -> Result<()> {
        self.cleanup
            .admits(scope::CleanupOp::Queue(request.label()))?;
        if self.completion.requests.len() >= MAX_COMPLETION_REQUESTS {
            return Err(Error::Invalid(format!(
                "dispatch completion batch exceeds {MAX_COMPLETION_REQUESTS} requests"
            )));
        }
        self.completion.requests.push_back(request);
        if self.completion_ready() {
            self.drain_completion().map_err(|error| error.source)?;
        }
        Ok(())
    }

    /// Apply the current FIFO batch, stopping and discarding the tail on
    /// failure.
    pub(super) fn drain_completion(&mut self) -> StdResult<(), DrainError> {
        if self.completion.draining {
            return Ok(());
        }
        self.enter_drain().drain_completion_inner()
    }

    /// Apply requests in FIFO order. A posted call or a removal applies only
    /// while its node's widget incarnation still matches the request.
    fn drain_completion_inner(&mut self) -> StdResult<(), DrainError> {
        let mut posted = 0;
        while let Some(request) = self.completion.requests.pop_front() {
            match request {
                CompletionRequest::Post(request) => {
                    if posted == MAX_POSTED_CALLS {
                        return Err(DrainError {
                            source: Error::Invalid(format!(
                                "one dispatch posted more than {MAX_POSTED_CALLS} calls; \
                                 a posted command may be posting itself"
                            )),
                            post: Some(request.failure()),
                        });
                    }
                    posted += 1;
                    if self.is_incarnation(request.target) {
                        let failure = request.failure();
                        self.deliver(request).map_err(|source| DrainError {
                            source,
                            post: Some(failure),
                        })?;
                    }
                }
                CompletionRequest::CloseModal(token) => self.close_modal_now(token)?,
                CompletionRequest::Notify(post) => {
                    let now = self.clock.now();
                    self.notices.post(post, None, now);
                }
                CompletionRequest::Remove(stamp) => {
                    if self.is_incarnation(stamp) {
                        self.remove_subtree(stamp.node())?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Return whether the node of `stamp` still holds the stamped widget
    /// incarnation.
    pub(super) fn is_incarnation(&self, stamp: WidgetStamp) -> bool {
        self.nodes
            .get(stamp.node())
            .is_some_and(|entry| entry.incarnation == stamp.incarnation())
    }

    /// Run a posted call in exactly the event it was posted in.
    ///
    /// The call's dispatch is its own boundary: a failure discards what the
    /// call queued, and a success leaves its work for this drain to pick up.
    fn deliver(&mut self, request: PostRequest) -> Result<()> {
        let target = request.target.node();
        let mut scope = self.enter_events(request.event.into_iter().collect());
        match request.work {
            PostedWork::Command(call) => commands::dispatch(&mut scope, target, &call)
                .map(|_| ())
                .map_err(Error::from),
            PostedWork::Widget(call) => {
                let mut dispatch = scope.enter_dispatch();
                let result = dispatch
                    .with_widget_ctx(target, |widget, ctx| call(widget, ctx))
                    .and_then(|result| result);
                let completion = dispatch.finish(result.is_ok());
                result.and(completion)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Context, Widget,
        runtime::{PollLifetime, WakeOutcome},
    };

    struct Leaf {
        veto: bool,
    }

    impl Widget for Leaf {
        fn pre_remove(&mut self, _ctx: &mut dyn Context) -> Result<()> {
            if self.veto {
                Err(Error::Invalid("removal veto".into()))
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn admission_overflow_fails_the_callback_without_removing_queued_nodes() -> Result<()> {
        let mut core = Core::new();
        let trigger = core.create_detached(Leaf { veto: false })?;
        let target = core.create_detached(Leaf { veto: false })?;
        let mut scope = core.enter_dispatch();
        let result = scope.with_widget_ctx(trigger, |_widget, ctx| {
            for _ in 0..=MAX_COMPLETION_REQUESTS {
                ctx.remove_after_dispatch(target)?;
            }
            Ok::<_, Error>(())
        })?;
        assert!(matches!(&result, Err(Error::Invalid(message))
            if message == "dispatch completion batch exceeds 1024 requests"));
        assert_eq!(scope.completion.requests.len(), MAX_COMPLETION_REQUESTS);
        assert!(scope.nodes.contains_key(trigger));
        assert!(scope.nodes.contains_key(target));
        scope.finish(result.is_ok())?;
        assert!(core.completion.requests.is_empty());
        core.enter_dispatch().finish(true)?;
        assert!(core.nodes.contains_key(trigger));
        assert!(core.nodes.contains_key(target));
        Ok(())
    }

    #[test]
    fn nested_failure_discards_only_its_removal_requests() -> Result<()> {
        let mut core = Core::new();
        let first = core.create_detached(Leaf { veto: false })?;
        let second = core.create_detached(Leaf { veto: false })?;
        let mut outer = core.enter_dispatch();
        outer.remove_after_dispatch(first)?;
        let mut nested = outer.enter_dispatch();
        nested.remove_after_dispatch(second)?;
        nested.finish(false)?;
        assert!(outer.nodes.contains_key(first));
        outer.finish(true)?;
        assert!(!core.nodes.contains_key(first));
        assert!(core.nodes.contains_key(second));
        Ok(())
    }

    #[test]
    fn duplicate_ancestor_child_and_replaced_requests_are_safe() -> Result<()> {
        let mut core = Core::new();
        let parent = core.create_detached(Leaf { veto: false })?;
        let child = core.create_detached(Leaf { veto: false })?;
        let replacement = core.create_detached(Leaf { veto: false })?;
        core.attach(parent, child)?;
        let mut scope = core.enter_dispatch();
        for node in [parent, child, parent, replacement] {
            scope.remove_after_dispatch(node)?;
        }
        scope.replace_subtree(replacement, Leaf { veto: false })?;
        scope.finish(true)?;
        assert!(!core.nodes.contains_key(parent));
        assert!(!core.nodes.contains_key(child));
        assert!(core.nodes.contains_key(replacement));
        Ok(())
    }

    #[test]
    fn completion_veto_retains_prior_removals_and_discards_the_tail() -> Result<()> {
        let mut core = Core::new();
        let first = core.create_detached(Leaf { veto: false })?;
        let veto = core.create_detached(Leaf { veto: true })?;
        let last = core.create_detached(Leaf { veto: false })?;
        let mut scope = core.enter_dispatch();
        for node in [first, veto, last] {
            scope.remove_after_dispatch(node)?;
        }
        assert!(scope.finish(true).is_err());
        assert!(!core.nodes.contains_key(first));
        assert!(core.nodes.contains_key(veto));
        assert!(core.nodes.contains_key(last));
        core.enter_dispatch().finish(true)?;
        assert!(core.nodes.contains_key(last));
        Ok(())
    }

    struct AttachmentLeaf;

    impl Widget for AttachmentLeaf {
        fn poll_lifetime(&self) -> PollLifetime {
            PollLifetime::Attachment
        }

        fn pre_remove(&mut self, ctx: &mut dyn Context) -> Result<()> {
            assert!(ctx.remove_after_dispatch(ctx.node_id()).is_err());
            Ok(())
        }
    }

    #[test]
    fn attachment_polling_reinitializes_and_cleanup_cannot_enqueue() -> Result<()> {
        let mut core = Core::new();
        let node = core.create_detached(AttachmentLeaf)?;
        core.attach(core.root, node)?;
        core.nodes[node].mark_polled();
        let failure: Result<()> = core.with_tree_edit("failed detach", |core| {
            core.detach(node)?;
            Err(Error::Invalid("abort edit".into()))
        });
        assert!(failure.is_err());
        assert!(core.nodes[node].is_polled());
        core.detach(node)?;
        assert!(!core.nodes[node].is_polled());
        core.attach(core.root, node)?;
        assert!(!core.nodes[node].is_polled());
        let mut scope = core.enter_dispatch();
        scope.remove_after_dispatch(node)?;
        scope.finish(true)?;
        assert!(!core.nodes.contains_key(node));
        Ok(())
    }

    #[test]
    fn nested_failure_does_not_expire_committed_wakes_before_outer_rollback() -> Result<()> {
        for lifetime in [PollLifetime::Node, PollLifetime::Attachment] {
            let mut core = Core::new();
            let node = core.create_detached(Leaf { veto: false })?;
            core.attach(core.root, node)?;
            let original = core.wake_handle(node, lifetime)?;
            let stamp = PollOwner {
                widget: core.widget_stamp(node)?,
                attachment: match lifetime {
                    PollLifetime::Node => None,
                    PollLifetime::Attachment => core.nodes[node].attachment_id(),
                },
            };
            assert_eq!(original.wake()?, WakeOutcome::Queued);
            let mut provisional = None;
            let result: Result<()> = core.with_tree_edit("outer replacement", |core| {
                core.replace_subtree(node, Leaf { veto: false })?;
                let handle = core.wake_handle(node, lifetime)?;
                assert_eq!(handle.wake()?, WakeOutcome::Queued);
                provisional = Some(handle);
                let nested: Result<()> = core.with_tree_edit("nested failure", |core| {
                    core.detach(node)?;
                    Err(Error::Invalid("nested edit failed".into()))
                });
                assert!(nested.is_err());
                Err(Error::Invalid("outer edit failed".into()))
            });
            assert!(result.is_err());
            assert_eq!(provisional.unwrap().wake()?, WakeOutcome::Expired);
            assert!(core.work_stamp_valid(stamp));
            assert_eq!(core.wake_registry.drain()?, vec![stamp]);
            assert_eq!(original.wake()?, WakeOutcome::Queued);
        }
        Ok(())
    }

    #[test]
    fn work_lifetimes_follow_committed_structural_changes() -> Result<()> {
        let mut core = Core::new();
        let node = core.create_detached(Leaf { veto: false })?;
        core.attach(core.root, node)?;
        let node_handle = core.wake_handle(node, PollLifetime::Node)?;
        let attached_handle = core.wake_handle(node, PollLifetime::Attachment)?;
        let incarnation = core.nodes[node].incarnation;
        let attachment = core.nodes[node].attachment;
        core.set_hidden(node, true)?;
        assert_eq!(attached_handle.wake()?, WakeOutcome::Queued);
        core.wake_registry.drain()?;
        let failure: Result<()> = core.with_tree_edit("failed detach", |core| {
            core.detach(node)?;
            core.replace_subtree(node, Leaf { veto: false })?;
            Err(Error::Invalid("abort edit".into()))
        });
        assert!(failure.is_err());
        assert_eq!(core.nodes[node].incarnation, incarnation);
        assert_eq!(core.nodes[node].attachment, attachment);
        assert_eq!(attached_handle.wake()?, WakeOutcome::Queued);
        core.wake_registry.drain()?;
        core.detach(node)?;
        assert_eq!(attached_handle.wake()?, WakeOutcome::Expired);
        assert_eq!(node_handle.wake()?, WakeOutcome::Queued);
        core.wake_registry.drain()?;
        core.attach(core.root, node)?;
        assert_ne!(core.nodes[node].attachment, attachment);
        let reattached = core.wake_handle(node, PollLifetime::Attachment)?;
        core.replace_subtree(node, Leaf { veto: false })?;
        assert_eq!(node_handle.wake()?, WakeOutcome::Expired);
        assert_eq!(reattached.wake()?, WakeOutcome::Expired);
        let replacement = core.wake_handle(node, PollLifetime::Node)?;
        core.remove_subtree(node)?;
        assert_eq!(replacement.wake()?, WakeOutcome::Expired);
        Ok(())
    }
}
