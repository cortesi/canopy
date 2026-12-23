//! Consumer-aware binding selection shared by routing and analysis.
//!
//! The registry ranks candidates. An intent candidate is eligible only
//! when the node's widget accepts the intent in its current state, and a
//! command candidate only when its command has a target that shows. A
//! navigation intent that the widget declines scrolls the view, but not with a
//! key that the widget takes itself. A key that no early binding takes is the
//! widget's when it accepts the key. Routing, route explanation, help, checked
//! dispatch, and diagnostics all decide through this module, so they cannot
//! disagree about the winner.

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
        let key = self.widget_key(input);
        self.input_map
            .candidates(path, input)
            .into_iter()
            .map(|candidate| candidate.record)
            .find(|record| self.binding_eligible(record, node, key, focus))
    }

    /// Return the key that `input` gives to a widget when no binding takes it
    /// first. A mouse event gives none, and neither does a key while a menu
    /// waits for it.
    pub(crate) fn widget_key(&self, input: InputSpec) -> Option<Key> {
        match input {
            InputSpec::Key(key) if self.open_menu_name().is_none() => Some(key),
            InputSpec::Key(_) | InputSpec::Mouse(_) => None,
        }
    }

    /// Return whether a candidate bound at `node` can act now. `key` is the
    /// input's [`Core::widget_key`].
    pub(crate) fn binding_eligible(
        &self,
        record: &BindingRecord,
        node: NodeId,
        key: Option<Key>,
        focus: NodeId,
    ) -> bool {
        match &record.action {
            BindingAction::Intent(intent) => self.node_accepts_intent(node, *intent, key, focus),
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

    /// Select the binding that the open menu runs for `key` on `start`'s route.
    ///
    /// The winner is the first node on the modal-bounded route with an
    /// eligible binding. Routing and analysis both use this, so a key of a menu
    /// dispatches where its explanation says it will.
    pub(crate) fn menu_winner(
        &self,
        start: NodeId,
        key: Key,
    ) -> Option<(NodeId, Path, &BindingRecord)> {
        self.route(start).find_map(|(node, path)| {
            self.select_key_binding(node, &path, key, start)
                .map(|binding| (node, path, binding))
        })
    }

    /// Return whether the widget at `node` consumes `key` on `focus`'s route.
    ///
    /// A widget outside the open modal takes no key, although the route still
    /// offers the key to the bindings of its node. A widget that cannot be
    /// read, because it is running the callback that asks, declines, as it
    /// does for an intent.
    pub(crate) fn node_accepts_key(&self, node: NodeId, key: Key, focus: NodeId) -> bool {
        let context = CoreViewContext::with_focus(self, node, focus);
        self.modal_admits(node)
            && self
                .with_widget(
                    node,
                    WidgetOperation::access("key selection"),
                    |widget, _| widget.accepts_key(key, &context),
                )
                .unwrap_or(false)
    }

    /// Give `key` to the widget of the node that accepted it.
    pub(crate) fn dispatch_key_on_node(&mut self, node: NodeId, key: Key) -> Result<()> {
        self.enter_event(&Event::Key(key))
            .with_widget_ctx(node, |widget, context| widget.on_key(key, context))?
    }

    /// Return whether `node` consumes `intent` on `focus`'s route: its widget
    /// accepts it, or its view scrolls with a navigation intent.
    ///
    /// An intent comes before the raw key, so the view scrolls only when the
    /// widget would decline `key`, the [`Core::widget_key`] of the input. A
    /// letter then stays text in a field whose view can move.
    ///
    /// A widget that cannot be read declines, so it never becomes the consumer
    /// of an intent.
    pub(crate) fn node_accepts_intent(
        &self,
        node: NodeId,
        intent: Intent,
        key: Option<Key>,
        focus: NodeId,
    ) -> bool {
        self.widget_accepts_intent(node, intent, key, focus)
            || intent.nav().is_some_and(|nav| {
                self.nav_scroll(self.nav_scroll_target(node, nav, focus), nav)
                    .is_some()
                    && !key.is_some_and(|key| self.node_accepts_key(node, key, focus))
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

    /// Return whether the widget at `node` itself accepts `intent` from the
    /// binding of `key`, the [`Core::widget_key`] of the input.
    fn widget_accepts_intent(
        &self,
        node: NodeId,
        intent: Intent,
        key: Option<Key>,
        focus: NodeId,
    ) -> bool {
        let context = CoreViewContext::with_focus(self, node, focus).offering(key);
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
    /// Selection admitted the intent for that route focus and for `key`, so
    /// dispatch asks the same question of it. When nothing has the focus, the
    /// route starts at the root, which is then its focus and not the live one.
    pub(crate) fn dispatch_intent_on_node(
        &mut self,
        node: NodeId,
        intent: Intent,
        event: &Event,
        key: Option<Key>,
        focus: NodeId,
    ) -> Result<()> {
        // A navigation intent the widget declines is the runtime's default:
        // it scrolls the widget's scroll target, or else the node's view.
        // Selection left the keys that the widget takes itself to it.
        if let Some(nav) = intent.nav()
            && !self.widget_accepts_intent(node, intent, key, focus)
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
