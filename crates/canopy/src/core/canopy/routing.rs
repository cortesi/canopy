//! Input routing and event dispatch for the canopy facade.

use std::mem;

use ruau::vm::Scope;

use super::{AUTOMATION_SERVICE_BUDGET, AdapterEvent, Canopy};
use crate::{
    NodeId, commands,
    core::{
        Core, inputmap,
        inputmap::{ResolvedBinding, RunBinding, RunTarget},
        notice::NoticeSource,
        world::{CoreOwner, scroll::DefaultAction},
    },
    error::{Error, Result},
    geom::{Point, PointI32, Size},
    input::{
        BindingActionKind, BindingId, BindingPhase, Event, Intent, KeyDispatchDivergence,
        KeyExpectation, KeyRouteExplanation, KeyRouteStep, RouteOutcome, StepBinding, key, mouse,
    },
    path::Path,
    script::LuauFunctionId,
    widget::EventOutcome,
};

/// What one entry in a key or mouse route trace records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, crate::ScriptEnum)]
pub enum RouteTraceKind {
    /// The route start was selected.
    Start,
    /// A before-widget binding matched.
    BeforeWidgetBinding,
    /// An intent was offered to the node, which accepted it.
    OfferIntent,
    /// The event was offered to the node's widget.
    Widget,
    /// An after-widget binding matched after the widget declined the event.
    AfterWidgetBinding,
    /// A resolved binding ran.
    RunBinding,
    /// The runtime applied the input's default action to a node.
    DefaultAction,
    /// Routing moved from a node to its parent.
    Bubble,
    /// A widget or binding handled the event.
    Handled,
    /// Routing ended without a handler.
    Unhandled,
    /// A binding or a widget handler failed, and the failure became a notice
    /// that consumed the input.
    Notice,
}

/// One entry in the most recent input route trace.
#[derive(Debug, Clone, PartialEq, Eq, crate::ScriptRecord)]
pub struct RouteTraceEntry {
    /// What this entry records.
    pub kind: RouteTraceKind,
    /// Node associated with this route step.
    pub node: Option<NodeId>,
    /// Path visible to binding resolution at this route step.
    pub path: String,
    /// Human-readable route detail.
    pub detail: String,
}

/// Input routed through the shared bubbling pipeline.
#[derive(Clone, Copy)]
enum RoutedInput {
    /// Key input.
    Key(key::Key),
    /// Mouse input in screen coordinates.
    Mouse(mouse::MouseEvent),
}

impl RoutedInput {
    /// Return the binding input spec for this routed input.
    fn input_spec(self) -> inputmap::InputSpec {
        match self {
            Self::Key(key) => inputmap::InputSpec::Key(key),
            Self::Mouse(mouse) => inputmap::InputSpec::Mouse(mouse.into()),
        }
    }

    /// Return the event to dispatch to a specific node.
    fn event_for_node(self, core: &Core, node_id: NodeId) -> Event {
        match self {
            Self::Key(key) => Event::Key(key),
            Self::Mouse(mouse) => Event::Mouse(Self::local_mouse(core, node_id, mouse)),
        }
    }

    /// Return the action the runtime applies when a route node declines this
    /// input.
    fn default_action(self) -> Option<DefaultAction> {
        match self {
            Self::Key(_) => None,
            Self::Mouse(mouse) => mouse.action.scroll_delta().map(DefaultAction::Scroll),
        }
    }

    /// Return a short diagnostic label.
    fn label(self) -> &'static str {
        match self {
            Self::Key(_) => "key",
            Self::Mouse(_) => "mouse",
        }
    }

    /// Convert a screen-space mouse event to a node-local event.
    ///
    /// The location becomes relative to the node's content origin. It stays
    /// signed, so padding above or left of the content, and captured events
    /// beyond the node, keep their true offset.
    fn local_mouse(core: &Core, node_id: NodeId, mouse: mouse::MouseEvent) -> mouse::MouseEvent {
        let view = core
            .nodes
            .get(node_id)
            .map(|node| node.view)
            .unwrap_or_default();
        mouse::MouseEvent {
            location: view.screen_to_viewport(mouse.location),
            ..mouse
        }
    }
}

impl Canopy {
    /// Return the node under a screen location, or none off screen.
    fn node_at(&self, location: PointI32) -> Result<Option<NodeId>> {
        match Point::try_from(location) {
            Ok(screen) => self.core.locate_node(self.core.root, screen),
            Err(_) => Ok(None),
        }
    }

