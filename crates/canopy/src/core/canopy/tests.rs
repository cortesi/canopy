use std::{
    any::Any,
    cell::{Cell, RefCell},
    mem,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use futures::{StreamExt, executor::block_on};

use super::*;
use crate::{
    Context, NodeName, ViewContext,
    commands::{CommandNode, CommandSpec, CommandStatus},
    core::{
        context::CoreViewContext,
        keyroute::BindingVerdict,
        world::{modal::ModalBindings, test_support::assert_error_context},
    },
    derive_commands,
    error::{Error, NodeOperationKind, Result, ScriptErrorKind},
    geom::{Point, PointI32, RectI32},
    input::{
        BindingActionKind, BindingId, BindingPhase, BindingTarget, BindingTier, Event, InputSpec,
        Intent, IntentName, KeyExpectation, ModalOptions, ModalSession, ModalToken, NavIntent,
        Opened, RouteOutcome, RouteWinner, key, mouse,
    },
    layout::{CanvasContext, Edges, Layout, LayoutOverride},
    path::Path,
    render::{NopBackend, Render},
    runtime::{NoticePost, NoticeSource, WidgetSemantics},
    script::LuauFunctionId,
    style::{Color, Paint},
    testing::{
        backend::TestRender,
        ttree::{Ba, BaLa, BaLb, OutcomeTarget, R, get_state, reset_state, run_ttree},
    },
    tree::FocusDirection,
    widget::{EventOutcome, Widget},
};

static POLL_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Build an application with no registrations.
fn app() -> Canopy {
    CanopyBuilder::new()
        .build()
        .expect("an empty application builds")
}

/// Build an application after one registration callback.
fn app_with(configure: impl FnOnce(&mut Setup) -> Result<()> + 'static) -> Canopy {
    CanopyBuilder::new()
        .configure(configure)
        .build()
        .expect("the application builds")
}

/// The intent that [`clear_intent_app`] registers.
const CLEAR: IntentName = IntentName::new("test.clear");

/// Build an application that registers the [`CLEAR`] intent.
fn clear_intent_app() -> Canopy {
    app_with(|setup| setup.register_intent(inputmap::IntentSpec::new(CLEAR, "Clear")?))
}

/// Install an application binding on a running application, as a script's
/// `canopy.bind` does.
fn bind(
    canopy: &mut Canopy,
    input: impl Into<InputSpec>,
    options: inputmap::BindingOptions,
    target: inputmap::BindingAction,
) -> Result<inputmap::BindingId> {
    let (id, removed) = canopy.core.input_map.bind(input.into(), options, target)?;
    canopy.release_removed_bindings(removed);
    Ok(id)
}

/// Install an application command binding on a running application.
fn bind_command(
    canopy: &mut Canopy,
    input: impl Into<InputSpec>,
    options: inputmap::BindingOptions,
    command: commands::CommandCall,
) -> Result<inputmap::BindingId> {
    bind(
        canopy,
        input,
        options,
        inputmap::BindingAction::Command(command),
    )
}

/// Install an application intent binding on a running application.
fn bind_intent(
    canopy: &mut Canopy,
    input: impl Into<InputSpec>,
    options: inputmap::BindingOptions,
    intent: IntentName,
) -> Result<inputmap::BindingId> {
    bind(
        canopy,
        input,
        options,
        inputmap::BindingAction::Intent(intent.into()),
    )
}

#[test]
fn synchronous_automation_request_rejects_ui_thread() {
    let canopy = app();
    let error = canopy
        .automation_handle()
        .request(|_| Ok(()))
        .expect_err("UI-thread request should be rejected");
    assert!(matches!(error, Error::Driver(_)));
}

#[test]
fn read_only_automation_service_is_bounded_without_redraw() -> Result<()> {
    let mut canopy = app();
    let handle = canopy.automation_handle();
    let count = Arc::new(AtomicUsize::new(0));
    for _ in 0..=AUTOMATION_SERVICE_BUDGET {
        let count = Arc::clone(&count);
        handle.submit(Box::new(move |_| {
            count.fetch_add(1, Ordering::Relaxed);
        }))?;
    }

    canopy.core.changes = crate::ChangeSet::default();
    assert_eq!(canopy.service_automation(), AUTOMATION_SERVICE_BUDGET);
    assert_eq!(count.load(Ordering::Relaxed), AUTOMATION_SERVICE_BUDGET);
    assert!(!canopy.core.changes.is_pending());
    assert_eq!(canopy.service_automation(), 1);
    assert_eq!(count.load(Ordering::Relaxed), AUTOMATION_SERVICE_BUDGET + 1);
    Ok(())
}

#[test]
fn automation_submission_applies_backpressure() -> Result<()> {
    let canopy = app();
    let handle = canopy.automation_handle();
    for _ in 0..AUTOMATION_QUEUE_CAPACITY {
        handle.submit(Box::new(|_| {}))?;
    }
    assert!(matches!(
        handle.submit(Box::new(|_| {})),
        Err(Error::Driver(_))
    ));
    Ok(())
}

#[test]
fn cross_thread_automation_request_completes_via_service_path() -> Result<()> {
    let mut canopy = app();
    let mut events = canopy
        .event_rx
        .take()
        .expect("test should own framework events");
    let handle = canopy.automation_handle();
    let worker = thread::spawn(move || handle.request(|_| Ok(42)));

    assert!(matches!(block_on(events.next()), Some(AdapterEvent::Wake)));
    assert_eq!(canopy.service_automation(), 1);
    assert_eq!(worker.join().expect("request worker should not panic")?, 42);
    Ok(())
}

fn canopy_with_binding_order(inputs: [char; 2]) -> Result<Canopy> {
    let mut canopy = app();
    for input in inputs {
        canopy.eval_script(&format!(
            "canopy.bind({{ key = {input:?}, description = \"Change mode\", action = function() canopy.enter_mode(\"next\") end }})"
        ))?;
    }
    Ok(canopy)
}

#[test]
fn help_and_diagnostics_use_canonical_binding_order() -> Result<()> {
    let forward = canopy_with_binding_order(['a', 'b'])?;
    let reverse = canopy_with_binding_order(['b', 'a'])?;
    let help_inputs = |canopy: &Canopy| {
        canopy
            .available_bindings(None)
            .expect("root binding snapshot")
            .bindings
            .iter()
            .map(|binding| binding.input.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(help_inputs(&forward), ["a", "b"]);
    assert_eq!(help_inputs(&reverse), ["a", "b"]);

    for canopy in [&forward, &reverse] {
        let diagnostics = canopy.diagnostic_dump(canopy.root_id());
        let a = diagnostics.find(" a  ->").expect("a binding");
        let b = diagnostics.find(" b  ->").expect("b binding");
        assert!(a < b);
    }
    Ok(())
}

pub struct PollWidget;

#[derive_commands]
impl PollWidget {
    pub fn new() -> Self {
        Self
    }
}

impl Widget for PollWidget {
    fn poll(&mut self, _ctx: &mut dyn Context) -> Result<Option<Duration>> {
        POLL_COUNT.fetch_add(1, Ordering::SeqCst);
        Ok(None)
    }
}

pub struct StaticWidget;

#[derive_commands]
impl StaticWidget {
    pub fn new() -> Self {
        Self
    }
}

impl Widget for StaticWidget {}

pub struct FailRenderWidget;

impl Widget for FailRenderWidget {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn render(&mut self, _rndr: &mut Render, _ctx: &dyn ViewContext) -> Result<()> {
        Err(Error::Invalid("render failed".into()))
    }

    fn name(&self) -> NodeName {
        NodeName::new("fail_render")
    }
}

pub struct CaptureWidget {
    drags: usize,
}

#[derive_commands]
impl CaptureWidget {
    pub fn new() -> Self {
        Self { drags: 0 }
    }
}

impl Widget for CaptureWidget {
    fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        if let Event::Mouse(mouse_event) = event {
            match mouse_event.action {
                mouse::Action::Down if mouse_event.button == mouse::Button::Left => {
                    ctx.capture_mouse()?;
                    return Ok(EventOutcome::Handle);
                }
                mouse::Action::Drag if mouse_event.button == mouse::Button::Left => {
                    self.drags = self.drags.saturating_add(1);
                    return Ok(EventOutcome::Handle);
                }
                mouse::Action::Up if mouse_event.button == mouse::Button::Left => {
                    ctx.release_mouse()?;
                    return Ok(EventOutcome::Handle);
                }
                _ => {}
            }
        }
        Ok(EventOutcome::Ignore)
    }
}

fn set_outcome<T: Any + OutcomeTarget>(core: &mut Core, id: NodeId, outcome: EventOutcome) {
    let _ignored = core.with_widget_dyn_mut(id, |w, _| {
        let any = w as &mut dyn Any;
        if let Some(node) = any.downcast_mut::<T>() {
            node.set_outcome(outcome);
        }
    });
}

fn capture_drag_count(core: &mut Core, id: NodeId) -> usize {
    core.with_widget_dyn_mut(id, |w, _| {
        let any = w as &mut dyn Any;
        any.downcast_mut::<CaptureWidget>()
            .map(|widget| widget.drags)
            .unwrap_or(0)
    })
    .unwrap_or(0)
}

/// Build a left-button press over `node_id`.
fn make_mouse_event(core: &Core, node_id: NodeId) -> mouse::MouseEvent {
    let loc = core
        .nodes
        .get(node_id)
        .map(|n| n.view.outer.tl)
        .unwrap_or_default();
    mouse::MouseEvent {
        offset: None,
        action: mouse::Action::Down,
        button: mouse::Button::Left,
        modifiers: key::Empty,
        location: loc,
    }
}

#[test]
fn render_errors_include_operation_node_and_path() -> Result<()> {
    let mut render = TestRender::new();
    let mut canopy = app();
    canopy
        .core
        .replace_subtree(canopy.core.root, FailRenderWidget)?;
    canopy.set_screen_size(Size::new(10, 2))?;
    let node_id = canopy.core.root;
    let path = canopy.core.path_of(canopy.core.root, node_id).to_string();

    let error = canopy
        .render(&mut render)
        .expect_err("render should include node context");

    assert!(
        matches!(&error, Error::NodeOperation(failure) if failure.kind == NodeOperationKind::Render
        )
    );
    assert_error_context(&error, "render", node_id, &path);
    Ok(())
}

/// A widget that cannot describe itself.
struct FailSemantics;

impl Widget for FailSemantics {
    fn semantics(&self, _ctx: &dyn ViewContext) -> Result<WidgetSemantics> {
        Err(Error::Invalid("no value".into()))
    }
}

#[test]
fn a_failure_of_semantics_names_its_node() -> Result<()> {
    let mut canopy = app();
    canopy.replace_root(FailSemantics)?;
    canopy.set_screen_size(Size::new(10, 2))?;
    let root = canopy.core.root;
    let path = canopy.core.path_of(root, root).to_string();
    let error = canopy
        .render(&mut NopBackend::new())
        .expect_err("the frame needs the semantics");
    assert_error_context(&error, "semantics", root, &path);
    Ok(())
}

#[test]
fn a_diagnostic_dump_names_each_node() -> Result<()> {
    run_ttree(|canopy, _, tree| {
        let dump = canopy.diagnostic_dump(tree.root);
        let nodes = dump
            .split_once("node tree:")
            .expect("the dump ends with the tree")
            .1;
        for (node, name) in [(tree.root, "r"), (tree.a, "ba"), (tree.b_a, "bb_la")] {
            let line = format!("{name} {node:?}");
            assert!(nodes.contains(&line), "{line}: {nodes}");
        }
        Ok(())
    })
}

#[test]
fn ignored_mouse_callback_conservatively_requests_render() -> Result<()> {
    let mut canopy = app();
    let app_id = canopy
        .core
        .add_child_to_boxed(canopy.core.root, Box::new(StaticWidget::new()))?;
    canopy.core.set_layout_of(app_id, Layout::fill())?;
    canopy.set_screen_size(Size::new(10, 6))?;

    let mut render = TestRender::new();
    canopy.render(&mut render)?;
    assert!(!canopy.core.changes.is_pending());

    let event = mouse::MouseEvent {
        offset: None,
        action: mouse::Action::Moved,
        button: mouse::Button::None,
        modifiers: key::Empty,
        location: PointI32 { x: 1, y: 1 },
    };
    canopy.event(&Event::Mouse(event))?;
    assert!(canopy.core.changes.is_pending());
    canopy.render(&mut render)?;
    assert!(!canopy.core.changes.is_pending());
    Ok(())
}

#[test]
fn mouse_capture_routes_drag_outside() -> Result<()> {
    let mut canopy = app();
    let app_id = canopy
        .core
        .add_child_to_boxed(canopy.core.root, Box::new(CaptureWidget::new()))?;
    canopy.core.set_layout_of(app_id, Layout::fill())?;
    canopy.set_screen_size(Size::new(10, 6))?;

    let mut render = TestRender::new();
    canopy.render(&mut render)?;

    let down = make_mouse_event(&canopy.core, app_id);
    canopy.event(&Event::Mouse(down))?;

    let drag = mouse::MouseEvent {
        offset: None,
        action: mouse::Action::Drag,
        button: mouse::Button::Left,
        modifiers: key::Empty,
        location: PointI32 { x: 50, y: 50 },
    };
    canopy.event(&Event::Mouse(drag))?;

    assert_eq!(capture_drag_count(&mut canopy.core, app_id), 1);

    let up = mouse::MouseEvent {
        offset: None,
        action: mouse::Action::Up,
        button: mouse::Button::Left,
        modifiers: key::Empty,
        location: PointI32 { x: 50, y: 50 },
    };
    canopy.event(&Event::Mouse(up))?;

    Ok(())
}

#[test]
fn mouse_routing_clears_a_stale_internal_capture() -> Result<()> {
    let mut canopy = app();
    let stale = canopy.core.create_detached(CaptureWidget::new())?;
    canopy.core.remove_subtree(stale)?;
    canopy.core.mouse_capture = Some(stale);

    let event = mouse::MouseEvent {
        offset: None,
        action: mouse::Action::Moved,
        button: mouse::Button::None,
        modifiers: key::Empty,
        location: PointI32::default(),
    };
    canopy.event(&Event::Mouse(event))?;
    assert_eq!(canopy.core.mouse_capture, None);
    Ok(())
}

#[test]
fn set_widget_resets_initialization() -> Result<()> {
    POLL_COUNT.store(0, Ordering::SeqCst);
    let mut canopy = app();
    let node_id = canopy
        .core
        .add_child_to_boxed(canopy.core.root, Box::new(PollWidget::new()))?;
    canopy.set_screen_size(Size::new(10, 10))?;

    let mut render = TestRender::new();
    canopy.render(&mut render)?;
    assert_eq!(POLL_COUNT.load(Ordering::SeqCst), 1);

    canopy.core.replace_subtree(node_id, PollWidget::new())?;
    canopy.render(&mut render)?;
    assert_eq!(POLL_COUNT.load(Ordering::SeqCst), 2);
    Ok(())
}

#[test]
fn tbindings() -> Result<()> {
    run_ttree(|c, _, tree| {
        c.eval_script(
            r#"
            canopy.bind({ key = "a", description = "Leaf command", action = function() ba_la.c_leaf() end })
            canopy.bind({ key = "r", description = "Root command", action = function() r.c_root() end })
            canopy.bind({ key = "x", path = "ba/", description = "Root fallback", action = function() r.c_root() end })
            "#,
        )?;

        c.core.set_focus(tree.a_a)?;
        c.key(None, 'a')?;
        let s = get_state();
        assert_eq!(s.path, vec!["ba_la@key->ignore", "ba_la.c_leaf()"]);

        reset_state();
        c.key(None, 'r')?;
        let s = get_state();
        assert_eq!(s.path, vec!["ba_la@key->ignore", "r.c_root()"]);

        reset_state();
        c.core.set_focus(tree.a)?;
        c.key(None, 'a')?;
        let s = get_state();
        assert_eq!(s.path, vec!["ba@key->ignore", "ba_la.c_leaf()"]);

        reset_state();
        c.core.set_focus(tree.a_a)?;
        c.key(None, 'x')?;
        let s = get_state();
        assert_eq!(
            s.path,
            vec!["ba_la@key->ignore", "ba@key->ignore", "r.c_root()"]
        );

        reset_state();
        c.core.set_focus(tree.root)?;
        c.key(None, 'x')?;
        let s = get_state();
        assert_eq!(s.path, vec!["r@key->ignore"]);

        Ok(())
    })?;
    Ok(())
}

#[test]
fn framework_command_bindings_share_route_resolution_and_event_scope() -> Result<()> {
    run_ttree(|c, _, tree| {
        const GROUP: inputmap::FrameworkBindingGroup =
            inputmap::FrameworkBindingGroup::new("test.modal");
        let group = GROUP;
        let (binding, _) = c.core.input_map.bind(
            'h'.into(),
            inputmap::BindingOptions {
                show_in_help: true,
                path: Some("/r/**/".parse()?),
                tier: inputmap::BindingTier::Framework(group),
                description: "Framework root command".to_string(),
                source: None,
                phase: Some(inputmap::BindingPhase::BeforeWidget),
            },
            inputmap::BindingAction::Command(R::call_c_root()),
        )?;
        c.core.input_map.set_modal_bindings(Some(ModalBindings {
            groups: vec![GROUP],
            ..ModalBindings::default()
        }));
        c.core.set_focus(tree.a_a)?;

        let snapshot = c.available_bindings(None)?;
        assert_eq!(snapshot.framework_group, Some(group));
        assert_eq!(snapshot.bindings.len(), 1);
        assert_eq!(snapshot.bindings[0].id, binding);

        reset_state();
        c.key(None, 'h')?;

        assert_eq!(get_state().path, ["r.c_root()"]);
        assert!(c.route_trace().iter().any(|entry| {
            entry.kind == RouteTraceKind::RunBinding && entry.detail == "Framework root command"
        }));
        c.core.input_map.set_modal_bindings(None);
        Ok(())
    })
}

#[test]
fn explicit_binding_phases_override_the_same_selector_and_change_route_trace() -> Result<()> {
    run_ttree(|c, _, tree| {
        c.core.set_focus(tree.a_a)?;
        for phase in [
            inputmap::BindingPhase::BeforeWidget,
            inputmap::BindingPhase::AfterWidget,
        ] {
            bind_command(
                c,
                'h',
                inputmap::BindingOptions {
                    show_in_help: true,
                    path: Some("/r/**/".parse()?),
                    tier: inputmap::BindingTier::Default,
                    description: "Root action".into(),
                    source: None,
                    phase: Some(phase),
                },
                R::call_c_root(),
            )?;
            let snapshot = c.available_bindings(None)?;
            let binding = snapshot
                .bindings
                .iter()
                .find(|binding| binding.input == 'h')
                .unwrap();
            assert_eq!(binding.phase, phase);
            assert_eq!(binding.path_filter, "/r/**/");
            reset_state();
            c.key(None, 'h')?;
            let phases = c
                .route_trace()
                .iter()
                .map(|entry| entry.kind)
                .collect::<Vec<_>>();
            if phase == inputmap::BindingPhase::BeforeWidget {
                assert_eq!(get_state().path, ["r.c_root()"]);
                assert!(phases.contains(&RouteTraceKind::BeforeWidgetBinding));
                assert!(!phases.contains(&RouteTraceKind::Widget));
            } else {
                assert_eq!(get_state().path, ["ba_la@key->ignore", "r.c_root()"]);
                assert!(phases.contains(&RouteTraceKind::AfterWidgetBinding));
                assert!(phases.contains(&RouteTraceKind::Widget));
                assert!(!phases.contains(&RouteTraceKind::BeforeWidgetBinding));
            }
        }
        Ok(())
    })
}

/// Records the input count of each key and event that it gets.
struct CountsInputs(Rc<RefCell<Vec<u64>>>);

impl Widget for CountsInputs {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn accepts_key(&self, key: key::Key, _ctx: &dyn ViewContext) -> bool {
        key == 'x'
    }

    fn on_key(&mut self, _key: key::Key, ctx: &mut dyn Context) -> Result<()> {
        self.0.borrow_mut().push(ctx.input_count());
        Ok(())
    }

    fn on_event(&mut self, _event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        self.0.borrow_mut().push(ctx.input_count());
        Ok(EventOutcome::Handle)
    }
}

#[test]
fn an_input_counts_once_it_ends() -> Result<()> {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut canopy = app();
    canopy
        .core
        .replace_subtree(canopy.core.root, CountsInputs(seen.clone()))?;
    canopy.set_screen_size(Size::new(10, 2))?;
    canopy.render(&mut TestRender::new())?;
    canopy.eval_script(
        r#"canopy.bind({ key = "b", phase = "before_widget", description = "Bound", action = function() end })"#,
    )?;
    let mouse = |action| {
        Event::Mouse(mouse::MouseEvent {
            action,
            ..make_mouse_event(&canopy.core, canopy.core.root)
        })
    };
    let inputs = [
        // A widget takes the key, then a binding, then nothing.
        (Event::Key('x'.into()), true, 1),
        (Event::Key('b'.into()), false, 1),
        (Event::Key('z'.into()), false, 1),
        (Event::Paste("text".into()), true, 1),
        (mouse(mouse::Action::Down), true, 1),
        (mouse(mouse::Action::Drag), true, 0),
        (mouse(mouse::Action::Up), true, 0),
        (mouse(mouse::Action::Moved), true, 0),
        (mouse(mouse::Action::ScrollDown), true, 1),
        (Event::FocusGained, true, 0),
    ];
    for (event, reaches_widget, counts) in inputs {
        let before = canopy.core.input_count;
        seen.borrow_mut().clear();
        canopy.event(&event)?;
        let expected = if reaches_widget { vec![before] } else { vec![] };
        assert_eq!(*seen.borrow(), expected, "{event:?}");
        assert_eq!(canopy.core.input_count, before + counts, "{event:?}");
    }
    Ok(())
}

/// Options for one mouse binding on the test tree.
fn mouse_options(path: &str, phase: inputmap::BindingPhase) -> Result<inputmap::BindingOptions> {
    Ok(inputmap::BindingOptions {
        show_in_help: true,
        path: Some(path.parse()?),
        tier: inputmap::BindingTier::Default,
        description: "Click action".into(),
        source: None,
        phase: Some(phase),
    })
}

#[test]
fn a_mouse_binding_runs_in_the_phase_it_declares() -> Result<()> {
    run_ttree(|c, mut tr, tree| {
        c.render(&mut tr)?;
        let click = inputmap::InputSpec::Mouse(make_mouse_event(&c.core, tree.a_a).into());
        for phase in [
            inputmap::BindingPhase::BeforeWidget,
            inputmap::BindingPhase::AfterWidget,
        ] {
            bind_command(
                c,
                click,
                mouse_options("/r/ba/ba_la/", phase)?,
                BaLa::call_c_leaf(),
            )?;
            reset_state();
            c.mouse(None, make_mouse_event(&c.core, tree.a_a))?;
            let phases = c
                .route_trace()
                .iter()
                .map(|entry| entry.kind)
                .collect::<Vec<_>>();
            if phase == inputmap::BindingPhase::BeforeWidget {
                // The early binding takes the click instead of the widget.
                assert_eq!(get_state().path, ["ba_la.c_leaf()"]);
                assert!(phases.contains(&RouteTraceKind::BeforeWidgetBinding));
                assert!(!phases.contains(&RouteTraceKind::Widget));
            } else {
                assert_eq!(get_state().path, ["ba_la@mouse->ignore", "ba_la.c_leaf()"]);
                assert!(phases.contains(&RouteTraceKind::AfterWidgetBinding));
                assert!(!phases.contains(&RouteTraceKind::BeforeWidgetBinding));
            }
        }
        Ok(())
    })
}

#[test]
fn one_winner_decides_each_route_node_and_phases_stay_local() -> Result<()> {
    run_ttree(|c, mut tr, tree| {
        c.render(&mut tr)?;
        let click = inputmap::InputSpec::Mouse(make_mouse_event(&c.core, tree.a_a).into());
        // An ancestor's early binding is early only at the ancestor. The leaf's
        // widget still sees the click first, because the route reaches the leaf
        // before the ancestor exists as a route node at all.
        bind_command(
            c,
            click,
            mouse_options("/r/", inputmap::BindingPhase::BeforeWidget)?,
            R::call_c_root(),
        )?;
        reset_state();
        c.mouse(None, make_mouse_event(&c.core, tree.a_a))?;
        assert_eq!(
            get_state().path,
            ["ba_la@mouse->ignore", "ba@mouse->ignore", "r.c_root()"]
        );

        // A more specific path wins at the leaf, and its phase is the one the
        // leaf uses. The ancestor binding never runs, because the route ends at
        // the first node that acts.
        bind_command(
            c,
            click,
            mouse_options("/r/**/ba_la/", inputmap::BindingPhase::BeforeWidget)?,
            BaLa::call_c_leaf(),
        )?;
        reset_state();
        c.mouse(None, make_mouse_event(&c.core, tree.a_a))?;
        assert_eq!(get_state().path, ["ba_la.c_leaf()"]);

        // A widget that handles the click ends the route before the winning
        // late binding at that node, and no second binding is tried.
        bind_command(
            c,
            click,
            mouse_options("/r/**/ba_la/", inputmap::BindingPhase::AfterWidget)?,
            BaLa::call_c_leaf(),
        )?;
        set_outcome::<BaLa>(&mut c.core, tree.a_a, EventOutcome::Handle);
        reset_state();
        c.mouse(None, make_mouse_event(&c.core, tree.a_a))?;
        assert_eq!(get_state().path, ["ba_la@mouse->handle"]);
        Ok(())
    })
}

/// Node that captures the mouse and records what an early binding saw.
struct ClickProbe {
    /// Node-local location of each click a binding ran for, and whether the
    /// probe still held capture when it ran.
    seen: Vec<(PointI32, bool)>,
}

#[derive_commands]
impl ClickProbe {
    /// Record the node-local location of the click that ran this command.
    #[command]
    fn note(&mut self, ctx: &dyn Context, event: mouse::MouseEvent) -> Result<()> {
        self.seen.push((event.location, ctx.has_mouse_capture()));
        Ok(())
    }
}

impl Widget for ClickProbe {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        if let Event::Mouse(m) = event
            && m.action == mouse::Action::Down
        {
            ctx.capture_mouse()?;
            return Ok(EventOutcome::Handle);
        }
        Ok(EventOutcome::Ignore)
    }
}

#[test]
fn early_mouse_bindings_keep_capture_and_node_local_coordinates() -> Result<()> {
    let mut c = app_with(|setup| setup.add_commands::<ClickProbe>());
    let probe = c.core.create_detached(ClickProbe { seen: Vec::new() })?;
    c.core.set_children(c.core.root, vec![probe])?;
    c.core
        .set_layout_of(c.core.root, Layout::fill().padding(Edges::all(4)))?;
    c.set_screen_size(Size::new(40, 20))?;
    c.core.update_layout(Size::new(40, 20))?;

    let drag = inputmap::InputSpec::Mouse(
        mouse::MouseEvent {
            offset: None,
            action: mouse::Action::Drag,
            button: mouse::Button::Left,
            modifiers: key::Empty,
            location: PointI32 { x: 0, y: 0 },
        }
        .into(),
    );
    bind_command(
        &mut c,
        drag,
        mouse_options("/root/click_probe/", inputmap::BindingPhase::BeforeWidget)?,
        ClickProbe::call_note(),
    )?;

    // The press captures the mouse, so the drag that follows routes to the
    // probe even though it leaves the node.
    c.mouse(
        None,
        mouse::MouseEvent {
            offset: None,
            action: mouse::Action::Down,
            button: mouse::Button::Left,
            modifiers: key::Empty,
            location: PointI32 { x: 6, y: 6 },
        },
    )?;
    assert_eq!(c.core.mouse_capture, Some(probe));
    c.mouse(
        None,
        mouse::MouseEvent {
            offset: None,
            action: mouse::Action::Drag,
            button: mouse::Button::Left,
            modifiers: key::Empty,
            location: PointI32 { x: 1, y: 9 },
        },
    )?;

    let content = c.core.nodes[probe].view.content.tl;
    let seen = c
        .core
        .with_widget_dyn_mut(probe, |widget, _| {
            (widget as &mut dyn Any)
                .downcast_mut::<ClickProbe>()
                .map(|probe| probe.seen.clone())
                .unwrap_or_default()
        })
        .unwrap_or_default();
    assert_eq!(
        seen,
        [(
            PointI32 {
                x: 1 - content.x,
                y: 9 - content.y,
            },
            true
        )],
        "an early binding sees the node-local location and the capture it ran under"
    );
    assert_eq!(
        c.core.mouse_capture,
        Some(probe),
        "an early binding does not disturb capture"
    );
    Ok(())
}

#[test]
fn an_early_mouse_binding_respects_modal_admission_and_wheel_fallback() -> Result<()> {
    const GROUP: inputmap::FrameworkBindingGroup =
        inputmap::FrameworkBindingGroup::new("test.modal");
    run_ttree(|c, mut tr, tree| {
        c.render(&mut tr)?;
        let wheel = inputmap::InputSpec::Mouse(
            mouse::MouseEvent {
                offset: None,
                action: mouse::Action::ScrollDown,
                button: mouse::Button::None,
                modifiers: key::Empty,
                location: PointI32 { x: 0, y: 0 },
            }
            .into(),
        );
        // An unbound wheel still reaches its default action rather than an
        // early binding that does not match this route.
        bind_command(
            c,
            wheel,
            mouse_options("/r/bb/**/", inputmap::BindingPhase::BeforeWidget)?,
            R::call_c_root(),
        )?;
        let mut scroll = make_mouse_event(&c.core, tree.a_a);
        scroll.action = mouse::Action::ScrollDown;
        scroll.button = mouse::Button::None;
        reset_state();
        c.mouse(None, scroll)?;
        assert!(
            !get_state().path.iter().any(|item| item == "r.c_root()"),
            "a binding outside the route never runs"
        );

        // A framework group blocks application bindings whatever their phase.
        bind_command(
            c,
            inputmap::InputSpec::Mouse(make_mouse_event(&c.core, tree.a_a).into()),
            mouse_options("/r/**/", inputmap::BindingPhase::BeforeWidget)?,
            R::call_c_root(),
        )?;
        c.core.input_map.set_modal_bindings(Some(ModalBindings {
            groups: vec![GROUP],
            ..ModalBindings::default()
        }));
        reset_state();
        c.mouse(None, make_mouse_event(&c.core, tree.a_a))?;
        assert!(
            !get_state().path.iter().any(|item| item == "r.c_root()"),
            "a framework group blocks an early application binding"
        );
        c.core.input_map.set_modal_bindings(None);
        Ok(())
    })
}

/// Node whose command is eligible only while it says so.
#[derive(Default)]
struct Gated {
    /// Whether the command reports itself eligible.
    enabled: bool,
    /// Whether the command fails once invoked.
    fail: bool,
    /// Times the command ran.
    runs: usize,
}

#[derive_commands]
impl Gated {
    fn eligibility(&self, _ctx: &dyn ViewContext) -> Result<CommandStatus> {
        Ok(if self.enabled {
            CommandStatus::Enabled
        } else {
            CommandStatus::Disabled("not now".into())
        })
    }

    #[command(enabled = "eligibility")]
    fn act(&mut self, ctx: &dyn Context) -> Result<()> {
        self.runs += 1;
        assert!(
            ctx.current_event().is_some(),
            "a routed command runs inside the event scope"
        );
        if self.fail {
            Err(Error::Invalid("action failed".into()))
        } else {
            Ok(())
        }
    }
}

impl Widget for Gated {
    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }
}

