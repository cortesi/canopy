//! Consumer-aware binding selection shared by routing and analysis.
//!
//! The registry ranks candidates. An intent candidate is eligible only
//! when the node's widget accepts the intent in its current state, and a
//! command candidate only when its command has a target that shows. Routing,
//! route explanation, help, checked dispatch, and diagnostics all select
//! through this module, so they cannot disagree about the winner.

use crate::{
    NodeId,
    commands::{CommandCall, CommandResolver},
    core::{
        Core,
        context::CoreViewContext,
        inputmap::BindingRecord,
        world::{CoreOwner, WidgetOperation},
    },
    error::Result,
    input::{BindingAction, Event, InputSpec, Intent, NavIntent, key::Key},
    path::Path,
    widget::EventOutcome,
};

impl Core {
    /// Select the first eligible binding for `key` at `node`.
    pub(crate) fn select_key_binding(
        &self,
        node: NodeId,
        path: &Path,
        key: Key,
        focus: NodeId,
    ) -> Option<&BindingRecord> {
        self.select_binding(node, path, InputSpec::Key(key), focus)
    }

    /// Select the first eligible binding for `input` at `node`.
    ///
    /// An intent candidate is eligible only when the node's widget accepts the
    /// intent, and a command candidate only when its command has a target that
    /// shows. An ineligible candidate is dormant: it falls through to the next
    /// candidate, so it never shadows a usable binding, and help never lists
    /// it. `focus` is the route start, so acceptance answers for the route the
    /// caller inspects.
    pub(crate) fn select_binding(
        &self,
        node: NodeId,
        path: &Path,
        input: InputSpec,
        focus: NodeId,
    ) -> Option<&BindingRecord> {
        self.input_map
            .candidates(path, input)
            .into_iter()
            .map(|candidate| candidate.record)
            .find(|record| self.binding_eligible(record, node, focus))
    }

    /// Return whether a candidate bound at `node` can act now.
    pub(crate) fn binding_eligible(
        &self,
        record: &BindingRecord,
        node: NodeId,
        focus: NodeId,
    ) -> bool {
        match &record.action {
            BindingAction::Intent(intent) => self.node_accepts_intent(node, *intent, focus),
            BindingAction::Command(call) => self.command_has_target(call, node),
            BindingAction::Script(_) | BindingAction::Menu(_) => true,
        }
    }

    /// Return whether `call`, bound at `node`, resolves to a target that
    /// shows.
    ///
    /// A command the registry does not know stays eligible, so dispatch
    /// reports the mistake instead of the key falling through in silence.
    fn command_has_target(&self, call: &CommandCall, node: NodeId) -> bool {
        self.commands.get(call.id.0).is_none_or(|spec| {
            CommandResolver::for_target(self, call.target_or(node)).has_target(spec)
        })
    }

    /// Select the binding a transient mode runs for `key` on `start`'s route.
    ///
    /// The winner is the first node on the modal-bounded route with an
    /// eligible binding. Routing and analysis both use this, so a transient
    /// key dispatches where its explanation says it will.
    pub(crate) fn transient_winner(
        &self,
        start: NodeId,
        key: Key,
    ) -> Option<(NodeId, Path, &BindingRecord)> {
        self.route(start).find_map(|(node, path)| {
            self.select_key_binding(node, &path, key, start)
                .map(|binding| (node, path, binding))
        })
    }

    /// Return the widget's key prediction at `node` on `focus`'s route.
    ///
    /// Fails when the widget cannot be read, as when it is running a
    /// callback.
    pub(crate) fn node_key_outcome(
        &self,
        node: NodeId,
        key: Key,
        focus: NodeId,
    ) -> Result<EventOutcome> {
        let context = CoreViewContext::with_focus(self, node, focus);
        self.with_widget(
            node,
            WidgetOperation::access("key prediction"),
            |widget, _| widget.key_outcome(key, &context),
        )
    }

    /// Return the widget's key prediction for analysis.
    ///
    /// A widget that cannot be read, because it is running the callback that
    /// asks, predicts [`EventOutcome::Ignore`], as it would decline an intent.
    pub(crate) fn predict_key(&self, node: NodeId, key: Key, focus: NodeId) -> EventOutcome {
        self.node_key_outcome(node, key, focus)
            .unwrap_or(EventOutcome::Ignore)
    }

    /// Return whether `node` consumes `intent` on `focus`'s route: its widget
    /// accepts it, or its view scrolls with a navigation intent.
    ///
    /// A widget that cannot be read declines, so it never becomes the consumer
    /// of an intent.
    pub(crate) fn node_accepts_intent(&self, node: NodeId, intent: Intent, focus: NodeId) -> bool {
        self.widget_accepts_intent(node, intent, focus)
            || intent.nav().is_some_and(|nav| {
                self.nav_scroll(self.nav_scroll_target(node, nav, focus), nav)
                    .is_some()
            })
    }

    /// Return the node whose view a declined `nav` at `node` scrolls: the
    /// widget's scroll target, or else the node itself.
    ///
    /// A widget that cannot be read names no target.
    fn nav_scroll_target(&self, node: NodeId, nav: NavIntent, focus: NodeId) -> NodeId {
        let context = CoreViewContext::with_focus(self, node, focus);
        self.with_widget(
            node,
            WidgetOperation::access("scroll target"),
            |widget, _| widget.scroll_target(nav, &context),
        )
        .ok()
        .flatten()
        .unwrap_or(node)
    }

    /// Return whether the widget at `node` itself accepts `intent`.
    fn widget_accepts_intent(&self, node: NodeId, intent: Intent, focus: NodeId) -> bool {
        let context = CoreViewContext::with_focus(self, node, focus);
        self.with_widget(
            node,
            WidgetOperation::access("intent selection"),
            |widget, _| widget.accepts_intent(intent, &context),
        )
        .unwrap_or(false)
    }

    /// Run one intent on the node that accepted it, for the route that `focus`
    /// started.
    ///
    /// Selection admitted the intent for that route focus, so dispatch asks
    /// the same question of it, even when a widget earlier on the route has
    /// moved the live focus since.
    pub(crate) fn dispatch_intent_on_node(
        &mut self,
        node: NodeId,
        intent: Intent,
        event: &Event,
        focus: NodeId,
    ) -> Result<()> {
        // A navigation intent the widget declines is the runtime's default:
        // it scrolls the widget's scroll target, or else the node's view.
        if let Some(nav) = intent.nav()
            && !self.widget_accepts_intent(node, intent, focus)
        {
            let target = self.nav_scroll_target(node, nav, focus);
            if let Some(op) = self.nav_scroll(target, nav) {
                self.scroll(target, op);
            }
            return Ok(());
        }
        self.enter_event(event)
            .with_widget_ctx(node, |widget, context| widget.on_intent(intent, context))?
    }
}