    /// Return the starting target and binding path for a mouse event.
    ///
    /// The node that holds the mouse gets the event, or else the node under
    /// the pointer. A modal takes an event outside its region, except the
    /// motion and the release of a drag that a node inside the modal holds.
    fn mouse_route_start(&mut self, event: mouse::MouseEvent) -> Result<(Option<NodeId>, Path)> {
        self.core.validate_track_capture()?;
        let hit = self.node_at(event.location)?;
        let inside = self
            .core
            .modal_region()
            .is_none_or(|modal| hit.is_some_and(|node| self.core.is_ancestor_or_self(modal, node)));
        let drags = matches!(
            event.action,
            mouse::Action::Drag | mouse::Action::Moved | mouse::Action::Up
        );
        if (inside || drags)
            && let Some(holder) = self.core.mouse_capture
            && self.core.validate_attached_node(holder).is_ok()
            && self.core.modal_admits(holder)
        {
            return Ok((Some(holder), self.core.path_of(self.core.root, holder)));
        }
        if !inside {
            return Ok((None, Path::empty()));
        }
        // A holder that is gone, or that a modal shuts out, loses the mouse.
        self.core.clear_mouse_capture()?;
        self.core.track_hit = self.core.track_at(event)?;
        let hit = self.core.track_hit.map(|hit| hit.track.owner).or(hit);
        let path = hit
            .map(|id| self.core.path_of(self.core.root, id))
            .unwrap_or_else(Path::empty);
        Ok((hit, path))
    }

    /// Add one entry to the current route trace.
    fn trace_route(
        &mut self,
        kind: RouteTraceKind,
        node: Option<NodeId>,
        path: &Path,
        detail: impl Into<String>,
    ) {
        self.route_trace.push(RouteTraceEntry {
            kind,
            node,
            path: path.to_string(),
            detail: detail.into(),
        });
    }

    /// Run one widget handler of a route in its own completion boundary, and
    /// name the widget as the source of a failure.
    fn run_handler<R>(&mut self, f: impl FnOnce(&mut Core) -> Result<R>) -> Result<R> {
        self.enter_notice(NoticeSource::Widget)
            .with_dispatch_boundary(|canopy| f(&mut canopy.core))
    }

    /// End a route whose binding or widget handler failed.
    ///
    /// A notice-class failure is recorded and traced, and consumes the input.
    /// Any other failure is fatal and returns.
    fn route_notice(
        &mut self,
        error: Error,
        source: NoticeSource,
        node: NodeId,
        path: &Path,
    ) -> Result<bool> {
        self.notice_or_fail(error, source, Some(node))?;
        let message = self
            .core
            .notices
            .entries()
            .last()
            .map(|notice| notice.message.clone())
            .unwrap_or_default();
        self.trace_route(RouteTraceKind::Notice, Some(node), path, message);
        Ok(true)
    }

    /// Propagate a key or mouse event through one bubbling route.
    ///
    /// At each node a before-widget binding or an accepted intent acts first,
    /// then the widget, then an after-widget binding. The first that acts
    /// consumes the input. A widget takes a key only when it accepts it, and a
    /// declined key runs nothing.
    ///
    /// `scope` carries an active script scope so Luau bindings run inside it.
    fn route_input(
        &mut self,
        start: Option<NodeId>,
        path: Path,
        input: RoutedInput,
        scope: Option<&Scope<'_>>,
        guard: Option<&mut KeyRouteGuard>,
    ) -> Result<bool> {
        self.with_notice_boundary(NoticeSource::Widget, None, |canopy| {
            canopy.route_input_inner(start, path, input, scope, guard)
        })
    }