/// Build a root and one child, both gated, with the child focused.
fn gated_pair() -> Result<(Canopy, NodeId, NodeId)> {
    let mut canopy = app_with(|setup| setup.add_commands::<Gated>());
    canopy.core.replace_subtree(
        canopy.core.root,
        Gated {
            enabled: true,
            ..Gated::default()
        },
    )?;
    let root = canopy.core.root;
    let child = canopy.core.create_detached(Gated::default())?;
    canopy.core.set_children(root, vec![child])?;
    canopy.core.set_focus(child)?;
    Ok((canopy, root, child))
}

/// Return how many times each gated node ran its command.
fn gated_runs(canopy: &mut Canopy, nodes: [NodeId; 2]) -> [usize; 2] {
    nodes.map(|node| {
        canopy
            .core
            .with_widget_dyn_mut(node, |widget, _| {
                (widget as &mut dyn Any)
                    .downcast_mut::<Gated>()
                    .map_or(0, |gated| gated.runs)
            })
            .unwrap_or(0)
    })
}

/// Options for one gated binding.
fn gated_options(path: &str) -> Result<inputmap::BindingOptions> {
    Ok(inputmap::BindingOptions {
        show_in_help: true,
        path: Some(path.parse()?),
        tier: inputmap::BindingTier::Default,
        description: "Act".into(),
        source: None,
        phase: Some(inputmap::BindingPhase::AfterWidget),
    })
}

#[test]
fn a_disabled_declarative_winner_is_consumed_without_running_or_bubbling() -> Result<()> {
    let (mut canopy, root, child) = gated_pair()?;
    bind_command(
        &mut canopy,
        'g',
        gated_options("/gated/gated/")?,
        Gated::call_act().with_target(commands::CommandTarget::Exact(child)),
    )?;
    bind_command(
        &mut canopy,
        'g',
        gated_options("/gated/")?,
        Gated::call_act().with_target(commands::CommandTarget::Exact(root)),
    )?;

    canopy.key(None, 'g')?;
    assert_eq!(
        gated_runs(&mut canopy, [root, child]),
        [0, 0],
        "a disabled winner neither runs nor lets an ancestor act in its place"
    );
    assert!(
        canopy
            .route_trace()
            .iter()
            .any(|entry| entry.detail == "binding disabled: not now"),
        "the trace names the reason"
    );
    assert!(
        canopy.core.current_event().is_none(),
        "the skipped binding restored the event scope"
    );

    // The check reads eligibility again rather than trusting the last frame.
    canopy.core.with_widget_dyn_mut(child, |widget, _| {
        if let Some(gated) = (widget as &mut dyn Any).downcast_mut::<Gated>() {
            gated.enabled = true;
        }
    })?;
    canopy.key(None, 'g')?;
    assert_eq!(gated_runs(&mut canopy, [root, child]), [0, 1]);
    assert!(canopy.core.current_event().is_none());
    Ok(())
}

/// Focusable widget whose key handler and command fail.
struct Faulty {
    /// Whether the failure is a runtime failure rather than the widget's own.
    fatal: bool,
}

#[derive_commands]
impl Faulty {
    /// Fail as an application does.
    #[command]
    fn fail(&self) -> Result<()> {
        Err(Error::app("command failed"))
    }
}

/// Build a root holding one focused faulty child.
fn faulty_app(fatal: bool) -> Result<(Canopy, NodeId)> {
    let mut canopy = app_with(|setup| setup.add_commands::<Faulty>());
    let child = canopy.core.create_detached(Faulty { fatal })?;
    let root = canopy.core.root;
    canopy.core.set_children(root, vec![child])?;
    canopy.core.set_focus(child)?;
    Ok((canopy, child))
}

impl Widget for Faulty {
    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }

    fn accepts_key(&self, _key: key::Key, _ctx: &dyn ViewContext) -> bool {
        true
    }

    fn on_key(&mut self, _key: key::Key, _ctx: &mut dyn Context) -> Result<()> {
        if self.fatal {
            Err(Error::Internal("handler broke".into()))
        } else {
            Err(Error::app("handler failed"))
        }
    }
}

#[test]
fn a_widget_handler_failure_is_a_notice_unless_it_is_a_runtime_failure() -> Result<()> {
    let (mut canopy, child) = faulty_app(false)?;
    canopy.eval_script(
        r#"canopy.bind({ key = "x", description = "Bound", action = function() canopy.enter_mode("ran") end })"#,
    )?;
    canopy.key(None, 'x')?;
    assert_eq!(
        canopy.mode(),
        None,
        "a failed handler still consumes the key"
    );
    let notice = canopy
        .notices()
        .last()
        .expect("the handler failure is a notice");
    let failure = notice.failure.expect("a caught failure");
    assert_eq!(failure.source, NoticeSource::Widget);
    assert_eq!(failure.node, Some(child));
    assert_eq!(notice.message, "handler failed");
    assert_eq!(
        canopy.route_trace().last().map(|entry| entry.kind),
        Some(RouteTraceKind::Notice)
    );

    canopy.core.with_widget_dyn_mut(child, |widget, _| {
        if let Some(faulty) = (widget as &mut dyn Any).downcast_mut::<Faulty>() {
            faulty.fatal = true;
        }
    })?;
    assert!(
        canopy.key(None, 'x').is_err(),
        "a runtime failure in a handler stays fatal"
    );
    assert_eq!(canopy.notices().len(), 1);
    Ok(())
}

/// Builds the error that a test fails with.
type MakeError = fn() -> Error;

/// Focusable widget whose key handler, poll, and command fail with one error
/// while there is one.
struct Failing {
    /// Builds the error, once a test sets it.
    error: Rc<Cell<Option<MakeError>>>,
}

#[derive_commands]
impl Failing {
    /// Fail with the error of the test.
    #[command]
    fn fail(&self) -> Result<()> {
        self.error.get().map_or(Ok(()), |error| Err(error()))
    }
}

impl Widget for Failing {
    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }

    fn accepts_key(&self, key: key::Key, _ctx: &dyn ViewContext) -> bool {
        key == 'h'
    }

    fn on_key(&mut self, _key: key::Key, _ctx: &mut dyn Context) -> Result<()> {
        self.fail()
    }

    fn poll(&mut self, _ctx: &mut dyn Context) -> Result<Option<Duration>> {
        self.fail().map(|()| None)
    }
}

