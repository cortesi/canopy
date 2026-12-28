use std::{
    any::TypeId,
    cell::Cell,
    panic::{AssertUnwindSafe, catch_unwind},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use proptest::{prelude::*, test_runner::TestCaseResult};

use super::{
    layout_driver::refresh_layouts,
    test_support::{TestWidget, assert_error_context, attach_root_child, simple_widget, wrap_node},
    *,
};
use crate::{
    Context, ViewContext,
    core::{
        context::{CoreContext, CoreViewContext},
        node::Lifecycle,
        script::validate_node_handle,
        testing::model::trace_result,
    },
    error::{Error, NodeOperationKind, Result},
    geom::Size,
    input::{FrameworkBindingGroup, ModalOptions, ModalToken},
    layout::{Layout, LayoutOverride, Measurement},
    path::Path,
    style::{effects, effects::Effect, themes},
    widget::{Mount, Widget},
};

struct FocusableWidget;

impl Widget for FocusableWidget {
    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }
}

struct DynamicFocusWidget {
    accepts: Arc<AtomicBool>,
}

impl Widget for DynamicFocusWidget {
    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        self.accepts.load(Ordering::Relaxed)
    }
}

struct MountFailWidget;

impl Widget for MountFailWidget {
    fn on_mount(&mut self, _ctx: &mut dyn Context) -> Result<()> {
        Err(Error::Invalid("mount failed".into()))
    }
}

#[derive(Debug, PartialEq, Eq)]
struct StructuralSnapshot {
    root: NodeId,
    nodes: Vec<NodeSnapshot>,
    focus: Option<NodeId>,
    mouse_capture: Option<NodeId>,
    deferred_focus_repair: Option<DeferredFocusRepair>,
    exit_requested: Option<i32>,
    pending_theme: bool,
    commands: Vec<&'static str>,
}

#[derive(Debug, PartialEq, Eq)]
struct NodeSnapshot {
    id: NodeId,
    widget_type: TypeId,
    parent: Option<NodeId>,
    children: Vec<NodeId>,
    slots: Vec<(String, NodeId)>,
    hidden: bool,
    lifecycle: Lifecycle,
}

impl StructuralSnapshot {
    fn capture(core: &Core) -> Self {
        let nodes = core
            .nodes
            .iter()
            .map(|(id, node)| {
                let mut slots: Vec<_> = node
                    .slots
                    .iter()
                    .map(|(key, child)| (key.clone(), *child))
                    .collect();
                slots.sort_by(|left, right| left.0.cmp(&right.0));
                NodeSnapshot {
                    id,
                    widget_type: node.widget_type,
                    parent: node.parent,
                    children: node.children.clone(),
                    slots,
                    hidden: node.hidden,
                    lifecycle: node.lifecycle,
                }
            })
            .collect();
        let mut commands: Vec<_> = core.commands.iter().map(|(id, _)| id).collect();
        commands.sort_unstable();
        Self {
            root: core.root,
            nodes,
            focus: core.focus,
            mouse_capture: core.mouse_capture,
            deferred_focus_repair: core.deferred_focus_repair,
            exit_requested: core.exit_requested,
            pending_theme: core.pending_theme.is_some(),
            commands,
        }
    }
}

fn assert_structural_rollback(
    core: &mut Core,
    edit: impl FnOnce(&mut Core) -> Result<()>,
) -> Error {
    let before = StructuralSnapshot::capture(core);
    let error = edit(core).expect_err("fault-injected edit should fail");
    assert_eq!(StructuralSnapshot::capture(core), before);
    core.validate_invariants()
        .expect("rolled-back core should satisfy its invariants");
    error
}

#[derive(Clone, Copy)]
enum MountAction {
    Succeed,
    FailAfterCoreMutations,
    FailFromNestedEdit,
    HandleNestedFailure,
}

#[derive(Clone, Copy)]
enum PreRemoveAction {
    Succeed,
    Fail,
    RemoveThenFail(NodeId),
}