    /// Route one synchronous input inside a shared completion boundary.
    fn route_input_inner(
        &mut self,
        start: Option<NodeId>,
        mut path: Path,
        input: RoutedInput,
        scope: Option<&Scope<'_>>,
        mut guard: Option<&mut KeyRouteGuard>,
    ) -> Result<bool> {
        self.route_trace.clear();
        if self.core.modal_region().is_some()
            && !start.is_some_and(|node| self.core.modal_admits(node))
        {
            return Ok(true);
        }
        let modal_owner = self.core.modal_owner();
        self.trace_route(
            RouteTraceKind::Start,
            start,
            &path,
            format!("{} route selected", input.label()),
        );

        let mut target = start;
        while let Some(id) = target {
            if !self.core.nodes.contains_key(id) {
                self.trace_route(
                    RouteTraceKind::Unhandled,
                    Some(id),
                    &path,
                    "target node disappeared",
                );
                return Ok(false);
            }
            if let Some(guard) = guard.as_deref_mut() {
                guard.observe_node(id);
                if guard.tripped() {
                    return Ok(true);
                }
            }

            let event = input.event_for_node(&self.core, id);
            let route_focus = start.unwrap_or(id);
            // An intent and a before-widget binding end the route here. An
            // after-widget binding waits for the widget to decline.
            let fallback_binding = match self.select_at(input, id, &path, route_focus) {
                Some(ResolvedBinding::Offer {
                    id: binding,
                    intent,
                }) => {
                    self.trace_route(
                        RouteTraceKind::OfferIntent,
                        Some(id),
                        &path,
                        format!("offered intent {intent}"),
                    );
                    if let Some(guard) = guard.as_deref_mut() {
                        guard.observe_intent(binding, id);
                        if guard.tripped() {
                            return Ok(true);
                        }
                    }
                    let key = self.core.widget_key(input.input_spec());
                    return self.run_intent(intent, id, &path, route_focus, input, key);
                }
                Some(ResolvedBinding::Run(binding))
                    if binding.phase == BindingPhase::BeforeWidget =>
                {
                    self.trace_route(
                        RouteTraceKind::BeforeWidgetBinding,
                        Some(id),
                        &path,
                        "matched before widget event",
                    );
                    if let Some(guard) = guard.as_deref_mut() {
                        guard.observe_binding(binding.id, BindingPhase::BeforeWidget);
                        if guard.tripped() {
                            return Ok(true);
                        }
                    }
                    return self
                        .execute_routed_binding_with_scope(id, &path, input, binding, scope);
                }
                Some(ResolvedBinding::Run(binding)) => Some(binding),
                None => None,
            };
            self.trace_route(
                RouteTraceKind::Widget,
                Some(id),
                &path,
                format!("{event:?}"),
            );
            let offered = match input {
                RoutedInput::Key(key) => {
                    let accepts = self.core.node_accepts_key(id, key, route_focus);
                    if let Some(guard) = guard.as_deref_mut() {
                        guard.observe_widget(accepts);
                        if guard.tripped() {
                            return Ok(true);
                        }
                    }
                    if accepts {
                        self.run_handler(|core| core.dispatch_key_on_node(id, key))
                            .map(|()| EventOutcome::Handle)
                    } else {
                        Ok(EventOutcome::Ignore)
                    }
                }
                RoutedInput::Mouse(_) if self.core.modal_admits(id) => {
                    self.run_handler(|core| core.dispatch_event_on_node(id, &event))
                }
                RoutedInput::Mouse(_) => Ok(EventOutcome::Ignore),
            };
            let outcome = match offered {
                Ok(outcome) => outcome,
                Err(error) => return self.route_notice(error, NoticeSource::Widget, id, &path),
            };

            match outcome {
                EventOutcome::Handle => {
                    self.trace_route(
                        RouteTraceKind::Handled,
                        Some(id),
                        &path,
                        format!("{outcome:?}"),
                    );
                    return Ok(true);
                }
                EventOutcome::Ignore => {
                    if let Some(binding) = fallback_binding {
                        self.trace_route(
                            RouteTraceKind::AfterWidgetBinding,
                            Some(id),
                            &path,
                            "matched after widget declined event",
                        );
                        if let Some(guard) = guard.as_deref_mut() {
                            guard.observe_binding(binding.id, BindingPhase::AfterWidget);
                            if guard.tripped() {
                                return Ok(true);
                            }
                        }
                        return self
                            .execute_routed_binding_with_scope(id, &path, input, binding, scope);
                    }
                    // The callback may have removed the node; a missing node
                    // cannot move.
                    if let Some(action) = input.default_action()
                        && self.core.modal_admits(id)
                        && self.core.apply_default_action(id, action)
                    {
                        self.trace_route(
                            RouteTraceKind::DefaultAction,
                            Some(id),
                            &path,
                            format!("{action:?}"),
                        );
                        self.trace_route(
                            RouteTraceKind::Handled,
                            Some(id),
                            &path,
                            "default action applied",
                        );
                        return Ok(true);
                    }
                    self.trace_route(RouteTraceKind::Bubble, Some(id), &path, "ignored");
                    if modal_owner == Some(id) {
                        if let Some(guard) = guard.as_deref_mut() {
                            guard.observe_end();
                        }
                        return Ok(true);
                    }
                    // A mouse handler can change the tree, so the next node is
                    // read only now. The modal owner ended the walk above, so
                    // this is the step `Core::route` takes.
                    target = self.core.route_step(id);
                    path.pop();
                }
            }
        }

        if let Some(guard) = guard {
            guard.observe_end();
            if guard.tripped() {
                return Ok(true);
            }
        }
        self.trace_route(RouteTraceKind::Unhandled, None, &path, "no handler");
        Ok(false)
    }

    /// Send `key` only when its prospective route matches `expectation`.
    ///
    /// The analysis runs inside the same dispatch boundary as the route, and a
    /// guard compares each actual step before it acts. An unexpected consumer
    /// stops the route with a structured divergence, and does not get the key.
    pub fn send_key_checked<T>(&mut self, key: T, expectation: KeyExpectation) -> Result<()>
    where
        T: Into<key::Key>,
    {
        self.key_checked(None, key, expectation)
    }

    /// Send a checked key inside an active script scope.
    ///
    /// Script-originated dispatch carries the live scope so bindings the route
    /// executes can re-enter the VM.
    pub(crate) fn key_checked<T>(
        &mut self,
        scope: Option<&Scope<'_>>,
        key: T,
        expectation: KeyExpectation,
    ) -> Result<()>
    where
        T: Into<key::Key>,
    {
        let key = key.into();
        self.with_notice_boundary(NoticeSource::Widget, None, |canopy| {
            canopy.key_checked_inner(scope, key, expectation)
        })
    }

