//! Modal input admission and the stack of open modals.

use std::{
    borrow::Cow,
    mem,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use super::{
    Core,
    completion::CompletionRequest,
    focus::{can_rest_focus, is_shown},
};
use crate::{
    Invalidation, NodeId, WidgetStamp,
    error::{Error, Result},
    input::{FrameworkBindingGroup, Intent},
    path::Path,
    runtime::NodeWakeHandle,
    style::{effects, effects::Effect},
};

/// Opaque identity of one modal, unique across applications.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModalToken(u64);

/// Bindings that a modal admits on its route, beside every global binding.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModalBindings {
    /// Framework groups. At each node of the route, the first group that binds
    /// a key wins. The first group names the modal in binding snapshots.
    pub groups: Vec<FrameworkBindingGroup>,
    /// Intents, admitted from application bindings.
    pub intents: Vec<Intent>,
    /// Whether the modal also admits the application bindings scoped inside
    /// its owner, and the bindings of the open menu.
    pub scoped: bool,
}

/// What a modal opens as.
///
/// [`ModalOptions::new`] builds a framework modal: it admits every global
/// binding, and no other until a builder adds some. The bindings that a modal
/// admits act on the route from the focus to the modal's owner. A framework
/// modal suspends a menu that waits for its key.
#[derive(Clone, Debug)]
pub struct ModalOptions {
    /// Ancestor that owns the modal lifetime and bounds binding routing.
    owner: NodeId,
    /// Subtree that receives normal input while this scope is on top.
    modal: NodeId,
    /// Node inside the modal that gets the focus on successful open, or passes
    /// it on.
    focus: NodeId,
    /// Optional subtree dimmed while the scope remains active.
    dim_target: Option<NodeId>,
    /// Bindings admitted by this scope.
    bindings: ModalBindings,
}

impl ModalOptions {
    /// Open `modal` for `owner`. The owner owns the lifetime and bounds the
    /// binding route, `modal` takes the input, and `focus`, inside `modal`,
    /// takes the keyboard. A `focus` that takes no focus itself passes it to
    /// the node that its
    /// [`Widget::focus_target`](crate::Widget::focus_target) names, or else to
    /// its first descendant that takes focus. With no such node, the modal
    /// does not open.
    pub fn new(
        owner: impl Into<NodeId>,
        modal: impl Into<NodeId>,
        focus: impl Into<NodeId>,
    ) -> Self {
        Self {
            owner: owner.into(),
            modal: modal.into(),
            focus: focus.into(),
            dim_target: None,
            bindings: ModalBindings::default(),
        }
    }

    /// Dim `node` while the modal is open.
    #[must_use]
    pub fn with_dim_target(mut self, node: impl Into<NodeId>) -> Self {
        self.dim_target = Some(node.into());
        self
    }

    /// Admit the keys of these framework groups, in place of an earlier list.
    ///
    /// At each node of the route, the first group that binds a key wins, so a
    /// host lists its own group before the groups that the widgets inside the
    /// modal ship. The first group names the modal in binding snapshots.
    #[must_use]
    pub fn with_groups(mut self, groups: impl IntoIterator<Item = FrameworkBindingGroup>) -> Self {
        self.bindings.groups = groups.into_iter().collect();
        self
    }

    /// Admit the application bindings of these intents, in place of an earlier
    /// list.
    #[must_use]
    pub fn with_intents(mut self, intents: impl IntoIterator<Item = Intent>) -> Self {
        self.bindings.intents = intents.into_iter().collect();
        self
    }

    /// Admit the application bindings scoped inside the owner, and the keys of
    /// a menu that they open.
    ///
    /// A binding is scoped inside the owner when it names a path that does not
    /// also match the path enclosing the owner. A host's menu keys scoped to
    /// the owner reach the modal, while bindings with no path, or with a path
    /// that names a region around the owner, stay out. A modal that takes
    /// ordinary keys, such as a table's arrows and letters, uses this to keep a
    /// host's menus.
    #[must_use]
    pub fn with_scoped_bindings(mut self) -> Self {
        self.bindings.scoped = true;
        self
    }
}

/// The input route from a start node toward the root.
///
/// Built by [`Core::route`].
pub struct Route<'a> {
    /// Tree the route walks.
    core: &'a Core,
    /// Next node to yield, if the route continues.
    next: Option<NodeId>,
    /// Path from the root to `next`.
    path: Path,
}

impl Iterator for Route<'_> {
    type Item = (NodeId, Path);

    fn next(&mut self) -> Option<Self::Item> {
        let node = self.next?;
        let path = self.path.clone();
        self.next = self.core.route_step(node);
        self.path.pop();
        Some((node, path))
    }
}

/// Owned state retained until a scope is closed or structurally retired.
#[derive(Clone)]
struct ModalScope {
    /// Stable public handle.
    token: ModalToken,
    /// Bindings admitted by this scope.
    bindings: ModalBindings,
    /// Owning widget lifetime.
    owner: WidgetStamp,
    /// Modal widget lifetime.
    modal: WidgetStamp,
    /// Dimming target lifetime, independent from its ordinary effects.
    dim: Option<WidgetStamp>,
    /// Reuse the dimming effect across renders of the covered view.
    dim_effect: Effect,
    /// The node that takes the focus when the scope closes, followed by its
    /// ancestors, nearest first: the focus from before the scope opened, or
    /// what [`Core::focus_when_admitted`] put in its place. Empty when nothing
    /// had the focus.
    focus_ancestry: Vec<WidgetStamp>,
    /// Handles woken once when the scope ends.
    close_wakes: Vec<NodeWakeHandle>,
    /// Whether the modal sits in the overlay layer rather than inside its
    /// owner, so its route ends at the modal itself.
    overlay: bool,
}

/// Stack of admitted modals, included in structural rollback snapshots.
#[derive(Clone, Default)]
pub(super) struct ModalStack {
    /// Last scope is the sole normal input region.
    scopes: Vec<ModalScope>,
    /// Close handles of scopes that ended inside an open tree edit, woken
    /// when it commits. A rollback restores the list with the scopes.
    ended_wakes: Vec<NodeWakeHandle>,
}

impl Core {
    /// Capture a live node's widget identity.
    fn modal_identity(&self, node: NodeId) -> Result<WidgetStamp> {
        self.validate_attached_node(node)?;
        self.widget_stamp(node)
    }

    /// Whether a saved identity still belongs to the active tree.
    fn modal_identity_live(&self, identity: WidgetStamp) -> bool {
        self.is_incarnation(identity) && self.is_attached_to_root(identity.node())
    }

    /// Whether `node` sits in the overlay layer: a child of the root.
    fn is_overlay(&self, node: NodeId) -> bool {
        self.nodes.get(node).and_then(|entry| entry.parent) == Some(self.root)
    }

    /// A modal's decorations and opaque writes are on their own surface,
    /// including when the modal is nested inside its owner's subtree.
    pub(crate) fn is_modal_root(&self, node: NodeId) -> bool {
        self.modals
            .scopes
            .iter()
            .any(|scope| scope.modal.node() == node)
    }