/// Build an application with one [`Failing`] widget, then give it its error.
/// `b` runs its command, and `s` a script that calls the command.
fn failing_app(error: MakeError) -> Result<(Canopy, NodeId)> {
    let mut canopy = app_with(|setup| setup.add_commands::<Failing>());
    let slot = Rc::new(Cell::new(None));
    let child = canopy.core.create_detached(Failing {
        error: Rc::clone(&slot),
    })?;
    let root = canopy.core.root;
    canopy.core.set_children(root, vec![child])?;
    canopy.core.set_focus(child)?;
    canopy.set_screen_size(Size::new(10, 3))?;
    canopy.turn(TurnInput::Prepare)?;
    canopy.eval_script(
        r#"
        canopy.bind({ key = "b", description = "Command", action = command.failing.fail() })
        canopy.bind({ key = "s", description = "Script", action = function() failing.fail() end })
        "#,
    )?;
    slot.set(Some(error));
    Ok((canopy, child))
}

/// Make each part of a [`Failing`] application fail in a turn: its key
/// handler, its command, the script that calls the command, and its poll.
fn fail_everywhere(error: MakeError) -> Result<Vec<(Canopy, Result<()>)>> {
    let mut failures = Vec::new();
    for key in ['h', 'b', 's'] {
        let (mut canopy, _) = failing_app(error)?;
        let turn = canopy.turn(TurnInput::Events(vec![Event::Key(key.into())]));
        failures.push((canopy, turn.map(|_| ()).map_err(Error::from)));
    }
    let (mut canopy, child) = failing_app(error)?;
    canopy.with_context(child, |ctx| ctx.request_poll())?;
    let turn = canopy.turn(TurnInput::Wake);
    failures.push((canopy, turn.map(|_| ()).map_err(Error::from)));
    Ok(failures)
}

#[test]
fn a_refused_request_is_a_notice_with_its_plain_message() -> Result<()> {
    let failures = fail_everywhere(|| Error::Invalid("no vault here".into()))?;
    let mut messages = Vec::new();
    for (canopy, turn) in &failures {
        assert!(turn.is_ok(), "{turn:?}");
        let [notice] = canopy.notices() else {
            panic!("one notice: {:?}", canopy.notices());
        };
        messages.push(notice.message.as_str());
    }
    let [handler, command, script, poll] = messages[..] else {
        panic!("four failures: {messages:?}");
    };
    assert_eq!([handler, command, poll], ["no vault here"; 3]);
    assert!(script.contains("no vault here"), "{script}");
    Ok(())
}

#[test]
fn a_broken_invariant_ends_the_run_from_each_source() -> Result<()> {
    for (canopy, turn) in fail_everywhere(|| Error::Internal("a rule broke".into()))? {
        let failure = turn.expect_err("a broken invariant is fatal");
        assert_eq!(
            failure.script_kind(),
            ScriptErrorKind::Internal,
            "{failure}"
        );
        assert!(failure.to_string().contains("a rule broke"), "{failure}");
        assert!(canopy.notices().is_empty(), "{:?}", canopy.notices());
    }
    Ok(())
}