    /// Run one checked key route inside its completion boundary.
    fn key_checked_inner(
        &mut self,
        scope: Option<&Scope<'_>>,
        key: key::Key,
        expectation: KeyExpectation,
    ) -> Result<()> {
        let start = self.focus_or_root()?;
        let path = self.core.path_of(self.core.root, start);
        let explanation = self.core.explain_key(Some(start), key)?;
        if !expectation.matches(&explanation.outcome) {
            return Err(Error::KeyDispatchDivergence(Box::new(
                KeyDispatchDivergence {
                    expected: expectation,
                    analysis_step: explanation.steps.last().cloned(),
                    actual_accepts: None,
                    actual_binding: None,
                },
            )));
        }
        let mut guard = KeyRouteGuard::new(&explanation, expectation);
        let changed = self.route_key(start, path, scope, key, Some(&mut guard))?;
        guard.finish();
        if let Some(divergence) = guard.divergence {
            return Err(Error::KeyDispatchDivergence(Box::new(divergence)));
        }
        if changed {
            self.core.invalidate(crate::Invalidation::Paint);
        }
        Ok(())
    }

    /// Route one key through the open menu or the normal guarded walk, and
    /// count it. A key that `guard` stops reaches nothing, so it does not
    /// count.
    fn route_key(
        &mut self,
        start: NodeId,
        path: Path,
        scope: Option<&Scope<'_>>,
        key: key::Key,
        mut guard: Option<&mut KeyRouteGuard>,
    ) -> Result<bool> {
        let routed = if self.core.open_menu_name().is_some() {
            self.with_notice_boundary(NoticeSource::Widget, None, |canopy| {
                canopy.route_menu_key(start, &path, key, scope, guard.as_deref_mut())
            })
        } else {
            let input = RoutedInput::Key(key);
            self.route_input(Some(start), path, input, scope, guard.as_deref_mut())
        };
        if !guard.is_some_and(|guard| guard.tripped()) {
            self.end_input();
        }
        routed
    }

    /// Count one input that ended, for `ViewContext::input_count`.
    fn end_input(&mut self) {
        self.core.input_count = self.core.input_count.saturating_add(1);
    }

    /// Route one key taken by the open menu.
    ///
    /// The menu closes before its binding runs, so the binding can enter a
    /// mode or open another menu. No widget sees the key, and a key the menu
    /// does not bind only closes the menu. The winner is searched on the
    /// modal-bounded route, as key analysis does.
    fn route_menu_key(
        &mut self,
        start: NodeId,
        path: &Path,
        key: key::Key,
        scope: Option<&Scope<'_>>,
        mut guard: Option<&mut KeyRouteGuard>,
    ) -> Result<bool> {
        self.route_trace.clear();
        let input = RoutedInput::Key(key);
        self.trace_route(
            RouteTraceKind::Start,
            Some(start),
            path,
            "key route selected for the open menu",
        );
        let winner = self
            .core
            .menu_winner(start, key)
            .map(|(id, path, record)| (id, path, record.resolved()));
        self.core.input_map.close_menu();
        let Some((id, path, binding)) = winner else {
            self.trace_route(RouteTraceKind::Handled, None, path, "menu closed");
            if let Some(guard) = guard.as_deref_mut() {
                guard.observe_end();
            }
            return Ok(true);
        };
        if let Some(guard) = guard.as_deref_mut() {
            guard.observe_node(id);
            if guard.tripped() {
                return Ok(true);
            }
        }
        let binding = match binding {
            ResolvedBinding::Offer {
                id: binding,
                intent,
            } => {
                self.trace_route(
                    RouteTraceKind::OfferIntent,
                    Some(id),
                    &path,
                    format!("offered intent {intent} from the menu"),
                );
                if let Some(guard) = guard {
                    guard.observe_intent(binding, id);
                    if guard.tripped() {
                        return Ok(true);
                    }
                }
                // The menu took the key, so no widget gets it.
                return self.run_intent(intent, id, &path, start, input, None);
            }
            ResolvedBinding::Run(binding) => binding,
        };
        self.trace_route(
            RouteTraceKind::BeforeWidgetBinding,
            Some(id),
            &path,
            "matched in the menu",
        );
        if let Some(guard) = guard {
            guard.observe_binding(binding.id, BindingPhase::BeforeWidget);
            if guard.tripped() {
                return Ok(true);
            }
        }
        self.execute_routed_binding_with_scope(id, &path, input, binding, scope)
    }