    /// The children of `node` in paint order, bottom first.
    ///
    /// Open modals in the overlay layer trade places among themselves, so
    /// the most recently opened paints on top, whatever order they mounted
    /// in. Every other child keeps its place.
    pub(crate) fn paint_order(&self, node: NodeId) -> Cow<'_, [NodeId]> {
        let children = &self.nodes[node].children;
        if node != self.root {
            return Cow::Borrowed(children);
        }
        let opened = self
            .modals
            .scopes
            .iter()
            .map(|scope| scope.modal.node())
            .filter(|modal| children.contains(modal))
            .collect::<Vec<_>>();
        if opened.len() < 2 {
            return Cow::Borrowed(children);
        }
        let mut order = children.clone();
        let slots = order
            .iter_mut()
            .filter(|child| opened.contains(child))
            .collect::<Vec<_>>();
        for (slot, modal) in slots.into_iter().zip(opened) {
            *slot = modal;
        }
        Cow::Owned(order)
    }

    /// Return the stack position of the scope that `token` owns.
    fn modal_index(&self, token: ModalToken) -> Option<usize> {
        self.modals
            .scopes
            .iter()
            .position(|scope| scope.token == token)
    }

    /// Return the stack position of the oldest scope that a queued close
    /// ends. The close also ends every younger scope.
    ///
    /// Closing is read from the queue, not stored, so each path that
    /// discards a queued close gives back an open modal.
    fn closing_from(&self) -> Option<usize> {
        self.completion
            .requests
            .iter()
            .filter_map(|request| match request {
                CompletionRequest::CloseModal(token) => self.modal_index(*token),
                CompletionRequest::Post(_)
                | CompletionRequest::Remove(_)
                | CompletionRequest::Notify(_) => None,
            })
            .min()
    }

    /// Whether a token owns a scope that no queued close ends.
    pub(crate) fn modal_is_open(&self, token: ModalToken) -> bool {
        self.modal_index(token)
            .is_some_and(|index| self.closing_from().is_none_or(|closing| index < closing))
    }

    /// Whether the scope of a token is gone: closed, retired with an older
    /// scope, or retired with its owner. A closing scope is not gone yet.
    pub(crate) fn modal_retired(&self, token: ModalToken) -> bool {
        self.modal_index(token).is_none()
    }

    /// Wake `handle` once when the scope of `token` ends, for any reason. A
    /// scope that is already gone wakes it at once.
    ///
    /// The wake follows the commit of the scope's removal, so a close that a
    /// failure discards wakes nothing.
    pub(crate) fn wake_on_modal_close(
        &mut self,
        token: ModalToken,
        handle: NodeWakeHandle,
    ) -> Result<()> {
        match self.modal_index(token) {
            Some(index) => {
                self.modals.scopes[index].close_wakes.push(handle);
                Ok(())
            }
            None => handle.wake().map(drop),
        }
    }

    /// Wake the close handles of scopes that ended, unless a tree edit is
    /// open: its commit wakes them, and its rollback restores them with
    /// their scopes.
    pub(crate) fn wake_ended_modals(&mut self) -> Result<()> {
        if self.tree_edit.is_some() {
            return Ok(());
        }
        for handle in mem::take(&mut self.modals.ended_wakes) {
            handle.wake()?;
        }
        Ok(())
    }

    /// Return the top normal-input subtree, if any.
    pub(crate) fn modal_region(&self) -> Option<NodeId> {
        self.modals.scopes.last().map(|scope| scope.modal.node())
    }

    /// Return the normal-input subtree that is left once the queued closes
    /// commit, if any.
    fn region_after_closes(&self) -> Option<NodeId> {
        let open = self.closing_from().unwrap_or(self.modals.scopes.len());
        self.modals.scopes[..open]
            .last()
            .map(|scope| scope.modal.node())
    }

    /// Return the owner for an overlay modal that `node` opens now: `node`, or
    /// the open modal that refuses it. A closing modal does not count.
    pub(crate) fn overlay_modal_owner(&self, node: NodeId) -> NodeId {
        self.region_after_closes()
            .filter(|modal| !self.is_ancestor_or_self(*modal, node))
            .unwrap_or(node)
    }

    /// Return the last ancestor eligible for modal binding routing.
    pub(crate) fn modal_owner(&self) -> Option<NodeId> {
        self.modals.scopes.last().map(|scope| scope.owner.node())
    }

    /// Whether normal input, focus, and capture may target this node.
    pub(crate) fn modal_admits(&self, node: NodeId) -> bool {
        self.region_admits(self.modal_region(), node)
    }

    /// Whether the normal-input subtree `region` admits `node`; no region
    /// admits every node.
    fn region_admits(&self, region: Option<NodeId>, node: NodeId) -> bool {
        region.is_none_or(|modal| self.is_ancestor_or_self(modal, node))
    }

    /// Return the name of the open menu, which takes the next key.
    ///
    /// A framework modal suspends menus, so none is in effect while one is
    /// open. A scoped modal leaves the menu in effect.
    pub(crate) fn open_menu_name(&self) -> Option<&str> {
        if self.input_map.modal_suspends_menus() {
            return None;
        }
        self.input_map.menu()
    }

    /// Walk the input route from `start` toward the root.
    ///
    /// Each step yields a node and its path from the root. The walk ends after
    /// the modal owner, and it is empty when the modal does not admit `start`.
    /// Routing, analysis, and discovery share this walk, so they agree about
    /// which nodes a route reaches.
    pub(crate) fn route(&self, start: NodeId) -> Route<'_> {
        Route {
            core: self,
            next: self.modal_admits(start).then_some(start),
            path: self.path_of(self.root, start),
        }
    }

    /// Return the node the input route visits after `node`: its parent, or
    /// none at the modal owner.
    ///
    /// [`Core::route`] steps with this. A dispatch walk whose handlers can
    /// change the tree takes each step live, after the handler returns.
    pub(crate) fn route_step(&self, node: NodeId) -> Option<NodeId> {
        if self.modal_owner() == Some(node) {
            return None;
        }
        // An overlay modal is not inside its owner, so its route ends at the
        // modal rather than climbing through the root.
        if let Some(scope) = self.modals.scopes.last()
            && scope.overlay
            && scope.modal.node() == node
        {
            return None;
        }
        self.nodes.get(node).and_then(|entry| entry.parent)
    }

    /// Return effects owned by scopes without altering widget-owned effects.
    pub(crate) fn modal_effects_for(&self, node: NodeId) -> Vec<Effect> {
        self.modals
            .scopes
            .iter()
            .filter(|scope| {
                scope.dim.is_some_and(|identity| {
                    identity.node() == node && self.modal_identity_live(identity)
                })
            })
            .map(|scope| Arc::clone(&scope.dim_effect))
            .collect()
    }

    /// Synchronize the binding map with the top scope after a change to the
    /// stack or a move of its owner.
    ///
    /// The map also learns the path that encloses the owner, which a scoped
    /// modal uses to tell bindings scoped to its owner from bindings scoped
    /// to a region around it.
    pub(crate) fn sync_modal_bindings(&mut self) {
        let top = self.modals.scopes.last();
        let enclosing = top.map(|scope| {
            let parent = self
                .nodes
                .get(scope.owner.node())
                .and_then(|node| node.parent);
            parent.map_or_else(Path::empty, |parent| self.path_of(self.root, parent))
        });
        self.input_map
            .set_modal_bindings(top.map(|scope| scope.bindings.clone()));
        self.input_map.set_modal_enclosing(enclosing);
    }

    /// Open one modal transaction, preserving prior interaction on failure.
    pub(crate) fn open_modal(&mut self, options: ModalOptions) -> Result<ModalToken> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let owner = self.modal_identity(options.owner)?;
        let modal = self.modal_identity(options.modal)?;
        self.validate_attached_node(options.focus)?;
        let dim = options
            .dim_target
            .map(|node| self.modal_identity(node))
            .transpose()?;
        // A modal in the overlay layer, a child of the root, may open over
        // its owner rather than inside it, and outside the current region:
        // only its owner must be admitted.
        let overlay = self.is_overlay(options.modal)
            && !self.is_ancestor_or_self(options.owner, options.modal);
        let formed = (overlay || self.is_ancestor_or_self(options.owner, options.modal))
            && self.is_ancestor_or_self(options.modal, options.focus);
        let admitted_in = |region| {
            (overlay || self.region_admits(region, options.modal))
                && self.region_admits(region, options.owner)
        };
        let admitted = admitted_in(self.modal_region());
        let duplicate = self
            .modals
            .scopes
            .iter()
            .position(|scope| scope.modal.node() == options.modal);
        let closing = self.closing_from();
        if !formed || !admitted || duplicate.is_some() || closing.is_some() {
            // A scope whose close is queued still holds its subtree and its
            // region until the close commits, and that close would end a scope
            // opened over it. The open waits for the close only when the region
            // the stack has after it admits the modal.
            let held_by_closing = closing.is_some_and(|closing| match duplicate {
                Some(index) => closing <= index,
                None => admitted_in(self.region_after_closes()),
            });
            if formed && held_by_closing {
                return Err(Error::ModalClosing);
            }
            return Err(Error::Invalid(
                "modal owner, subtree, and focus must form an admitted route".into(),
            ));
        }
        let focus_ancestry = self.focus_ancestry(self.focus)?;
        let token = ModalToken(
            NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
                next.checked_add(1)
            })
            .map_err(|_| Error::Internal("modal token space exhausted".into()))?,
        );
        let hidden = self.nodes[options.modal].hidden;
        let focus = self.focus;
        let capture = self.mouse_capture;
        self.nodes[options.modal].hidden = false;
        self.mouse_capture = None;
        self.modals.scopes.push(ModalScope {
            token,
            bindings: options.bindings,
            owner,
            modal,
            dim,
            dim_effect: effects::modal_dim(),
            focus_ancestry,
            close_wakes: Vec::new(),
            overlay,
        });
        self.sync_modal_bindings();
        let result = match self.focus_passed_to(options.focus) {
            Some(focus) => self.set_focus(focus).map(drop),
            None => Err(Error::Invalid(
                "the initial focus of the modal takes no focus or is hidden, \
                 and so do the nodes below it"
                    .into(),
            )),
        };
        if let Err(error) = result {
            self.modals.scopes.pop();
            self.sync_modal_bindings();
            self.nodes[options.modal].hidden = hidden;
            self.focus = focus;
            self.sync_mode_holders();
            self.mouse_capture = capture;
            return Err(error);
        }
        self.captured_track = None;
        self.invalidate(Invalidation::Layout);
        Ok(token)
    }

    /// Return the node that takes the focus of `node`: the node itself, or
    /// else the one that its widget names, or else the first one below it.
    fn focus_passed_to(&self, node: NodeId) -> Option<NodeId> {
        if can_rest_focus(self, node) {
            return Some(node);
        }
        self.named_focus(node, false)
            .or_else(|| self.first_focus_in(node))
    }

    /// Return the first node of a subtree that can take the focus, which is
    /// its root when the root can. The open modals must admit it. A widget
    /// that a callback holds cannot answer yet, so it counts, and the focus
    /// rests on it until the callback returns.
    fn first_focus_in(&self, root: NodeId) -> Option<NodeId> {
        self.subtree_pre_order(root)
            .into_iter()
            .find(|node| can_rest_focus(self, *node))
    }

    /// Capture the identities of `node` and its ancestors, nearest first.
    fn focus_ancestry(&self, node: Option<NodeId>) -> Result<Vec<WidgetStamp>> {
        let mut ancestry = Vec::new();
        let mut current = node;
        while let Some(node) = current {
            ancestry.push(self.modal_identity(node)?);
            current = self.nodes[node].parent;
        }
        Ok(ancestry)
    }

    /// Return the stack position of the scope whose close admits `node`, or
    /// `None` when the open modals admit it now.
    ///
    /// The scopes above the newest one that holds the node refuse it, and the
    /// lowest of them closes last. A scope below that one does not count, even
    /// when it does not hold the node: an overlay modal is not inside the
    /// modal of its owner.
    fn refusing_scope(&self, node: NodeId) -> Option<usize> {
        let scopes = &self.modals.scopes;
        let refusing = scopes
            .iter()
            .rposition(|scope| self.is_ancestor_or_self(scope.modal.node(), node))
            .map_or(0, |holding| holding + 1);
        (refusing < scopes.len()).then_some(refusing)
    }

    /// Focus an attached node now, or make it the node that takes the focus
    /// when the scope that refuses it closes. A node that takes no focus
    /// itself passes it on at once, or when the callbacks that hold widgets
    /// return, so that the next key finds its reader.
    pub(crate) fn focus_when_admitted(&mut self, node: NodeId) -> Result<()> {
        let Some(index) = self.refusing_scope(node) else {
            self.set_focus(node)?;
            return self.pass_focus_on();
        };
        let ancestry = self.focus_ancestry(Some(node))?;
        self.modals.scopes[index].focus_ancestry = ancestry;
        Ok(())
    }

    /// Return the node that has the focus when the open modals admit `node`,
    /// where `focus` is the node that has it now. A target that is hidden
    /// cannot take the focus, and neither can a node inside it.
    pub(crate) fn returning_focus(&self, node: NodeId, focus: Option<NodeId>) -> Option<NodeId> {
        let Some(index) = self.refusing_scope(node) else {
            return focus;
        };
        self.modals.scopes[index]
            .focus_ancestry
            .iter()
            .filter(|identity| self.modal_identity_live(**identity))
            .map(|identity| identity.node())
            .find(|node| is_shown(self, *node))
    }

    /// Close the requested scope and all younger scopes after callbacks return.
    pub(crate) fn close_modal_now(&mut self, token: ModalToken) -> Result<()> {
        let Some(index) = self.modal_index(token) else {
            return Ok(());
        };
        let retired: Vec<_> = self.modals.scopes.drain(index..).collect();
        for scope in &retired {
            self.modals
                .ended_wakes
                .extend(scope.close_wakes.iter().cloned());
        }
        self.sync_modal_bindings();
        self.captured_track = None;
        self.mouse_capture = None;
        for scope in retired.iter().rev() {
            if self.modal_identity_live(scope.modal) {
                self.nodes[scope.modal.node()].hidden = true;
            }
        }
        self.invalidate(Invalidation::Layout);
        // Focus goes to the target of the scope, or else to its nearest
        // ancestor that still lives and has a node to take it, or else to the
        // first such node of the region left open.
        let focus = retired[0]
            .focus_ancestry
            .iter()
            .filter(|identity| self.modal_identity_live(**identity))
            .find_map(|identity| self.focus_passed_to(identity.node()))
            .or_else(|| self.first_focus_in(self.modal_region().unwrap_or(self.root)));
        let mut focused = self.transition_focus(focus).map(drop);
        // A close inside a callback can choose the widget that the callback
        // holds, which says only afterwards whether it takes the focus. A
        // close that finds no node leaves a pending recovery as it is.
        if focused.is_ok() && focus.is_some() {
            focused = self.pass_focus_on();
        }
        let woken = self.wake_ended_modals();
        focused.and(woken)
    }

    /// Close the oldest modal that hiding `node` hides, with the younger ones.
    ///
    /// A modal that nobody sees would still take every key. An overlay is not
    /// inside its owner, so hiding the owner leaves it open.
    pub(super) fn close_hidden_modals(&mut self, node: NodeId) -> Result<()> {
        let hidden = self
            .modals
            .scopes
            .iter()
            .find(|scope| self.is_ancestor_or_self(node, scope.modal.node()))
            .map(|scope| scope.token);
        hidden.map_or(Ok(()), |token| self.close_modal_now(token))
    }

    /// Retire scopes invalidated by a successful structural commit.
    pub(crate) fn retire_invalid_modals(&mut self) -> Result<()> {
        let invalid = self
            .modals
            .scopes
            .iter()
            .enumerate()
            .position(|(index, scope)| {
                !self.modal_identity_live(scope.owner)
                    || !self.modal_identity_live(scope.modal)
                    // The edit moved the modal under a hidden node, where it
                    // would still take every key.
                    || !is_shown(self, scope.modal.node())
                    || !(scope.overlay
                        || self.is_ancestor_or_self(scope.owner.node(), scope.modal.node()))
                    || (index > 0
                        && !self.is_ancestor_or_self(
                            self.modals.scopes[index - 1].modal.node(),
                            scope.owner.node(),
                        ))
            });
        if let Some(index) = invalid {
            self.close_modal_now(self.modals.scopes[index].token)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc, sync::Arc};

    use super::*;
    use crate::{
        Canopy, Context, ViewContext, Widget,
        core::{context::CoreContext, world::CoreOwner},
        input::{BindingAction, BindingOptions, BindingTier, Event, key, mouse},
        path::PathFilter,
        runtime::PollLifetime,
        testing::ttree::{Bb, BbLa, TestTree, get_state, reset_state, run_ttree},
        widget::EventOutcome,
    };

    #[test]
    fn modal_input_skips_owner_widgets_and_consumes_outside_capture_events() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            canopy
                .core
                .open_modal(ModalOptions::new(tree.root, tree.b, tree.b_a))?;
            reset_state();
            canopy.event(&Event::Key('z'.into()))?;
            assert_eq!(
                get_state().path.len(),
                2,
                "only leaf and modal widgets receive the key"
            );
            assert!(
                get_state()
                    .path
                    .iter()
                    .all(|event| !event.starts_with("r@"))
            );
            canopy.core.capture_mouse(tree.b_a)?;
            let location = canopy.core.nodes[tree.a_a].view.content.tl;
            reset_state();
            canopy.event(&Event::Mouse(mouse::MouseEvent {
                offset: None,
                action: mouse::Action::Down,
                button: mouse::Button::Left,
                modifiers: key::Empty,
                location,
            }))?;
            assert!(
                get_state().path.is_empty(),
                "outside input must not reach capture or background"
            );
            Ok(())
        })
    }

    /// Open `a` as a picker-like modal over the root, then `b`, a child of the
    /// root, as an overlay modal owned by `a`.
    fn open_overlay_over_a(core: &mut Core, tree: &TestTree) -> Result<(ModalToken, ModalToken)> {
        core.set_focus(tree.a_a)?;
        core.set_hidden(tree.b, true)?;
        let picker = core.open_modal(ModalOptions::new(tree.root, tree.a, tree.a_a))?;
        let question =
            core.open_modal(ModalOptions::new(tree.a, tree.b, tree.b_a).with_dim_target(tree.a))?;
        Ok((picker, question))
    }

    #[test]
    fn an_overlay_modal_opens_over_its_owner_and_takes_admission() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            let core = &mut canopy.core;
            let (_, question) = open_overlay_over_a(core, &tree)?;
            // Admission moves to the overlay, and the owner's region is shut.
            assert_eq!(core.modal_region(), Some(tree.b));
            assert!(!core.nodes[tree.b].hidden, "opening shows the overlay");
            assert_eq!(core.focus, Some(tree.b_a));
            assert!(core.modal_admits(tree.b_a));
            assert!(!core.modal_admits(tree.a_a));
            assert!(core.set_focus(tree.a_a).is_err());
            // The route ends at the overlay rather than climbing to the root.
            let route: Vec<_> = core.route(tree.b_a).map(|(node, _)| node).collect();
            assert_eq!(route, [tree.b_a, tree.b]);
            // The owner's dialog dims behind the question.
            assert!(!core.modal_effects_for(tree.a).is_empty());
            // Closing restores focus inside the owner's region, and its dim.
            core.close_modal_after_dispatch(question)?;
            assert_eq!(core.modal_region(), Some(tree.a));
            assert_eq!(core.focus, Some(tree.a_a));
            assert!(core.nodes[tree.b].hidden, "closing hides the overlay");
            assert!(core.modal_effects_for(tree.a).is_empty());
            Ok(())
        })
    }

    #[test]
    fn closing_the_owner_closes_its_overlay_and_rollback_restores_both() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            let (picker, _) = open_overlay_over_a(&mut canopy.core, &tree)?;
            // A failed edit that closes nothing leaves the stack as it was.
            let failed: Result<()> = canopy.with_root_context(|context| {
                context.edit_structure(|context| {
                    context.set_hidden(tree.a, true)?;
                    Err(Error::Invalid("abandoned".into()))
                })
            });
            assert!(failed.is_err());
            assert!(!canopy.core.nodes[tree.a].hidden, "the edit rolls back");
            assert_eq!(canopy.core.modal_region(), Some(tree.b));
            assert_eq!(canopy.core.focus, Some(tree.b_a));
            // Closing the older scope closes the overlay above it.
            canopy.core.close_modal_after_dispatch(picker)?;
            assert_eq!(canopy.core.modal_region(), None);
            assert!(canopy.core.nodes[tree.b].hidden, "the overlay closes");
            assert!(canopy.core.nodes[tree.a].hidden, "the picker closes");
            Ok(())
        })
    }

    /// Return the owner that an overlay modal of `node` gets now.
    fn owner_for(core: &mut Core, node: NodeId) -> NodeId {
        CoreContext::new(core, node).overlay_owner()
    }

    #[test]
    fn an_overlay_belongs_to_the_modal_that_refuses_its_caller() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            let core = &mut canopy.core;
            core.set_focus(tree.a_a)?;
            core.set_hidden(tree.b, true)?;
            assert_eq!(owner_for(core, tree.root), tree.root, "no modal is open");

            let picker = core.open_modal(ModalOptions::new(tree.root, tree.a, tree.a_a))?;
            assert_eq!(owner_for(core, tree.a_b), tree.a_b, "the picker admits it");
            assert_eq!(owner_for(core, tree.root), tree.a);
            let owner = owner_for(core, tree.root);
            let help = core.open_modal(ModalOptions::new(owner, tree.b, tree.b_a))?;
            assert_eq!(owner_for(core, tree.a_b), tree.b, "the top modal decides");
            // The node that had the focus can go. Its modal keeps the overlay.
            core.remove_subtree(tree.a_a)?;
            assert!(core.modal_is_open(help));

            // A closing modal does not count, and one that a failure gives
            // back counts again.
            let mut scope = core.enter_dispatch();
            scope.close_modal_after_dispatch(help)?;
            assert_eq!(owner_for(&mut scope, tree.a_b), tree.a_b);
            assert_eq!(owner_for(&mut scope, tree.root), tree.a);
            scope.close_modal_after_dispatch(picker)?;
            assert_eq!(owner_for(&mut scope, tree.root), tree.root);
            assert!(matches!(
                scope.open_modal(ModalOptions::new(tree.root, tree.b, tree.b_a)),
                Err(Error::ModalClosing)
            ));
            scope.finish(false)?;
            assert_eq!(owner_for(core, tree.root), tree.b);

            // The overlay closes with the modal that it covers.
            core.close_modal_after_dispatch(picker)?;
            assert!(core.modal_retired(help));
            assert_eq!(owner_for(core, tree.root), tree.root);
            Ok(())
        })
    }

    #[test]
    fn removing_the_owner_retires_its_overlay() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            open_overlay_over_a(&mut canopy.core, &tree)?;
            canopy.with_root_context(|context| context.remove_subtree(tree.a))?;
            assert_eq!(canopy.core.modal_region(), None, "both scopes retire");
            Ok(())
        })
    }

    #[test]
    fn a_modal_ends_when_it_shows_no_more() -> Result<()> {
        // A switch from the page `a`, which holds the modal, to the page `b`.
        let switch = |core: &mut Core, tree: &TestTree| -> Result<()> {
            core.set_hidden(tree.a, true)?;
            core.set_hidden(tree.b, false).map(drop)
        };
        for in_an_edit in [false, true] {
            run_ttree(|canopy, _, tree| {
                let core = &mut canopy.core;
                core.set_hidden(tree.b, true)?;
                core.set_focus(tree.a_a)?;
                let token = core.open_modal(ModalOptions::new(tree.a, tree.a_b, tree.a_b))?;
                let probe = wake_probe(core, tree.a)?;
                core.wake_on_modal_close(token, probe)?;
                if in_an_edit {
                    core.with_tree_edit("switch", |core| switch(core, &tree))?;
                } else {
                    switch(core, &tree)?;
                }
                assert!(core.modal_retired(token));
                assert_eq!(core.modal_region(), None);
                assert!(woke(core, tree.a)?, "the owner learns of the end");
                let focus = core.focus.expect("the page that shows has the focus");
                assert!(is_shown(core, focus));
                assert!(core.set_focus(tree.b_a)?.changed());

                // The page comes back without the modal.
                core.set_hidden(tree.a, false)?;
                assert!(core.nodes[tree.a_b].hidden);
                Ok(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn a_modal_that_still_shows_stays_open() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            // An overlay shows over the page of its owner, not inside it.
            let core = &mut canopy.core;
            core.set_hidden(tree.b, true)?;
            let token = core.open_modal(ModalOptions::new(tree.a, tree.b, tree.b_a))?;
            core.set_hidden(tree.a, true)?;
            assert!(core.modal_is_open(token));
            assert_eq!(core.focus, Some(tree.b_a));

            // A node beside the modal does not hold it.
            core.set_hidden(tree.b_b, true)?;
            assert!(core.modal_is_open(token));
            Ok(())
        })
    }

    #[test]
    fn failed_open_restores_capture_focus_visibility_and_admission() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            let core = &mut canopy.core;
            core.set_focus(tree.a_a)?;
            core.capture_mouse(tree.a_a)?;
            core.set_hidden(tree.b, true)?;
            core.set_hidden(tree.b_a, true)?;
            let result = core
                .open_modal(ModalOptions::new(tree.root, tree.b, tree.b_a).with_dim_target(tree.a));
            assert!(result.is_err());
            assert_eq!(core.focus, Some(tree.a_a));
            assert_eq!(core.mouse_capture, Some(tree.a_a));
            assert!(core.nodes[tree.b].hidden);
            assert_eq!(core.modal_region(), None);
            assert!(core.modal_effects_for(tree.a).is_empty());
            Ok(())
        })
    }

    #[test]
    fn nested_close_restores_focus_and_keeps_unrelated_effects() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            let core = &mut canopy.core;
            core.set_focus(tree.a_a)?;
            core.capture_mouse(tree.a_a)?;
            let ordinary = effects::brightness(0.8);
            core.set_effect(tree.a, "test.ordinary", Some(Arc::clone(&ordinary)))?;
            let outer = core.open_modal(
                ModalOptions::new(tree.root, tree.b, tree.b_a).with_dim_target(tree.a),
            )?;
            assert_eq!(core.mouse_capture, None);
            assert!(core.set_focus(tree.a_a).is_err());
            assert!(core.capture_mouse(tree.a_a).is_err());
            let inner = core.open_modal(
                ModalOptions::new(tree.b, tree.b_b, tree.b_b).with_dim_target(tree.b_a),
            )?;
            core.close_modal_after_dispatch(inner)?;
            assert_eq!(core.modal_region(), Some(tree.b));
            assert_eq!(core.focus, Some(tree.b_a));
            let _inner = core.open_modal(
                ModalOptions::new(tree.b, tree.b_b, tree.b_b).with_dim_target(tree.b_a),
            )?;
            core.close_modal_after_dispatch(outer)?;
            assert_eq!(core.modal_region(), None);
            assert_eq!(core.focus, Some(tree.a_a));
            assert_eq!(core.mouse_capture, None);
            assert!(core.nodes[tree.b].hidden);
            assert!(core.nodes[tree.b_b].hidden);
            assert!(core.modal_effects_for(tree.a).is_empty());
            assert_eq!(core.nodes[tree.a].effects.len(), 1);
            assert!(Arc::ptr_eq(&ordinary, &core.nodes[tree.a].effects[0].1));
            core.close_modal_after_dispatch(outer)?;
            Ok(())
        })
    }

    #[test]
    fn close_uses_dispatch_checkpoint_and_replacement_retires_scope() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            let core = &mut canopy.core;
            core.set_focus(tree.a_a)?;
            let token = core.open_modal(
                ModalOptions::new(tree.root, tree.b, tree.b_a).with_dim_target(tree.a),
            )?;
            let mut scope = core.enter_dispatch();
            scope.close_modal_after_dispatch(token)?;
            assert_eq!(scope.modal_region(), Some(tree.b));
            scope.finish(false)?;
            assert_eq!(core.modal_region(), Some(tree.b));
            let mut scope = core.enter_dispatch();
            scope.close_modal_after_dispatch(token)?;
            assert!(!scope.nodes[tree.b].hidden);
            scope.finish(true)?;
            assert!(core.nodes[tree.b].hidden);
            let _token = core.open_modal(
                ModalOptions::new(tree.root, tree.b, tree.b_a).with_dim_target(tree.a),
            )?;
            core.replace_subtree(tree.b, Bb::new())?;
            assert_eq!(core.modal_region(), None);
            assert!(core.modal_effects_for(tree.a).is_empty());
            assert!(
                !core.nodes[tree.b].hidden,
                "retirement must not hide the replacement widget"
            );
            Ok(())
        })
    }

    #[test]
    fn removed_origin_focus_falls_back_inside_surviving_ancestor() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            let core = &mut canopy.core;
            core.set_focus(tree.a_a)?;
            let token = core.open_modal(ModalOptions::new(tree.root, tree.b, tree.b_a))?;
            core.remove_subtree(tree.a_a)?;
            core.close_modal_after_dispatch(token)?;
            assert_eq!(core.focus, Some(tree.a));
            Ok(())
        })
    }

    /// Takes no focus and names no target.
    struct Silent;

    impl Widget for Silent {}

    /// Records the paste events it declines.
    struct PasteLog {
        name: &'static str,
        log: Rc<RefCell<Vec<&'static str>>>,
    }

    impl Widget for PasteLog {
        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            true
        }

        fn on_event(&mut self, event: &Event, _ctx: &mut dyn Context) -> Result<EventOutcome> {
            if matches!(event, Event::Paste(_)) {
                self.log.borrow_mut().push(self.name);
            }
            Ok(EventOutcome::Ignore)
        }
    }

    #[test]
    fn focus_events_stop_at_the_modal_owner() -> Result<()> {
        let log = Rc::new(RefCell::new(Vec::new()));
        let mut core = Core::new();
        let mut parent = core.root;
        let mut nodes = Vec::new();
        for name in ["outside", "owner", "modal", "leaf"] {
            let node = core.create_detached(PasteLog {
                name,
                log: Rc::clone(&log),
            })?;
            core.attach(parent, node)?;
            nodes.push(node);
            parent = node;
        }
        core.open_modal(ModalOptions::new(nodes[1], nodes[2], nodes[3]))?;
        core.dispatch_event(nodes[3], &Event::Paste("text".into()))?;
        assert_eq!(*log.borrow(), ["leaf", "modal", "owner"]);
        Ok(())
    }

    /// Return a wake handle on `node`.
    fn wake_probe(core: &Core, node: NodeId) -> Result<NodeWakeHandle> {
        core.wake_handle(node, PollLifetime::Node)
    }

    /// Return whether the registry woke `node` since the last drain, and
    /// drain it.
    fn woke(core: &Core, node: NodeId) -> Result<bool> {
        Ok(core
            .wake_registry
            .drain()?
            .iter()
            .any(|owner| owner.node() == node))
    }

    #[test]
    fn regression_a_closing_modal_reads_closed_and_refuses_a_reopen() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            let core = &mut canopy.core;
            core.set_focus(tree.a_a)?;
            let token = core.open_modal(ModalOptions::new(tree.root, tree.b, tree.b_a))?;
            let mut scope = core.enter_dispatch();
            scope.close_modal_after_dispatch(token)?;
            scope.close_modal_after_dispatch(token)?;
            assert!(!scope.modal_is_open(token), "a closing modal reads closed");
            assert!(!scope.modal_retired(token), "its scope is not gone yet");
            assert!(matches!(
                scope.open_modal(ModalOptions::new(tree.root, tree.b, tree.b_a)),
                Err(Error::ModalClosing)
            ));
            scope.finish(true)?;
            assert!(core.modal_retired(token));
            assert!(!core.modal_is_open(token));
            let reopened = core.open_modal(ModalOptions::new(tree.root, tree.b, tree.b_a))?;
            assert!(core.modal_is_open(reopened));
            Ok(())
        })
    }

    #[test]
    fn regression_an_open_outside_the_region_left_by_a_close_is_invalid() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            let core = &mut canopy.core;
            core.set_focus(tree.a_a)?;
            core.open_modal(ModalOptions::new(tree.root, tree.a, tree.a_a))?;
            let inner = core.open_modal(ModalOptions::new(tree.a, tree.a_a, tree.a_a))?;
            let mut scope = core.enter_dispatch();
            scope.close_modal_after_dispatch(inner)?;
            // After the close, A's region still refuses B.
            assert!(matches!(
                scope.open_modal(ModalOptions::new(tree.root, tree.b, tree.b_a)),
                Err(Error::Invalid(_))
            ));
            // A modal inside A waits for the close.
            assert!(matches!(
                scope.open_modal(ModalOptions::new(tree.a, tree.a_b, tree.a_b)),
                Err(Error::ModalClosing)
            ));
            scope.finish(true)
        })
    }

    #[test]
    fn regression_an_open_from_inside_a_closing_modal_waits_for_the_close() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            let core = &mut canopy.core;
            core.set_focus(tree.a_a)?;
            core.set_hidden(tree.b, true)?;
            let picker = core.open_modal(ModalOptions::new(tree.root, tree.a, tree.a_a))?;
            let mut scope = core.enter_dispatch();
            scope.close_modal_after_dispatch(picker)?;
            // The queued close would end each of these with the picker.
            let overlay = ModalOptions::new(owner_for(&mut scope, tree.a_b), tree.b, tree.b_a);
            let nested = ModalOptions::new(tree.a, tree.a_b, tree.a_b);
            for options in [overlay, nested] {
                let opened = scope.open_modal(options);
                assert!(matches!(opened, Err(Error::ModalClosing)), "{opened:?}");
            }
            assert!(scope.nodes[tree.b].hidden, "a refused open shows nothing");
            scope.finish(true)
        })
    }

    #[test]
    fn regression_a_discarded_close_gives_back_an_open_modal() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            let core = &mut canopy.core;
            core.set_focus(tree.a_a)?;
            let token = core.open_modal(ModalOptions::new(tree.root, tree.b, tree.b_a))?;
            let probe = wake_probe(core, tree.a)?;
            core.wake_on_modal_close(token, probe)?;

            // A failed dispatch.
            let mut scope = core.enter_dispatch();
            scope.close_modal_after_dispatch(token)?;
            assert!(!scope.modal_is_open(token));
            scope.finish(false)?;
            assert!(core.modal_is_open(token));

            // A nested dispatch that fails.
            let mut outer = core.enter_dispatch();
            let mut nested = outer.enter_dispatch();
            nested.close_modal_after_dispatch(token)?;
            assert!(!nested.modal_is_open(token));
            nested.finish(false)?;
            assert!(outer.modal_is_open(token));
            outer.finish(true)?;
            assert!(core.modal_is_open(token));

            // A tree edit that rolls back.
            let mut scope = core.enter_dispatch();
            let failed: Result<()> = scope.with_tree_edit("failed edit", |core| {
                core.close_modal_after_dispatch(token)?;
                assert!(!core.modal_is_open(token));
                Err(Error::Invalid("abort edit".into()))
            });
            assert!(failed.is_err());
            assert!(scope.modal_is_open(token));
            scope.finish(true)?;
            assert!(core.modal_is_open(token));

            // An earlier posted call that fails before the queued close.
            let stamp = core.widget_stamp(tree.b_a)?;
            let mut scope = core.enter_dispatch();
            let ran = scope.with_widget_ctx(tree.b_a, |_widget, ctx| -> Result<()> {
                ctx.with_widget_mut_or_post(stamp, |_: &mut BbLa, _| {
                    Err(Error::Invalid("posted call failed".into()))
                })?;
                ctx.close_modal(token)?;
                assert!(!ctx.modal_is_open(token));
                Ok(())
            })?;
            ran?;
            assert!(
                scope.finish(true).is_err(),
                "the posted call stops the drain"
            );
            assert!(core.modal_is_open(token));
            assert!(!woke(core, tree.a)?, "a discarded close wakes nothing");
            Ok(())
        })
    }

    #[test]
    fn closing_an_older_modal_closes_and_wakes_the_younger() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            let core = &mut canopy.core;
            core.set_focus(tree.a_a)?;
            let outer = core.open_modal(ModalOptions::new(tree.root, tree.b, tree.b_a))?;
            let inner = core.open_modal(ModalOptions::new(tree.b, tree.b_b, tree.b_b))?;
            core.wake_on_modal_close(inner, wake_probe(core, tree.a)?)?;
            core.wake_on_modal_close(outer, wake_probe(core, tree.a_b)?)?;
            let mut scope = core.enter_dispatch();
            scope.close_modal_after_dispatch(outer)?;
            assert!(!scope.modal_is_open(inner), "the younger modal closes too");
            assert!(!woke(&scope, tree.a)?, "no wake before the close commits");
            scope.finish(true)?;
            assert!(core.modal_retired(inner));
            let woken = core.wake_registry.drain()?;
            assert!(woken.iter().any(|owner| owner.node() == tree.a));
            assert!(woken.iter().any(|owner| owner.node() == tree.a_b));
            Ok(())
        })
    }

    #[test]
    fn a_move_under_a_hidden_node_closes_the_modal_inside() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            let core = &mut canopy.core;
            core.set_hidden(tree.b, true)?;
            let token = core.open_modal(ModalOptions::new(tree.a, tree.a_a, tree.a_a))?;
            core.set_children(tree.b, vec![tree.b_a, tree.b_b, tree.a])?;
            assert!(core.modal_retired(token), "nobody sees the modal");
            assert!(core.modal_admits(tree.root));
            Ok(())
        })
    }

    #[test]
    fn a_scoped_modal_follows_its_owner_to_another_parent() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            let core = &mut canopy.core;
            core.input_map.bind(
                'x'.into(),
                BindingOptions::new(BindingTier::Default, "Around B")
                    .with_path(PathFilter::new("bb")?),
                BindingAction::Menu("menu".into()),
            )?;
            core.open_modal(ModalOptions::new(tree.a, tree.a_a, tree.a_a).with_scoped_bindings())?;
            assert_eq!(core.input_map.candidate_keys(), [key::Key::from('x')]);

            core.set_children(tree.b, vec![tree.b_a, tree.b_b, tree.a])?;
            assert!(
                core.input_map.candidate_keys().is_empty(),
                "the binding is now scoped to a region around the owner"
            );
            Ok(())
        })
    }

    #[test]
    fn removing_a_modal_owner_wakes_its_close_handle_once() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            let core = &mut canopy.core;
            core.set_focus(tree.a_a)?;
            let token = core.open_modal(ModalOptions::new(tree.b, tree.b_b, tree.b_b))?;
            core.wake_on_modal_close(token, wake_probe(core, tree.a)?)?;
            core.replace_subtree(tree.b, Bb::new())?;
            assert!(core.modal_retired(token));
            assert!(woke(core, tree.a)?);
            core.remove_subtree(tree.a_b)?;
            assert!(!woke(core, tree.a)?, "the handle wakes once");
            // A handle registered after the scope is gone wakes at once.
            core.wake_on_modal_close(token, wake_probe(core, tree.a)?)?;
            assert!(woke(core, tree.a)?);
            Ok(())
        })
    }

    /// Return the node that has the focus once the modals admit `node`.
    fn returning(canopy: &Canopy, node: NodeId) -> Option<NodeId> {
        canopy.with_root_view(|context| context.returning_focus(node))
    }

    /// Give `node` the focus from the root's context, now or later.
    fn give_focus(canopy: &mut Canopy, node: NodeId) -> Result<()> {
        canopy.with_root_context(|context| context.focus_when_admitted(node))
    }

    #[test]
    fn a_refused_node_takes_the_focus_when_its_modal_closes() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            // Without a modal, the focus moves at once.
            give_focus(canopy, tree.a_a)?;
            assert_eq!(canopy.core.focus, Some(tree.a_a));
            assert_eq!(returning(canopy, tree.b_a), Some(tree.a_a));

            let token = canopy
                .core
                .open_modal(ModalOptions::new(tree.root, tree.b, tree.b_a))?;
            assert_eq!(returning(canopy, tree.a_b), Some(tree.a_a));
            // The last call decides, and the focus stays in the modal.
            give_focus(canopy, tree.a)?;
            give_focus(canopy, tree.a_b)?;
            assert_eq!(canopy.core.focus, Some(tree.b_a));
            assert_eq!(returning(canopy, tree.a_a), Some(tree.a_b));
            // The modal admits its own nodes, so they take the focus now.
            give_focus(canopy, tree.b_b)?;
            assert_eq!(canopy.core.focus, Some(tree.b_b));
            assert_eq!(returning(canopy, tree.b), Some(tree.b_b));

            canopy.core.close_modal_after_dispatch(token)?;
            assert_eq!(canopy.core.focus, Some(tree.a_b));
            Ok(())
        })
    }

    #[test]
    fn a_region_keeps_the_focus_that_its_modal_returns_to_it() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            // What a region says: that it keeps the focus, and that it is on
            // the focus path now.
            let says = |canopy: &Canopy, node: NodeId| {
                canopy.with_root_view(|context| {
                    (context.keeps_focus(node), context.is_on_focus_path(node))
                })
            };
            canopy.core.set_focus(tree.a_a)?;
            assert_eq!(says(canopy, tree.a), (true, true));
            assert_eq!(says(canopy, tree.a_a), (true, true), "the node itself");
            assert_eq!(says(canopy, tree.b), (false, false));

            // A modal inside `b` while the focus belongs to `a`.
            let token = canopy
                .core
                .open_modal(ModalOptions::new(tree.b, tree.b_b, tree.b_b))?;
            assert_eq!(says(canopy, tree.a), (true, false));
            assert_eq!(says(canopy, tree.b), (false, true));
            assert_eq!(says(canopy, tree.b_b), (true, true), "the modal has it");
            assert_eq!(says(canopy, tree.root), (true, true));
            give_focus(canopy, tree.b_a)?;
            assert_eq!(says(canopy, tree.a), (false, false));
            assert_eq!(says(canopy, tree.b), (true, true));

            canopy.core.close_modal_after_dispatch(token)?;
            assert_eq!(says(canopy, tree.b), (true, true));
            assert_eq!(says(canopy, tree.b_b), (false, false));
            Ok(())
        })
    }

    #[test]
    fn a_hidden_region_does_not_keep_the_focus_that_it_cannot_get_back() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            for hidden in [tree.a, tree.a_a] {
                canopy.core.set_focus(tree.a_a)?;
                let token = canopy
                    .core
                    .open_modal(ModalOptions::new(tree.b, tree.b_b, tree.b_b))?;
                canopy.core.set_hidden(hidden, true)?;
                let keeps = |canopy: &Canopy| {
                    [tree.a, tree.a_a]
                        .map(|node| canopy.with_root_view(|ctx| ctx.keeps_focus(node)))
                };
                let (said, target) = (keeps(canopy), returning(canopy, tree.a));
                canopy.core.close_modal_after_dispatch(token)?;
                assert_eq!(said, keeps(canopy), "the close keeps the answer");
                assert_eq!(target, canopy.core.focus);
                canopy.core.set_hidden(hidden, false)?;
            }
            Ok(())
        })
    }

    #[test]
    fn each_nested_modal_restores_its_own_target() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            canopy.core.set_focus(tree.a_a)?;
            for together in [false, true] {
                let outer = canopy
                    .core
                    .open_modal(ModalOptions::new(tree.root, tree.b, tree.b_a))?;
                let inner = canopy
                    .core
                    .open_modal(ModalOptions::new(tree.b, tree.b_b, tree.b_b))?;
                // Outside both modals, between them, and inside the inner one.
                give_focus(canopy, tree.a_b)?;
                give_focus(canopy, tree.b)?;
                give_focus(canopy, tree.b_b)?;
                assert_eq!(canopy.core.focus, Some(tree.b_b));
                assert_eq!(returning(canopy, tree.a), Some(tree.a_b));
                assert_eq!(returning(canopy, tree.b_a), Some(tree.b));
                if !together {
                    canopy.core.close_modal_after_dispatch(inner)?;
                    assert_eq!(canopy.core.focus, Some(tree.b));
                }
                canopy.core.close_modal_after_dispatch(outer)?;
                assert_eq!(canopy.core.focus, Some(tree.a_b));
            }
            Ok(())
        })
    }

    #[test]
    fn an_overlay_and_its_owner_restore_their_own_targets() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            for together in [false, true] {
                let (picker, question) = open_overlay_over_a(&mut canopy.core, &tree)?;
                // The question is not inside the picker, so it alone refuses
                // a node of the picker.
                give_focus(canopy, tree.root)?;
                give_focus(canopy, tree.a_b)?;
                give_focus(canopy, tree.b_b)?;
                assert_eq!(canopy.core.focus, Some(tree.b_b));
                assert_eq!(returning(canopy, tree.root), Some(tree.root));
                assert_eq!(returning(canopy, tree.a), Some(tree.a_b));
                if !together {
                    canopy.core.close_modal_after_dispatch(question)?;
                    assert_eq!(canopy.core.focus, Some(tree.a_b));
                }
                canopy.core.close_modal_after_dispatch(picker)?;
                assert_eq!(canopy.core.focus, Some(tree.root));
                canopy.core.set_hidden(tree.a, false)?;
            }
            Ok(())
        })
    }

    #[test]
    fn a_target_that_left_falls_back_and_a_missing_one_changes_nothing() -> Result<()> {
        type Leave = fn(&mut Core, NodeId) -> Result<()>;
        let ways: [Leave; 4] = [
            Core::remove_subtree,
            Core::detach,
            |core, node| core.set_hidden(node, true).map(drop),
            |core, node| core.replace_subtree(node, Silent),
        ];
        for leave in ways {
            run_ttree(|canopy, _, tree| {
                canopy.core.set_focus(tree.b_a)?;
                let token = canopy
                    .core
                    .open_modal(ModalOptions::new(tree.b, tree.b_b, tree.b_b))?;
                give_focus(canopy, tree.a_b)?;
                leave(&mut canopy.core, tree.a_b)?;
                canopy.core.close_modal_after_dispatch(token)?;
                assert_eq!(canopy.core.focus, Some(tree.a), "its nearest ancestor");
                Ok(())
            })?;
        }
        run_ttree(|canopy, _, tree| {
            canopy.core.set_focus(tree.a_a)?;
            canopy.core.detach(tree.a_b)?;
            for modal in [false, true] {
                if modal {
                    canopy
                        .core
                        .open_modal(ModalOptions::new(tree.root, tree.b, tree.b_a))?;
                }
                let focus = canopy.core.focus;
                assert!(matches!(
                    give_focus(canopy, tree.a_b),
                    Err(Error::NodeDetached(node)) if node == tree.a_b
                ));
                assert_eq!(canopy.core.focus, focus);
                assert_eq!(returning(canopy, tree.a), Some(tree.a_a));
            }
            canopy.core.remove_subtree(tree.a_b)?;
            assert!(matches!(
                give_focus(canopy, tree.a_b),
                Err(Error::NodeNotFound(node)) if node == tree.a_b
            ));
            assert_eq!(returning(canopy, tree.a), Some(tree.a_a));
            Ok(())
        })
    }

    #[test]
    fn a_failure_keeps_or_restores_the_focus_target() -> Result<()> {
        run_ttree(|canopy, _, tree| {
            canopy.core.set_focus(tree.a_a)?;
            let token = canopy
                .core
                .open_modal(ModalOptions::new(tree.root, tree.b, tree.b_a))?;
            // An edit that rolls back restores the target.
            let failed: Result<()> = canopy.with_root_context(|context| {
                context.edit_structure(|context| {
                    context.focus_when_admitted(tree.a_b)?;
                    assert_eq!(context.returning_focus(tree.a), Some(tree.a_b));
                    Err(Error::Invalid("abandoned".into()))
                })
            });
            assert!(failed.is_err());
            assert_eq!(returning(canopy, tree.a), Some(tree.a_a));

            // The target can change after the close is queued. A failed
            // dispatch drops the close and keeps the target.
            let mut scope = canopy.core.enter_dispatch();
            scope.close_modal_after_dispatch(token)?;
            scope.focus_when_admitted(tree.a_b)?;
            scope.finish(false)?;
            assert_eq!(canopy.core.focus, Some(tree.b_a));
            assert_eq!(returning(canopy, tree.a), Some(tree.a_b));
            canopy.core.close_modal_after_dispatch(token)?;
            assert_eq!(canopy.core.focus, Some(tree.a_b));
            Ok(())
        })
    }
}