#[derive(Clone, Copy)]
enum UnmountAction {
    None,
    TryStructuralEdit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum HookEvent {
    Mount(&'static str),
    PreRemove(&'static str),
    Unmount(&'static str),
    RollbackEditRejected(bool),
}

struct FaultWidget {
    name: &'static str,
    log: Arc<Mutex<Vec<HookEvent>>>,
    mount: MountAction,
    pre_remove: PreRemoveAction,
    unmount: UnmountAction,
}

impl FaultWidget {
    fn new(name: &'static str, log: Arc<Mutex<Vec<HookEvent>>>) -> Self {
        Self {
            name,
            log,
            mount: MountAction::Succeed,
            pre_remove: PreRemoveAction::Succeed,
            unmount: UnmountAction::None,
        }
    }

    fn with_mount(mut self, mount: MountAction) -> Self {
        self.mount = mount;
        self
    }

    fn with_pre_remove(mut self, pre_remove: PreRemoveAction) -> Self {
        self.pre_remove = pre_remove;
        self
    }

    fn with_unmount(mut self, unmount: UnmountAction) -> Self {
        self.unmount = unmount;
        self
    }

    fn record(&self, event: HookEvent) {
        self.log.lock().unwrap().push(event);
    }
}

impl Widget for FaultWidget {
    fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.record(HookEvent::Mount(self.name));
        match self.mount {
            MountAction::Succeed => Ok(()),
            MountAction::FailAfterCoreMutations => {
                ctx.set_hidden(ctx.node_id(), true)?;
                ctx.exit(73);
                ctx.set_theme(themes::default_dark());
                Err(Error::Invalid("fault-injected mount failure".into()))
            }
            MountAction::FailFromNestedEdit => {
                ctx.add_child(ctx.node_id(), MountFailWidget)?;
                Ok(())
            }
            MountAction::HandleNestedFailure => {
                let error = match ctx.add_child(ctx.node_id(), MountFailWidget) {
                    Ok(_) => panic!("nested mount should fail"),
                    Err(error) => error,
                };
                assert!(matches!(error, Error::Invalid(_)));
                Ok(())
            }
        }
    }

    fn pre_remove(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.record(HookEvent::PreRemove(self.name));
        match self.pre_remove {
            PreRemoveAction::Succeed => Ok(()),
            PreRemoveAction::Fail => {
                Err(Error::Invalid("fault-injected pre-remove failure".into()))
            }
            PreRemoveAction::RemoveThenFail(node_id) => {
                ctx.remove_subtree(node_id)?;
                Err(Error::Invalid(
                    "fault-injected nested pre-remove failure".into(),
                ))
            }
        }
    }

    fn on_unmount(&mut self, ctx: &mut dyn Context) {
        self.record(HookEvent::Unmount(self.name));
        if matches!(self.unmount, UnmountAction::TryStructuralEdit) {
            let rejected = matches!(
                ctx.create_detached(MountFailWidget),
                Err(Error::TreeEditDuringRollback { .. })
            );
            self.record(HookEvent::RollbackEditRejected(rejected));
        }
    }
}

#[derive(Clone, Debug)]
enum TreeMutation {
    Attach { parent: usize, child: usize },
    Detach { child: usize },
    SetChildren { parent: usize, children: Vec<usize> },
    Remove { node: usize },
    Replace { target: usize },
}

const PROPERTY_NODE_COUNT: usize = 8;

#[test]
fn typed_id_conversion_rejects_wrong_type_and_stale_generation() -> Result<()> {
    let mut core = Core::new();
    let original = core.create_detached(simple_widget())?;

    let typed = {
        let context = CoreContext::new(&mut core, original);
        let context: &dyn Context = &context;
        (context as &dyn ViewContext).typed_id::<TestWidget>(original)?
    };
    assert_eq!(NodeId::from(typed), original);

    let wrong_type = {
        let context = CoreContext::new(&mut core, original);
        let context: &dyn Context = &context;
        (context as &dyn ViewContext).typed_id::<FocusableWidget>(original)
    };
    assert!(matches!(wrong_type, Err(Error::NodeTypeMismatch { .. })));

    core.remove_subtree(original)?;
    let replacement = core.create_detached(simple_widget())?;
    assert_ne!(replacement, original);
    let stale = {
        let context = CoreContext::new(&mut core, replacement);
        let context: &dyn Context = &context;
        (context as &dyn ViewContext).typed_id::<TestWidget>(original)
    };
    assert!(matches!(stale, Err(Error::NodeNotFound(id)) if id == original));
    Ok(())
}

struct CallbackMutationNodes {
    parent: NodeId,
    current: NodeId,
    sibling: NodeId,
    focused: NodeId,
    focus_fallback: NodeId,
    mouse_capture: NodeId,
}

fn callback_mutation_tree() -> Result<(Core, CallbackMutationNodes)> {
    let mut core = Core::new();
    let parent = core.create_detached(simple_widget())?;
    let current = core.create_detached(simple_widget())?;
    let sibling = core.create_detached(simple_widget())?;
    let focused = core.create_detached(FocusableWidget)?;
    let focus_fallback = core.create_detached(FocusableWidget)?;
    let mouse_capture = core.create_detached(simple_widget())?;
    core.set_children(
        parent,
        vec![current, sibling, focused, focus_fallback, mouse_capture],
    )?;
    attach_root_child(&mut core, parent)?;
    for node in [
        core.root,
        parent,
        current,
        sibling,
        focused,
        focus_fallback,
        mouse_capture,
    ] {
        core.set_layout_of(node, Layout::fill())?;
    }
    core.update_layout(Size::new(40, 20))?;
    let nodes = CallbackMutationNodes {
        parent,
        current,
        sibling,
        focused,
        focus_fallback,
        mouse_capture,
    };
    Ok((core, nodes))
}

fn with_callback_context(
    core: &mut Core,
    node: NodeId,
    f: impl FnOnce(&mut dyn Context) -> Result<()>,
) -> Result<Result<()>> {
    core.with_widget_ctx(node, |_widget, ctx| f(ctx))
}

fn with_callback_core(
    core: &mut Core,
    node: NodeId,
    f: impl FnOnce(&mut Core) -> Result<()>,
) -> Result<Result<()>> {
    core.with_widget_dyn_mut(node, |_widget, core| f(core))
}

fn property_nodes(core: &mut Core) -> Result<Vec<Option<NodeId>>> {
    (0..PROPERTY_NODE_COUNT)
        .map(|_| core.create_detached(simple_widget()).map(Some))
        .collect()
}

fn target_node(core: &Core, nodes: &[Option<NodeId>], target: usize) -> Option<NodeId> {
    if target == 0 {
        Some(core.root)
    } else {
        nodes.get(target - 1).copied().flatten()
    }
}

fn child_node(nodes: &[Option<NodeId>], child: usize) -> Option<NodeId> {
    nodes.get(child).copied().flatten()
}

fn forget_removed_nodes(nodes: &mut [Option<NodeId>], core: &Core) {
    for node in nodes {
        if node.is_some_and(|node_id| !core.nodes.contains_key(node_id)) {
            *node = None;
        }
    }
}

fn tree_mutation_strategy() -> impl Strategy<Value = Vec<TreeMutation>> {
    prop::collection::vec(
        prop_oneof![
            (0usize..=PROPERTY_NODE_COUNT, 0usize..=PROPERTY_NODE_COUNT)
                .prop_map(|(parent, child)| TreeMutation::Attach { parent, child }),
            (0usize..PROPERTY_NODE_COUNT).prop_map(|child| TreeMutation::Detach { child }),
            (
                0usize..=PROPERTY_NODE_COUNT,
                prop::collection::vec(0usize..=PROPERTY_NODE_COUNT, 0..=4),
            )
                .prop_map(|(parent, children)| TreeMutation::SetChildren { parent, children }),
            (0usize..PROPERTY_NODE_COUNT).prop_map(|node| TreeMutation::Remove { node }),
            (0usize..=PROPERTY_NODE_COUNT).prop_map(|target| TreeMutation::Replace { target }),
        ],
        1..80,
    )
}

fn apply_tree_mutation(
    core: &mut Core,
    nodes: &mut [Option<NodeId>],
    mutation: &TreeMutation,
) -> TestCaseResult {
    match mutation {
        TreeMutation::Attach { parent, child } => {
            if let (Some(parent_id), Some(child_id)) = (
                target_node(core, nodes, *parent),
                target_node(core, nodes, *child),
            ) {
                drop(core.attach(parent_id, child_id));
            }
        }
        TreeMutation::Detach { child } => {
            if let Some(child_id) = child_node(nodes, *child) {
                drop(core.detach(child_id));
            }
        }
        TreeMutation::SetChildren { parent, children } => {
            if let Some(parent_id) = target_node(core, nodes, *parent) {
                let child_ids = children
                    .iter()
                    .filter_map(|child| target_node(core, nodes, *child))
                    .collect();
                drop(core.set_children(parent_id, child_ids));
            }
        }
        TreeMutation::Remove { node } => {
            if let Some(node_id) = child_node(nodes, *node) {
                drop(core.remove_subtree(node_id));
            }
        }
        TreeMutation::Replace { target } => {
            if let Some(target_id) = target_node(core, nodes, *target) {
                drop(core.replace_subtree(target_id, simple_widget()));
            }
        }
    }

    forget_removed_nodes(nodes, core);
    let validation = core.validate_invariants();
    prop_assert!(
        validation.is_ok(),
        "after {mutation:?}, validation failed: {validation:?}"
    );
    Ok(())
}

proptest! {
    #[test]
    fn random_tree_mutations_preserve_invariants(mutations in tree_mutation_strategy()) {
        let mut core = Core::new();
        let mut nodes = property_nodes(&mut core)?;
        prop_assert!(core.validate_invariants().is_ok());

        for (index, mutation) in mutations.iter().enumerate() {
            trace_result(
                apply_tree_mutation(&mut core, &mut nodes, mutation),
                &mutations,
                index,
            )?;
        }
    }
}

#[derive(Clone, Debug)]
enum IdentityMutation {
    Attach(usize),
    Detach(usize),
    Remove(usize),
    Replace { node: usize, focusable: bool },
    Focus(usize),
    Capture(usize),
    Visibility { node: usize, hidden: bool },
    CheckRustHandle(usize),
    CheckScriptHandle(usize),
}

#[derive(Clone, Copy, Debug)]
struct IdentityNodeModel {
    id: NodeId,
    live: bool,
    attached: bool,
    focusable: bool,
    hidden: bool,
}

const IDENTITY_NODE_COUNT: usize = 6;

fn identity_mutation_strategy() -> impl Strategy<Value = Vec<IdentityMutation>> {
    prop::collection::vec(
        prop_oneof![
            (0usize..IDENTITY_NODE_COUNT).prop_map(IdentityMutation::Attach),
            (0usize..IDENTITY_NODE_COUNT).prop_map(IdentityMutation::Detach),
            (0usize..IDENTITY_NODE_COUNT).prop_map(IdentityMutation::Remove),
            (0usize..IDENTITY_NODE_COUNT, any::<bool>())
                .prop_map(|(node, focusable)| IdentityMutation::Replace { node, focusable }),
            (0usize..IDENTITY_NODE_COUNT).prop_map(IdentityMutation::Focus),
            (0usize..IDENTITY_NODE_COUNT).prop_map(IdentityMutation::Capture),
            (0usize..IDENTITY_NODE_COUNT, any::<bool>())
                .prop_map(|(node, hidden)| IdentityMutation::Visibility { node, hidden }),
            (0usize..IDENTITY_NODE_COUNT).prop_map(IdentityMutation::CheckRustHandle),
            (0usize..IDENTITY_NODE_COUNT).prop_map(IdentityMutation::CheckScriptHandle),
        ],
        1..100,
    )
}

fn assert_identity_model(core: &Core, model: &[IdentityNodeModel]) -> TestCaseResult {
    for node in model {
        prop_assert_eq!(core.nodes.contains_key(node.id), node.live);
        if node.live {
            prop_assert_eq!(core.is_attached_to_root(node.id), node.attached);
            prop_assert_eq!(core.nodes[node.id].hidden, node.hidden);
            let expected_type = if node.focusable {
                TypeId::of::<FocusableWidget>()
            } else {
                TypeId::of::<TestWidget>()
            };
            prop_assert_eq!(core.nodes[node.id].widget_type, expected_type);
        }
    }
    for target in [core.focus, core.mouse_capture].into_iter().flatten() {
        let node = model.iter().find(|node| node.id == target);
        prop_assert!(node.is_some_and(|node| node.live && node.attached));
    }
    prop_assert!(core.validate_invariants().is_ok());
    Ok(())
}

fn apply_identity_mutation(
    core: &mut Core,
    model: &mut [IdentityNodeModel],
    mutation: &IdentityMutation,
) -> TestCaseResult {
    let index = match mutation {
        IdentityMutation::Attach(index)
        | IdentityMutation::Detach(index)
        | IdentityMutation::Remove(index)
        | IdentityMutation::Focus(index)
        | IdentityMutation::Capture(index)
        | IdentityMutation::CheckRustHandle(index)
        | IdentityMutation::CheckScriptHandle(index) => *index,
        IdentityMutation::Replace { node, .. } | IdentityMutation::Visibility { node, .. } => *node,
    };
    let state = model[index];

    match *mutation {
        IdentityMutation::Attach(_) => {
            let result = core.attach(core.root, state.id);
            prop_assert_eq!(result.is_ok(), state.live && !state.attached);
            if result.is_ok() {
                model[index].attached = true;
            }
        }
        IdentityMutation::Detach(_) => {
            let result = core.detach(state.id);
            prop_assert_eq!(result.is_ok(), state.live);
            if result.is_ok() {
                model[index].attached = false;
            }
        }
        IdentityMutation::Remove(_) => {
            let result = core.remove_subtree(state.id);
            prop_assert_eq!(result.is_ok(), state.live);
            if result.is_ok() {
                model[index].live = false;
                model[index].attached = false;
            }
        }
        IdentityMutation::Replace { focusable, .. } => {
            let result = if focusable {
                core.replace_subtree(state.id, FocusableWidget)
            } else {
                core.replace_subtree(state.id, simple_widget())
            };
            prop_assert_eq!(result.is_ok(), state.live);
            if result.is_ok() {
                model[index].focusable = focusable;
            }
        }
        IdentityMutation::Focus(_) => match core.set_focus(state.id) {
            Ok(_) => prop_assert!(state.live && state.attached),
            Err(Error::NodeNotFound(id)) => prop_assert!(!state.live && id == state.id),
            Err(Error::NodeDetached(id)) => {
                prop_assert!(state.live && !state.attached && id == state.id)
            }
            Err(error) => prop_assert!(false, "unexpected focus error: {error}"),
        },
        IdentityMutation::Capture(_) => match core.capture_mouse(state.id) {
            Ok(_) => prop_assert!(state.live && state.attached),
            Err(Error::NodeNotFound(id)) => prop_assert!(!state.live && id == state.id),
            Err(Error::NodeDetached(id)) => {
                prop_assert!(state.live && !state.attached && id == state.id)
            }
            Err(error) => prop_assert!(false, "unexpected capture error: {error}"),
        },
        IdentityMutation::Visibility { hidden, .. } => {
            let result = core.set_hidden(state.id, hidden);
            prop_assert_eq!(result.is_ok(), state.live);
            if result.is_ok() {
                model[index].hidden = hidden;
            }
        }
        IdentityMutation::CheckRustHandle(_) => {
            let context = CoreViewContext::new(core, core.root);
            let context: &dyn ViewContext = &context;
            let valid = if state.focusable {
                context.typed_id::<FocusableWidget>(state.id).is_ok()
            } else {
                context.typed_id::<TestWidget>(state.id).is_ok()
            };
            prop_assert_eq!(valid, state.live);
        }
        IdentityMutation::CheckScriptHandle(_) => {
            let valid = validate_node_handle(core, state.id).is_ok();
            prop_assert_eq!(valid, state.live);
        }
    }

    assert_identity_model(core, model)
}

proptest! {
    #[test]
    fn identity_state_machine_matches_core(actions in identity_mutation_strategy()) {
        let mut core = Core::new();
        let mut model = Vec::with_capacity(IDENTITY_NODE_COUNT);
        for _ in 0..IDENTITY_NODE_COUNT {
            model.push(IdentityNodeModel {
                id: core.create_detached(FocusableWidget)?,
                live: true,
                attached: false,
                focusable: true,
                hidden: false,
            });
        }
        assert_identity_model(&core, &model)?;

        for (index, action) in actions.iter().enumerate() {
            trace_result(
                apply_identity_mutation(&mut core, &mut model, action),
                &actions,
                index,
            )?;
        }
    }
}

#[test]
fn validate_invariants_accepts_laid_out_tree() -> Result<()> {
    let mut core = Core::new();
    let parent = core.create_detached(simple_widget())?;
    let child = core.create_detached(simple_widget())?;
    core.set_children(parent, vec![child])?;
    attach_root_child(&mut core, parent)?;
    core.update_layout(Size::new(10, 10))?;
    core.validate_invariants()
}

#[test]
fn focus_transition_reports_changes_and_rejects_invalid_targets() -> Result<()> {
    let mut core = Core::new();
    let child = core.create_detached(FocusableWidget)?;
    assert!(matches!(core.set_focus(child), Err(Error::NodeDetached(id)) if id == child));

    core.attach(core.root, child)?;
    assert_eq!(core.set_focus(child)?, ChangeOutcome::Changed);
    assert_eq!(core.set_focus(child)?, ChangeOutcome::Unchanged);
    assert_eq!(core.transition_focus(None)?, ChangeOutcome::Changed);
    assert_eq!(core.transition_focus(None)?, ChangeOutcome::Unchanged);

    core.remove_subtree(child)?;
    assert!(matches!(core.set_focus(child), Err(Error::NodeNotFound(id)) if id == child));
    core.validate_invariants()
}

#[test]
fn focus_path_queries_tolerate_a_stale_internal_id() -> Result<()> {
    let mut core = Core::new();
    let child = core.create_detached(FocusableWidget)?;
    core.attach(core.root, child)?;
    core.remove_subtree(child)?;

    core.focus = Some(child);
    assert!(!CoreViewContext::new(&core, core.root).is_on_focus_path(core.root));
    assert_eq!(core.focus_path(core.root), Path::empty());
    core.ensure_focus_valid()?;
    assert_eq!(core.focus, None);
    Ok(())
}

#[test]
fn mouse_capture_transition_reports_changes_and_rejects_invalid_targets() -> Result<()> {
    let mut core = Core::new();
    let child = core.create_detached(simple_widget())?;
    assert!(matches!(core.capture_mouse(child), Err(Error::NodeDetached(id)) if id == child));

    core.attach(core.root, child)?;
    assert_eq!(core.capture_mouse(child)?, ChangeOutcome::Changed);
    assert_eq!(core.capture_mouse(child)?, ChangeOutcome::Unchanged);
    assert_eq!(core.release_mouse(core.root)?, ChangeOutcome::Unchanged);
    assert_eq!(core.release_mouse(child)?, ChangeOutcome::Changed);
    assert_eq!(core.release_mouse(child)?, ChangeOutcome::Unchanged);

    core.remove_subtree(child)?;
    assert!(matches!(core.capture_mouse(child), Err(Error::NodeNotFound(id)) if id == child));
    core.validate_invariants()
}

#[test]
fn visibility_transition_reports_changes_and_missing_nodes() -> Result<()> {
    let mut core = Core::new();
    let node = core.create_detached(simple_widget())?;
    assert_eq!(core.set_hidden(node, true)?, ChangeOutcome::Changed);
    assert_eq!(core.set_hidden(node, true)?, ChangeOutcome::Unchanged);
    assert_eq!(core.set_hidden(node, false)?, ChangeOutcome::Changed);

    core.remove_subtree(node)?;
    assert!(matches!(
        core.set_hidden(node, true),
        Err(Error::NodeNotFound(id)) if id == node
    ));
    assert!(matches!(
        core.set_layout_override(node, LayoutOverride::new()),
        Err(Error::NodeNotFound(id)) if id == node
    ));
    Ok(())
}

#[test]
fn validate_invariants_rejects_missing_child_link() -> Result<()> {
    let mut core = Core::new();
    let parent = core.create_detached(simple_widget())?;
    let child = core.create_detached(simple_widget())?;
    core.set_children(parent, vec![child])?;
    core.nodes.remove(child);

    let error = core
        .validate_invariants()
        .expect_err("missing child should fail validation");
    assert!(matches!(error, Error::Internal(_)));
    Ok(())
}

#[test]
fn read_only_widget_access_allows_nested_reads() -> Result<()> {
    let mut core = Core::new();
    let child = core.create_detached(simple_widget())?;

    let nested = core.with_widget(
        child,
        WidgetOperation::access("outer read"),
        |_widget, core| {
            core.with_widget(
                child,
                WidgetOperation::access("inner read"),
                |_widget, _core| true,
            )
        },
    )??;

    assert!(nested);
    Ok(())
}

#[test]
fn widget_read_errors_include_operation_node_and_path() -> Result<()> {
    let mut core = Core::new();
    let child = core.create_detached(simple_widget())?;
    attach_root_child(&mut core, child)?;
    let path = core.path_of(core.root, child).to_string();

    let error = core
        .with_widget_dyn_mut(child, |_widget, core| {
            core.with_widget(
                child,
                WidgetOperation::access("test read"),
                |_widget, _core| (),
            )
        })?
        .expect_err("nested read should fail while the widget is extracted");

    assert!(
        matches!(&error, Error::NodeOperation(failure) if failure.kind == NodeOperationKind::Access
        )
    );
    assert_error_context(&error, "test read", child, &path);
    Ok(())
}

#[test]
fn widget_slot_restores_after_nested_access_error() -> Result<()> {
    let mut core = Core::new();
    let child = core.create_detached(simple_widget())?;

    core.with_widget_dyn_mut(child, |_widget, core| {
        let nested = core.with_widget_dyn_mut(child, |_widget, _core| ());
        let error = nested.expect_err("nested mutation should fail");
        assert!(matches!(&error, Error::NodeOperation(failure) if failure.kind == NodeOperationKind::Access
        ));
        assert_error_context(&error, "mutation callback", child, "<detached>");
    })?;
    core.with_widget_dyn_mut(child, |_widget, _core| ())?;

    Ok(())
}

#[test]
fn layout_refresh_errors_include_operation_node_and_path() -> Result<()> {
    let mut core = Core::new();
    let child = core.create_detached(simple_widget())?;
    attach_root_child(&mut core, child)?;
    let path = core.path_of(core.root, child).to_string();
    core.nodes[child].layout_dirty = true;

    let error = core
        .with_widget_dyn_mut(child, |_widget, core| refresh_layouts(core))?
        .expect_err("layout refresh should fail while the widget is extracted");

    assert!(
        matches!(&error, Error::NodeOperation(failure) if failure.kind == NodeOperationKind::Layout
        )
    );
    assert_error_context(&error, "layout refresh", child, &path);
    Ok(())
}

#[test]
fn widget_slot_restores_after_callback_error() -> Result<()> {
    let mut core = Core::new();
    let child = core.create_detached(simple_widget())?;

    let result = core.with_widget_dyn_mut(child, |_widget, _core| -> Result<()> {
        Err(Error::Invalid("callback failed".into()))
    })?;
    assert!(matches!(result, Err(Error::Invalid(_))));
    core.with_widget_dyn_mut(child, |_widget, _core| ())?;

    Ok(())
}

#[test]
fn widget_slot_restores_after_callback_panic() -> Result<()> {
    let mut core = Core::new();
    let child = core.create_detached(simple_widget())?;

    let result = catch_unwind(AssertUnwindSafe(|| {
        let _ignored = core.with_widget_dyn_mut(child, |_widget, _core| {
            panic!("callback panic");
        });
    }));

    assert!(result.is_err());
    core.with_widget_dyn_mut(child, |_widget, _core| ())?;
    // Completion work drains once the panicked callback has left its scope.
    let doomed = core.create_detached(simple_widget())?;
    core.remove_after_dispatch(doomed)?;
    assert!(!core.nodes.contains_key(doomed));
    Ok(())
}

#[test]
fn regression_completion_drains_after_a_dispatch_panic() -> Result<()> {
    let mut core = Core::new();
    let child = core.create_detached(simple_widget())?;
    let doomed = core.create_detached(simple_widget())?;
    let result = catch_unwind(AssertUnwindSafe(|| {
        let mut scope = core.enter_dispatch();
        scope.remove_after_dispatch(doomed).expect("queued");
        let _ignored = scope.with_widget_dyn_mut(child, |_widget, _core| {
            panic!("callback panic");
        });
    }));
    assert!(result.is_err());
    assert!(
        core.nodes.contains_key(doomed),
        "the panic discards its work"
    );
    core.remove_after_dispatch(doomed)?;
    assert!(!core.nodes.contains_key(doomed));
    Ok(())
}

#[test]
fn regression_a_panicked_tree_edit_rolls_back_and_the_next_edit_commits_alone() -> Result<()> {
    let mut core = Core::new();
    let first = core.create_detached(simple_widget())?;
    let second = core.create_detached(simple_widget())?;
    let result = catch_unwind(AssertUnwindSafe(|| {
        let _ignored: Result<()> = core.with_tree_edit("panicking edit", |core| {
            core.attach(core.root, first)?;
            panic!("edit panic");
        });
    }));
    assert!(result.is_err());
    assert!(
        !core.is_attached_to_root(first),
        "the panicked edit rolls back"
    );
    let failed: Result<()> = core.with_tree_edit("failing edit", |core| {
        core.attach(core.root, second)?;
        Err(Error::Invalid("abort edit".into()))
    });
    assert!(failed.is_err());
    assert!(!core.is_attached_to_root(second));
    assert!(
        !core.is_attached_to_root(first),
        "no edit joins the panicked one"
    );
    core.attach(core.root, second)?;
    assert!(core.is_attached_to_root(second));
    core.validate_invariants()
}

/// Widget whose unmount hook panics while its flag is set.
struct PanicUnmount {
    /// Whether the next unmount panics.
    panics: Arc<AtomicBool>,
    /// Count of unmount hooks run.
    unmounts: Arc<Mutex<usize>>,
}

impl Widget for PanicUnmount {
    fn on_unmount(&mut self, _ctx: &mut dyn Context) {
        *self.unmounts.lock().unwrap() += 1;
        if self.panics.swap(false, Ordering::Relaxed) {
            panic!("unmount panic");
        }
    }
}

#[test]
fn regression_an_unmount_panic_during_rollback_leaves_the_restored_tree() -> Result<()> {
    let mut core = Core::new();
    let panics = Arc::new(AtomicBool::new(true));
    let unmounts = Arc::new(Mutex::new(0));
    let first = core.create_detached(PanicUnmount {
        panics: Arc::new(AtomicBool::new(false)),
        unmounts: Arc::clone(&unmounts),
    })?;
    let second = core.create_detached(PanicUnmount {
        panics: Arc::clone(&panics),
        unmounts: Arc::clone(&unmounts),
    })?;
    let result = catch_unwind(AssertUnwindSafe(|| {
        let _ignored: Result<()> = core.with_tree_edit("failing edit", |core| {
            core.attach(core.root, first)?;
            core.attach(core.root, second)?;
            Err(Error::Invalid("abort edit".into()))
        });
    }));
    assert!(result.is_err());
    // The second widget's hook ran first and panicked; no hook runs twice.
    assert_eq!(*unmounts.lock().unwrap(), 1);
    assert!(!core.is_attached_to_root(first));
    assert!(!core.is_attached_to_root(second));
    core.validate_invariants()?;
    let doomed = core.create_detached(simple_widget())?;
    core.remove_after_dispatch(doomed)?;
    assert!(!core.nodes.contains_key(doomed));
    core.attach(core.root, first)?;
    assert!(core.is_attached_to_root(first));
    assert_eq!(*unmounts.lock().unwrap(), 1);
    core.validate_invariants()
}

#[test]
fn regression_an_unmount_panic_during_a_panicked_edit_does_not_abort() -> Result<()> {
    let mut core = Core::new();
    let unmounts = Arc::new(Mutex::new(0));
    let node = core.create_detached(PanicUnmount {
        panics: Arc::new(AtomicBool::new(true)),
        unmounts: Arc::clone(&unmounts),
    })?;
    let result = catch_unwind(AssertUnwindSafe(|| {
        let _ignored: Result<()> = core.with_tree_edit("panicking edit", |core| {
            core.attach(core.root, node)?;
            panic!("edit panic");
        });
    }));
    assert!(result.is_err());
    assert_eq!(*unmounts.lock().unwrap(), 1, "the rollback ran the hook");
    assert!(!core.is_attached_to_root(node), "the tree is restored");
    core.validate_invariants()?;
    core.attach(core.root, node)?;
    assert!(core.is_attached_to_root(node));
    core.validate_invariants()
}

#[test]
fn callback_cannot_remove_current_node() -> Result<()> {
    let (mut core, nodes) = callback_mutation_tree()?;
    let path = core.path_of(core.root, nodes.current).to_string();

    let error = with_callback_context(&mut core, nodes.current, |ctx| {
        ctx.remove_subtree(nodes.current)
    })?
    .expect_err("callback should not remove the current node");

    assert!(
        matches!(&error, Error::NodeOperation(failure) if failure.kind == NodeOperationKind::Access
        )
    );
    assert_error_context(&error, "remove subtree", nodes.current, &path);
    assert!(core.nodes.contains_key(nodes.current));
    core.validate_invariants()
}

#[test]
fn callback_cannot_replace_current_node() -> Result<()> {
    let (mut core, nodes) = callback_mutation_tree()?;
    let path = core.path_of(core.root, nodes.current).to_string();

    let error = with_callback_core(&mut core, nodes.current, |core| {
        core.replace_subtree(nodes.current, simple_widget())
    })?
    .expect_err("callback should not replace the current node");

    assert!(
        matches!(&error, Error::NodeOperation(failure) if failure.kind == NodeOperationKind::Access
        )
    );
    assert_error_context(&error, "replace subtree", nodes.current, &path);
    assert_eq!(
        core.nodes[nodes.current].widget_type,
        TypeId::of::<TestWidget>()
    );
    core.validate_invariants()
}

#[test]
fn callback_cannot_remove_parent_containing_current_node() -> Result<()> {
    let (mut core, nodes) = callback_mutation_tree()?;
    let path = core.path_of(core.root, nodes.current).to_string();

    let error = with_callback_context(&mut core, nodes.current, |ctx| {
        ctx.remove_subtree(nodes.parent)
    })?
    .expect_err("callback should not remove the current node's parent");

    assert!(
        matches!(&error, Error::NodeOperation(failure) if failure.kind == NodeOperationKind::Access
        )
    );
    assert_error_context(&error, "remove subtree", nodes.current, &path);
    assert!(core.nodes.contains_key(nodes.parent));
    assert!(core.nodes.contains_key(nodes.current));
    core.validate_invariants()
}

#[test]
fn callback_cannot_replace_parent_containing_current_node() -> Result<()> {
    let (mut core, nodes) = callback_mutation_tree()?;
    let path = core.path_of(core.root, nodes.current).to_string();

    let error = with_callback_core(&mut core, nodes.current, |core| {
        core.replace_subtree(nodes.parent, simple_widget())
    })?
    .expect_err("callback should not replace the current node's parent");

    assert!(
        matches!(&error, Error::NodeOperation(failure) if failure.kind == NodeOperationKind::Access
        )
    );
    assert_error_context(&error, "replace subtree", nodes.current, &path);
    assert!(core.nodes.contains_key(nodes.parent));
    assert!(core.nodes.contains_key(nodes.current));
    core.validate_invariants()
}

#[test]
fn callback_removes_sibling_immediately() -> Result<()> {
    let (mut core, nodes) = callback_mutation_tree()?;

    with_callback_context(&mut core, nodes.current, |ctx| {
        ctx.remove_subtree(nodes.sibling)
    })??;

    assert!(!core.nodes.contains_key(nodes.sibling));
    assert!(!core.nodes[nodes.parent].children.contains(&nodes.sibling));
    core.validate_invariants()
}

#[test]
fn callback_replaces_sibling_immediately() -> Result<()> {
    let (mut core, nodes) = callback_mutation_tree()?;

    with_callback_core(&mut core, nodes.current, |core| {
        core.replace_subtree(nodes.sibling, FocusableWidget)
    })??;

    assert!(core.nodes.contains_key(nodes.sibling));
    assert_eq!(
        core.nodes[nodes.sibling].widget_type,
        TypeId::of::<FocusableWidget>()
    );
    core.validate_invariants()
}

#[test]
fn callback_removing_focused_node_recovers_focus() -> Result<()> {
    let (mut core, nodes) = callback_mutation_tree()?;
    core.set_focus(nodes.focused)?;

    with_callback_context(&mut core, nodes.current, |ctx| {
        ctx.remove_subtree(nodes.focused)
    })??;

    assert!(!core.nodes.contains_key(nodes.focused));
    assert_eq!(core.focus, Some(nodes.focus_fallback));
    core.validate_invariants()
}

#[test]
fn callback_removing_mouse_capture_node_clears_capture() -> Result<()> {
    let (mut core, nodes) = callback_mutation_tree()?;
    core.capture_mouse(nodes.mouse_capture)?;

    with_callback_context(&mut core, nodes.current, |ctx| {
        ctx.remove_subtree(nodes.mouse_capture)
    })??;

    assert!(!core.nodes.contains_key(nodes.mouse_capture));
    assert!(core.mouse_capture.is_none());
    core.validate_invariants()
}

#[test]
fn set_children_detaches_from_previous_parent() -> Result<()> {
    let mut core = Core::new();
    let parent_a = wrap_node(&mut core)?;
    let parent_b = wrap_node(&mut core)?;
    let child = wrap_node(&mut core)?;

    core.set_children(parent_a, vec![child])?;
    core.set_children(parent_b, vec![child])?;

    assert!(core.nodes[parent_a].children.is_empty());
    assert_eq!(core.nodes[parent_b].children, vec![child]);
    assert_eq!(core.nodes[child].parent, Some(parent_b));
    Ok(())
}

#[test]
fn set_children_rejects_omitted_children() -> Result<()> {
    let mut core = Core::new();
    let parent = wrap_node(&mut core)?;
    let first = wrap_node(&mut core)?;
    let second = wrap_node(&mut core)?;
    core.set_children(parent, vec![first, second])?;

    let err = core
        .set_children(parent, vec![second])
        .expect_err("an omitted child is rejected");
    assert!(matches!(err, Error::Invalid(_)));
    assert!(!err.to_string().contains("NodeId"), "{err}");
    assert_eq!(core.nodes[parent].children, vec![first, second]);
    assert_eq!(core.nodes[first].parent, Some(parent));

    // Reordering and adding keep every current child.
    let third = wrap_node(&mut core)?;
    core.set_children(parent, vec![second, third, first])?;
    assert_eq!(core.nodes[parent].children, vec![second, third, first]);

    // An explicit detach takes a child out.
    core.detach(first)?;
    core.set_children(parent, vec![third, second])?;
    assert_eq!(core.nodes[parent].children, vec![third, second]);
    assert_eq!(core.nodes[first].parent, None);
    core.validate_invariants()
}

#[test]
fn set_children_rejects_cycles() -> Result<()> {
    let mut core = Core::new();
    let parent = wrap_node(&mut core)?;
    let child = wrap_node(&mut core)?;
    core.set_children(parent, vec![child])?;

    let err = core.set_children(child, vec![parent]).unwrap_err();
    assert!(matches!(err, Error::WouldCreateCycle { .. }));
    Ok(())
}

#[test]
fn set_children_rejects_duplicates() -> Result<()> {
    let mut core = Core::new();
    let parent = wrap_node(&mut core)?;
    let child = wrap_node(&mut core)?;

    let err = core
        .set_children(parent, vec![child, child])
        .expect_err("expected duplicate child error");
    assert!(matches!(
        err,
        Error::DuplicateChild {
            parent: err_parent,
            child: err_child,
        } if err_parent == parent && err_child == child
    ));
    Ok(())
}

#[test]
fn attach_rejects_cycles() -> Result<()> {
    let mut core = Core::new();
    let parent = wrap_node(&mut core)?;
    let child = wrap_node(&mut core)?;

    core.attach(parent, child)?;
    let err = core.attach(child, parent).unwrap_err();
    assert!(matches!(err, Error::WouldCreateCycle { .. }));
    Ok(())
}

#[test]
fn attach_rejects_root_as_child() -> Result<()> {
    let mut core = Core::new();
    let root = core.root;
    let parent = core.create_detached(simple_widget())?;

    assert!(matches!(
        core.attach(parent, root).unwrap_err(),
        Error::Invalid(_)
    ));
    assert!(matches!(
        core.set_children(parent, vec![root]).unwrap_err(),
        Error::Invalid(_)
    ));

    assert!(core.nodes[root].parent.is_none());
    assert!(core.validate_invariants().is_ok());
    Ok(())
}

/// Build a laid-out core whose root has two focusable children.
fn two_focusable_root_children() -> Result<(Core, NodeId, NodeId)> {
    let mut core = Core::new();
    let first = core.create_detached(FocusableWidget)?;
    let second = core.create_detached(FocusableWidget)?;
    core.set_children(core.root, vec![first, second])?;
    core.set_layout_of(core.root, Layout::fill())?;
    core.set_layout_of(first, Layout::fill())?;
    core.set_layout_of(second, Layout::fill())?;
    core.update_layout(Size::new(10, 10))?;
    Ok((core, first, second))
}

/// Build a laid-out core whose root has one focusable child for each entry of
/// `shows`, which says whether the layout gives the child an area.
fn focusable_root_children(shows: &[bool]) -> Result<(Core, Vec<NodeId>)> {
    let mut core = Core::new();
    let children = shows
        .iter()
        .map(|_| core.create_detached(FocusableWidget))
        .collect::<Result<Vec<_>>>()?;
    core.set_children(core.root, children.clone())?;
    core.set_layout_of(core.root, Layout::fill())?;
    for (child, shows) in children.iter().zip(shows) {
        let layout = Layout::fill();
        let layout = if *shows {
            layout
        } else {
            layout.fixed_height(0)
        };
        core.set_layout_of(*child, layout)?;
    }
    core.update_layout(Size::new(10, 10))?;
    Ok((core, children))
}

#[test]
fn a_focus_step_wraps_past_a_node_without_an_area() -> Result<()> {
    let (mut core, nodes) = focusable_root_children(&[false, true, true, false])?;
    let root = core.root;

    core.set_focus(nodes[1])?;
    core.focus_prev(root)?;
    assert_eq!(core.focus, Some(nodes[2]), "back from the first that shows");

    core.focus_next(root)?;
    assert_eq!(core.focus, Some(nodes[1]), "on from the last that shows");
    Ok(())
}

#[test]
fn a_focus_step_takes_a_node_without_an_area_when_none_shows() -> Result<()> {
    let (mut core, nodes) = focusable_root_children(&[false, false])?;
    let root = core.root;

    core.set_focus(nodes[0])?;
    for expected in [nodes[1], nodes[0]] {
        core.focus_next(root)?;
        assert_eq!(core.focus, Some(expected));
    }
    for expected in [nodes[1], nodes[0]] {
        core.focus_prev(root)?;
        assert_eq!(core.focus, Some(expected));
    }
    Ok(())
}

#[test]
fn a_layout_moves_focus_to_a_node_that_shows() -> Result<()> {
    let (mut core, nodes) = focusable_root_children(&[true, false, false])?;

    core.set_focus(nodes[1])?;
    core.update_layout(Size::new(10, 10))?;

    assert_eq!(core.focus, Some(nodes[0]));
    Ok(())
}

#[test]
fn a_hidden_page_passes_focus_to_the_page_shown_after_it() -> Result<()> {
    let (mut core, nodes) = focusable_root_children(&[true, true, true])?;
    core.set_hidden(nodes[2], true)?;
    core.update_layout(Size::new(10, 10))?;
    core.set_focus(nodes[1])?;

    // The page shown last has no view before the next layout.
    core.set_hidden(nodes[2], false)?;
    core.set_hidden(nodes[1], true)?;

    assert_eq!(core.focus, Some(nodes[2]));
    Ok(())
}

/// A container that takes no focus itself, and names the node that takes
/// its focus, if any.
struct Keyholder {
    target: SharedTarget,
}

impl Widget for Keyholder {
    fn focus_target(&self, _ctx: &dyn ViewContext) -> Option<NodeId> {
        self.target.get()
    }
}

/// The node that a [`Keyholder`] names, which a test changes.
type SharedTarget = Rc<Cell<Option<NodeId>>>;

/// Build a laid-out core whose root holds a container that takes no focus,
/// with two focusable children.
fn container_of_two() -> Result<(Core, NodeId, [NodeId; 2], SharedTarget)> {
    let mut core = Core::new();
    let target = Rc::new(Cell::new(None));
    let container = core.create_detached(Keyholder {
        target: Rc::clone(&target),
    })?;
    let first = core.create_detached(FocusableWidget)?;
    let second = core.create_detached(FocusableWidget)?;
    core.set_children(container, vec![first, second])?;
    core.set_children(core.root, vec![container])?;
    for node in [core.root, container, first, second] {
        core.set_layout_of(node, Layout::fill())?;
    }
    core.update_layout(Size::new(10, 10))?;
    Ok((core, container, [first, second], target))
}

#[test]
fn a_node_that_declines_the_focus_holds_it_until_the_next_layout() -> Result<()> {
    let (mut core, container, [first, _], _) = container_of_two()?;
    assert_eq!(core.set_focus(container)?, ChangeOutcome::Changed);
    assert_eq!(core.focus, Some(container));
    core.update_layout(Size::new(10, 10))?;
    assert_eq!(core.focus, Some(first));
    Ok(())
}

#[test]
fn focus_on_a_container_rests_on_the_node_it_names() -> Result<()> {
    // A container that names no target passes its focus to its first
    // focusable descendant.
    let (mut core, container, [first, second], target) = container_of_two()?;
    core.set_focus(container)?;
    core.ensure_focus_valid()?;
    assert_eq!(core.focus, Some(first));

    // A container that names a target passes its focus there.
    target.set(Some(second));
    core.set_focus(container)?;
    core.ensure_focus_valid()?;
    assert_eq!(core.focus, Some(second));

    // A target that takes no focus passes it on to its own descendants, and
    // then to the search that follows the container.
    target.set(Some(container));
    core.set_focus(container)?;
    core.ensure_focus_valid()?;
    assert_eq!(core.focus, Some(first), "a container that names itself");
    Ok(())
}

/// Open a modal over [`container_of_two`], with the focus on `prior`, and
/// return its token.
fn modal_over_container(core: &mut Core, prior: NodeId) -> Result<ModalToken> {
    let modal = core.create_detached(FocusableWidget)?;
    core.attach(core.root, modal)?;
    core.set_focus(prior)?;
    core.open_modal(ModalOptions::new(core.root, modal, modal))
}

#[test]
fn a_composite_names_the_child_that_takes_the_keys_when_a_modal_closes() -> Result<()> {
    let (mut core, container, [first, second], target) = container_of_two()?;
    let token = modal_over_container(&mut core, first)?;
    let root = core.root;
    // The composite answers for the state of the close, not of the call.
    target.set(Some(first));
    CoreContext::new(&mut core, root).focus_when_admitted(container)?;
    assert_eq!(
        CoreViewContext::new(&core, root).returning_focus(first),
        Some(container)
    );
    target.set(Some(second));
    core.close_modal_after_dispatch(token)?;
    assert_eq!(core.focus, Some(second));
    Ok(())
}

#[test]
fn a_modal_that_opens_on_a_composite_focuses_the_child_that_takes_the_keys() -> Result<()> {
    for named in [false, true] {
        let (mut core, container, [first, second], target) = container_of_two()?;
        target.set(named.then_some(second));
        core.open_modal(ModalOptions::new(core.root, container, container))?;
        assert_eq!(core.focus, Some(if named { second } else { first }));
    }

    // A modal in which nothing takes the focus still refuses to open.
    let (mut core, container, [first, second], _) = container_of_two()?;
    core.set_hidden(first, true)?;
    core.set_hidden(second, true)?;
    let focus = core.focus;
    let error = core
        .open_modal(ModalOptions::new(core.root, container, container))
        .expect_err("no node of the modal takes the focus");
    assert!(
        error.to_string().contains("the initial focus of the modal"),
        "{error}"
    );
    assert_eq!(core.focus, focus);
    Ok(())
}

#[test]
fn a_composite_passes_an_admitted_focus_on_before_the_next_layout() -> Result<()> {
    for inside in [false, true] {
        let (mut core, container, [_, second], target) = container_of_two()?;
        target.set(Some(second));
        let root = core.root;
        if inside {
            // The callback holds the composite, so it answers once it ends.
            core.with_widget_ctx(container, |_, ctx| ctx.focus_when_admitted(ctx.node_id()))??;
        } else {
            CoreContext::new(&mut core, root).focus_when_admitted(container)?;
        }
        assert_eq!(core.focus, Some(second), "inside a callback: {inside}");
    }
    Ok(())
}

#[test]
fn a_composite_that_removes_a_modal_itself_still_names_its_child() -> Result<()> {
    let (mut core, container, [first, second], target) = container_of_two()?;
    let token = modal_over_container(&mut core, first)?;
    let modal = core.focus.expect("the modal has the focus");
    target.set(Some(second));
    // The callback holds the composite, so it answers only afterwards.
    core.with_widget_ctx(container, |_, ctx| {
        ctx.focus_when_admitted(ctx.node_id())?;
        ctx.remove_subtree(modal)?;
        assert!(ctx.modal_retired(token));
        assert!(ctx.is_on_focus_path(ctx.node_id()));
        Ok::<_, Error>(())
    })??;
    assert_eq!(core.focus, Some(second));
    Ok(())
}

#[test]
fn a_host_that_hides_the_page_of_a_modal_passes_the_focus_on() -> Result<()> {
    let mut core = Core::new();
    let host = core.create_detached(simple_widget())?;
    let left = core.create_detached(simple_widget())?;
    let right = core.create_detached(simple_widget())?;
    let field = core.create_detached(FocusableWidget)?;
    let modal = core.create_detached(FocusableWidget)?;
    let other = core.create_detached(FocusableWidget)?;
    core.set_children(left, vec![field, modal])?;
    core.set_children(right, vec![other])?;
    core.set_children(host, vec![left, right])?;
    core.set_children(core.root, vec![host])?;
    core.set_hidden(right, true)?;
    core.set_focus(field)?;
    let token = core.open_modal(ModalOptions::new(left, modal, modal))?;

    // The callback holds the host, so it refuses the focus only afterwards.
    core.with_widget_ctx(host, |_, ctx| {
        ctx.set_hidden(left, true)?;
        ctx.set_hidden(right, false)?;
        assert!(ctx.modal_retired(token));
        Ok::<_, Error>(())
    })??;
    assert_eq!(core.focus, Some(other));
    Ok(())
}

#[test]
fn a_child_that_removes_a_modal_itself_takes_the_focus_of_its_composite() -> Result<()> {
    for named in [false, true] {
        let (mut core, container, [first, second], target) = container_of_two()?;
        let token = modal_over_container(&mut core, second)?;
        let modal = core.focus.expect("the modal has the focus");
        // The composite names the child, or takes its first one.
        let child = if named { second } else { first };
        target.set(named.then_some(second));
        // The callback holds the child, so it cannot say that it takes focus.
        core.with_widget_ctx(child, |_, ctx| {
            ctx.focus_when_admitted(container)?;
            ctx.remove_subtree(modal)?;
            assert!(ctx.modal_retired(token));
            Ok::<_, Error>(())
        })??;
        assert_eq!(core.focus, Some(child));
    }
    Ok(())
}

#[test]
fn a_closed_modal_asks_the_composite_that_held_the_removed_focus() -> Result<()> {
    let (mut core, container, [first, second], target) = container_of_two()?;
    let third = core.create_detached(FocusableWidget)?;
    core.attach(container, third)?;
    let token = modal_over_container(&mut core, first)?;
    core.remove_subtree(first)?;
    target.set(Some(third));
    core.close_modal_after_dispatch(token)?;
    assert_eq!(
        core.focus,
        Some(third),
        "not {second:?}, the first child left"
    );
    Ok(())
}

/// Add an overlay node from the context of `owner`, with the overlay node
/// that it adds in turn, and return both.
fn owned_overlays(core: &mut Core, owner: NodeId) -> Result<(NodeId, NodeId)> {
    let mut context = CoreContext::new(core, owner);
    let overlay: NodeId = context.add_modal(FocusableWidget)?.into();
    let mut context = CoreContext::new(core, overlay);
    let inner: NodeId = context.add_modal(FocusableWidget)?.into();
    Ok((overlay, inner))
}

#[test]
fn an_overlay_node_leaves_with_the_node_that_added_it() -> Result<()> {
    let (mut core, first, second) = two_focusable_root_children()?;
    let (overlay, inner) = owned_overlays(&mut core, first)?;
    let (kept, _) = owned_overlays(&mut core, second)?;
    assert!(core.nodes[overlay].hidden, "an overlay node starts hidden");

    core.remove_subtree(first)?;
    for node in [first, overlay, inner] {
        assert!(!core.nodes.contains_key(node), "{node:?} is gone");
    }
    assert!(
        core.nodes.contains_key(kept),
        "another owner's overlay stays"
    );

    // A replaced widget's overlays go too, since the new widget did not add
    // them.
    core.replace_subtree(second, FocusableWidget)?;
    assert!(!core.nodes.contains_key(kept));
    assert!(core.validate_invariants().is_ok());

    // The root owns nothing, since it is never removed.
    let root = core.root;
    let (by_root, _) = owned_overlays(&mut core, root)?;
    assert_eq!(core.nodes[by_root].overlay_owner, None);
    Ok(())
}

#[test]
fn remove_subtree_recovers_focus_to_next() -> Result<()> {
    let (mut core, first, second) = two_focusable_root_children()?;

    core.set_focus(first)?;
    core.remove_subtree(first)?;

    assert_eq!(core.focus, Some(second));
    Ok(())
}

#[test]
fn remove_subtree_recovers_focus_to_prev() -> Result<()> {
    let (mut core, first, second) = two_focusable_root_children()?;

    core.set_focus(second)?;
    core.remove_subtree(second)?;

    assert_eq!(core.focus, Some(first));
    Ok(())
}

#[test]
fn detach_clears_mouse_capture() -> Result<()> {
    let mut core = Core::new();
    let child = core.create_detached(FocusableWidget)?;
    core.attach(core.root, child)?;
    core.capture_mouse(child)?;

    core.detach(child)?;

    assert!(core.mouse_capture.is_none());
    assert!(core.nodes.get(child).is_some());
    assert!(core.nodes[child].parent.is_none());
    Ok(())
}

#[test]
fn remove_subtree_clears_mouse_capture() -> Result<()> {
    let mut core = Core::new();
    let child = core.create_detached(FocusableWidget)?;
    core.attach(core.root, child)?;
    core.capture_mouse(child)?;

    core.remove_subtree(child)?;

    assert!(core.mouse_capture.is_none());
    assert!(core.nodes.get(child).is_none());
    Ok(())
}

#[test]
fn keyed_children_require_unique_keys() -> Result<()> {
    let mut core = Core::new();
    let parent = wrap_node(&mut core)?;
    core.attach(core.root, parent)?;
    let (child_widget, _) = TestWidget::new(|_c| Measurement::Wrap);
    let child = core.add_child_to_slot_boxed(parent, "slot", Box::new(child_widget))?;
    let node_count = core.nodes.len();

    let (other_widget, _) = TestWidget::new(|_c| Measurement::Wrap);
    let err = core
        .add_child_to_slot_boxed(parent, "slot", Box::new(other_widget))
        .unwrap_err();

    assert!(matches!(err, Error::DuplicateSlot(_)));
    assert_eq!(core.nodes.len(), node_count);
    assert_eq!(core.child_slot(parent, "slot"), Some(child));
    Ok(())
}

#[test]
fn detach_clears_keyed_mapping() -> Result<()> {
    let mut core = Core::new();
    let parent = wrap_node(&mut core)?;
    core.attach(core.root, parent)?;
    let (child_widget, _) = TestWidget::new(|_c| Measurement::Wrap);
    let child = core.add_child_to_slot_boxed(parent, "slot", Box::new(child_widget))?;

    core.detach(child)?;

    assert!(core.child_slot(parent, "slot").is_none());
    assert!(core.nodes[child].parent.is_none());
    Ok(())
}

#[test]
fn add_child_rolls_back_on_mount_failure() -> Result<()> {
    let mut core = Core::new();
    let parent = wrap_node(&mut core)?;
    core.attach(core.root, parent)?;
    let node_count = core.nodes.len();

    let err = core
        .add_child_to_boxed(parent, Box::new(MountFailWidget))
        .unwrap_err();

    assert!(matches!(err, Error::Invalid(_)));
    assert_eq!(core.nodes.len(), node_count);
    assert!(core.nodes[parent].children.is_empty());
    Ok(())
}

#[test]
fn a_named_child_that_cannot_attach_leaves_no_node() -> Result<()> {
    let mut core = Core::new();
    let gone = core.create_detached(simple_widget())?;
    core.remove_subtree(gone)?;
    let node_count = core.nodes.len();

    let root = core.root;
    let mut ctx = CoreContext::new(&mut core, root);
    let error = ctx.add_child(gone, simple_widget().named("side").with_layer("panel"));

    assert!(matches!(error, Err(Error::NodeNotFound(node)) if node == gone));
    assert_eq!(core.nodes.len(), node_count);
    Ok(())
}

#[test]
fn set_children_fault_restores_core_state_and_unwinds_completed_mounts() -> Result<()> {
    let mut core = Core::new();
    core.set_focus(core.root)?;
    core.capture_mouse(core.root)?;
    let log = Arc::new(Mutex::new(Vec::new()));
    let mounted = core.create_detached(
        FaultWidget::new("mounted", Arc::clone(&log))
            .with_unmount(UnmountAction::TryStructuralEdit),
    )?;
    let failing = core.create_detached(
        FaultWidget::new("failing", Arc::clone(&log))
            .with_mount(MountAction::FailAfterCoreMutations),
    )?;

    let error = assert_structural_rollback(&mut core, |core| {
        core.set_children(core.root, vec![mounted, failing])
    });

    assert!(matches!(error, Error::Invalid(_)));
    assert_eq!(
        *log.lock().unwrap(),
        vec![
            HookEvent::Mount("mounted"),
            HookEvent::Mount("failing"),
            HookEvent::Unmount("mounted"),
            HookEvent::RollbackEditRejected(true),
        ]
    );
    Ok(())
}

#[test]
fn a_failed_edit_unmounts_its_completed_mounts_in_reverse_order() -> Result<()> {
    let mut core = Core::new();
    let log = Arc::new(Mutex::new(Vec::new()));
    let first = core.create_detached(FaultWidget::new("first", Arc::clone(&log)))?;
    let second = core.create_detached(FaultWidget::new("second", Arc::clone(&log)))?;
    let failing = core.create_detached(
        FaultWidget::new("failing", Arc::clone(&log))
            .with_mount(MountAction::FailAfterCoreMutations),
    )?;

    assert_structural_rollback(&mut core, |core| {
        core.set_children(core.root, vec![first, second, failing])
    });

    assert_eq!(
        *log.lock().unwrap(),
        vec![
            HookEvent::Mount("first"),
            HookEvent::Mount("second"),
            HookEvent::Mount("failing"),
            HookEvent::Unmount("second"),
            HookEvent::Unmount("first"),
        ]
    );
    Ok(())
}

#[test]
fn nested_mount_failure_joins_outer_tree_edit() -> Result<()> {
    let mut core = Core::new();
    let log = Arc::new(Mutex::new(Vec::new()));
    let parent = core.create_detached(
        FaultWidget::new("parent", Arc::clone(&log)).with_mount(MountAction::FailFromNestedEdit),
    )?;

    let error = assert_structural_rollback(&mut core, |core| core.attach(core.root, parent));

    assert!(matches!(error, Error::Invalid(_)));
    assert_eq!(*log.lock().unwrap(), vec![HookEvent::Mount("parent")]);
    Ok(())
}

#[test]
fn handled_nested_failure_restores_its_savepoint() -> Result<()> {
    let mut core = Core::new();
    let log = Arc::new(Mutex::new(Vec::new()));
    let parent = core.create_detached(
        FaultWidget::new("parent", Arc::clone(&log)).with_mount(MountAction::HandleNestedFailure),
    )?;

    core.attach(core.root, parent)?;

    assert_eq!(*log.lock().unwrap(), vec![HookEvent::Mount("parent")]);
    assert!(core.nodes[parent].children.is_empty());
    assert_eq!(core.nodes.len(), 2);
    core.validate_invariants()
}

#[test]
fn pre_remove_nested_edit_rolls_back_with_outer_failure() -> Result<()> {
    let mut core = Core::new();
    let log = Arc::new(Mutex::new(Vec::new()));
    let sibling = core.create_detached(FaultWidget::new("sibling", Arc::clone(&log)))?;
    let target = core.create_detached(
        FaultWidget::new("target", Arc::clone(&log))
            .with_pre_remove(PreRemoveAction::RemoveThenFail(sibling)),
    )?;
    core.set_children(core.root, vec![target, sibling])?;
    log.lock().unwrap().clear();

    let error = assert_structural_rollback(&mut core, |core| core.remove_subtree(target));

    assert!(matches!(error, Error::Invalid(_)));
    assert_eq!(
        *log.lock().unwrap(),
        vec![
            HookEvent::PreRemove("target"),
            HookEvent::PreRemove("sibling"),
            HookEvent::Unmount("sibling"),
        ]
    );
    Ok(())
}

#[test]
fn replacement_mount_failure_restores_old_widget_and_children() -> Result<()> {
    let mut core = Core::new();
    let log = Arc::new(Mutex::new(Vec::new()));
    let target = core.create_detached(FaultWidget::new("old", Arc::clone(&log)))?;
    let child = core.create_detached(simple_widget())?;
    core.set_children(target, vec![child])?;
    core.attach(core.root, target)?;
    log.lock().unwrap().clear();

    let error = assert_structural_rollback(&mut core, |core| {
        core.replace_subtree(
            target,
            FaultWidget::new("new", Arc::clone(&log))
                .with_mount(MountAction::FailAfterCoreMutations),
        )
    });

    assert!(matches!(error, Error::Invalid(_)));
    assert_eq!(
        *log.lock().unwrap(),
        vec![
            HookEvent::PreRemove("old"),
            HookEvent::Unmount("old"),
            HookEvent::Mount("new"),
        ]
    );
    Ok(())
}

#[test]
fn replace_subtree_runs_complete_lifecycle_in_tree_order() -> Result<()> {
    let mut core = Core::new();
    let log = Arc::new(Mutex::new(Vec::new()));
    let target = core.create_detached(FaultWidget::new("old", Arc::clone(&log)))?;
    let child = core.create_detached(FaultWidget::new("child", Arc::clone(&log)))?;
    core.set_children(target, vec![child])?;
    core.attach(core.root, target)?;
    log.lock().unwrap().clear();

    core.replace_subtree(target, FaultWidget::new("new", Arc::clone(&log)))?;

    assert!(!core.nodes.contains_key(child));
    assert!(core.nodes[target].children.is_empty());
    assert_eq!(
        *log.lock().unwrap(),
        vec![
            HookEvent::PreRemove("old"),
            HookEvent::PreRemove("child"),
            HookEvent::Unmount("child"),
            HookEvent::Unmount("old"),
            HookEvent::Mount("new"),
        ]
    );
    core.validate_invariants()
}

#[test]
fn keyed_child_add_rolls_back_key_and_node_on_mount_failure() -> Result<()> {
    let mut core = Core::new();
    let parent = core.create_detached(simple_widget())?;
    core.attach(core.root, parent)?;

    let error = assert_structural_rollback(&mut core, |core| {
        core.add_child_to_slot_boxed(parent, "fault", Box::new(MountFailWidget))?;
        Ok(())
    });

    assert!(matches!(error, Error::Invalid(_)));
    assert!(core.child_slot(parent, "fault").is_none());
    Ok(())
}

#[test]
fn pre_remove_veto_leaves_subtree_mounted() -> Result<()> {
    let mut core = Core::new();
    let log = Arc::new(Mutex::new(Vec::new()));
    let target = core.create_detached(
        FaultWidget::new("target", Arc::clone(&log)).with_pre_remove(PreRemoveAction::Fail),
    )?;
    core.attach(core.root, target)?;
    log.lock().unwrap().clear();

    let error = assert_structural_rollback(&mut core, |core| core.remove_subtree(target));

    assert!(matches!(error, Error::Invalid(_)));
    assert_eq!(*log.lock().unwrap(), vec![HookEvent::PreRemove("target")]);
    Ok(())
}

#[test]
fn successful_detach_prunes_modal_bindings_owned_by_the_subtree() -> Result<()> {
    const GROUP: FrameworkBindingGroup = FrameworkBindingGroup::new("test.modal");
    let mut core = Core::new();
    let modal = core.create_detached(FocusableWidget)?;
    core.attach(core.root, modal)?;
    core.open_modal(ModalOptions::new(core.root, modal, modal).with_groups([GROUP]))?;

    core.detach(modal)?;

    assert_eq!(core.input_map.active_framework_group(), None);
    Ok(())
}

#[test]
fn failed_removal_keeps_the_restored_owners_modal_bindings() -> Result<()> {
    const GROUP: FrameworkBindingGroup = FrameworkBindingGroup::new("test.modal");
    let mut core = Core::new();
    let log = Arc::new(Mutex::new(Vec::new()));
    let modal = core.create_detached(FocusableWidget)?;
    core.attach(core.root, modal)?;
    let child = core
        .create_detached(FaultWidget::new("child", log).with_pre_remove(PreRemoveAction::Fail))?;
    core.set_children(modal, vec![child])?;
    let group = GROUP;
    core.open_modal(ModalOptions::new(core.root, modal, modal).with_groups([GROUP]))?;

    assert!(core.remove_subtree(modal).is_err());

    assert_eq!(core.input_map.active_framework_group(), Some(group));
    Ok(())
}

#[test]
fn successful_widget_replacement_retires_the_old_owners_modal_bindings() -> Result<()> {
    const GROUP: FrameworkBindingGroup = FrameworkBindingGroup::new("test.modal");
    let mut core = Core::new();
    let modal = core.create_detached(FocusableWidget)?;
    core.attach(core.root, modal)?;
    core.open_modal(ModalOptions::new(core.root, modal, modal).with_groups([GROUP]))?;

    core.replace_subtree(modal, FocusableWidget)?;

    assert_eq!(core.input_map.active_framework_group(), None);
    Ok(())
}

#[test]
fn failed_widget_replacement_keeps_the_old_owners_modal_bindings() -> Result<()> {
    const GROUP: FrameworkBindingGroup = FrameworkBindingGroup::new("test.modal");
    let mut core = Core::new();
    let modal = core.create_detached(FocusableWidget)?;
    core.attach(core.root, modal)?;
    let group = GROUP;
    core.open_modal(ModalOptions::new(core.root, modal, modal).with_groups([GROUP]))?;

    assert!(core.replace_subtree(modal, MountFailWidget).is_err());

    assert_eq!(core.input_map.active_framework_group(), Some(group));
    Ok(())
}

#[test]
fn focus_next_and_prev_keep_focus_in_a_subtree_with_no_focusable_node() -> Result<()> {
    let mut core = Core::new();
    let focused = core.create_detached(FocusableWidget)?;
    let empty = core.create_detached(simple_widget())?;
    core.set_children(core.root, vec![focused, empty])?;
    core.set_focus(focused)?;
    assert_eq!(core.focus_next(empty)?, ChangeOutcome::Unchanged);
    assert_eq!(core.focus, Some(focused));
    assert_eq!(core.focus_prev(empty)?, ChangeOutcome::Unchanged);
    assert_eq!(core.focus, Some(focused));
    Ok(())
}

#[test]
fn focus_recovery_excludes_hidden_ancestor_subtrees() -> Result<()> {
    for laid_out in [false, true] {
        let mut core = Core::new();
        let parent = core.create_detached(simple_widget())?;
        let child = core.create_detached(FocusableWidget)?;
        let sibling = core.create_detached(FocusableWidget)?;
        core.set_children(parent, vec![child])?;
        core.set_children(core.root, vec![parent, sibling])?;
        for id in [core.root, parent, child, sibling] {
            core.set_layout_of(id, Layout::fill())?;
        }
        if laid_out {
            core.update_layout(Size::new(20, 10))?;
        }
        core.set_focus(child)?;
        core.set_hidden(parent, true)?;
        assert_eq!(core.focus, Some(sibling));
        assert!(!core.focusable_leaves(core.root).contains(&child));
        core.focus_next(core.root)?;
        assert_eq!(core.focus, Some(sibling));
        core.set_hidden(sibling, true)?;
        assert_eq!(core.focus, None);
        core.set_hidden(parent, false)?;
        core.set_layout_of(parent, Layout::fill())?;
        core.focus_first(core.root)?;
        assert_eq!(core.focus, Some(child));
    }
    Ok(())
}

#[test]
fn focus_on_a_node_awaiting_layout_survives_structural_edits() -> Result<()> {
    let mut core = Core::new();
    let focused = core.create_detached(FocusableWidget)?;
    core.attach(core.root, focused)?;
    core.set_focus(focused)?;

    // Neither node has a view until layout runs.
    let other = core.create_detached(FocusableWidget)?;
    core.attach(core.root, other)?;
    assert_eq!(core.focus, Some(focused));

    for id in [core.root, focused, other] {
        core.set_layout_of(id, Layout::fill())?;
    }
    core.update_layout(Size::new(10, 10))?;
    assert_eq!(core.focus, Some(focused));
    Ok(())
}

#[test]
fn focused_widget_survives_unrelated_visibility_change_during_its_callback() -> Result<()> {
    let mut core = Core::new();
    let focused = core.create_detached(FocusableWidget)?;
    let sibling = core.create_detached(FocusableWidget)?;
    core.set_children(core.root, vec![focused, sibling])?;
    core.set_focus(focused)?;

    core.with_widget_dyn_mut(focused, |_widget, core| core.set_hidden(sibling, true))??;

    assert_eq!(core.focus, Some(focused));
    Ok(())
}

#[test]
fn focused_child_survives_nested_parent_callback_visibility_change() -> Result<()> {
    let mut core = Core::new();
    let parent = core.create_detached(simple_widget())?;
    let focused = core.create_detached(FocusableWidget)?;
    let sibling = core.create_detached(FocusableWidget)?;
    core.set_children(parent, vec![focused])?;
    core.set_children(core.root, vec![parent, sibling])?;
    core.set_focus(focused)?;

    core.with_widget_dyn_mut(focused, |_widget, core| {
        core.with_widget_dyn_mut(parent, |_widget, core| core.set_hidden(sibling, true))?
    })??;

    assert_eq!(core.focus, Some(focused));
    Ok(())
}

/// Build a focusable parent whose focused, focusable child sits under the
/// root beside nothing else that takes focus.
fn focused_child_of_focusable_parent() -> Result<(Core, NodeId, NodeId)> {
    let mut core = Core::new();
    let parent = core.create_detached(FocusableWidget)?;
    let child = core.create_detached(FocusableWidget)?;
    core.set_children(parent, vec![child])?;
    core.set_children(core.root, vec![parent])?;
    core.set_focus(child)?;
    Ok((core, parent, child))
}

#[test]
fn edits_inside_a_callback_recover_focus_to_the_callback_widget() -> Result<()> {
    for remove in [false, true] {
        let (mut core, parent, child) = focused_child_of_focusable_parent()?;

        // The parent's callback holds its cell, so a repair during the call
        // could not consider the parent. Focus clears, and the repair waits.
        core.with_widget_dyn_mut(parent, |_widget, core| {
            if remove {
                core.remove_subtree(child)?;
            } else {
                core.detach(child)?;
            }
            assert_eq!(core.focus, None);
            core.debug_assert_tree_invariants();
            Ok::<_, Error>(())
        })??;

        assert_eq!(core.focus, Some(parent));
        core.validate_invariants()?;
    }
    Ok(())
}

#[test]
fn hiding_focus_inside_a_callback_repairs_once_the_cell_returns() -> Result<()> {
    let (mut core, parent, child) = focused_child_of_focusable_parent()?;

    core.with_widget_dyn_mut(parent, |_widget, core| {
        core.with_widget_dyn_mut(child, |_widget, core| core.set_hidden(child, true))??;
        // The outer callback still holds the parent's cell.
        assert_eq!(core.focus, Some(child));
        Ok::<_, Error>(())
    })??;

    assert_eq!(core.focus, Some(parent));
    Ok(())
}

#[test]
fn focus_set_inside_a_callback_overrides_the_deferred_repair() -> Result<()> {
    let (mut core, parent, child) = focused_child_of_focusable_parent()?;
    let other = core.create_detached(FocusableWidget)?;
    core.attach(core.root, other)?;

    core.with_widget_dyn_mut(parent, |_widget, core| {
        core.detach(child)?;
        core.set_focus(other).map(drop)
    })??;

    assert_eq!(core.focus, Some(other));
    Ok(())
}

#[test]
fn detach_recovers_focus_like_removal() -> Result<()> {
    for remove in [false, true] {
        let mut core = Core::new();
        let nodes = (0..3)
            .map(|_| core.create_detached(FocusableWidget))
            .collect::<Result<Vec<_>>>()?;
        core.set_children(core.root, nodes.clone())?;
        core.set_focus(nodes[1])?;

        // Both edits prefer the next candidate after the subtree, not the
        // first focusable node in the tree.
        if remove {
            core.remove_subtree(nodes[1])?;
        } else {
            core.detach(nodes[1])?;
        }
        assert_eq!(core.focus, Some(nodes[2]));

        core.set_focus(nodes[2])?;
        if remove {
            core.remove_subtree(nodes[2])?;
        } else {
            core.detach(nodes[2])?;
        }
        assert_eq!(core.focus, Some(nodes[0]));
    }
    Ok(())
}

#[test]
fn attachment_refresh_changes_only_the_moved_subtree() -> Result<()> {
    let mut core = Core::new();
    let stay = core.create_detached(simple_widget())?;
    let moved = core.create_detached(simple_widget())?;
    let moved_child = core.create_detached(simple_widget())?;
    core.attach(moved, moved_child)?;
    core.attach(core.root, stay)?;
    let stay_generation = core.nodes[stay].attachment;
    assert!(stay_generation.is_some());
    assert_eq!(core.nodes[moved_child].attachment, None);

    core.attach(core.root, moved)?;
    assert!(core.nodes[moved].attachment.is_some());
    assert!(core.nodes[moved_child].attachment.is_some());
    core.detach(moved)?;
    assert_eq!(core.nodes[moved].attachment, None);
    assert_eq!(core.nodes[moved_child].attachment, None);
    assert_eq!(core.nodes[stay].attachment, stay_generation);
    core.validate_invariants()
}

#[test]
fn hidden_or_refusing_focused_widget_still_recovers_during_callbacks() -> Result<()> {
    let mut core = Core::new();
    let accepts = Arc::new(AtomicBool::new(true));
    let focused = core.create_detached(DynamicFocusWidget {
        accepts: Arc::clone(&accepts),
    })?;
    let sibling = core.create_detached(FocusableWidget)?;
    core.set_children(core.root, vec![focused, sibling])?;
    core.set_focus(focused)?;

    core.with_widget_dyn_mut(focused, |_widget, core| core.set_hidden(focused, true))??;
    assert_eq!(core.focus, Some(sibling));

    core.set_hidden(focused, false)?;
    core.set_focus(focused)?;
    core.with_widget_dyn_mut(focused, |_widget, core| {
        accepts.store(false, Ordering::Relaxed);
        core.set_hidden(sibling, true)
    })??;
    assert_eq!(core.focus, Some(focused));

    core.repair_focus_and_capture(None)?;
    assert_eq!(core.focus, None);
    Ok(())
}

/// Composite widget that builds a child when it mounts, holding it in a
/// `Mount`.
struct Composite {
    /// Count of mounts, kept in the pending value; and the child built.
    parts: Mount<Rc<Cell<usize>>, NodeId>,
    /// The child of the latest mount.
    child: Rc<Cell<Option<NodeId>>>,
}

impl Widget for Composite {
    fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
        let child = &self.child;
        self.parts.mount(|mounts| {
            mounts.set(mounts.get() + 1);
            let id = NodeId::from(ctx.add_child(ctx.node_id(), simple_widget())?);
            child.set(Some(id));
            Ok(id)
        })
    }

    fn on_unmount(&mut self, _ctx: &mut dyn Context) {
        self.parts.unmount();
    }
}

#[test]
fn a_retained_composite_mounts_again_after_a_sibling_fails_its_edit() -> Result<()> {
    let mut core = Core::new();
    let mounts = Rc::new(Cell::new(0));
    let child = Rc::new(Cell::new(None));
    let composite = core.create_detached(Composite {
        parts: Mount::new(Rc::clone(&mounts)),
        child: Rc::clone(&child),
    })?;
    let failing = core.create_detached(MountFailWidget)?;
    let failed: Result<()> = core.with_tree_edit("attach both", |core| {
        core.attach(core.root, composite)?;
        core.attach(core.root, failing)
    });
    assert!(failed.is_err(), "the sibling's mount fails the edit");
    assert_eq!(mounts.get(), 1);
    assert!(!core.is_attached_to_root(composite));
    assert!(
        core.nodes[composite].children.is_empty(),
        "the edit's child is gone"
    );

    core.attach(core.root, composite)?;
    assert_eq!(
        mounts.get(),
        2,
        "the composite mounts again from its pending value"
    );
    let rebuilt = child.get().expect("the mount built a child");
    assert_eq!(core.nodes[composite].children, vec![rebuilt]);
    assert!(core.is_attached_to_root(rebuilt));
    core.validate_invariants()
}

/// Return the effects of `node` as pairs of a key and the identity of its
/// effect, in the order in which they apply.
fn effects_of(core: &Core, node: NodeId) -> Vec<(&'static str, *const ())> {
    core.nodes[node]
        .effects
        .iter()
        .map(|(key, effect)| (*key, Arc::as_ptr(effect).cast()))
        .collect()
}

#[test]
fn each_key_owns_one_effect_and_keeps_its_place() -> Result<()> {
    fn id(effect: &Effect) -> *const () {
        Arc::as_ptr(effect).cast()
    }

    let (mut core, first, second) = two_focusable_root_children()?;
    let [shade, dim, dimmer] = [0.8, 0.5, 0.2].map(effects::brightness);
    core.set_effect(first, "shade", Some(Arc::clone(&shade)))?;
    core.set_effect(first, "dim", Some(Arc::clone(&dim)))?;
    assert_eq!(
        effects_of(&core, first),
        [("shade", id(&shade)), ("dim", id(&dim))]
    );
    assert!(effects_of(&core, second).is_empty());

    // A replacement takes the place of the effect that it replaces.
    core.set_effect(first, "shade", Some(Arc::clone(&dimmer)))?;
    assert_eq!(
        effects_of(&core, first),
        [("shade", id(&dimmer)), ("dim", id(&dim))]
    );

    // One owner removes its effect and leaves the other. A key set again
    // goes last.
    core.set_effect(first, "shade", None)?;
    assert_eq!(effects_of(&core, first), [("dim", id(&dim))]);
    core.set_effect(first, "shade", Some(Arc::clone(&shade)))?;
    assert_eq!(
        effects_of(&core, first),
        [("dim", id(&dim)), ("shade", id(&shade))]
    );

    // A hidden or detached node keeps its effects, and takes new ones.
    core.set_hidden(first, true)?;
    core.detach(first)?;
    core.set_effect(first, "dim", None)?;
    assert_eq!(effects_of(&core, first), [("shade", id(&shade))]);

    core.remove_subtree(first)?;
    for effect in [Some(dim), None] {
        assert!(matches!(
            core.set_effect(first, "dim", effect),
            Err(Error::NodeNotFound(node)) if node == first
        ));
    }
    Ok(())
}

#[test]
fn a_failed_edit_restores_the_effects() -> Result<()> {
    let (mut core, first, _) = two_focusable_root_children()?;
    core.set_effect(first, "shade", Some(effects::brightness(0.8)))?;
    core.set_effect(first, "dim", Some(effects::brightness(0.5)))?;
    let before = effects_of(&core, first);
    let failed: Result<()> = core.with_tree_edit("abandoned effects", |core| {
        core.set_effect(first, "shade", None)?;
        core.set_effect(first, "dim", Some(effects::invert_rgb()))?;
        core.set_effect(first, "bold", Some(effects::bold()))?;
        Err(Error::Invalid("abandoned".into()))
    });
    assert!(failed.is_err());
    assert_eq!(effects_of(&core, first), before);
    Ok(())
}