    /// Run a command or callback binding after route resolution, preserving
    /// an active script scope.
    fn execute_routed_binding_with_scope(
        &mut self,
        node_id: NodeId,
        path: &Path,
        input: RoutedInput,
        binding: RunBinding,
        scope: Option<&Scope<'_>>,
    ) -> Result<bool> {
        self.trace_route(
            RouteTraceKind::RunBinding,
            Some(node_id),
            path,
            binding.description,
        );

        let event = input.event_for_node(&self.core, node_id);
        // The run has its own completion boundary, so a failed run drops the
        // removals it queued even when its failure becomes a notice.
        let result = self
            .enter_event(&event)
            .enter_notice(NoticeSource::Binding)
            .with_dispatch_boundary(|canopy| match binding.target {
                RunTarget::Script(function) => canopy
                    .execute_binding_with_scope(node_id, function, scope)
                    .map(|()| None),
                // A menu that conflicts with an active mode or waiting menu
                // reports a notice, as a failing script binding does.
                RunTarget::Menu(mode) => canopy
                    .core
                    .input_map
                    .open_menu(&mode)
                    .map(|()| None)
                    .map_err(Error::app),
                RunTarget::Command(call) => {
                    // Eligibility is read here, inside the event scope, rather
                    // than taken from the last frame, so a
                    // status hook sees the same injections
                    // the command would.
                    match commands::command_status(&canopy.core, node_id, &call) {
                        Ok(commands::CommandStatus::Disabled(reason)) => Ok(Some(reason)),
                        Ok(commands::CommandStatus::Enabled) => {
                            commands::dispatch(&mut canopy.core, node_id, &call)
                                .map(|_| None)
                                .map_err(Into::into)
                        }
                        Err(error) => Err(error),
                    }
                }
            });
        let skipped = match result {
            Ok(skipped) => skipped,
            Err(error) => return self.route_notice(error, NoticeSource::Binding, node_id, path),
        };

        // A disabled winner still consumes its input. Falling through would let
        // an ancestor act on a control the user saw as unavailable.
        let detail = skipped.map_or_else(
            || "binding completed".to_string(),
            |reason| format!("binding disabled: {reason}"),
        );
        self.trace_route(RouteTraceKind::Handled, Some(node_id), path, detail);
        Ok(true)
    }

    /// Propagate a mouse event through the node under the event and all its
    /// ancestors.
    ///
    /// `scope` carries an active script scope for a script-originated event.
    pub(crate) fn mouse(&mut self, scope: Option<&Scope<'_>>, m: mouse::MouseEvent) -> Result<()> {
        if m.action == mouse::Action::Leave {
            return self.leave_all();
        }
        // Native changes and script calls can move a divider even before
        // the first mouse event in a batch. Settle here for every source.
        self.settle_layout(false)?;
        let under = self.node_at(m.location)?;
        self.leave(under, m.location)?;
        let changed = {
            let mut route = self.enter_mouse_route();
            let (target, path) = route.mouse_route_start(m)?;
            route.route_input(target, path, RoutedInput::Mouse(m), scope, None)
        };
        if m.action == mouse::Action::Down || m.action.scroll_delta().is_some() {
            self.end_input();
        }
        if changed? {
            self.core.invalidate(crate::Invalidation::Paint);
        }
        Ok(())
    }

    /// Send `Leave` to the nodes that the pointer left: the node under the
    /// last mouse event, and each of its ancestors then that does not hold
    /// `under`, the node under the pointer now. `None` means that the
    /// pointer left every node. A node that was removed gets nothing, and
    /// its ancestors still get `Leave`.
    fn leave(&mut self, under: Option<NodeId>, location: PointI32) -> Result<()> {
        let chain = under.map(|node| (self.chain(node), location));
        let last = mem::replace(&mut self.pointer, chain);
        let Some((last, _)) = last else {
            return Ok(());
        };
        if last.first().copied() == under {
            return Ok(());
        }
        let event = mouse::MouseEvent {
            offset: None,
            action: mouse::Action::Leave,
            button: mouse::Button::None,
            modifiers: key::Empty,
            location,
        };
        for node in last {
            // A handler can remove a node that is still in the list.
            if !self.core.nodes.contains_key(node) {
                continue;
            }
            if under.is_some_and(|under| self.core.is_ancestor_or_self(node, under)) {
                break;
            }
            let local = Event::Mouse(RoutedInput::local_mouse(&self.core, node, event));
            let dispatched = self.run_handler(|core| core.dispatch_event_on_node(node, &local));
            if let Err(error) = dispatched {
                self.notice_or_fail(error, NoticeSource::Widget, Some(node))?;
            }
        }
        Ok(())
    }

    /// Returns `node` and its ancestors, from the node up to the root.
    fn chain(&self, node: NodeId) -> Vec<NodeId> {
        let mut chain = Vec::new();
        let mut current = Some(node);
        while let Some(node) = current {
            chain.push(node);
            current = self.core.nodes.get(node).and_then(|record| record.parent);
        }
        chain
    }

    /// Send `Leave` to every node under the pointer, as when the terminal
    /// loses focus.
    fn leave_all(&mut self) -> Result<()> {
        match &self.pointer {
            Some((_, location)) => self.leave(None, *location),
            None => Ok(()),
        }
    }