#[test]
fn a_script_call_still_raises_a_failing_command() -> Result<()> {
    let (mut canopy, _child) = faulty_app(false)?;
    assert!(
        canopy
            .eval_script(r#"canopy.run(command.faulty.fail(), "focus")"#)
            .is_err(),
        "a script call raises the failure"
    );
    assert!(
        canopy.notices().is_empty(),
        "a script call records no notice"
    );

    // A key a script sends routes as input, so its binding's failure is a
    // notice the script can read.
    canopy.eval_script(
        r#"
        canopy.bind({ key = "g", description = "Fail", phase = "before_widget", action = command.faulty.fail() })
        canopy.send_key("g")
        local notices = canopy.notices()
        canopy.assert(#notices == 1, "one notice")
        canopy.assert(notices[1].source == "binding", "from a binding")
        canopy.assert(notices[1].kind == "command_exec", "a command failure")
        canopy.assert(notices[1].message == "command failed", notices[1].message)
        canopy.assert(notices[1].node ~= nil, "on a node")
        "#,
    )?;
    Ok(())
}

#[test]
fn binding_failures_become_notices_and_still_restore_the_event_scope() -> Result<()> {
    let (mut canopy, root, child) = gated_pair()?;
    canopy.core.with_widget_dyn_mut(child, |widget, _| {
        if let Some(gated) = (widget as &mut dyn Any).downcast_mut::<Gated>() {
            gated.enabled = true;
            gated.fail = true;
        }
    })?;
    bind_command(
        &mut canopy,
        'g',
        gated_options("/gated/gated/")?,
        Gated::call_act().with_target(commands::CommandTarget::Exact(child)),
    )?;
    canopy.key(None, 'g')?;
    assert_eq!(gated_runs(&mut canopy, [root, child]), [0, 1]);
    assert!(canopy.core.current_event().is_none());
    let notice = canopy.notices().last().expect("the failure is a notice");
    let failure = notice.failure.expect("a caught failure");
    assert_eq!(failure.source, NoticeSource::Binding);
    assert_eq!(failure.node, Some(child));
    assert_eq!(failure.kind, ScriptErrorKind::CommandExecution);
    assert_eq!(
        canopy.route_trace().last().map(|entry| entry.kind),
        Some(RouteTraceKind::Notice),
        "the route trace records the notice"
    );
    let now = canopy.core.clock.now();
    assert_eq!(
        canopy.core.notices.live_toasts(now).len(),
        1,
        "the notice shows as a toast"
    );

    // An opaque script callback's failure becomes a notice the same way.
    canopy.eval_script(
        r#"canopy.bind({ key = "s", description = "Fail", action = function() error("script failed") end })"#,
    )?;
    canopy.key(None, 's')?;
    assert!(canopy.core.current_event().is_none());
    assert_eq!(canopy.notices().len(), 2);
    let notice = canopy
        .notices()
        .last()
        .expect("the script failure is a notice");
    assert!(
        notice.message.ends_with(": script failed"),
        "a notice shows no traceback: {}",
        notice.message
    );

    // Input leaves the toasts to their time, and keeps the record.
    canopy.key(None, 'z')?;
    let now = canopy.core.clock.now();
    assert_eq!(canopy.core.notices.live_toasts(now).len(), 2);
    assert_eq!(canopy.notices().len(), 2);
    Ok(())
}

thread_local! {
    /// Number of notice hook runs on this test thread.
    static NOTICE_HOOK_RUNS: Cell<usize> = const { Cell::new(0) };
}

/// Count one notice hook run.
fn count_notice_hook(_ctx: &mut dyn Context) -> Result<()> {
    NOTICE_HOOK_RUNS.with(|runs| runs.set(runs.get() + 1));
    Ok(())
}

#[test]
fn notice_hooks_run_once_per_observed_generation() -> Result<()> {
    NOTICE_HOOK_RUNS.with(|runs| runs.set(0));
    let mut canopy = CanopyBuilder::new()
        .configure(|setup| {
            setup.register_notice_hook("count", count_notice_hook);
            Ok(())
        })
        .build()?;
    canopy.set_screen_size(Size::new(10, 2))?;
    canopy.render(&mut NopBackend::new())?;
    let start = NOTICE_HOOK_RUNS.with(Cell::get);

    let root = canopy.root_id();
    canopy.with_context(root, |ctx| {
        ctx.notify(NoticePost::info("one"))?;
        ctx.notify(NoticePost::warning("two"))?;
        ctx.notify(NoticePost::error("three"))
    })?;
    assert_eq!(canopy.notices().len(), 3);
    canopy.render(&mut NopBackend::new())?;
    assert_eq!(
        NOTICE_HOOK_RUNS.with(Cell::get),
        start + 1,
        "three changes before one synchronization run the hook once"
    );
    canopy.render(&mut NopBackend::new())?;
    assert_eq!(
        NOTICE_HOOK_RUNS.with(Cell::get),
        start + 1,
        "no change runs no hook"
    );
    Ok(())
}

thread_local! {
    /// Notices that the last run of `see_notices` found on this test thread.
    static NOTICES_SEEN: Cell<usize> = const { Cell::new(0) };
}

/// Record how many notices the log holds.
fn see_notices(ctx: &mut dyn Context) -> Result<()> {
    NOTICES_SEEN.with(|seen| seen.set(ctx.notice_log().entries().len()));
    Ok(())
}

/// A notice that an `on_start` function posts reaches its hooks, which draw it,
/// before the frame that ran the function publishes.
#[test]
fn the_first_frame_shows_a_notice_of_on_start() -> Result<()> {
    NOTICES_SEEN.with(|seen| seen.set(0));
    let mut canopy = app_with(|setup| {
        setup.register_notice_hook("see", see_notices);
        Ok(())
    });
    canopy.eval_script(r#"canopy.on_start(function() canopy.notify("ready") end)"#)?;
    canopy.set_screen_size(Size::new(10, 2))?;
    canopy.render(&mut NopBackend::new())?;
    assert_eq!(canopy.notices().len(), 1);
    assert_eq!(NOTICES_SEEN.with(Cell::get), 1);
    Ok(())
}

thread_local! {
    /// Runs of the failing and the counting hook on this test thread.
    static FAILING_HOOK_RUNS: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

/// Count a run, and fail.
fn failing_notice_hook(_ctx: &mut dyn Context) -> Result<()> {
    FAILING_HOOK_RUNS.with(|runs| runs.set((runs.get().0 + 1, runs.get().1)));
    Err(Error::Invalid("hook failed".into()))
}

/// Count a run.
fn later_notice_hook(_ctx: &mut dyn Context) -> Result<()> {
    FAILING_HOOK_RUNS.with(|runs| runs.set((runs.get().0, runs.get().1 + 1)));
    Ok(())
}

#[test]
fn regression_a_failing_state_hook_does_not_skip_the_rest() -> Result<()> {
    FAILING_HOOK_RUNS.with(|runs| runs.set((0, 0)));
    let mut canopy = CanopyBuilder::new()
        .configure(|setup| {
            setup.register_notice_hook("a.fail", failing_notice_hook);
            setup.register_notice_hook("b.count", later_notice_hook);
            Ok(())
        })
        .build()?;
    canopy.set_screen_size(Size::new(10, 2))?;
    let root = canopy.root_id();
    canopy.with_context(root, |ctx| ctx.notify(NoticePost::info("one")))?;
    let error = canopy
        .render(&mut NopBackend::new())
        .expect_err("the failing hook fails the frame");
    assert!(error.to_string().contains("hook failed"), "{error}");
    assert_eq!(
        FAILING_HOOK_RUNS.with(Cell::get),
        (1, 1),
        "the later hook runs after the failure"
    );
    canopy.render(&mut NopBackend::new())?;
    assert_eq!(
        FAILING_HOOK_RUNS.with(Cell::get),
        (1, 1),
        "a failure does not retry the generation"
    );
    canopy.with_context(root, |ctx| ctx.notify(NoticePost::info("two")))?;
    assert!(canopy.render(&mut NopBackend::new()).is_err());
    assert_eq!(FAILING_HOOK_RUNS.with(Cell::get), (2, 2));
    Ok(())
}

#[test]
fn notify_reads_its_level_and_duration_and_scripts_read_the_log() -> Result<()> {
    let mut canopy = CanopyBuilder::new().build()?;
    canopy.eval_script(
        r#"
        canopy.notify("saved")
        canopy.notify("top of repo", { level = "warning", duration = 5 })
        canopy.notify("top of repo", { level = "warning" })
        local notices = canopy.notices()
        canopy.assert(#notices == 2, "a repeat joins its entry")
        canopy.assert(notices[1].level == "info" and notices[1].repeats == 1)
        canopy.assert(notices[2].level == "warning" and notices[2].repeats == 2)
        canopy.assert(notices[2].live, "the toast shows")
        canopy.assert(notices[1].kind == nil, "a posted notice carries no failure")
        "#,
    )?;
    let notices = canopy.notices();
    assert_eq!(
        notices[1].duration,
        Duration::from_secs(4),
        "the repeat's own time: a warning's default"
    );
    let failed = canopy.eval_script(r#"canopy.notify("x", { level = "loud" })"#);
    assert!(failed.is_err(), "an unknown level fails");
    canopy.eval_script(
        r#"
        canopy.notify("kept", { duration = 1e300 })
        local notices = canopy.notices()
        canopy.assert(notices[#notices].live, "a toast without an end shows")
        "#,
    )?;
    Ok(())
}

#[test]
fn mode_binding_target_switches_modes() -> Result<()> {
    let mut canopy = app();
    canopy.eval_script(r#"canopy.bind({ key = "i", description = "Insert mode", action = function() canopy.enter_mode("insert") end })"#)?;

    canopy.key(None, 'i')?;

    assert_eq!(canopy.mode(), Some("insert"));
    assert!(
        canopy
            .route_trace()
            .iter()
            .any(|entry| entry.kind == RouteTraceKind::RunBinding)
    );
    Ok(())
}

#[test]
fn a_widget_enters_and_leaves_a_mode_through_its_context() -> Result<()> {
    let mut canopy = app();
    canopy.eval_script(
        r#"
        canopy.keymap({
            mode = "voice",
            { key = "r", description = "Replace", action = function() canopy.enter_mode("replaced") end },
        })
        "#,
    )?;
    let ran = |canopy: &Canopy| {
        canopy
            .route_trace()
            .iter()
            .any(|entry| entry.kind == RouteTraceKind::RunBinding)
    };

    // Outside the mode, the key binds nothing.
    canopy.key(None, 'r')?;
    assert!(!ran(&canopy));

    canopy.with_root_context(|context| context.enter_mode("voice"))?;
    assert_eq!(canopy.mode(), Some("voice"));
    canopy.key(None, 'r')?;
    assert!(ran(&canopy));
    assert_eq!(canopy.core.input_map.active_modes(), ["replaced", "voice"]);

    canopy.with_root_context(|context| {
        context.leave_mode("replaced")?;
        context.leave_mode("voice")?;
        // Leaving a mode that is not active changes nothing.
        context.leave_mode("voice")
    })?;
    assert_eq!(canopy.mode(), None);
    canopy.key(None, 'r')?;
    assert!(!ran(&canopy));

    assert!(
        canopy
            .with_root_context(|context| context.enter_mode(""))
            .is_err(),
        "an empty name fails"
    );
    Ok(())
}

#[test]
fn a_menu_takes_the_next_key_before_widgets() -> Result<()> {
    let mut canopy = app();
    canopy.eval_script(
        r#"
        canopy.bind({ key = "z", description = "Default z", action = function() canopy.enter_mode("default") end })
        canopy.keymap({
            mode = "prefix",
            { key = "y", description = "Prefix y", action = function() canopy.enter_mode("after") end },
        })
        "#,
    )?;
    open_menu(&mut canopy, "prefix")?;
    canopy.eval_script(
        r#"
        local snapshot = canopy.available_bindings()
        canopy.assert(snapshot.menu == "prefix", "the snapshot names the menu")
        "#,
    )?;
    let phases = |canopy: &Canopy| {
        canopy
            .route_trace()
            .iter()
            .map(|entry| entry.kind)
            .collect::<Vec<_>>()
    };

    // The menu closes before its binding runs, so the binding can enter a mode.
    canopy.key(None, 'y')?;
    assert_eq!(canopy.core.input_map.active_modes(), ["after"]);
    assert!(phases(&canopy).contains(&RouteTraceKind::RunBinding));
    assert!(!phases(&canopy).contains(&RouteTraceKind::Widget));

    // A key the mode does not bind only pops it.
    clear_modes(&mut canopy)?;
    open_menu(&mut canopy, "prefix")?;
    canopy.key(None, 'z')?;
    assert_eq!(canopy.mode(), None);
    assert!(!phases(&canopy).contains(&RouteTraceKind::RunBinding));
    assert!(!phases(&canopy).contains(&RouteTraceKind::Widget));
    Ok(())
}

#[test]
fn a_mode_entered_under_a_menu_is_active_after_the_menu_takes_its_key() -> Result<()> {
    let mut canopy = app();
    canopy.eval_script(
        r#"
        canopy.keymap({
            mode = "prefix",
            { key = "y", description = "Prefix y", action = function() canopy.enter_mode("after") end },
        })
        "#,
    )?;
    open_menu(&mut canopy, "prefix")?;
    canopy.enter_mode("insert")?;
    assert_eq!(canopy.core.input_map.active_modes(), ["prefix", "insert"]);
    assert!(canopy.enter_mode("prefix").is_err());
    canopy.key(None, 'y')?;
    assert_eq!(canopy.core.input_map.active_modes(), ["after", "insert"]);
    Ok(())
}

#[test]
fn mode_hooks_run_once_for_each_mode_change() -> Result<()> {
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    fn count(_context: &mut dyn Context) -> Result<()> {
        RUNS.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    let mut canopy = app_with(|setup| {
        setup.register_mode_hook("test.count", count);
        Ok(())
    });
    canopy.set_screen_size(Size::new(10, 4))?;
    let mut backend = NopBackend::new();
    canopy.render(&mut backend)?;
    canopy.render(&mut backend)?;
    assert_eq!(RUNS.load(Ordering::Relaxed), 0, "no mode change yet");

    open_menu(&mut canopy, "prefix")?;
    canopy.render(&mut backend)?;
    canopy.render(&mut backend)?;
    assert_eq!(RUNS.load(Ordering::Relaxed), 1);

    canopy.core.input_map.close_menu();
    canopy.render(&mut backend)?;
    assert_eq!(RUNS.load(Ordering::Relaxed), 2);
    Ok(())
}

#[test]
fn binding_hooks_follow_the_focus_and_the_open_modal() -> Result<()> {
    thread_local! {
        /// The focus that each run of the hook saw.
        static SEEN: RefCell<Vec<Option<NodeId>>> = const { RefCell::new(Vec::new()) };
    }
    fn record(context: &mut dyn Context) -> Result<()> {
        let focus = context.focused_node();
        SEEN.with_borrow_mut(|seen| seen.push(focus));
        Ok(())
    }
    let seen = || SEEN.with_borrow_mut(mem::take);

    run_ttree(|c, mut render, tree| {
        c.binding_hooks.insert("test.record", record);
        c.core.set_focus(tree.a_a)?;
        c.render(&mut render)?;
        assert_eq!(seen().last(), Some(&Some(tree.a_a)));
        c.render(&mut render)?;
        assert_eq!(seen(), [], "no change runs no hook");

        c.core.set_focus(tree.b_a)?;
        c.render(&mut render)?;
        assert_eq!(seen(), [Some(tree.b_a)]);

        // A modal around the focus ends the routes of its keys.
        let root = c.root_id();
        let token =
            c.with_root_context(|ctx| ctx.open_modal(ModalOptions::new(root, tree.b, tree.b_a)))?;
        c.render(&mut render)?;
        assert_eq!(seen(), [Some(tree.b_a)]);
        c.with_root_context(|ctx| ctx.close_modal(token))?;
        c.render(&mut render)?;
        assert!(!seen().is_empty(), "the close runs the hook again");

        // The layout moves the focus off a node that takes no room, and the
        // hook sees the new focus in the same frame.
        c.with_root_context(|ctx| ctx.set_hidden(tree.b, false))?;
        c.core.set_focus(tree.b_a)?;
        c.render(&mut render)?;
        seen();
        c.core
            .set_layout_override(tree.b_a, LayoutOverride::new().collapsed(true))?;
        c.render(&mut render)?;
        assert_ne!(c.core.focus, Some(tree.b_a));
        assert_eq!(seen(), [c.core.focus]);
        Ok(())
    })
}

#[test]
fn route_trace_records_unhandled_key_pipeline() -> Result<()> {
    run_ttree(|c, _, tree| {
        c.core.set_focus(tree.a_a)?;
        c.key(None, 'z')?;
        let phases = c
            .route_trace()
            .iter()
            .map(|entry| entry.kind)
            .collect::<Vec<_>>();

        assert!(phases.contains(&RouteTraceKind::Start));
        assert!(phases.contains(&RouteTraceKind::Widget));
        assert!(phases.contains(&RouteTraceKind::Bubble));
        assert!(phases.contains(&RouteTraceKind::Unhandled));
        assert!(c.diagnostic_dump(tree.a_a).contains("route trace:"));
        Ok(())
    })?;
    Ok(())
}

#[test]
fn register_default_bindings_is_idempotent_for_identical_scripts() -> Result<()> {
    let mut setup = Setup::new();
    setup.add_commands::<R>()?;
    setup.register_default_bindings("r", "canopy.log(\"once\")")?;
    setup.register_default_bindings("r", "canopy.log(\"once\")")?;

    let err = setup
        .register_default_bindings("r", "canopy.log(\"twice\")")
        .unwrap_err();
    assert!(matches!(err, error::Error::Invalid(_)));
    Ok(())
}

#[test]
fn every_application_offers_the_shared_navigation_keys() -> Result<()> {
    let mut canopy = app();
    assert!(
        canopy.core.input_map.bindings().is_empty(),
        "an application takes the keys when it asks for them"
    );
    canopy.eval_script("nav.default_bindings()")?;
    let bound = |canopy: &Canopy| {
        let bindings = canopy.core.input_map.bindings().iter();
        bindings
            .map(|binding| {
                assert_eq!(binding.tier, BindingTier::Default);
                assert_eq!(binding.path_filter(), "", "a key applies at every path");
                (
                    binding.input.to_string(),
                    binding.description.clone(),
                    binding.action.clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    let expected = [
        ("Up", "Up", NavIntent::Up),
        ("k", "Up", NavIntent::Up),
        ("Down", "Down", NavIntent::Down),
        ("j", "Down", NavIntent::Down),
        ("Left", "Left", NavIntent::Left),
        ("h", "Left", NavIntent::Left),
        ("Right", "Right", NavIntent::Right),
        ("l", "Right", NavIntent::Right),
        ("PageUp", "Page up", NavIntent::PageUp),
        ("PageDown", "Page down", NavIntent::PageDown),
        ("Space", "Page down", NavIntent::PageDown),
        ("Home", "First", NavIntent::First),
        ("g", "First", NavIntent::First),
        ("End", "Last", NavIntent::Last),
        ("G", "Last", NavIntent::Last),
    ]
    .map(|(key, description, nav)| {
        let key = key::Key::parse_spec(key).expect("a valid key");
        (
            key.to_string(),
            description.to_string(),
            inputmap::BindingAction::from(nav),
        )
    });
    assert_eq!(bound(&canopy), expected);
    canopy.eval_script("nav.default_bindings()")?;
    assert_eq!(
        bound(&canopy),
        expected,
        "a second call binds the same keys"
    );
    Ok(())
}

#[test]
fn bind_rejects_an_unknown_option_field() {
    let mut canopy = app();
    let error = canopy
        .eval_script(
            r#"canopy.bind({ key = "x", description = "X", mdoe = "m", action = function() end })"#,
        )
        .expect_err("a misspelt option fails");
    assert!(
        error
            .to_string()
            .contains("binding has an unknown field `mdoe`"),
        "{error}"
    );
    assert!(
        !canopy
            .core
            .input_map
            .bindings()
            .iter()
            .any(|binding| binding.description == "X"),
        "nothing is bound"
    );
}

#[test]
fn a_value_that_is_not_a_node_fails_as_a_type_mismatch_in_rust() {
    let mut canopy = app();
    let error = canopy
        .eval_script("local forged: any = 1\ncanopy.node_info(forged)")
        .expect_err("a number is not a node handle");
    assert_eq!(
        error.script_kind(),
        ScriptErrorKind::TypeMismatch,
        "{error}"
    );
}

#[test]
fn unbind_key_rejects_an_unknown_selector_field() -> Result<()> {
    let mut canopy = app();
    canopy
        .eval_script(r#"canopy.bind({ key = "x", description = "X", action = function() end })"#)?;
    let error = canopy
        .eval_script(r#"canopy.unbind_key("x", {pth = "a/"})"#)
        .expect_err("a misspelt selector fails");
    assert!(
        error
            .to_string()
            .contains("binding selector has an unknown field `pth`"),
        "{error}"
    );
    Ok(())
}

#[test]
fn tkey() -> Result<()> {
    run_ttree(|c, _, tree| {
        c.core.set_focus(tree.root)?;
        set_outcome::<R>(&mut c.core, tree.root, EventOutcome::Handle);
        c.key(None, 'a')?;
        let s = get_state();
        assert_eq!(s.path, vec!["r@key->handle"]);
        Ok(())
    })?;

    run_ttree(|c, _, tree| {
        c.core.set_focus(tree.a_a)?;
        set_outcome::<BaLa>(&mut c.core, tree.a_a, EventOutcome::Handle);
        c.key(None, 'a')?;
        let s = get_state();
        assert_eq!(s.path, vec!["ba_la@key->handle"]);
        Ok(())
    })?;

    run_ttree(|c, _, tree| {
        c.core.set_focus(tree.a_a)?;
        set_outcome::<Ba>(&mut c.core, tree.a, EventOutcome::Handle);
        c.key(None, 'a')?;
        let s = get_state();
        assert_eq!(s.path, vec!["ba_la@key->ignore", "ba@key->handle"]);
        Ok(())
    })?;

    run_ttree(|c, _, tree| {
        c.core.set_focus(tree.a_a)?;
        set_outcome::<R>(&mut c.core, tree.root, EventOutcome::Handle);
        c.key(None, 'a')?;
        let s = get_state();
        assert_eq!(
            s.path,
            vec!["ba_la@key->ignore", "ba@key->ignore", "r@key->handle"]
        );
        Ok(())
    })?;

    run_ttree(|c, _, tree| {
        c.core.set_focus(tree.a)?;
        set_outcome::<Ba>(&mut c.core, tree.a, EventOutcome::Handle);
        c.key(None, 'a')?;
        let s = get_state();
        assert_eq!(s.path, vec!["ba@key->handle"]);
        Ok(())
    })?;

    run_ttree(|c, _, tree| {
        c.core.set_focus(tree.a)?;
        set_outcome::<R>(&mut c.core, tree.root, EventOutcome::Handle);
        c.key(None, 'a')?;
        let s = get_state();
        assert_eq!(s.path, vec!["ba@key->ignore", "r@key->handle"]);
        c.key(None, 'a')?;
        let s = get_state();
        assert_eq!(
            s.path,
            vec![
                "ba@key->ignore",
                "r@key->handle",
                "ba@key->ignore",
                "r@key->ignore"
            ]
        );
        Ok(())
    })?;

    run_ttree(|c, _, tree| {
        c.core.set_focus(tree.a_b)?;
        set_outcome::<Ba>(&mut c.core, tree.a, EventOutcome::Ignore);
        set_outcome::<R>(&mut c.core, tree.root, EventOutcome::Handle);
        c.key(None, 'a')?;
        let s = get_state();
        assert_eq!(
            s.path,
            vec!["ba_lb@key->ignore", "ba@key->ignore", "r@key->handle"]
        );
        Ok(())
    })?;

    run_ttree(|c, _, tree| {
        c.core.set_focus(tree.a_b)?;
        set_outcome::<Ba>(&mut c.core, tree.a, EventOutcome::Handle);
        c.key(None, 'a')?;
        let s = get_state();
        assert_eq!(s.path, vec!["ba_lb@key->ignore", "ba@key->handle"]);
        Ok(())
    })?;

    run_ttree(|c, _, tree| {
        c.core.set_focus(tree.a_b)?;
        set_outcome::<BaLb>(&mut c.core, tree.a_b, EventOutcome::Handle);
        c.key(None, 'a')?;
        let s = get_state();
        assert_eq!(s.path, vec!["ba_lb@key->handle"]);
        Ok(())
    })?;

    run_ttree(|c, _, tree| {
        c.core.set_focus(tree.a_b)?;
        set_outcome::<BaLb>(&mut c.core, tree.a_b, EventOutcome::Handle);
        set_outcome::<Ba>(&mut c.core, tree.a, EventOutcome::Handle);
        c.key(None, 'a')?;
        let s = get_state();
        assert_eq!(s.path, vec!["ba_lb@key->handle"]);
        Ok(())
    })?;

    Ok(())
}

#[test]
fn tmouse() -> Result<()> {
    run_ttree(|c, mut tr, tree| {
        c.core.set_focus(tree.root)?;
        set_outcome::<R>(&mut c.core, tree.root, EventOutcome::Handle);
        c.render(&mut tr)?;
        let evt = make_mouse_event(&c.core, tree.a_a);
        c.mouse(None, evt)?;
        let s = get_state();
        assert_eq!(
            s.path,
            vec!["ba_la@mouse->ignore", "ba@mouse->ignore", "r@mouse->handle"]
        );
        Ok(())
    })?;

    run_ttree(|c, mut tr, tree| {
        set_outcome::<BaLa>(&mut c.core, tree.a_a, EventOutcome::Handle);
        c.render(&mut tr)?;
        let evt = make_mouse_event(&c.core, tree.a_a);
        c.mouse(None, evt)?;
        let s = get_state();
        assert_eq!(s.path, vec!["ba_la@mouse->handle"]);
        Ok(())
    })?;

    Ok(())
}

#[test]
fn tresize() -> Result<()> {
    run_ttree(|c, mut tr, tree| {
        let size: u32 = 100;
        let half = i32::try_from(size / 2).expect("size fits i32");
        c.render(&mut tr)?;
        assert_eq!(
            c.core.nodes[tree.root].view.outer,
            RectI32::new(0, 0, size, size)
        );
        assert_eq!(
            c.core.nodes[tree.a].view.outer,
            RectI32::new(0, 0, size / 2, size)
        );
        assert_eq!(
            c.core.nodes[tree.b].view.outer,
            RectI32::new(half, 0, size / 2, size)
        );

        c.set_screen_size(Size::new(50, 50))?;
        c.render(&mut tr)?;
        assert_eq!(c.core.nodes[tree.b].view.outer, RectI32::new(25, 0, 25, 50));
        Ok(())
    })?;
    Ok(())
}

#[test]
fn trender() -> Result<()> {
    run_ttree(|c, mut tr, tree| {
        c.render(&mut tr)?;
        assert!(!tr.buf_empty());

        c.render(&mut tr)?;
        assert!(tr.buf_empty());
        c.render(&mut tr)?;
        c.render(&mut tr)?;
        c.render(&mut tr)?;

        c.render(&mut tr)?;
        assert!(tr.buf_empty());

        c.core.set_focus(tree.a_a)?;
        c.render(&mut tr)?;
        assert!(tr.buf_empty());

        c.core.focus_next(c.core.root)?;
        c.render(&mut tr)?;
        assert!(tr.buf_empty());

        c.core.focus_prev(c.core.root)?;
        c.render(&mut tr)?;
        assert!(tr.buf_empty());

        c.render(&mut tr)?;
        assert!(tr.buf_empty());

        Ok(())
    })?;

    Ok(())
}

#[test]
fn focus_path() -> Result<()> {
    run_ttree(|c, _, _tree| {
        assert_eq!(c.core.focus_path(c.core.root), Path::empty());
        c.core.focus_next(c.core.root)?;
        assert_eq!(c.core.focus_path(c.core.root), Path::new(["r"]));
        c.core.focus_next(c.core.root)?;
        assert_eq!(c.core.focus_path(c.core.root), Path::new(["r", "ba"]));
        c.core.focus_next(c.core.root)?;
        assert_eq!(
            c.core.focus_path(c.core.root),
            Path::new(["r", "ba", "ba_la"])
        );
        Ok(())
    })?;
    Ok(())
}

#[test]
fn focus_next() -> Result<()> {
    run_ttree(|c, _, tree| {
        assert!(!c.core.is_focused(tree.root));
        c.core.focus_next(c.core.root)?;
        assert!(c.core.is_focused(tree.root));

        c.core.focus_next(c.core.root)?;
        assert!(c.core.is_focused(tree.a));

        c.core.focus_next(c.core.root)?;
        assert!(c.core.is_focused(tree.a_a));
        c.core.focus_next(c.core.root)?;
        assert!(c.core.is_focused(tree.a_b));
        c.core.focus_next(c.core.root)?;
        assert!(c.core.is_focused(tree.b));

        c.core.focus_next(c.core.root)?;
        assert!(c.core.is_focused(tree.b_a));
        c.core.focus_next(c.core.root)?;
        assert!(c.core.is_focused(tree.b_b));

        c.core.focus_next(c.core.root)?;
        assert!(c.core.is_focused(tree.root));
        Ok(())
    })?;
    Ok(())
}

#[test]
fn focus_prev() -> Result<()> {
    run_ttree(|c, _, tree| {
        assert!(!c.core.is_focused(tree.root));
        c.core.focus_prev(c.core.root)?;
        assert!(c.core.is_focused(tree.b_b));

        c.core.focus_prev(c.core.root)?;
        assert!(c.core.is_focused(tree.b_a));

        c.core.focus_prev(c.core.root)?;
        assert!(c.core.is_focused(tree.b));

        c.core.set_focus(tree.root)?;
        c.core.focus_prev(c.core.root)?;
        assert!(c.core.is_focused(tree.b_b));

        Ok(())
    })?;
    Ok(())
}

#[test]
fn tshift_right() -> Result<()> {
    run_ttree(|c, mut tr, tree| {
        c.render(&mut tr)?;
        c.core.set_focus(tree.a_a)?;
        c.core.focus_move(c.core.root, FocusDirection::Right)?;
        assert!(c.core.is_focused(tree.b_a));
        c.core.focus_move(c.core.root, FocusDirection::Right)?;
        assert!(c.core.is_focused(tree.b_a));

        c.core.set_focus(tree.a_b)?;
        c.core.focus_move(c.core.root, FocusDirection::Right)?;
        assert!(c.core.is_focused(tree.b_b));
        c.core.focus_move(c.core.root, FocusDirection::Right)?;
        assert!(c.core.is_focused(tree.b_b));
        Ok(())
    })?;

    Ok(())
}

/// Whether `node` is on the focus path, as a widget's context reports it.
fn on_focus_path(core: &Core, node: NodeId) -> bool {
    CoreViewContext::new(core, core.root).is_on_focus_path(node)
}

#[test]
fn tfoci() -> Result<()> {
    run_ttree(|c, _, tree| {
        assert_eq!(c.core.focus_path(c.core.root), Path::empty());

        assert!(!on_focus_path(&c.core, tree.root));
        assert!(!on_focus_path(&c.core, tree.a));

        c.core.set_focus(tree.a_a)?;
        assert!(on_focus_path(&c.core, tree.root));
        assert!(on_focus_path(&c.core, tree.a));
        assert!(!on_focus_path(&c.core, tree.b));
        assert_eq!(
            c.core.focus_path(c.core.root),
            Path::new(["r", "ba", "ba_la"])
        );

        c.core.set_focus(tree.a)?;
        assert_eq!(c.core.focus_path(c.core.root), Path::new(["r", "ba"]));

        c.core.set_focus(tree.root)?;
        assert_eq!(c.core.focus_path(c.core.root), Path::new(["r"]));

        c.core.set_focus(tree.b_a)?;
        assert_eq!(
            c.core.focus_path(c.core.root),
            Path::new(["r", "bb", "bb_la"])
        );
        Ok(())
    })?;

    Ok(())
}

#[test]
fn tkey_no_render() -> Result<()> {
    struct N;

    impl CommandNode for N {
        fn commands() -> &'static [&'static CommandSpec] {
            &[]
        }
    }

    impl Widget for N {
        fn layout(&self) -> Layout {
            Layout::fill()
        }

        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            true
        }

        fn render(&mut self, r: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
            r.text("any", ctx.view().outer_rect_local().line(0), "<n>")
        }

        fn accepts_key(&self, _key: key::Key, _ctx: &dyn ViewContext) -> bool {
            true
        }
    }

    let mut tr = TestRender::new();
    let mut canopy = app_with(|setup| setup.add_commands::<N>());
    canopy.core.replace_subtree(canopy.core.root, N)?;

    canopy.set_screen_size(Size::new(10, 1))?;
    canopy.core.set_focus(canopy.core.root)?;
    canopy.render(&mut tr)?;
    assert!(!tr.buf_empty());
    let prev_buf = canopy.published_buf().cloned().expect("missing buffer");
    tr.text.clear();

    canopy.key(None, 'a')?;
    canopy.render(&mut tr)?;
    let next_buf = canopy.published_buf().cloned().expect("missing buffer");
    assert_eq!(prev_buf.cells, next_buf.cells);
    Ok(())
}

#[test]
fn zero_size_child_ok() -> Result<()> {
    struct Child;

    #[derive_commands]
    impl Child {}

    impl Widget for Child {}

    struct Parent;

    #[derive_commands]
    impl Parent {
        fn new() -> Self {
            Self
        }
    }

    impl Widget for Parent {}

    let size = Size::new(5, 1);
    let mut cr = NopBackend::new();
    let mut canopy = app();
    canopy
        .core
        .replace_subtree(canopy.core.root, Parent::new())?;
    let child = canopy
        .core
        .add_child_to_boxed(canopy.core.root, Box::new(Child))?;
    canopy
        .core
        .set_layout_of(child, Layout::column().fixed_width(0).fixed_height(0))?;

    canopy.set_screen_size(size)?;
    canopy.render(&mut cr)?;
    Ok(())
}

#[test]
fn visible_render_limits_reject_sizes_before_publication() -> Result<()> {
    let mut canopy = app();
    assert!(matches!(
        canopy.set_screen_size(Size::new(2049, 1)),
        Err(Error::RenderWidthLimit { .. })
    ));
    assert_eq!(canopy.frame.screen_size, None);

    let mut canopy = app_with(|setup| {
        setup.set_render_limits(RenderLimits::new(4, 4, 15));
        Ok(())
    });
    assert!(matches!(
        canopy.set_screen_size(Size::new(4, 4)),
        Err(Error::RenderCellLimit { .. })
    ));
    assert_eq!(canopy.frame.screen_size, None);

    let accepted = RenderLimits::new(4, 4, 16);
    let mut canopy = app_with(move |setup| {
        setup.set_render_limits(accepted);
        Ok(())
    });
    canopy.set_screen_size(Size::new(4, 4))?;
    assert_eq!(canopy.frame.render_limits, accepted);
    Ok(())
}

/// Takes `x`, and declines every other key.
struct KeyLeaf;

impl Widget for KeyLeaf {
    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }

    fn accepts_key(&self, key: key::Key, _context: &dyn ViewContext) -> bool {
        key == 'x'
    }
}

/// Keeps the default, which declines every key.
struct PlainLeaf;

impl Widget for PlainLeaf {}

/// What a [`Recorder`] saw, shared with its test.
#[derive(Clone, Default)]
struct Seen {
    /// Name of each recorder that a key ran on, in order.
    keys: Rc<RefCell<Vec<&'static str>>>,
    /// Number of calls of `on_event`.
    events: Rc<Cell<usize>>,
}

/// Records the calls of its handlers, and takes one key.
struct Recorder {
    /// Name of the node.
    name: &'static str,
    /// The key that this widget takes.
    takes: char,
    /// Whether the widget removes its own node when it takes the key.
    leaves: bool,
    /// The record.
    seen: Seen,
}

impl Widget for Recorder {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn accept_focus(&self, _context: &dyn ViewContext) -> bool {
        true
    }

    fn accepts_key(&self, key: key::Key, _context: &dyn ViewContext) -> bool {
        key == self.takes
    }

    fn on_key(&mut self, key: key::Key, context: &mut dyn Context) -> Result<()> {
        assert!(
            matches!(context.current_event(), Some(Event::Key(current)) if *current == key),
            "the handler runs inside the event scope of its key"
        );
        self.seen.keys.borrow_mut().push(self.name);
        if self.leaves {
            context.remove_after_dispatch(context.node_id())?;
        }
        Ok(())
    }

    fn on_event(&mut self, _event: &Event, _context: &mut dyn Context) -> Result<EventOutcome> {
        self.seen.events.set(self.seen.events.get() + 1);
        Ok(EventOutcome::Ignore)
    }

    fn name(&self) -> NodeName {
        NodeName::convert(self.name)
    }
}

/// Mount an `outer` recorder that takes `outer`, with a focused `inner` one
/// below it that takes `inner`. Return the application, the two nodes, and
/// their record.
fn recorders(outer: char, inner: char, leaves: bool) -> Result<(Canopy, [NodeId; 2], Seen)> {
    let mut canopy = app();
    let seen = Seen::default();
    let recorder = |name, takes, leaves| Recorder {
        name,
        takes,
        leaves,
        seen: seen.clone(),
    };
    let parent = canopy
        .core
        .create_detached(recorder("outer", outer, false))?;
    canopy.core.attach(canopy.core.root, parent)?;
    let leaf = canopy
        .core
        .create_detached(recorder("inner", inner, leaves))?;
    canopy.core.attach(parent, leaf)?;
    canopy.core.set_focus(leaf)?;
    canopy.set_screen_size(Size::new(10, 2))?;
    canopy.turn(TurnInput::Prepare)?;
    Ok((canopy, [parent, leaf], seen))
}

/// Attach a leaf and focus it.
fn focused_leaf<W: Widget + 'static>(canopy: &mut Canopy, widget: W) -> Result<NodeId> {
    let leaf = canopy.core.create_detached(widget)?;
    canopy.core.attach(canopy.root_id(), leaf)?;
    canopy.core.set_focus(leaf)?;
    Ok(leaf)
}

/// Bind an opaque script callback to one character.
fn bind_key(canopy: &mut Canopy, key: char) -> Result<BindingId> {
    bind_key_phase(canopy, key, BindingPhase::AfterWidget)
}

/// Bind an opaque script callback with an explicit phase.
fn bind_key_phase(canopy: &mut Canopy, key: char, phase: BindingPhase) -> Result<BindingId> {
    use crate::input::{BindingAction, BindingOptions};
    let (id, _) = canopy.core.input_map.bind(
        InputSpec::Key(key.into()),
        BindingOptions {
            show_in_help: true,
            path: None,
            tier: BindingTier::Default,
            description: "Test binding".to_string(),
            source: None,
            phase: Some(phase),
        },
        BindingAction::Script(LuauFunctionId::for_test(1)),
    )?;
    Ok(id)
}

#[test]
fn an_accepted_key_runs_on_one_widget_and_no_later_binding() -> Result<()> {
    let (mut canopy, _, seen) = recorders('x', 'x', false)?;
    bind_key(&mut canopy, 'x')?;
    canopy.key(None, 'x')?;
    assert_eq!(*seen.keys.borrow(), ["inner"]);
    assert_eq!(seen.events.get(), 0, "a key is no event of `on_event`");
    assert!(
        !canopy
            .route_trace()
            .iter()
            .any(|entry| entry.kind == RouteTraceKind::RunBinding)
    );
    Ok(())
}

#[test]
fn a_declined_key_runs_no_handler_and_requests_no_frame() -> Result<()> {
    let (mut canopy, _, seen) = recorders('x', 'x', false)?;
    let outcome = canopy.turn(TurnInput::Events(vec![Event::Key('y'.into())]))?;
    assert!(seen.keys.borrow().is_empty());
    assert_eq!(seen.events.get(), 0);
    assert_eq!(outcome.frame, None);

    // The same key takes a frame once a widget accepts it.
    let outcome = canopy.turn(TurnInput::Events(vec![Event::Key('x'.into())]))?;
    assert!(outcome.frame.is_some());
    Ok(())
}

#[test]
fn a_widget_that_leaves_in_its_key_handler_ends_the_route() -> Result<()> {
    let (mut canopy, [_, leaf], seen) = recorders('x', 'x', true)?;
    canopy.key(None, 'x')?;
    assert!(!canopy.core.nodes.contains_key(leaf));
    assert_eq!(*seen.keys.borrow(), ["inner"], "the parent gets no key");
    Ok(())
}

#[test]
fn explain_key_names_the_widget_that_then_acts() -> Result<()> {
    let (mut canopy, [parent, leaf], seen) = recorders('p', 'x', false)?;
    for (key, node, name) in [('x', leaf, "inner"), ('p', parent, "outer")] {
        let explanation = canopy.explain_key(None, key.into())?;
        assert!(
            matches!(explanation.outcome, RouteOutcome::Widget { node: at, .. } if at == node),
            "{key}: {explanation:?}"
        );
        canopy.key(None, key)?;
        assert_eq!(seen.keys.borrow().last(), Some(&name));
    }

    // The owner of a modal keeps its bindings, but its widget takes no key
    // while the modal is open.
    canopy
        .core
        .open_modal(ModalOptions::new(parent, leaf, leaf))?;
    seen.keys.borrow_mut().clear();
    let explanation = canopy.explain_key(None, 'p'.into())?;
    assert_eq!(explanation.outcome, RouteOutcome::Unhandled);
    canopy.key(None, 'p')?;
    assert!(seen.keys.borrow().is_empty());
    Ok(())
}

#[test]
fn explain_key_reports_a_widget_outcome_for_the_focus() -> Result<()> {
    let mut canopy = app();
    let leaf = focused_leaf(&mut canopy, KeyLeaf)?;
    let explanation = canopy.explain_key(Some(leaf), 'x'.into())?;
    assert_eq!(explanation.focus, leaf);
    assert_eq!(
        explanation.outcome,
        RouteOutcome::Widget {
            node: leaf,
            path: Path::from("/root/key_leaf")
        }
    );
    assert_eq!(explanation.steps.len(), 1);
    assert!(explanation.steps[0].accepts);
    Ok(())
}

#[test]
fn a_widget_without_keys_passes_a_key_to_an_after_widget_binding() -> Result<()> {
    let mut canopy = app();
    let leaf = focused_leaf(&mut canopy, PlainLeaf)?;
    let id = bind_key(&mut canopy, 'q')?;
    let explanation = canopy.explain_key(Some(leaf), 'q'.into())?;
    assert_eq!(
        explanation.outcome.winner().map(|winner| winner.binding),
        Some(id)
    );
    assert_eq!(explanation.steps[0].node, leaf);
    assert!(!explanation.steps[0].accepts);
    assert_eq!(
        explanation.steps[0].binding.map(|binding| binding.phase),
        Some(BindingPhase::AfterWidget)
    );
    Ok(())
}

#[test]
fn send_key_checked_delivers_a_matching_binding_from_a_script() -> Result<()> {
    let mut canopy = app();
    // The check runs from evaluated source, so a replay that records the
    // source repeats it.
    canopy.eval_script(
        r#"
        canopy.bind({ key = "x", description = "Switch", action = function() canopy.enter_mode("ran") end })
        local active = canopy.available_bindings()
        canopy.send_key_checked("x", { kind = "binding", binding = active.bindings[1].id })
        "#,
    )?;
    assert_eq!(canopy.mode(), Some("ran"));
    Ok(())
}

#[test]
fn send_key_checked_allows_a_widget_to_suppress_an_after_widget_binding() -> Result<()> {
    let mut canopy = app();
    let leaf = focused_leaf(&mut canopy, KeyLeaf)?;
    bind_key(&mut canopy, 'x')?;

    canopy.send_key_checked('x', KeyExpectation::Widget(leaf))?;

    assert!(
        !canopy
            .route_trace()
            .iter()
            .any(|entry| entry.kind == RouteTraceKind::RunBinding)
    );
    Ok(())
}

#[test]
fn send_key_checked_accepts_an_unhandled_route_at_a_modal_boundary() -> Result<()> {
    let mut canopy = app();
    modal_leaf(&mut canopy)?;

    canopy.send_key_checked('u', KeyExpectation::Unhandled)?;

    assert!(
        !canopy
            .route_trace()
            .iter()
            .any(|entry| entry.kind == RouteTraceKind::RunBinding)
    );
    Ok(())
}

/// Open a modal over a focused leaf and return the leaf and the modal's
/// token.
fn modal_leaf(canopy: &mut Canopy) -> Result<(NodeId, ModalToken)> {
    modal_leaf_with(canopy, |options| options)
}

/// Open a modal over a focused leaf, with the bindings that `admit` adds, and
/// return the leaf and the modal's token.
fn modal_leaf_with(
    canopy: &mut Canopy,
    admit: impl FnOnce(ModalOptions) -> ModalOptions,
) -> Result<(NodeId, ModalToken)> {
    let modal = focused_leaf(canopy, KeyLeaf)?;
    let options = ModalOptions::new(canopy.root_id(), modal, modal);
    let token = canopy.core.open_modal(admit(options))?;
    Ok((modal, token))
}

/// Open `mode` as a menu that waits for one key, as a menu binding does.
fn open_menu(canopy: &mut Canopy, mode: &str) -> Result<()> {
    canopy.core.input_map.open_menu(mode)
}

/// Leave every active mode.
fn clear_modes(canopy: &mut Canopy) -> Result<()> {
    let modes: Vec<String> = canopy
        .active_modes()
        .into_iter()
        .map(str::to_string)
        .collect();
    for mode in modes {
        canopy.leave_mode(&mode)?;
    }
    Ok(())
}

/// Bind a default-tier `z` on the leaf and a `prefix` mode `y`, each entering
/// a mode.
fn bind_prefix_mode(canopy: &mut Canopy) -> Result<()> {
    canopy.eval_script(
        r#"
        canopy.bind({ key = "z", path = "key_leaf", description = "Default z", action = function() canopy.enter_mode("default_ran") end })
        canopy.keymap({
            mode = "prefix",
            { key = "y", description = "Prefix y", action = function() canopy.enter_mode("after") end },
        })
        "#,
    )?;
    Ok(())
}

#[test]
fn a_menu_under_a_scoped_modal_takes_the_next_key() -> Result<()> {
    let mut canopy = app();
    modal_leaf_with(&mut canopy, ModalOptions::with_scoped_bindings)?;
    bind_prefix_mode(&mut canopy)?;

    // Discovery, analysis, and routing agree that the mode takes the key.
    open_menu(&mut canopy, "prefix")?;
    let snapshot = canopy.available_bindings(None)?;
    assert_eq!(snapshot.menu.as_deref(), Some("prefix"));
    assert_eq!(
        snapshot
            .bindings
            .iter()
            .map(|binding| binding.description.as_str())
            .collect::<Vec<_>>(),
        ["Prefix y"]
    );
    assert!(matches!(
        canopy.explain_key(None, 'y'.into())?.outcome,
        RouteOutcome::Menu(_)
    ));
    canopy.key(None, 'y')?;
    assert_eq!(
        canopy.core.input_map.active_modes(),
        ["after"],
        "the menu closes before its binding runs"
    );

    // A key the mode does not bind pops it without reaching the default tier.
    clear_modes(&mut canopy)?;
    open_menu(&mut canopy, "prefix")?;
    assert_eq!(
        canopy.explain_key(None, 'z'.into())?.outcome,
        RouteOutcome::MenuDismiss
    );
    canopy.key(None, 'z')?;
    assert!(canopy.core.input_map.active_modes().is_empty());

    // Once the mode has popped, the default tier is reachable again.
    assert!(matches!(
        canopy.explain_key(None, 'z'.into())?.outcome,
        RouteOutcome::Binding(RouteWinner {
            phase: BindingPhase::AfterWidget,
            ..
        })
    ));
    canopy.key(None, 'z')?;
    assert_eq!(canopy.core.input_map.active_modes(), ["default_ran"]);
    Ok(())
}

#[test]
fn a_checked_menu_key_under_a_scoped_modal_matches_its_analysis() -> Result<()> {
    let mut canopy = app();
    modal_leaf_with(&mut canopy, ModalOptions::with_scoped_bindings)?;
    bind_prefix_mode(&mut canopy)?;
    open_menu(&mut canopy, "prefix")?;
    let RouteOutcome::Menu(winner) = canopy.explain_key(None, 'y'.into())?.outcome else {
        panic!("expected a menu binding");
    };

    canopy.send_key_checked('y', KeyExpectation::Menu(winner.binding))?;
    assert_eq!(canopy.core.input_map.active_modes(), ["after"]);

    open_menu(&mut canopy, "prefix")?;
    canopy.send_key_checked('q', KeyExpectation::MenuDismiss)?;
    assert_eq!(canopy.core.input_map.active_modes(), ["after"]);
    Ok(())
}

#[test]
fn a_framework_modal_suspends_a_menu() -> Result<()> {
    const GROUP: inputmap::FrameworkBindingGroup =
        inputmap::FrameworkBindingGroup::new("test.modal");
    let mut canopy = app();
    modal_leaf_with(&mut canopy, |options| options.with_groups([GROUP]))?;
    bind_prefix_mode(&mut canopy)?;
    open_menu(&mut canopy, "prefix")?;

    let snapshot = canopy.available_bindings(None)?;
    assert_eq!(snapshot.menu, None);
    assert!(snapshot.bindings.is_empty());
    assert_eq!(
        canopy.explain_key(None, 'y'.into())?.outcome,
        RouteOutcome::Unhandled
    );
    canopy.key(None, 'y')?;
    assert_eq!(
        canopy.core.input_map.active_modes(),
        ["prefix"],
        "a suspended mode neither runs nor pops"
    );
    Ok(())
}

#[test]
fn a_modal_admits_only_global_bindings_until_a_builder_adds_some() -> Result<()> {
    let mut canopy = app();
    let (_, token) = modal_leaf(&mut canopy)?;
    canopy.eval_script(
        r#"
        canopy.bind({ key = "g", tier = "global", description = "Global", action = function() end })
        canopy.bind({ key = "s", path = "key_leaf", description = "Scoped", action = function() end })
        canopy.bind({ key = "u", description = "Unscoped", action = function() end })
        "#,
    )?;
    let admitted = |canopy: &Canopy| -> Result<Vec<String>> {
        let snapshot = canopy.available_bindings(None)?;
        assert_eq!(snapshot.framework_group, None);
        Ok(snapshot
            .bindings
            .into_iter()
            .map(|binding| binding.description)
            .collect())
    };
    assert_eq!(admitted(&canopy)?, ["Global"]);
    assert!(
        canopy
            .diagnostic_dump(canopy.root_id())
            .contains("Unscoped (blocked by the open modal)"),
        "the dump names the cause"
    );

    canopy.core.close_modal_now(token)?;
    modal_leaf_with(&mut canopy, ModalOptions::with_scoped_bindings)?;
    assert_eq!(admitted(&canopy)?, ["Global", "Scoped"]);
    Ok(())
}

#[test]
fn explain_key_reports_before_widget_and_unhandled_outcomes() -> Result<()> {
    let mut canopy = app();
    let leaf = focused_leaf(&mut canopy, KeyLeaf)?;
    let id = bind_key_phase(&mut canopy, 'b', BindingPhase::BeforeWidget)?;

    let before = canopy.explain_key(Some(leaf), 'b'.into())?;
    assert_eq!(
        before.outcome,
        RouteOutcome::Binding(RouteWinner {
            binding: id,
            node: leaf,
            path: Path::from("/root/key_leaf"),
            kind: BindingActionKind::Script,
            phase: BindingPhase::BeforeWidget,
        })
    );

    let unhandled = canopy.explain_key(Some(leaf), 'u'.into())?;
    assert_eq!(unhandled.outcome, RouteOutcome::Unhandled);
    Ok(())
}

#[test]
fn explain_key_matches_the_actual_route() -> Result<()> {
    let mut canopy = app();
    canopy.eval_script(
        r#"canopy.bind({ key = "q", description = "Switch", action = function() canopy.enter_mode("ran") end })"#,
    )?;
    let id = canopy
        .core
        .input_map
        .bindings()
        .iter()
        .find(|record| record.input == InputSpec::Key('q'.into()))
        .expect("binding")
        .id;

    let explanation = canopy.explain_key(None, 'q'.into())?;
    assert_eq!(
        explanation.outcome,
        RouteOutcome::Binding(RouteWinner {
            binding: id,
            node: canopy.root_id(),
            path: Path::from("/root"),
            kind: BindingActionKind::Script,
            phase: BindingPhase::AfterWidget,
        })
    );

    canopy.key(None, 'q')?;
    assert_eq!(canopy.mode(), Some("ran"));
    assert!(
        canopy
            .route_trace()
            .iter()
            .any(|entry| { entry.kind == RouteTraceKind::RunBinding && entry.detail == "Switch" })
    );
    Ok(())
}

#[test]
fn explain_key_reports_menu_binding_and_dismissal() -> Result<()> {
    let mut canopy = app();
    canopy.eval_script(
        r#"
        canopy.keymap({
            mode = "prefix",
            { key = "y", description = "Prefix y", action = function() canopy.enter_mode("after") end },
        })
        "#,
    )?;
    open_menu(&mut canopy, "prefix")?;
    let id = canopy
        .core
        .input_map
        .bindings()
        .iter()
        .find(|record| record.tier == BindingTier::Mode("prefix".to_string()))
        .expect("mode binding")
        .id;

    let bound = canopy.explain_key(None, 'y'.into())?;
    assert_eq!(
        bound.outcome,
        RouteOutcome::Menu(RouteWinner {
            binding: id,
            node: canopy.root_id(),
            path: Path::from("/root"),
            kind: BindingActionKind::Script,
            phase: BindingPhase::AfterWidget,
        })
    );
    assert!(bound.steps.is_empty());
    assert!(KeyExpectation::Menu(id).matches(&bound.outcome));
    assert!(!KeyExpectation::MenuDismiss.matches(&bound.outcome));

    let dismissed = canopy.explain_key(None, 'z'.into())?;
    assert_eq!(dismissed.outcome, RouteOutcome::MenuDismiss);
    assert!(KeyExpectation::MenuDismiss.matches(&dismissed.outcome));
    assert!(!KeyExpectation::Menu(id).matches(&dismissed.outcome));

    // Scripts read and write the same words.
    canopy.eval_script(
        r#"
        canopy.assert(canopy.available_bindings().menu == "prefix", "the menu waits")
        canopy.assert(canopy.explain_key("z").outcome.kind == "menu_dismiss")
        local bound = canopy.explain_key("y").outcome
        canopy.assert(bound.kind == "menu")
        canopy.send_key_checked("y", { kind = "menu", binding = bound.binding })
        canopy.assert(canopy.mode() == "after", "the binding of the menu ran")
        "#,
    )?;
    open_menu(&mut canopy, "prefix")?;
    canopy.eval_script(
        r#"
        canopy.send_key_checked("z", { kind = "menu_dismiss" })
        canopy.assert(canopy.available_bindings().menu == nil, "the menu closed")
        "#,
    )?;
    Ok(())
}

#[test]
fn send_key_checked_rechecks_between_calls() -> Result<()> {
    let mut canopy = app();
    canopy.eval_script(
        r#"canopy.bind({ key = "x", description = "Switch", action = function() canopy.enter_mode("ran") end })"#,
    )?;
    let id = canopy
        .core
        .input_map
        .bindings()
        .iter()
        .find(|record| record.input == InputSpec::Key('x'.into()))
        .expect("binding")
        .id;
    canopy.send_key_checked('x', KeyExpectation::Binding(id))?;
    assert_eq!(canopy.mode(), Some("ran"));

    // A later evaluation that removes the winner makes the next check fail.
    canopy.eval_script(&format!("canopy.unbind({})", id.as_u64()))?;
    let error = canopy
        .send_key_checked('x', KeyExpectation::Binding(id))
        .expect_err("a stale expectation must be rejected");
    assert!(matches!(error, Error::KeyDispatchDivergence(_)));
    Ok(())
}

#[test]
fn send_key_checked_rechecks_focus_and_tree_changes() -> Result<()> {
    let mut canopy = app();
    let first = focused_leaf(&mut canopy, KeyLeaf)?;
    let second = canopy.core.create_detached(KeyLeaf)?;
    canopy.core.attach(canopy.root_id(), second)?;

    // Focus moving to another consumer invalidates the first expectation.
    canopy.core.set_focus(second)?;
    let error = canopy
        .send_key_checked('x', KeyExpectation::Widget(first))
        .expect_err("stale focus must be rejected");
    assert!(matches!(error, Error::KeyDispatchDivergence(_)));

    // A removed node can no longer be the expected consumer.
    canopy.core.set_focus(first)?;
    canopy.core.remove_subtree(second)?;
    let error = canopy
        .send_key_checked('x', KeyExpectation::Widget(second))
        .expect_err("a removed node must be rejected");
    assert!(matches!(error, Error::KeyDispatchDivergence(_)));
    Ok(())
}

#[test]
fn send_key_checked_rejects_a_mismatched_expectation_without_delivery() -> Result<()> {
    let mut canopy = app();
    canopy.eval_script(
        r#"canopy.bind({ key = "x", description = "Switch", action = function() canopy.enter_mode("ran") end })"#,
    )?;
    let error = canopy
        .send_key_checked('x', KeyExpectation::Unhandled)
        .expect_err("expectation must be rejected");
    assert!(matches!(error, Error::KeyDispatchDivergence(_)));
    assert_eq!(canopy.mode(), None);
    assert!(
        !canopy
            .route_trace()
            .iter()
            .any(|entry| entry.kind == RouteTraceKind::RunBinding)
    );
    Ok(())
}

/// A leaf that accepts one intent and records what it receives.
struct IntentLeaf {
    /// Name of the intent this leaf implements.
    intent: IntentName,
    /// Whether the leaf accepts the intent.
    accepted: bool,
    /// Number of completed intent calls.
    calls: Arc<AtomicUsize>,
    /// Number of raw keys the leaf was asked for. It declines each one.
    raw: Arc<AtomicUsize>,
}

impl Widget for IntentLeaf {
    fn accept_focus(&self, _context: &dyn ViewContext) -> bool {
        true
    }

    fn accepts_key(&self, _key: key::Key, _context: &dyn ViewContext) -> bool {
        self.raw.fetch_add(1, Ordering::Relaxed);
        false
    }

    fn accepts_intent(&self, intent: Intent, _context: &dyn ViewContext) -> bool {
        self.accepted && intent == Intent::Named(self.intent)
    }

    fn on_intent(&mut self, _intent: Intent, _context: &mut dyn Context) -> Result<()> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

#[test]
fn the_rendered_api_narrows_the_action_arm_to_registered_names() -> Result<()> {
    let bare = app();
    assert!(
        bare.script_api()?.contains("\"canopy.nav.down\""),
        "every application binds the built-in navigation intents"
    );

    let mut canopy = app_with(|setup| {
        setup.register_intent(inputmap::IntentSpec::new(CLEAR, "Clear the test leaf")?)
    });
    let api = canopy.script_api()?;
    assert!(
        api.contains("| \"test.clear\""),
        "the union holds every registered name: {api}"
    );
    assert!(
        api.contains("`test.clear`: Clear the test leaf"),
        "the union documents each action: {api}"
    );
    let unknown = canopy.check_script(
        "unknown-action",
        "--!strict\ncanopy.bind({ key = \"x\", description = \"x\", action = \"test.other\" })",
    )?;
    assert!(
        unknown.has_errors(),
        "an unregistered intent name fails the typechecker: {unknown:?}"
    );
    let known = canopy.check_script(
        "known-action",
        "--!strict\ncanopy.bind({ key = \"x\", description = \"x\", action = \"test.clear\" })",
    )?;
    assert!(
        !known.has_errors(),
        "a registered intent name typechecks: {known:?}"
    );
    Ok(())
}

#[test]
fn an_intent_dispatches_to_its_accepting_consumer() -> Result<()> {
    let mut canopy = clear_intent_app();
    let calls = Arc::new(AtomicUsize::new(0));
    let leaf = focused_leaf(
        &mut canopy,
        IntentLeaf {
            intent: CLEAR,
            accepted: true,
            calls: Arc::clone(&calls),
            raw: Arc::new(AtomicUsize::new(0)),
        },
    )?;
    canopy.eval_script(
        r#"canopy.bind({ key = "ctrl-x", description = "Clear", action = "test.clear" })"#,
    )?;
    let key = key::Key::parse_spec("ctrl-x")?;
    canopy.key(None, key)?;
    assert_eq!(calls.load(Ordering::Relaxed), 1, "the consumer runs once");

    let explanation = canopy.core.explain_key(Some(leaf), key)?;
    assert!(
        matches!(
            explanation.outcome,
            RouteOutcome::Binding(RouteWinner {
                kind: BindingActionKind::Intent,
                phase: BindingPhase::BeforeWidget,
                ..
            })
        ),
        "the analysis names the action, got {:?}",
        explanation.outcome
    );
    let snapshot = canopy.available_bindings(Some(leaf))?;
    assert!(
        snapshot.bindings.iter().any(|binding| {
            binding.description == "Clear"
                && binding.action == inputmap::BindingActionKind::Intent
                && binding
                    .intent
                    .is_some_and(|intent| intent.name() == "test.clear")
        }),
        "help shows the exact intent row"
    );
    Ok(())
}

#[test]
fn a_dormant_action_does_not_shadow_the_next_candidate() -> Result<()> {
    let mut canopy = clear_intent_app();
    let raw = Arc::new(AtomicUsize::new(0));
    let leaf = focused_leaf(
        &mut canopy,
        IntentLeaf {
            intent: CLEAR,
            accepted: false,
            calls: Arc::new(AtomicUsize::new(0)),
            raw: Arc::clone(&raw),
        },
    )?;
    canopy.eval_script(
        r#"
        canopy.bind({ key = "ctrl-x", description = "Clear", path = "intent_leaf/", action = "test.clear" })
        canopy.bind({ key = "ctrl-x", description = "Fallback", action = function()
            canopy.enter_mode("fallback")
        end })
        "#,
    )?;
    let key = key::Key::parse_spec("ctrl-x")?;
    canopy.key(None, key)?;
    assert_eq!(canopy.mode(), Some("fallback"), "the fallback runs");
    assert_eq!(
        raw.load(Ordering::Relaxed),
        1,
        "the widget is asked for the raw key first"
    );
    let explanation = canopy.core.explain_key(Some(leaf), key)?;
    assert!(matches!(
        explanation.outcome,
        RouteOutcome::Binding(RouteWinner {
            phase: BindingPhase::AfterWidget,
            ..
        })
    ));
    Ok(())
}

#[test]
fn a_modal_admits_its_listed_intents_in_any_order_of_the_builders() -> Result<()> {
    let mut canopy = clear_intent_app();
    let leaf = focused_leaf(
        &mut canopy,
        IntentLeaf {
            intent: CLEAR,
            accepted: true,
            calls: Arc::new(AtomicUsize::new(0)),
            raw: Arc::new(AtomicUsize::new(0)),
        },
    )?;
    canopy.eval_script(
        r#"
        canopy.bind({ key = "ctrl-x", description = "Clear", action = "test.clear" })
        canopy.bind({ key = "s", path = "intent_leaf", description = "Scoped", action = function() end })
        "#,
    )?;
    let options = ModalOptions::new(canopy.root_id(), leaf, leaf);
    let listed = options.clone().with_intents([CLEAR.into()]);
    for (options, expected) in [
        (listed.clone(), vec!["Clear"]),
        (listed.clone().with_intents([]), vec![]),
        (listed.with_scoped_bindings(), vec!["Clear", "Scoped"]),
        (
            options.with_scoped_bindings().with_intents([CLEAR.into()]),
            vec!["Clear", "Scoped"],
        ),
    ] {
        let token = canopy.core.open_modal(options)?;
        let mut admitted: Vec<_> = canopy
            .available_bindings(None)?
            .bindings
            .into_iter()
            .map(|binding| binding.description)
            .collect();
        admitted.sort();
        assert_eq!(admitted, expected);
        canopy.core.close_modal_now(token)?;
    }
    Ok(())
}

/// A scrollable root that accepts the down intent only for a route that starts
/// at itself.
struct RouteRoot(Rc<Cell<usize>>);

impl Widget for RouteRoot {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn canvas(&self, view: Size, _context: &CanvasContext) -> Size {
        Size::new(view.w, 100)
    }

    fn accepts_intent(&self, intent: Intent, context: &dyn ViewContext) -> bool {
        intent == Intent::Nav(NavIntent::Down) && context.is_focused()
    }

    fn on_intent(&mut self, _intent: Intent, _context: &mut dyn Context) -> Result<()> {
        self.0.set(self.0.get() + 1);
        Ok(())
    }
}

#[test]
fn an_intent_dispatches_for_the_route_focus_when_nothing_has_the_focus() -> Result<()> {
    let mut canopy = app();
    let calls = Rc::new(Cell::new(0));
    canopy.replace_root(RouteRoot(Rc::clone(&calls)))?;
    canopy.set_screen_size(Size::new(10, 5))?;
    canopy.render(&mut TestRender::new())?;
    canopy.eval_script(
        r#"canopy.bind({ key = "ctrl-x", description = "Down", action = "canopy.nav.down" })"#,
    )?;

    canopy.key(None, key::Key::parse_spec("ctrl-x")?)?;
    assert_eq!(canopy.core.focus, None, "the root takes no focus");
    assert_eq!(
        calls.get(),
        1,
        "the root runs the intent that selection admitted for the route focus"
    );
    assert_eq!(
        canopy.core.nodes[canopy.core.root].scroll,
        Point::ZERO,
        "the navigation fallback does not run"
    );
    Ok(())
}

/// A leaf that takes every key, and whose view can move.
struct TextLeaf {
    /// Each key the leaf took.
    typed: Rc<RefCell<Vec<key::Key>>>,
}

impl Widget for TextLeaf {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn canvas(&self, view: Size, _context: &CanvasContext) -> Size {
        Size::new(view.w, 100)
    }

    fn accept_focus(&self, _context: &dyn ViewContext) -> bool {
        true
    }

    fn accepts_key(&self, _key: key::Key, _context: &dyn ViewContext) -> bool {
        true
    }

    fn on_key(&mut self, key: key::Key, _context: &mut dyn Context) -> Result<()> {
        self.typed.borrow_mut().push(key);
        Ok(())
    }
}

#[test]
fn a_navigation_intent_scrolls_only_where_the_widget_gets_no_key() -> Result<()> {
    let mut canopy = app();
    let typed = Rc::new(RefCell::new(Vec::new()));
    let leaf = focused_leaf(
        &mut canopy,
        TextLeaf {
            typed: Rc::clone(&typed),
        },
    )?;
    canopy.set_screen_size(Size::new(10, 5))?;
    canopy.render(&mut TestRender::new())?;
    let down = inputmap::BindingAction::Intent(NavIntent::Down.into());
    let id = bind(
        &mut canopy,
        'j',
        default_options(None, "Down", None)?,
        down.clone(),
    )?;

    // The leaf takes the letter, so its view stays.
    let explanation = canopy.core.explain_key(None, 'j'.into())?;
    assert!(
        matches!(explanation.outcome, RouteOutcome::Widget { node, .. } if node == leaf),
        "got {:?}",
        explanation.outcome
    );
    assert_eq!(
        canopy.core.binding_verdict(id, leaf),
        BindingVerdict::NoConsumer
    );
    assert!(canopy.available_bindings(None)?.bindings.is_empty());
    canopy.key(None, 'j')?;
    assert_eq!(typed.borrow().as_slice(), &[key::Key::from('j')]);
    assert_eq!(canopy.core.nodes[leaf].scroll, Point::ZERO);

    // No widget gets a key of a menu, so the menu's binding scrolls.
    bind(
        &mut canopy,
        'j',
        inputmap::BindingOptions::new(BindingTier::Mode("window".to_string()), "Scroll down"),
        down,
    )?;
    assert_eq!(canopy.core.menu_bindings(None, "window")?.len(), 1);
    open_menu(&mut canopy, "window")?;
    assert_eq!(canopy.available_bindings(None)?.bindings.len(), 1);
    canopy.key(None, 'j')?;
    assert_eq!(typed.borrow().len(), 1, "the menu took the key");
    assert_eq!(canopy.core.nodes[leaf].scroll, Point { x: 0, y: 1 });
    Ok(())
}

/// A leaf that moves down for an intent, but reads `y` itself.
#[derive(Default)]
struct LetterLeaf {
    /// How many times the leaf moved, and how many times it read its letter.
    counts: Rc<Cell<(usize, usize)>>,
}

impl LetterLeaf {
    /// The key that the leaf reads itself.
    const LETTER: key::Key = key::Key {
        mods: key::Empty,
        key: key::KeyCode::Char('y'),
    };
}

impl Widget for LetterLeaf {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn canvas(&self, view: Size, _context: &CanvasContext) -> Size {
        Size::new(view.w, 100)
    }

    fn accept_focus(&self, _context: &dyn ViewContext) -> bool {
        true
    }

    fn accepts_key(&self, key: key::Key, context: &dyn ViewContext) -> bool {
        assert_eq!(context.offered_key(), None, "no binding offers a raw key");
        key == Self::LETTER
    }

    fn on_key(&mut self, _key: key::Key, _context: &mut dyn Context) -> Result<()> {
        let (moved, read) = self.counts.get();
        self.counts.set((moved, read + 1));
        Ok(())
    }

    fn accepts_intent(&self, intent: Intent, context: &dyn ViewContext) -> bool {
        intent == Intent::Nav(NavIntent::Down) && context.offered_key() != Some(Self::LETTER)
    }

    fn on_intent(&mut self, _intent: Intent, _context: &mut dyn Context) -> Result<()> {
        let (moved, read) = self.counts.get();
        self.counts.set((moved + 1, read));
        Ok(())
    }
}

#[test]
fn a_widget_declines_an_intent_for_the_keys_that_it_reads_itself() -> Result<()> {
    let mut canopy = app();
    let leaf = LetterLeaf::default();
    let counts = Rc::clone(&leaf.counts);
    let leaf = focused_leaf(&mut canopy, leaf)?;
    canopy.set_screen_size(Size::new(10, 5))?;
    canopy.render(&mut TestRender::new())?;
    let down = inputmap::BindingAction::Intent(NavIntent::Down.into());
    let mut ids = Vec::new();
    for key in ['x', 'y'] {
        let options = default_options(None, "Down", None)?;
        ids.push(bind(&mut canopy, key, options, down.clone())?);
    }

    // The same intent reaches the leaf by one key and not by the other, and
    // discovery agrees with dispatch.
    let offered: Vec<_> = canopy
        .available_bindings(None)?
        .bindings
        .iter()
        .map(|binding| binding.id)
        .collect();
    assert_eq!(offered, [ids[0]]);
    assert_eq!(
        canopy.core.binding_verdict(ids[0], leaf),
        BindingVerdict::Exact
    );
    assert_eq!(
        canopy.core.binding_verdict(ids[1], leaf),
        BindingVerdict::NoConsumer
    );
    canopy.key(None, 'x')?;
    assert_eq!(counts.get(), (1, 0));
    canopy.key(None, 'y')?;
    assert_eq!(counts.get(), (1, 1));

    // A menu takes its keys from every widget, so the letter offers the intent
    // there.
    bind(
        &mut canopy,
        'y',
        inputmap::BindingOptions::new(BindingTier::Mode("window".to_string()), "Down"),
        down,
    )?;
    open_menu(&mut canopy, "window")?;
    canopy.key(None, 'y')?;
    assert_eq!(counts.get(), (2, 1));
    assert_eq!(canopy.core.nodes[leaf].scroll, Point::ZERO);
    Ok(())
}

#[test]
fn a_dormant_global_action_falls_through_to_the_default_tier() -> Result<()> {
    let mut canopy = clear_intent_app();
    focused_leaf(
        &mut canopy,
        IntentLeaf {
            intent: CLEAR,
            accepted: false,
            calls: Arc::new(AtomicUsize::new(0)),
            raw: Arc::new(AtomicUsize::new(0)),
        },
    )?;
    canopy.eval_script(
        r#"
        canopy.bind({
            key = "ctrl-x",
            description = "Global clear",
            tier = "global",
            action = "test.clear",
        })
        canopy.bind({ key = "ctrl-x", description = "Default fallback", action = function()
            canopy.enter_mode("default_won")
        end })
        "#,
    )?;
    canopy.key(None, key::Key::parse_spec("ctrl-x")?)?;
    assert_eq!(
        canopy.mode(),
        Some("default_won"),
        "the dormant global action gives way to the default tier"
    );
    Ok(())
}

#[test]
fn a_menu_offers_its_action_before_the_raw_key() -> Result<()> {
    let mut canopy = clear_intent_app();
    let calls = Arc::new(AtomicUsize::new(0));
    let raw = Arc::new(AtomicUsize::new(0));
    focused_leaf(
        &mut canopy,
        IntentLeaf {
            intent: CLEAR,
            accepted: true,
            calls: Arc::clone(&calls),
            raw: Arc::clone(&raw),
        },
    )?;
    canopy.eval_script(
        r#"
        canopy.keymap({
            mode = "prefix",
            { key = "ctrl-x", description = "Clear", action = "test.clear" },
        })
        "#,
    )?;
    open_menu(&mut canopy, "prefix")?;
    let key = key::Key::parse_spec("ctrl-x")?;
    let explanation = canopy.core.explain_key(None, key)?;
    assert!(
        matches!(
            explanation.outcome,
            RouteOutcome::Menu(RouteWinner {
                kind: BindingActionKind::Intent,
                ..
            })
        ),
        "the menu analysis names the action, got {:?}",
        explanation.outcome
    );
    canopy.key(None, key)?;
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(raw.load(Ordering::Relaxed), 0, "no raw key is delivered");
    assert_eq!(canopy.mode(), None, "the menu closes");
    Ok(())
}

#[test]
fn a_menu_closes_on_a_dormant_action() -> Result<()> {
    let mut canopy = clear_intent_app();
    let raw = Arc::new(AtomicUsize::new(0));
    focused_leaf(
        &mut canopy,
        IntentLeaf {
            intent: CLEAR,
            accepted: false,
            calls: Arc::new(AtomicUsize::new(0)),
            raw: Arc::clone(&raw),
        },
    )?;
    canopy.eval_script(
        r#"
        canopy.keymap({
            mode = "prefix",
            { key = "ctrl-x", description = "Clear", action = "test.clear" },
        })
        canopy.bind({ key = "ctrl-x", description = "Default", action = function()
            canopy.enter_mode("default_won")
        end })
        "#,
    )?;
    open_menu(&mut canopy, "prefix")?;
    canopy.key(None, key::Key::parse_spec("ctrl-x")?)?;
    assert_eq!(canopy.mode(), None, "the menu closes");
    assert_eq!(
        raw.load(Ordering::Relaxed),
        0,
        "the raw key is not delivered"
    );
    Ok(())
}

#[test]
fn only_the_first_accepting_consumer_runs() -> Result<()> {
    let mut canopy = clear_intent_app();
    let leaf_calls = Arc::new(AtomicUsize::new(0));
    let parent_calls = Arc::new(AtomicUsize::new(0));
    let parent = canopy.core.create_detached(IntentLeaf {
        intent: CLEAR,
        accepted: true,
        calls: Arc::clone(&parent_calls),
        raw: Arc::new(AtomicUsize::new(0)),
    })?;
    canopy.core.attach(canopy.core.root, parent)?;
    let leaf = canopy.core.create_detached(IntentLeaf {
        intent: CLEAR,
        accepted: true,
        calls: Arc::clone(&leaf_calls),
        raw: Arc::new(AtomicUsize::new(0)),
    })?;
    canopy.core.attach(parent, leaf)?;
    canopy.core.set_focus(leaf)?;
    canopy.eval_script(
        r#"canopy.bind({ key = "ctrl-x", description = "Clear", action = "test.clear" })"#,
    )?;
    canopy.key(None, key::Key::parse_spec("ctrl-x")?)?;
    assert_eq!(leaf_calls.load(Ordering::Relaxed), 1, "the child runs");
    assert_eq!(
        parent_calls.load(Ordering::Relaxed),
        0,
        "the ancestor does not"
    );
    Ok(())
}

#[test]
fn a_declining_child_leaves_an_intent_to_its_accepting_ancestor() -> Result<()> {
    let mut canopy = clear_intent_app();
    let parent_calls = Arc::new(AtomicUsize::new(0));
    let parent = canopy.core.create_detached(IntentLeaf {
        intent: CLEAR,
        accepted: true,
        calls: Arc::clone(&parent_calls),
        raw: Arc::new(AtomicUsize::new(0)),
    })?;
    canopy.core.attach(canopy.core.root, parent)?;
    let leaf = canopy.core.create_detached(IntentLeaf {
        intent: CLEAR,
        accepted: false,
        calls: Arc::new(AtomicUsize::new(0)),
        raw: Arc::new(AtomicUsize::new(0)),
    })?;
    canopy.core.attach(parent, leaf)?;
    canopy.core.set_focus(leaf)?;
    let key = key::Key::parse_spec("ctrl-x")?;
    let id = bind_intent(
        &mut canopy,
        key,
        default_options(None, "Clear", None)?,
        CLEAR,
    )?;
    canopy.key(None, key)?;
    assert_eq!(
        parent_calls.load(Ordering::Relaxed),
        1,
        "the ancestor consumes the intent the child declined"
    );
    assert_ne!(
        canopy.core.binding_verdict(id, leaf),
        BindingVerdict::NoConsumer,
        "the diagnostic follows the same route as dispatch"
    );
    Ok(())
}

/// A container that asks, while it answers for a key, which key reaches the
/// `test.clear` intent.
struct KeyForAsker {
    /// Each answer `key_for` gave to a call of `accepts_key`.
    answers: Rc<RefCell<Vec<Option<key::Key>>>>,
    /// Whether a `key_for` call is running. Its own discovery asks this
    /// widget for keys again, and those nested calls must not ask.
    asking: Cell<bool>,
}

impl Widget for KeyForAsker {
    fn accepts_key(&self, _key: key::Key, context: &dyn ViewContext) -> bool {
        if self.asking.replace(true) {
            return false;
        }
        let target = BindingTarget::Intent(CLEAR.into());
        let answer = context.key_for(&target);
        self.asking.set(false);
        self.answers.borrow_mut().push(answer);
        false
    }
}

#[test]
fn key_for_in_a_key_answer_follows_the_focus_of_the_route() -> Result<()> {
    let mut canopy = clear_intent_app();
    let answers = Rc::new(RefCell::new(Vec::new()));
    let asker = canopy.core.create_detached(KeyForAsker {
        answers: Rc::clone(&answers),
        asking: Cell::new(false),
    })?;
    canopy.core.attach(canopy.core.root, asker)?;
    let leaf = |accepted| IntentLeaf {
        intent: CLEAR,
        accepted,
        calls: Arc::new(AtomicUsize::new(0)),
        raw: Arc::new(AtomicUsize::new(0)),
    };
    let declining = canopy.core.create_detached(leaf(false))?;
    let accepting = canopy.core.create_detached(leaf(true))?;
    canopy.core.attach(asker, declining)?;
    canopy.core.attach(asker, accepting)?;
    canopy.core.set_focus(declining)?;
    let clear = key::Key::parse_spec("ctrl-x")?;
    bind_intent(
        &mut canopy,
        clear,
        default_options(None, "Clear", None)?,
        CLEAR,
    )?;

    // From the live focus, no node accepts the intent.
    canopy.explain_key(Some(declining), 'y'.into())?;
    assert_eq!(answers.borrow().as_slice(), &[None]);

    // The answer for the other leaf names the key that reaches the intent
    // there, although the live focus has not moved.
    answers.borrow_mut().clear();
    canopy.explain_key(Some(accepting), 'y'.into())?;
    assert_eq!(answers.borrow().as_slice(), &[Some(clear)]);
    assert_eq!(canopy.core.focus, Some(declining));
    Ok(())
}

/// A leaf with one command that counts its runs.
struct CountLeaf {
    calls: Arc<AtomicUsize>,
}

#[derive_commands]
impl CountLeaf {
    #[command]
    fn count(&self) {
        self.calls.fetch_add(1, Ordering::Relaxed);
    }
}

impl Widget for CountLeaf {}

/// Mount a [`CountLeaf`] under the root, and return it with its run count.
fn counting_app() -> Result<(Canopy, NodeId, Arc<AtomicUsize>)> {
    let mut canopy = app();
    canopy.core.commands.add::<CountLeaf>()?;
    let calls = Arc::new(AtomicUsize::new(0));
    let leaf = canopy.core.create_detached(CountLeaf {
        calls: Arc::clone(&calls),
    })?;
    canopy.core.attach(canopy.core.root, leaf)?;
    Ok((canopy, leaf, calls))
}

/// Bind `z` to `call`, described as "Count".
fn bind_count(canopy: &mut Canopy, call: commands::CommandCall) -> Result<()> {
    bind_command(
        canopy,
        key::Key::parse_spec("z")?,
        default_options(None, "Count", None)?,
        call,
    )
    .map(|_| ())
}

/// Return whether help lists the count binding.
fn count_listed(canopy: &Canopy) -> Result<bool> {
    Ok(canopy
        .core
        .available_bindings(None)?
        .bindings
        .iter()
        .any(|binding| binding.description == "Count"))
}

#[test]
fn a_command_whose_widget_is_hidden_is_dormant() -> Result<()> {
    let (mut canopy, leaf, calls) = counting_app()?;
    bind_count(&mut canopy, CountLeaf::call_count())?;
    let key = key::Key::parse_spec("z")?;
    canopy.core.set_hidden(leaf, true)?;
    canopy.key(None, key)?;
    assert_eq!(
        calls.load(Ordering::Relaxed),
        0,
        "a hidden widget takes no command"
    );
    assert!(
        !count_listed(&canopy)?,
        "help leaves the dormant binding out"
    );

    canopy.core.set_hidden(leaf, false)?;
    assert!(
        count_listed(&canopy)?,
        "help lists it once the widget shows"
    );
    canopy.key(None, key)?;
    assert_eq!(calls.load(Ordering::Relaxed), 1, "the shown widget runs it");
    Ok(())
}

#[test]
fn an_exact_target_reaches_a_hidden_widget() -> Result<()> {
    let (mut canopy, leaf, calls) = counting_app()?;
    bind_count(
        &mut canopy,
        CountLeaf::call_count().with_target(commands::CommandTarget::Exact(leaf)),
    )?;
    canopy.core.set_hidden(leaf, true)?;
    assert!(
        count_listed(&canopy)?,
        "an exact target names its node outright"
    );
    canopy.key(None, key::Key::parse_spec("z")?)?;
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    Ok(())
}

/// Mount a [`DisabledLeaf`] under `parent`, where a command bound at the
/// parent finds it.
fn mount_disabled_leaf(canopy: &mut Canopy, parent: NodeId) -> Result<NodeId> {
    let node = canopy.core.create_detached(DisabledLeaf)?;
    canopy.core.attach(parent, node)?;
    Ok(node)
}

/// A leaf with one command that is always disabled.
struct DisabledLeaf;

#[derive_commands]
impl DisabledLeaf {
    fn ready(&self, _ctx: &dyn ViewContext) -> Result<CommandStatus> {
        Ok(CommandStatus::Disabled("not ready".into()))
    }

    #[command(enabled = "ready")]
    fn fire(&self) {}
}

impl Widget for DisabledLeaf {
    fn accept_focus(&self, _context: &dyn ViewContext) -> bool {
        true
    }
}

#[test]
fn a_mode_follows_the_focus_of_its_holders() -> Result<()> {
    let mut canopy = app();
    let root = canopy.core.root;
    let (a, b) = canopy.with_root_context(|context| {
        let a: NodeId = context.add_child(root, DisabledLeaf)?.into();
        let b: NodeId = context.add_child(root, DisabledLeaf)?.into();
        Ok((a, b))
    })?;
    canopy.core.set_focus(a)?;
    canopy.core.enter_mode("voice", a)?;
    // Another holder enters and leaves the same mode, as a second editor
    // does when it starts and ends its own run.
    canopy.core.enter_mode("voice", b)?;
    canopy.core.leave_mode("voice", b)?;
    assert_eq!(
        canopy.mode(),
        Some("voice"),
        "another holder's leave keeps the hold"
    );

    canopy.core.set_focus(b)?;
    assert_eq!(
        canopy.mode(),
        None,
        "a holder off the focus path holds nothing"
    );
    canopy.core.set_focus(a)?;
    assert_eq!(
        canopy.mode(),
        Some("voice"),
        "the mode comes back with the focus"
    );

    canopy.with_root_context(|context| context.remove_subtree(a))?;
    assert_eq!(canopy.mode(), None, "a removed holder holds nothing");
    assert!(
        canopy.core.input_map.menu_stack("voice").is_some(),
        "the removed holder's hold is gone, so the name is free"
    );
    Ok(())
}

/// Build binding options for an action or command in the default tier.
fn default_options(
    path: Option<&str>,
    description: &str,
    phase: Option<inputmap::BindingPhase>,
) -> Result<inputmap::BindingOptions> {
    Ok(inputmap::BindingOptions {
        show_in_help: true,
        path: path.map(str::parse).transpose()?,
        tier: inputmap::BindingTier::Default,
        description: description.to_string(),
        source: None,
        phase,
    })
}

#[test]
fn a_disabled_command_claims_the_key_after_a_dormant_action() -> Result<()> {
    let mut canopy = clear_intent_app();
    canopy.core.commands.add::<DisabledLeaf>()?;
    let calls = Arc::new(AtomicUsize::new(0));
    let leaf = focused_leaf(
        &mut canopy,
        IntentLeaf {
            intent: CLEAR,
            accepted: false,
            calls: Arc::clone(&calls),
            raw: Arc::new(AtomicUsize::new(0)),
        },
    )?;
    // The command's widget shows under the focused leaf, so the command
    // resolves and reports its own disabled status.
    mount_disabled_leaf(&mut canopy, leaf)?;
    let key = key::Key::parse_spec("ctrl-x")?;
    bind_intent(
        &mut canopy,
        key,
        default_options(Some("intent_leaf/"), "Dormant clear", None)?,
        CLEAR,
    )?;
    bind_command(
        &mut canopy,
        key,
        default_options(
            None,
            "Disabled fire",
            Some(inputmap::BindingPhase::AfterWidget),
        )?,
        DisabledLeaf::call_fire(),
    )?;
    canopy.key(None, key)?;
    assert!(
        canopy
            .route_trace()
            .iter()
            .any(|entry| entry.detail.contains("binding disabled")),
        "the dormant intent gives way to the disabled command: {:?}",
        canopy.route_trace()
    );
    assert_eq!(
        calls.load(Ordering::Relaxed),
        0,
        "the dormant intent never runs"
    );
    Ok(())
}

#[test]
fn a_disabled_command_claims_the_key_before_an_accepting_intent() -> Result<()> {
    let mut canopy = clear_intent_app();
    canopy.core.commands.add::<DisabledLeaf>()?;
    let calls = Arc::new(AtomicUsize::new(0));
    let leaf = focused_leaf(
        &mut canopy,
        IntentLeaf {
            intent: CLEAR,
            accepted: true,
            calls: Arc::clone(&calls),
            raw: Arc::new(AtomicUsize::new(0)),
        },
    )?;
    // The command's widget shows under the focused leaf, so the command
    // resolves and reports its own disabled status.
    mount_disabled_leaf(&mut canopy, leaf)?;
    let key = key::Key::parse_spec("ctrl-x")?;
    bind_command(
        &mut canopy,
        key,
        default_options(
            Some("intent_leaf/"),
            "Disabled fire",
            Some(inputmap::BindingPhase::AfterWidget),
        )?,
        DisabledLeaf::call_fire(),
    )?;
    bind_intent(
        &mut canopy,
        key,
        default_options(None, "Clear", None)?,
        CLEAR,
    )?;
    canopy.key(None, key)?;
    assert_eq!(
        calls.load(Ordering::Relaxed),
        0,
        "the higher-ranked disabled command hides the intent"
    );
    assert!(
        canopy
            .route_trace()
            .iter()
            .any(|entry| entry.detail.contains("binding disabled")),
        "the disabled command claims the key"
    );
    Ok(())
}

#[test]
fn an_unreadable_widget_declines_an_intent() -> Result<()> {
    let mut canopy = clear_intent_app();
    let calls = Arc::new(AtomicUsize::new(0));
    let leaf = focused_leaf(
        &mut canopy,
        IntentLeaf {
            intent: CLEAR,
            accepted: true,
            calls: Arc::clone(&calls),
            raw: Arc::new(AtomicUsize::new(0)),
        },
    )?;
    let key = key::Key::parse_spec("ctrl-x")?;
    bind_intent(
        &mut canopy,
        key,
        default_options(None, "Clear", None)?,
        CLEAR,
    )?;
    let path = canopy.core.path_of(canopy.core.root, leaf);
    canopy
        .core
        .with_widget_dyn_mut(leaf, |_, core| -> Result<()> {
            assert!(
                core.select_key_binding(leaf, &path, key, leaf).is_none(),
                "a borrowed widget declines the intent"
            );
            let explanation = core.explain_key(Some(leaf), key)?;
            assert!(
                matches!(explanation.outcome, RouteOutcome::Unhandled),
                "an unreadable consumer is not an intent consumer, got {:?}",
                explanation.outcome
            );
            Ok(())
        })??;
    canopy.key(None, key)?;
    assert_eq!(calls.load(Ordering::Relaxed), 1, "the intent works again");
    Ok(())
}

#[test]
fn an_unreadable_widget_declines_a_key() -> Result<()> {
    let mut canopy = app();
    let leaf = focused_leaf(&mut canopy, KeyLeaf)?;
    let explanation = canopy
        .core
        .with_widget_dyn_mut(leaf, |_, core| core.explain_key(Some(leaf), 'x'.into()))??;
    assert_eq!(explanation.outcome, RouteOutcome::Unhandled);
    assert!(!explanation.steps[0].accepts);
    Ok(())
}

#[test]
fn checked_dispatch_accepts_an_intent_expectation() -> Result<()> {
    let mut canopy = clear_intent_app();
    let calls = Arc::new(AtomicUsize::new(0));
    focused_leaf(
        &mut canopy,
        IntentLeaf {
            intent: CLEAR,
            accepted: true,
            calls: Arc::clone(&calls),
            raw: Arc::new(AtomicUsize::new(0)),
        },
    )?;
    let key = key::Key::parse_spec("ctrl-x")?;
    let id = bind_intent(
        &mut canopy,
        key,
        default_options(None, "Clear", None)?,
        CLEAR,
    )?;
    canopy.send_key_checked(key, KeyExpectation::Binding(id))?;
    assert_eq!(calls.load(Ordering::Relaxed), 1);

    let error = canopy
        .send_key_checked(key, KeyExpectation::Unhandled)
        .expect_err("a mismatched expectation is rejected");
    assert!(matches!(error, Error::KeyDispatchDivergence(_)));
    assert_eq!(
        calls.load(Ordering::Relaxed),
        1,
        "a rejected expectation delivers nothing"
    );
    Ok(())
}

#[test]
fn a_checked_key_stops_before_an_unexpected_intent_runs() -> Result<()> {
    /// A leaf that declines each key. Its answer is no pure read: the second
    /// one, which the route asks for after the analysis, opens the parent to
    /// intents.
    struct Waker {
        /// Number of keys the leaf was asked for.
        asked: Cell<usize>,
        /// Whether the parent accepts intents.
        awake: Rc<Cell<bool>>,
    }

    impl Widget for Waker {
        fn accepts_key(&self, _key: key::Key, _context: &dyn ViewContext) -> bool {
            self.asked.set(self.asked.get() + 1);
            self.awake.set(self.asked.get() > 1);
            false
        }
    }

    /// A parent that accepts intents once the leaf opened it.
    struct Sleeper {
        /// Whether the parent accepts intents.
        awake: Rc<Cell<bool>>,
        /// Number of intents that ran.
        calls: Rc<Cell<usize>>,
    }

    impl Widget for Sleeper {
        fn accepts_intent(&self, _intent: Intent, _context: &dyn ViewContext) -> bool {
            self.awake.get()
        }

        fn on_intent(&mut self, _intent: Intent, _context: &mut dyn Context) -> Result<()> {
            self.calls.set(self.calls.get() + 1);
            Ok(())
        }
    }

    let mut canopy = clear_intent_app();
    let awake = Rc::new(Cell::new(false));
    let calls = Rc::new(Cell::new(0));
    let parent = canopy.core.create_detached(Sleeper {
        awake: Rc::clone(&awake),
        calls: Rc::clone(&calls),
    })?;
    canopy.core.attach(canopy.core.root, parent)?;
    let leaf = canopy.core.create_detached(Waker {
        asked: Cell::new(0),
        awake,
    })?;
    canopy.core.attach(parent, leaf)?;
    canopy.core.set_focus(leaf)?;
    let key = key::Key::parse_spec("ctrl-x")?;
    let id = bind_intent(
        &mut canopy,
        key,
        default_options(None, "Clear", None)?,
        CLEAR,
    )?;

    let error = canopy
        .send_key_checked(key, KeyExpectation::Unhandled)
        .expect_err("the leaf changed the route");
    let Error::KeyDispatchDivergence(divergence) = error else {
        panic!("expected a divergence, got {error:?}");
    };
    assert_eq!(divergence.actual_binding, Some(id));
    assert_eq!(calls.get(), 0, "the unexpected intent does not run");

    canopy.key(None, key)?;
    assert_eq!(calls.get(), 1, "an unchecked key runs it");
    Ok(())
}

#[test]
fn a_checked_key_stops_before_an_unexpected_widget_gets_it() -> Result<()> {
    /// A leaf whose answer is no pure read: it declines the key for the
    /// analysis, and accepts it for each later question.
    struct Turncoat {
        /// Whether the leaf was asked before.
        asked: Cell<bool>,
        /// Number of keys that the leaf got.
        keys: Rc<Cell<usize>>,
    }

    impl Widget for Turncoat {
        fn accepts_key(&self, _key: key::Key, _context: &dyn ViewContext) -> bool {
            self.asked.replace(true)
        }

        fn on_key(&mut self, _key: key::Key, _context: &mut dyn Context) -> Result<()> {
            self.keys.set(self.keys.get() + 1);
            Ok(())
        }
    }

    let mut canopy = app();
    let keys = Rc::new(Cell::new(0));
    let leaf = focused_leaf(
        &mut canopy,
        Turncoat {
            asked: Cell::new(false),
            keys: Rc::clone(&keys),
        },
    )?;

    let error = canopy
        .send_key_checked('x', KeyExpectation::Unhandled)
        .expect_err("the leaf changed its answer");
    let Error::KeyDispatchDivergence(divergence) = error else {
        panic!("expected a divergence, got {error:?}");
    };
    assert_eq!(divergence.analysis_step.map(|step| step.node), Some(leaf));
    assert_eq!(divergence.actual_accepts, Some(true));
    assert_eq!(keys.get(), 0, "the unexpected widget does not get the key");

    canopy.key(None, 'x')?;
    assert_eq!(keys.get(), 1, "an unchecked key reaches it");
    Ok(())
}

#[test]
fn an_intent_that_fails_posts_a_notice_and_consumes_the_key() -> Result<()> {
    /// A leaf that accepts the clear intent and then fails.
    struct FailingLeaf;

    impl Widget for FailingLeaf {
        fn accepts_intent(&self, intent: Intent, _context: &dyn ViewContext) -> bool {
            intent == Intent::Named(CLEAR)
        }

        fn on_intent(&mut self, _intent: Intent, _context: &mut dyn Context) -> Result<()> {
            Err(Error::app("nothing to clear"))
        }
    }

    let mut canopy = clear_intent_app();
    let raw = Arc::new(AtomicUsize::new(0));
    let parent = canopy.core.create_detached(IntentLeaf {
        intent: CLEAR,
        accepted: false,
        calls: Arc::new(AtomicUsize::new(0)),
        raw: Arc::clone(&raw),
    })?;
    canopy.core.attach(canopy.core.root, parent)?;
    let leaf = canopy.core.create_detached(FailingLeaf)?;
    canopy.core.attach(parent, leaf)?;
    canopy.core.set_focus(leaf)?;
    let key = key::Key::parse_spec("ctrl-x")?;
    bind_intent(
        &mut canopy,
        key,
        default_options(None, "Clear", None)?,
        CLEAR,
    )?;

    canopy.key(None, key)?;

    let entries = canopy.core.notices.entries();
    let notice = entries.last().expect("the failure posts a notice");
    assert!(notice.message.contains("nothing to clear"), "{notice:?}");
    assert_eq!(notice.failure.and_then(|failure| failure.node), Some(leaf));
    assert_eq!(
        raw.load(Ordering::Relaxed),
        0,
        "the accepted key stops at the leaf"
    );
    Ok(())
}

#[test]
fn a_script_names_only_registered_intents() -> Result<()> {
    let mut canopy = clear_intent_app();
    let clear = r#"canopy.bind({ key = "ctrl-x", description = "Clear", action = "test.clear" })"#;
    canopy.eval_script(clear)?;
    for (script, message) in [
        (
            r#"canopy.bind({ key = "x", description = "Other", action = "test.other" :: any })"#,
            "binding uses unregistered intent `test.other`",
        ),
        (
            r#"canopy.key_for("test.other" :: any)"#,
            "intent `test.other` is not registered in this application",
        ),
        (
            r#"canopy.keymap({
                { key = "x", description = "Clear", action = "test.clear" },
                { key = "y", description = "Other", action = "test.other" :: any },
            })"#,
            "keymap entry 2 uses unregistered intent `test.other`",
        ),
        (
            r#"canopy.keymap({
                { key = "x", description = "Clear", action = "\xff" :: any },
            })"#,
            "keymap entry 1 ",
        ),
        // A name with a bad shape was never registered either.
        (
            r#"canopy.bind({ key = "x", description = "Clear", action = "clear" :: any })"#,
            "binding uses unregistered intent `clear`",
        ),
    ] {
        let error = canopy.eval_script(script).expect_err(script).to_string();
        assert!(error.contains(message), "{script}: {error}");
    }
    assert!(
        canopy
            .core
            .input_map
            .bindings()
            .iter()
            .filter(|binding| binding.action.intent() == Some(CLEAR.into()))
            .count()
            == 1,
        "a refused script installs no binding"
    );
    Ok(())
}

#[test]
fn widget_styles_follow_theme_switches() -> Result<()> {
    let mut canopy = CanopyBuilder::new()
        .configure(|setup| {
            setup.widget_styles(|palette, rules| rules.fg("app/badge", palette.red).apply());
            Ok(())
        })
        .build()?;
    let badge = |canopy: &Canopy| canopy.style().resolve("app/badge").fg;
    assert_eq!(badge(&canopy), Paint::Solid(themes::default_dark().red));
    canopy.set_theme(themes::dracula());
    assert_eq!(
        badge(&canopy),
        Paint::Solid(themes::dracula().red),
        "the rule set is reapplied from the new palette"
    );
    assert_eq!(canopy.palette().accent, themes::dracula().accent);
    Ok(())
}

/// Return the ground of the top left cell of the last frame.
fn ground(canopy: &Canopy) -> Color {
    let frame = canopy.snapshot().expect("a frame is published");
    let cell = frame.buffer.get(Point::ZERO).expect("the screen has cells");
    cell.style.bg
}

/// A widget that switches the theme from its first poll, which runs while a
/// frame prepares.
struct ThemePoll;

impl Widget for ThemePoll {
    fn poll(&mut self, ctx: &mut dyn Context) -> Result<Option<Duration>> {
        ctx.set_theme(themes::dracula());
        Ok(None)
    }
}

#[test]
fn a_theme_set_while_a_frame_prepares_colors_that_frame() -> Result<()> {
    let mut canopy = app();
    canopy.replace_root(ThemePoll)?;
    canopy.set_screen_size(Size::new(4, 1))?;
    canopy.render(&mut NopBackend::new())?;
    assert_eq!(ground(&canopy), themes::dracula().bg);
    Ok(())
}

#[test]
fn the_last_theme_set_wins() -> Result<()> {
    let mut canopy = app();
    canopy.set_screen_size(Size::new(4, 1))?;
    // The context's theme waits for the next frame, and the later one of the
    // application acts at once.
    canopy.with_root_context(|ctx| {
        ctx.set_theme(themes::dracula());
        Ok(())
    })?;
    canopy.set_theme(themes::gruvbox_dark());
    canopy.render(&mut NopBackend::new())?;
    assert_eq!(ground(&canopy), themes::gruvbox_dark().bg);
    Ok(())
}

#[test]
fn a_menu_action_checks_its_name_when_it_opens() -> Result<()> {
    let mut canopy = app();
    // The action is built while no mode named "go" is active, and it runs
    // only when its key arrives.
    canopy.eval_script(
        r#"canopy.bind({ key = "g", description = "Go", action = canopy.menu("go") })"#,
    )?;
    canopy.enter_mode("go")?;
    let generation = canopy.core.input_map.mode_generation();

    canopy.key(None, 'g')?;
    let notice = canopy
        .notices()
        .last()
        .expect("the failed menu is a notice");
    assert!(notice.message.contains("go"), "{}", notice.message);
    assert_eq!(canopy.active_modes(), ["go"], "the modes stay as they were");
    assert_eq!(canopy.core.input_map.mode_generation(), generation);
    Ok(())
}

#[test]
fn the_script_api_declares_named_mode_operations_only() -> Result<()> {
    let canopy = app();
    let api = canopy.script_api()?;
    for name in ["enter_mode", "leave_mode", "active_modes", "menu"] {
        assert!(api.contains(name), "the API declares {name}");
    }
    for name in ["set_mode", "push_mode", "pop_mode", "PushModeOptions"] {
        assert!(!api.contains(name), "the API omits {name}");
    }
    Ok(())
}

#[test]
fn a_mouse_menu_cannot_bury_a_waiting_menu() -> Result<()> {
    run_ttree(|c, mut tr, tree| {
        c.render(&mut tr)?;
        let click = make_mouse_event(&c.core, tree.a_a);
        let mut options = mouse_options("/r/ba/ba_la/", BindingPhase::BeforeWidget)?;
        options.tier = BindingTier::Global;
        bind(
            c,
            InputSpec::Mouse(click.into()),
            options,
            inputmap::BindingAction::Menu("other".into()),
        )?;
        open_menu(c, "go")?;
        let generation = c.core.input_map.mode_generation();

        c.mouse(None, click)?;
        assert_eq!(c.active_modes(), ["go"], "the waiting menu stays on top");
        assert_eq!(c.core.input_map.mode_generation(), generation);
        assert!(
            c.notices()
                .last()
                .expect("the rejected menu reports a notice")
                .message
                .contains("go")
        );
        c.key(None, 'x')?;
        assert!(c.active_modes().is_empty(), "one key dismisses the menu");
        Ok(())
    })
}

/// Build an application with one focused leaf, and the options that open the
/// leaf as a modal.
fn modal_options() -> Result<(Canopy, ModalOptions)> {
    let mut canopy = app();
    let modal = focused_leaf(&mut canopy, KeyLeaf)?;
    let options = ModalOptions::new(canopy.root_id(), modal, modal);
    Ok((canopy, options))
}

#[test]
fn a_modal_session_reads_closed_as_its_close_is_queued_and_reopens_after_it() -> Result<()> {
    let (mut canopy, options) = modal_options()?;
    let mut session = ModalSession::new();
    canopy.with_root_context(|ctx| {
        assert_eq!(session.token(ctx), None);
        assert_eq!(session.open(ctx, options.clone(), "first")?, Opened::Now);
        assert!(session.is_open(ctx) && !session.can_open(ctx));
        assert_eq!(session.kind(ctx), Some(&"first"));
        *session.kind_mut(ctx).expect("the modal is open") = "renamed";
        Ok(())
    })?;
    canopy.with_root_context(|ctx| {
        assert_eq!(session.close(ctx)?, Some(&"renamed"));
        assert!(!session.is_open(ctx));
        assert_eq!(session.kind(ctx), None);
        assert_eq!(session.kind_mut(ctx), None);
        assert_eq!(session.close(ctx)?, None, "a second answer finds nothing");
        // The scope stays until the dispatch ends, so a reopen has to wait.
        assert!(session.token(ctx).is_some() && !session.can_open(ctx));
        assert_eq!(
            session.open(ctx, options.clone(), "second")?,
            Opened::Closing
        );
        Ok(())
    })?;
    canopy.with_root_context(|ctx| {
        assert!(session.can_open(ctx));
        assert_eq!(session.token(ctx), None);
        assert_eq!(session.open(ctx, options.clone(), "second")?, Opened::Now);
        assert_eq!(session.kind(ctx), Some(&"second"));
        Ok(())
    })
}

#[test]
fn a_modal_session_whose_close_is_discarded_reads_open_and_closes_again() -> Result<()> {
    let (mut canopy, options) = modal_options()?;
    let mut session = ModalSession::new();
    canopy.with_root_context(|ctx| {
        assert_eq!(session.open(ctx, options, "question")?, Opened::Now);
        Ok(())
    })?;
    let failed: Result<()> = canopy.with_root_context(|ctx| {
        assert_eq!(session.close(ctx)?, Some(&"question"));
        assert!(!session.is_open(ctx));
        Err(Error::Invalid("the dispatch fails".into()))
    });
    assert!(failed.is_err());
    canopy.with_root_context(|ctx| {
        assert_eq!(session.kind(ctx), Some(&"question"));
        assert_eq!(session.close(ctx)?, Some(&"question"));
        Ok(())
    })?;
    assert!(canopy.with_root_view(|ctx| session.can_open(ctx)));
    Ok(())
}

#[test]
fn a_modal_session_reads_closed_when_another_route_ends_its_modal() -> Result<()> {
    run_ttree(|canopy, _, tree| {
        let mut lower = ModalSession::new();
        let mut upper = ModalSession::new();
        for remove_owner in [false, true] {
            canopy.with_root_context(|ctx| {
                let options = ModalOptions::new(tree.root, tree.a, tree.a_a);
                assert_eq!(lower.open(ctx, options, "lower")?, Opened::Now);
                let options = ModalOptions::new(tree.a, tree.b, tree.b_a);
                assert_eq!(upper.open(ctx, options, "upper")?, Opened::Now);
                Ok(())
            })?;
            canopy.with_root_context(|ctx| {
                if remove_owner {
                    // The owner of the upper modal is the lower modal.
                    return ctx.remove_subtree(tree.a);
                }
                assert_eq!(lower.close(ctx)?, Some(&"lower"));
                assert_eq!(upper.kind(ctx), None, "the upper modal closes too");
                assert!(!upper.can_open(ctx));
                Ok(())
            })?;
            canopy.with_root_view(|ctx| {
                assert!(lower.can_open(ctx) && upper.can_open(ctx));
                assert_eq!(upper.kind(ctx), None);
            });
        }
        Ok(())
    })
}

#[test]
fn a_modal_session_opens_through_a_function_only_when_it_can() -> Result<()> {
    run_ttree(|canopy, _, tree| {
        let options = ModalOptions::new(tree.root, tree.b, tree.b_a);
        let mut session = ModalSession::new();
        let mut other = ModalSession::new();
        canopy.with_root_context(|ctx| {
            let refused = session.open_with(ctx, "refused", |_| {
                Err(Error::Invalid("the function fails".into()))
            });
            assert!(matches!(refused, Err(Error::Invalid(_))), "{refused:?}");
            assert!(session.can_open(ctx));

            let opened = session.open_with(ctx, "first", |ctx| ctx.open_modal(options.clone()))?;
            assert_eq!(opened, Opened::Now);
            let again = session.open_with(ctx, "second", |_| panic!("the modal is open"))?;
            assert_eq!(again, Opened::Already);
            assert_eq!(session.kind(ctx), Some(&"first"));
            Ok(())
        })?;
        canopy.with_root_context(|ctx| {
            session.close(ctx)?;
            let again = session.open_with(ctx, "second", |_| panic!("the modal is closing"))?;
            assert_eq!(again, Opened::Closing);
            // The region of the closing modal holds off every other modal.
            let options = ModalOptions::new(tree.root, tree.a, tree.a_a);
            assert_eq!(other.open(ctx, options, ())?, Opened::Closing);
            assert!(other.can_open(ctx));
            Ok(())
        })
    })
}

#[test]
fn a_modal_session_opened_in_an_edit_that_rolls_back_reads_closed() -> Result<()> {
    let (mut canopy, options) = modal_options()?;
    let mut session = ModalSession::new();
    canopy.with_root_context(|ctx| {
        let edit: Result<()> = ctx.edit_structure(|ctx| {
            assert_eq!(session.open(ctx, options.clone(), ())?, Opened::Now);
            Err(Error::Invalid("the edit fails".into()))
        });
        assert!(edit.is_err());
        assert!(session.can_open(ctx));
        assert_eq!(session.open(ctx, options, ())?, Opened::Now);
        Ok(())
    })
}