    /// Propagate a key event through the focus and all its ancestors.
    ///
    /// `scope` carries an active script scope for a script-originated event.
    pub(crate) fn key<T>(&mut self, scope: Option<&Scope<'_>>, tk: T) -> Result<()>
    where
        T: Into<key::Key>,
    {
        let start = self.focus_or_root()?;
        let path = self.core.path_of(self.core.root, start);
        let changed = self.route_key(start, path, scope, tk.into(), None)?;
        if changed {
            self.core.invalidate(crate::Invalidation::Paint);
        }
        Ok(())
    }

    /// Return the focused node, focusing the first candidate when nothing holds
    /// focus.
    fn focus_or_root(&mut self) -> Result<NodeId> {
        if self.core.focus.is_none() {
            self.core.focus_first(self.core.root)?;
        }
        Ok(self.core.focus.unwrap_or(self.core.root))
    }

    /// Run one selected intent on the node that accepted it, for the route
    /// that `focus` started. `key` is the key that selection offered it for.
    /// The input is consumed, also when the widget fails.
    fn run_intent(
        &mut self,
        intent: Intent,
        node: NodeId,
        path: &Path,
        focus: NodeId,
        input: RoutedInput,
        key: Option<key::Key>,
    ) -> Result<bool> {
        let event = input.event_for_node(&self.core, node);
        let dispatched =
            self.run_handler(|core| core.dispatch_intent_on_node(node, intent, &event, key, focus));
        if let Err(error) = dispatched {
            return self.route_notice(error, NoticeSource::Widget, node, path);
        }
        self.trace_route(
            RouteTraceKind::Handled,
            Some(node),
            path,
            format!("intent {intent} handled"),
        );
        Ok(true)
    }

    /// Select the first eligible binding at one route node, and copy it to
    /// run.
    fn select_at(
        &self,
        input: RoutedInput,
        node: NodeId,
        path: &Path,
        focus: NodeId,
    ) -> Option<ResolvedBinding> {
        self.core
            .select_binding(node, path, input.input_spec(), focus)
            .map(inputmap::BindingRecord::resolved)
    }

    /// Dispatch a paste or focus event to the focused node, bubbling as
    /// needed.
    ///
    /// A handler's notice-class failure becomes a notice.
    fn dispatch_focus_event(&mut self, event: &Event) -> Result<()> {
        let start = self.focus_or_root()?;
        let dispatched = self.with_notice_boundary(NoticeSource::Widget, None, |canopy| {
            canopy.core.dispatch_event(start, event)
        });
        if matches!(event, Event::Paste(_)) {
            self.end_input();
        }
        match dispatched {
            Ok(_) => Ok(()),
            Err(error) => self.notice_or_fail(error, NoticeSource::Widget, None),
        }
    }

    /// Service a bounded batch of callbacks marshalled onto the UI thread.
    ///
    /// The in-crate run loop calls this after receiving an adapter wake. The
    /// return value is the number of callbacks executed during this turn.
    pub(crate) fn service_automation(&mut self) -> usize {
        let mut serviced = 0;
        while serviced < AUTOMATION_SERVICE_BUDGET {
            let Ok(callback) = self.automation_rx.try_recv() else {
                break;
            };
            self.service_message(callback);
            serviced += 1;
        }
        if serviced == AUTOMATION_SERVICE_BUDGET {
            let _receiver_closed = self.event_tx.unbounded_send(AdapterEvent::Wake);
        }
        serviced
    }

    /// Propagate an event through the tree.
    pub(crate) fn event(&mut self, e: &Event) -> Result<()> {
        self.with_notice_boundary(NoticeSource::Widget, None, |canopy| {
            canopy.dispatch_input(e)
        })
    }

    /// Dispatch an event inside its completion boundary.
    fn dispatch_input(&mut self, e: &Event) -> Result<()> {
        match e {
            Event::Key(k) => self.key(None, *k),
            Event::Mouse(m) => self.mouse(None, *m),
            Event::Resize(s) => {
                self.core.invalidate(crate::Invalidation::Paint);
                self.set_screen_size(*s)
            }
            Event::FocusLost => {
                self.core.invalidate(crate::Invalidation::Paint);
                self.core.cancel_track_capture();
                self.leave_all()?;
                self.dispatch_focus_event(e)
            }
            Event::Paste(_) | Event::FocusGained => {
                self.core.invalidate(crate::Invalidation::Paint);
                self.dispatch_focus_event(e)
            }
        }
    }

    /// Return whether [`Self::set_screen_size`] accepts `size`.
    pub(crate) fn fits_render_limits(&self, size: Size) -> bool {
        self.frame.render_limits.cell_count(size).is_ok()
    }

    /// Set the size on the root node.
    pub fn set_screen_size(&mut self, size: Size) -> Result<()> {
        self.frame.render_limits.cell_count(size)?;
        if self.frame.screen_size != Some(size) {
            self.core.trace.resize();
            self.core.cancel_track_capture();
        }
        self.frame.screen_size = Some(size);
        self.core.invalidate(crate::Invalidation::Layout);
        Ok(())
    }

    /// Call a bound Luau closure or an `on_start` function, re-entering the
    /// live scope when one is active.
    pub(super) fn execute_binding_with_scope(
        &mut self,
        node_id: NodeId,
        binding: LuauFunctionId,
        scope: Option<&Scope<'_>>,
    ) -> Result<()> {
        let host = self.script.host.clone();
        match scope {
            Some(scope) => host.call_function_in_scope(scope, node_id, binding),
            None => host.call_function(self, node_id, binding),
        }
    }

    /// Release the closures that only the removed bindings ran, and return the
    /// count of all removed bindings.
    pub(crate) fn release_removed_bindings(
        &mut self,
        removed: Vec<(inputmap::BindingId, inputmap::BindingAction)>,
    ) -> usize {
        let removed_count = removed.len();
        for (_, target) in removed {
            if let inputmap::BindingAction::Script(binding) = target {
                self.release_binding_target(binding);
            }
        }
        removed_count
    }

    /// Release the script host's reference to a bound closure, unless a binding
    /// still runs it. Bindings can share a closure, so the last one releases
    /// it. A second release of a closure changes nothing.
    pub(crate) fn release_binding_target(&mut self, binding: LuauFunctionId) {
        if self
            .core
            .input_map
            .callbacks()
            .any(|callback| callback == binding)
        {
            return;
        }
        if let Some(releases) = &mut self.script.deferred_binding_releases {
            releases.push(binding);
        } else {
            self.script.host.release_function(binding);
        }
    }
}

/// One expected event on a checked route.
#[derive(Clone, Debug, PartialEq, Eq)]
enum GuardEvent {
    /// Route reached a node.
    Node(NodeId),
    /// Route resolved and executed a binding.
    Binding(BindingId, BindingPhase),
    /// Route offered an intent to a consumer node.
    Intent(BindingId, NodeId),
    /// Route asked a widget, which accepted or declined the key.
    Widget(bool),
    /// Route ended without a handler.
    End,
}

/// Compare a checked route with its prospective analysis step by step.
struct KeyRouteGuard {
    /// Expected events with the analysis step each belongs to.
    events: Vec<(GuardEvent, Option<usize>)>,
    /// Analysis steps, for divergence detail.
    steps: Vec<KeyRouteStep>,
    /// Expectation the caller supplied.
    expected: KeyExpectation,
    /// Index of the next expected event.
    index: usize,
    /// First divergence observed, if any.
    divergence: Option<KeyDispatchDivergence>,
}

impl KeyRouteGuard {
    /// Build the expected event stream for one analysis.
    fn new(explanation: &KeyRouteExplanation, expected: KeyExpectation) -> Self {
        let mut events: Vec<(GuardEvent, Option<usize>)> = Vec::new();
        for (step_index, step) in explanation.steps.iter().enumerate() {
            let mut push = |event| events.push((event, Some(step_index)));
            push(GuardEvent::Node(step.node));
            match step.binding {
                Some(StepBinding {
                    id,
                    kind: BindingActionKind::Intent,
                    ..
                }) => push(GuardEvent::Intent(id, step.node)),
                Some(StepBinding {
                    id,
                    phase: BindingPhase::BeforeWidget,
                    ..
                }) => push(GuardEvent::Binding(id, BindingPhase::BeforeWidget)),
                Some(StepBinding {
                    id,
                    phase: BindingPhase::AfterWidget,
                    ..
                }) => {
                    push(GuardEvent::Widget(step.accepts));
                    if explanation
                        .outcome
                        .winner()
                        .is_some_and(|winner| winner.binding == id)
                    {
                        push(GuardEvent::Binding(id, BindingPhase::AfterWidget));
                    }
                }
                None => push(GuardEvent::Widget(step.accepts)),
            }
        }
        // The explanation of a key that a menu takes carries no route steps, so
        // its outcome supplies the expected stream.
        match &explanation.outcome {
            RouteOutcome::Menu(winner) => {
                events.push((GuardEvent::Node(winner.node), None));
                let event = match winner.kind {
                    BindingActionKind::Intent => GuardEvent::Intent(winner.binding, winner.node),
                    BindingActionKind::Script
                    | BindingActionKind::Command
                    | BindingActionKind::Menu => {
                        GuardEvent::Binding(winner.binding, BindingPhase::BeforeWidget)
                    }
                };
                events.push((event, None));
            }
            RouteOutcome::MenuDismiss | RouteOutcome::Unhandled => {
                events.push((GuardEvent::End, None));
            }
            RouteOutcome::Binding(_) | RouteOutcome::Widget { .. } => {}
        }
        Self {
            events,
            steps: explanation.steps.clone(),
            expected,
            index: 0,
            divergence: None,
        }
    }

    /// Return whether a divergence has been observed.
    fn tripped(&self) -> bool {
        self.divergence.is_some()
    }

    /// Observe one visited node.
    fn observe_node(&mut self, node: NodeId) {
        self.expect(&GuardEvent::Node(node), None, None);
    }

    /// Observe one executed binding.
    fn observe_binding(&mut self, binding: BindingId, phase: BindingPhase) {
        self.expect(&GuardEvent::Binding(binding, phase), None, Some(binding));
    }

    /// Observe one intent offered to a consumer node.
    fn observe_intent(&mut self, binding: BindingId, node: NodeId) {
        self.expect(&GuardEvent::Intent(binding, node), None, Some(binding));
    }

    /// Observe one widget's answer before it gets the key.
    fn observe_widget(&mut self, accepts: bool) {
        self.expect(&GuardEvent::Widget(accepts), Some(accepts), None);
    }

    /// Observe the route ending without a handler.
    fn observe_end(&mut self) {
        self.expect(&GuardEvent::End, None, None);
    }

    /// Reject a route that returned before consuming its expected events.
    fn finish(&mut self) {
        if !self.tripped() && self.index != self.events.len() {
            self.record_divergence(None, None);
        }
    }

    /// Compare one actual event with the next expected event.
    fn expect(
        &mut self,
        actual: &GuardEvent,
        actual_accepts: Option<bool>,
        actual_binding: Option<BindingId>,
    ) {
        if self.tripped() {
            return;
        }
        let matched = self
            .events
            .get(self.index)
            .is_some_and(|(expected, _)| expected == actual);
        if matched {
            self.index += 1;
            return;
        }
        self.record_divergence(actual_accepts, actual_binding);
    }

    /// Record the first divergence at the next expected analysis step.
    fn record_divergence(
        &mut self,
        actual_accepts: Option<bool>,
        actual_binding: Option<BindingId>,
    ) {
        let step = self
            .events
            .get(self.index)
            .and_then(|(_, step)| *step)
            .and_then(|index| self.steps.get(index).cloned());
        self.divergence = Some(KeyDispatchDivergence {
            expected: self.expected,
            analysis_step: step,
            actual_accepts,
            actual_binding,
        });
    }
}

#[cfg(test)]
mod guard_tests {
    use super::*;

    #[test]
    fn an_incomplete_checked_route_diverges() -> Result<()> {
        let canopy = super::super::CanopyBuilder::new().build()?;
        let explanation = canopy.core.explain_key(None, 'x'.into())?;
        let mut guard = KeyRouteGuard::new(&explanation, KeyExpectation::Unhandled);

        guard.finish();

        assert!(guard.tripped());
        assert_eq!(
            guard
                .divergence
                .as_ref()
                .and_then(|divergence| divergence.analysis_step.as_ref())
                .map(|step| step.node),
            explanation.steps.first().map(|step| step.node)
        );
        Ok(())
    }

    #[test]
    fn a_widget_divergence_records_the_actual_answer() -> Result<()> {
        let canopy = super::super::CanopyBuilder::new().build()?;
        let explanation = canopy.core.explain_key(None, 'x'.into())?;
        let mut guard = KeyRouteGuard::new(&explanation, KeyExpectation::Unhandled);
        let step = explanation.steps.first().expect("root step");

        guard.observe_node(step.node);
        guard.observe_widget(true);

        let divergence = guard.divergence.expect("widget divergence");
        assert_eq!(divergence.analysis_step, Some(step.clone()));
        assert_eq!(divergence.actual_accepts, Some(true));
        assert_eq!(divergence.actual_binding, None);
        Ok(())
    }

    #[test]
    fn a_binding_divergence_records_the_actual_binding() -> Result<()> {
        let mut canopy = super::super::CanopyBuilder::new().build()?;
        canopy.eval_script(
            r#"canopy.bind({ key = "x", description = "Expected", action = function() end })"#,
        )?;
        let explanation = canopy.core.explain_key(None, 'x'.into())?;
        let RouteOutcome::Binding(winner) = &explanation.outcome else {
            panic!("expected a binding");
        };
        assert_eq!(winner.phase, BindingPhase::AfterWidget);
        let expected = winner.binding;
        let actual = BindingId::from_u64(expected.as_u64() + 1);
        let mut guard = KeyRouteGuard::new(&explanation, KeyExpectation::Binding(expected));
        let step = explanation.steps.first().expect("root step");

        guard.observe_node(step.node);
        guard.observe_widget(false);
        guard.observe_binding(actual, BindingPhase::AfterWidget);

        let divergence = guard.divergence.expect("binding divergence");
        assert_eq!(divergence.analysis_step, Some(step.clone()));
        assert_eq!(divergence.actual_accepts, None);
        assert_eq!(divergence.actual_binding, Some(actual));
        Ok(())
    }
}
