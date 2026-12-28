//! Tests for the Luau scripting host.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};

use proptest::{
    prelude::*,
    test_runner::{TestCaseError, TestCaseResult},
};
use ruau::vm::{
    ContainerShape, HostArgCursor, MarshaledPair, MultiValue, OwnedValue, ScopedValue,
    TableSnapshot, ValueSnapshot,
};
use tokio::runtime::Builder;

use super::{base_api::read_node_id, bridge::REENTRANT_CANOPY, *};
use crate::{
    CanopyBuilder, ViewContext, Widget,
    core::{
        canopy::EvalRequest, id::testing_node_id, inputmap::IntentCatalog,
        testing::model::trace_result,
    },
    derive_commands,
    error::Result,
    geom::Size,
    input::Event,
    render::MotionSettings,
    runtime::TurnInput,
    testing::ttree::{get_state, run_ttree},
};

#[derive(Clone, Debug)]
enum ClosureOperation {
    Bind(u8),
    Unbind(u8),
    Rebind { from: u8, to: u8, keep: bool },
    ClearBindings,
    OnStart,
    InvalidKey,
    InvalidPath,
    ExhaustClosureIdentifier,
    ExhaustBindingIdentifier,
}

#[derive(Debug)]
struct ClosureModel {
    /// The callback of each bound key. Keys share one after a move that keeps
    /// the old key.
    bound_keys: BTreeMap<char, usize>,
    next_callback: usize,
    on_start_hooks: usize,
}

impl ClosureModel {
    fn new() -> Self {
        Self {
            bound_keys: BTreeMap::new(),
            next_callback: 0,
            on_start_hooks: 0,
        }
    }
}

fn closure_operation_strategy() -> impl Strategy<Value = Vec<ClosureOperation>> {
    prop::collection::vec(
        prop_oneof![
            (0_u8..3).prop_map(ClosureOperation::Bind),
            (0_u8..3).prop_map(ClosureOperation::Unbind),
            (0_u8..3, 0_u8..3, any::<bool>())
                .prop_map(|(from, to, keep)| ClosureOperation::Rebind { from, to, keep }),
            Just(ClosureOperation::ClearBindings),
            Just(ClosureOperation::OnStart),
            Just(ClosureOperation::InvalidKey),
            Just(ClosureOperation::InvalidPath),
            Just(ClosureOperation::ExhaustClosureIdentifier),
            Just(ClosureOperation::ExhaustBindingIdentifier),
        ],
        1..30,
    )
}

fn closure_key(index: u8) -> char {
    ['a', 'b', 'c'][usize::from(index) % 3]
}

fn execute_registry_script(canopy: &mut Canopy, host: &LuauHost, source: &str) -> Result<()> {
    let script = host.compile(source)?;
    host.execute(canopy, canopy.core.root, script).map(|_| ())
}

fn assert_closure_model(canopy: &Canopy, host: &LuauHost, model: &ClosureModel) -> TestCaseResult {
    let state = host.state.borrow();
    prop_assert_eq!(state.on_start_hooks.len(), model.on_start_hooks);
    prop_assert_eq!(
        state.closures.functions.len(),
        model.bound_keys.values().collect::<BTreeSet<_>>().len() + model.on_start_hooks
    );
    prop_assert_eq!(
        canopy.core.input_map.bindings().len(),
        model.bound_keys.len()
    );
    Ok(())
}

fn apply_closure_operation(
    canopy: &mut Canopy,
    host: &LuauHost,
    model: &mut ClosureModel,
    operation: &ClosureOperation,
) -> TestCaseResult {
    match *operation {
        ClosureOperation::Bind(index) => {
            let key = closure_key(index);
            let result = execute_registry_script(
                canopy,
                host,
                &format!(
                    r#"canopy.bind({{ key = "{key}", description = "Test binding", action = function() end }})"#
                ),
            );
            prop_assert!(result.is_ok(), "{result:?}");
            model.bound_keys.insert(key, model.next_callback);
            model.next_callback += 1;
        }
        ClosureOperation::Unbind(index) => {
            let key = closure_key(index);
            let result =
                execute_registry_script(canopy, host, &format!(r#"canopy.unbind_key("{key}")"#));
            prop_assert!(result.is_ok(), "{result:?}");
            model.bound_keys.remove(&key);
        }
        ClosureOperation::Rebind { from, to, keep } => {
            let (from, to) = (closure_key(from), closure_key(to));
            let keys = if keep {
                format!(r#"{{ "{from}", "{to}" }}"#)
            } else {
                format!(r#""{to}""#)
            };
            let result = execute_registry_script(
                canopy,
                host,
                &format!(r#"canopy.rebind("{from}", {keys})"#),
            );
            let callback = model.bound_keys.get(&from).copied();
            // A key moves onto itself, but not twice.
            let free = if from == to {
                !keep
            } else {
                !model.bound_keys.contains_key(&to)
            };
            prop_assert_eq!(result.is_ok(), callback.is_some() && free, "{:?}", result);
            if let Some(callback) = callback.filter(|_| free) {
                if !keep {
                    model.bound_keys.remove(&from);
                }
                model.bound_keys.insert(to, callback);
            }
        }
        ClosureOperation::ClearBindings => {
            let result = execute_registry_script(canopy, host, "canopy.clear_bindings()");
            prop_assert!(result.is_ok(), "{result:?}");
            model.bound_keys.clear();
        }
        ClosureOperation::OnStart => {
            let result = execute_registry_script(canopy, host, "canopy.on_start(function() end)");
            prop_assert!(result.is_ok(), "{result:?}");
            model.on_start_hooks += 1;
        }
        ClosureOperation::InvalidKey => {
            let result = execute_registry_script(
                canopy,
                host,
                r#"canopy.bind({ key = "Ctrl+", description = "Invalid key", action = function() end })"#,
            );
            prop_assert!(result.is_err());
        }
        ClosureOperation::InvalidPath => {
            let result = execute_registry_script(
                canopy,
                host,
                r#"canopy.bind({ key = "a", path = "invalid-name", description = "Invalid path", action = function() end })"#,
            );
            prop_assert!(result.is_err());
        }
        ClosureOperation::ExhaustClosureIdentifier => {
            let previous = host.state.borrow().closures.next_function_id;
            host.state.borrow_mut().closures.next_function_id = u64::MAX;
            let result = execute_registry_script(canopy, host, "canopy.on_start(function() end)");
            prop_assert!(result.is_err());
            host.state.borrow_mut().closures.next_function_id = previous;
        }
        ClosureOperation::ExhaustBindingIdentifier => {
            let previous = canopy.core.input_map.replace_next_id(u64::MAX);
            let result = execute_registry_script(
                canopy,
                host,
                r#"canopy.bind({ key = "z", description = "Test binding", action = function() end })"#,
            );
            prop_assert!(result.is_err());
            canopy.core.input_map.replace_next_id(previous);
        }
    }
    assert_closure_model(canopy, host, model)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn script_closure_registry_matches_model(operations in closure_operation_strategy()) {
        let mut canopy = CanopyBuilder::new()
            .build()
            .map_err(|error| TestCaseError::fail(error.to_string()))?;
        let host = canopy.script.host.clone();
        let mut model = ClosureModel::new();
        for (index, operation) in operations.iter().enumerate() {
            trace_result(
                apply_closure_operation(&mut canopy, &host, &mut model, operation),
                &operations,
                index,
            )?;
        }
    }
}

#[test]
fn script_check_severity_serializes_to_stable_strings() {
    assert_eq!(
        serde_json::to_value(ScriptCheckSeverity::Error).unwrap(),
        serde_json::json!("error"),
    );
    assert_eq!(
        serde_json::to_value(ScriptCheckSeverity::Warning).unwrap(),
        serde_json::json!("warning"),
    );
}

#[test]
fn reentrant_canopy_guard_restores_nested_stack() -> Result<()> {
    REENTRANT_CANOPY.with(|stack| assert!(stack.borrow().is_empty()));
    let mut outer = CanopyBuilder::new().build()?;
    let mut inner = CanopyBuilder::new().build()?;

    {
        let _outer_guard = ReentrantCanopyGuard::push(&mut outer);
        with_reentrant_canopy(|canopy| {
            canopy.script.context_stack.push(canopy.root_id());
            Ok(())
        })
        .expect("outer guard installed")?;

        {
            let _inner_guard = ReentrantCanopyGuard::push(&mut inner);
            with_reentrant_canopy(|canopy| {
                canopy.script.context_stack.push(canopy.root_id());
                Ok(())
            })
            .expect("inner guard installed")?;
        }

        with_reentrant_canopy(|canopy| {
            canopy.script.context_stack.push(canopy.root_id());
            Ok(())
        })
        .expect("outer guard restored")?;
    }

    assert_eq!(outer.script.context_stack.len(), 2);
    assert_eq!(inner.script.context_stack.len(), 1);
    assert!(with_reentrant_canopy(|_| Ok(())).is_none());
    Ok(())
}

/// Build one marshaled table pair for value-policy tests.
fn pair(key: ValueSnapshot, value: ValueSnapshot) -> MarshaledPair {
    MarshaledPair { key, value }
}

#[test]
fn marshaled_scalar_policy_is_explicit() {
    assert_eq!(
        marshaled_to_arg_value(&ValueSnapshot::Nil),
        Ok(ArgValue::Null)
    );
    assert_eq!(
        marshaled_to_arg_value(&ValueSnapshot::Boolean(true)),
        Ok(ArgValue::Bool(true))
    );
    assert_eq!(
        marshaled_to_arg_value(&ValueSnapshot::Number(7.0)),
        Ok(ArgValue::Int(7))
    );
    assert_eq!(
        marshaled_to_arg_value(&ValueSnapshot::Number(7.5)),
        Ok(ArgValue::Float(7.5))
    );
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            marshaled_to_arg_value(&ValueSnapshot::Number(value)),
            Err("result: non-finite numbers are not supported".to_string())
        );
    }
    assert_eq!(
        marshaled_to_arg_value(&ValueSnapshot::String(vec![0xff])),
        Err(
            "result: invalid UTF-8 string: invalid utf-8 sequence of 1 bytes from index 0"
                .to_string()
        )
    );
}

#[test]
fn marshaled_table_policy_uses_shared_layouts_and_paths() {
    assert_eq!(
        marshaled_to_arg_value(&ValueSnapshot::Table(Default::default())),
        Ok(ArgValue::Map(BTreeMap::new()))
    );
    assert_eq!(
        marshaled_to_arg_value(&ValueSnapshot::Table(TableSnapshot {
            shape: ContainerShape::Array,
            pairs: Vec::new(),
        })),
        Ok(ArgValue::Array(Vec::new()))
    );
    assert_eq!(
        marshaled_to_arg_value(&ValueSnapshot::Table(TableSnapshot {
            shape: ContainerShape::Array,
            pairs: vec![pair(
                ValueSnapshot::String(b"a".to_vec()),
                ValueSnapshot::Boolean(true)
            )],
        })),
        Err("result: the table keys conflict with its array or object shape".to_string())
    );
    assert_eq!(
        marshaled_to_arg_value(&ValueSnapshot::Table(
            vec![
                pair(
                    ValueSnapshot::Number(2.0),
                    ValueSnapshot::String(b"b".to_vec())
                ),
                pair(
                    ValueSnapshot::Number(1.0),
                    ValueSnapshot::String(b"a".to_vec())
                ),
            ]
            .into()
        )),
        Ok(ArgValue::Array(vec![
            ArgValue::String("a".to_string()),
            ArgValue::String("b".to_string()),
        ]))
    );

    let external_node = ValueSnapshot::Table(
        vec![
            pair(
                ValueSnapshot::String(b"type".to_vec()),
                ValueSnapshot::String(b"NodeId".to_vec()),
            ),
            pair(
                ValueSnapshot::String(b"token".to_vec()),
                ValueSnapshot::String(b"node-1".to_vec()),
            ),
        ]
        .into(),
    );
    assert!(matches!(
        marshaled_to_arg_value(&external_node),
        Ok(ArgValue::Map(_))
    ));

    let nested = ValueSnapshot::Table(
        vec![pair(
            ValueSnapshot::String(b"actions".to_vec()),
            ValueSnapshot::Table(
                vec![pair(
                    ValueSnapshot::Number(1.0),
                    ValueSnapshot::Table(
                        vec![pair(
                            ValueSnapshot::String(b"target".to_vec()),
                            ValueSnapshot::Opaque("userdata"),
                        )]
                        .into(),
                    ),
                )]
                .into(),
            ),
        )]
        .into(),
    );
    assert_eq!(
        marshaled_to_arg_value(&nested),
        Err("result.actions[1].target: unsupported script value type: userdata".to_string())
    );

    let invalid = [
        (
            ValueSnapshot::Table(
                vec![
                    pair(ValueSnapshot::Number(1.0), ValueSnapshot::Nil),
                    pair(ValueSnapshot::Number(3.0), ValueSnapshot::Nil),
                ]
                .into(),
            ),
            "result: sparse table missing index 2",
        ),
        (
            ValueSnapshot::Table(
                vec![
                    pair(ValueSnapshot::Number(1.0), ValueSnapshot::Nil),
                    pair(ValueSnapshot::String(b"name".to_vec()), ValueSnapshot::Nil),
                ]
                .into(),
            ),
            "result: mixed integer and string table keys are not supported",
        ),
        (
            ValueSnapshot::Table(
                vec![pair(ValueSnapshot::Boolean(true), ValueSnapshot::Nil)].into(),
            ),
            "result: unsupported table key type: boolean",
        ),
    ];
    for (value, expected) in invalid {
        assert_eq!(marshaled_to_arg_value(&value), Err(expected.to_string()));
    }
}

#[test]
fn live_and_marshaled_value_policy_agree_without_erasing_node_identity() {
    let surface = Surface::builder()
        .module(
            build_base_module(&mut TypeNames::new(), &IntentCatalog::default())
                .expect("base module builds"),
        )
        .build()
        .expect("surface builds");
    let mut vm = surface
        .vm_builder(&VmConfig::untrusted(
            Ambient::deterministic(0),
            Limits::unlimited(),
        ))
        .build()
        .expect("VM builds");
    vm.step(|scope| {
        let exact = 1_u64 << 53;
        assert!(matches!(
            arg_value_to_scoped(scope, &ArgValue::UInt(exact))?,
            ScopedValue::Number(value) if value == 9_007_199_254_740_992.0
        ));
        for rounded in [
            ArgValue::UInt(exact + 1),
            ArgValue::Int(-(1 << 53) - 1),
            ArgValue::UInt(u64::MAX),
        ] {
            assert!(arg_value_to_scoped(scope, &rounded).is_err(), "{rounded:?}");
        }

        let ordinary = scope.create_table()?;
        ordinary.set_index(scope, 2, "two")?;
        ordinary.set_index(scope, 1, true)?;
        let live = scoped_to_arg_value(scope, ScopedValue::Table(ordinary))
            .expect("ordinary live value converts");
        let marshaled = scope.marshal(ScopedValue::Table(ordinary))?;
        let owned = marshaled_to_arg_value(&marshaled).expect("ordinary marshaled value converts");
        assert_eq!(live, owned);

        let node_id = testing_node_id();
        let nested_node = scope.create_table()?;
        nested_node.set(scope, "target", scope.create_userdata(node_id)?)?;
        assert_eq!(
            scoped_to_arg_value(scope, ScopedValue::Table(nested_node)),
            Ok(ArgValue::Map(BTreeMap::from([(
                "target".to_string(),
                ArgValue::Node(node_id),
            )])))
        );

        let sparse = scope.create_table()?;
        sparse.set_index(scope, 1, true)?;
        sparse.set_index(scope, 3, true)?;
        assert_eq!(
            scoped_to_arg_value(scope, ScopedValue::Table(sparse)),
            Err("value: sparse table missing index 2".to_string())
        );

        let mixed = scope.create_table()?;
        mixed.set_index(scope, 1, true)?;
        mixed.set(scope, "name", "mixed")?;
        assert_eq!(
            scoped_to_arg_value(scope, ScopedValue::Table(mixed)),
            Err("value: mixed integer and string table keys are not supported".to_string())
        );
        assert_eq!(
            scoped_to_arg_value(scope, ScopedValue::Number(f64::INFINITY)),
            Err("value: non-finite numbers are not supported".to_string())
        );
        let invalid_utf8 = scope.create_string([0xff])?;
        assert!(
            scoped_to_arg_value(scope, ScopedValue::String(invalid_utf8))
                .is_err_and(|error| error.starts_with("value: invalid UTF-8 string:"))
        );
        Ok(())
    })
    .expect("live conversion scope succeeds");
}

/// Strip a conversion error's root path label so scoped ("value") and
/// marshaled ("result") error text can be compared for agreement.
fn strip_error_root(message: String, root: &str) -> String {
    match message.strip_prefix(root) {
        Some(rest) => format!("<root>{rest}"),
        None => message,
    }
}

#[test]
fn scoped_and_marshaled_value_policy_agree_on_layouts_and_errors() {
    let surface = Surface::builder()
        .module(
            build_base_module(&mut TypeNames::new(), &IntentCatalog::default())
                .expect("base module builds"),
        )
        .build()
        .expect("surface builds");
    let mut vm = surface
        .vm_builder(&VmConfig::untrusted(
            Ambient::deterministic(0),
            Limits::unlimited(),
        ))
        .build()
        .expect("VM builds");
    vm.step(|scope| {
        // Dense array: both paths assemble the same sequence.
        let dense = scope.create_table()?;
        dense.set_index(scope, 1, "a")?;
        dense.set_index(scope, 2, "b")?;
        let dense_marshaled = scope.marshal(ScopedValue::Table(dense))?;
        assert_eq!(
            scoped_to_arg_value(scope, ScopedValue::Table(dense)),
            marshaled_to_arg_value(&dense_marshaled),
        );

        // String map: both paths assemble the same map.
        let map = scope.create_table()?;
        map.set(scope, "x", 1)?;
        map.set(scope, "y", 2)?;
        let map_marshaled = scope.marshal(ScopedValue::Table(map))?;
        assert_eq!(
            scoped_to_arg_value(scope, ScopedValue::Table(map)),
            marshaled_to_arg_value(&map_marshaled),
        );

        // Sparse array: both paths reject with the same reason.
        let sparse = scope.create_table()?;
        sparse.set_index(scope, 1, true)?;
        sparse.set_index(scope, 3, true)?;
        let sparse_marshaled = scope.marshal(ScopedValue::Table(sparse))?;
        let scoped_error = scoped_to_arg_value(scope, ScopedValue::Table(sparse))
            .map_err(|error| strip_error_root(error, "value"));
        let marshaled_error = marshaled_to_arg_value(&sparse_marshaled)
            .map_err(|error| strip_error_root(error, "result"));
        assert_eq!(scoped_error, marshaled_error);
        assert_eq!(
            scoped_error,
            Err("<root>: sparse table missing index 2".to_string())
        );

        // Mixed integer and string keys: both paths reject with the same
        // reason.
        let mixed = scope.create_table()?;
        mixed.set_index(scope, 1, true)?;
        mixed.set(scope, "name", "mixed")?;
        let mixed_marshaled = scope.marshal(ScopedValue::Table(mixed))?;
        let scoped_error = scoped_to_arg_value(scope, ScopedValue::Table(mixed))
            .map_err(|error| strip_error_root(error, "value"));
        let marshaled_error = marshaled_to_arg_value(&mixed_marshaled)
            .map_err(|error| strip_error_root(error, "result"));
        assert_eq!(scoped_error, marshaled_error);
        assert_eq!(
            scoped_error,
            Err("<root>: mixed integer and string table keys are not supported".to_string())
        );

        // Nested error paths: both paths report the same failing sub-path.
        let nested = scope.create_table()?;
        nested.set_index(scope, 1, true)?;
        nested.set_index(scope, 3, true)?;
        let outer = scope.create_table()?;
        outer.set(scope, "items", nested)?;
        let outer_marshaled = scope.marshal(ScopedValue::Table(outer))?;
        let scoped_error = scoped_to_arg_value(scope, ScopedValue::Table(outer))
            .map_err(|error| strip_error_root(error, "value"));
        let marshaled_error = marshaled_to_arg_value(&outer_marshaled)
            .map_err(|error| strip_error_root(error, "result"));
        assert_eq!(scoped_error, marshaled_error);
        assert_eq!(
            scoped_error,
            Err("<root>.items: sparse table missing index 2".to_string())
        );

        Ok(())
    })
    .expect("agreement scope succeeds");
}

#[test]
fn tcompile_error_reports_details() {
    let host = LuauHost::new();
    let err = host.compile("local =").unwrap_err();
    let error::Error::Parse(parse) = err else {
        panic!("expected a parse error");
    };
    // The compiler carries the position as a structured field.
    assert!(
        parse.to_string().contains("(line 1"),
        "parse error should carry the source line: {parse}"
    );
}

#[test]
fn execute_with_many_waits_survives_tokio_coop_budget() -> Result<()> {
    Builder::new_multi_thread()
        .worker_threads(1)
        .enable_time()
        .build()
        .expect("test runtime")
        .block_on(async {
            run_ttree(|c, _, _| {
                let host = c.script.host.clone();
                let script = host.compile(
                    "for _ = 1, 300 do canopy.wait_for(function() return true end, 50) end return 42",
                )?;
                assert_eq!(
                    host.execute(c, c.core.root, script)?,
                    ArgValue::Int(42)
                );
                Ok(())
            })
        })
}

#[test]
fn tprint_output_lands_in_script_logs() -> Result<()> {
    run_ttree(|c, _, _| {
        let scr = c.script.host.compile(r#"print("plain print", 42)"#)?;
        let host = c.script.host.clone();
        host.execute(c, c.core.root, scr)?;
        let logs = host.take_logs();
        assert!(
            logs.iter().any(|line| line.contains("plain print")),
            "print output should land in the evaluation log: {logs:?}"
        );
        Ok(())
    })
}

#[test]
fn print_quota_and_sequential_diagnostics_are_per_invocation() -> Result<()> {
    run_ttree(|c, _, _| {
        let host = c.script.host.clone();
        let noisy = host.compile("for i = 1, 5000 do print(i) end")?;
        host.execute(c, c.core.root, noisy)?;
        let logs = host.take_logs();
        let marker = String::from_utf8_lossy(SinkQuota::TRUNCATION_MARKER)
            .trim_end()
            .to_string();
        assert!(logs.iter().any(|line| line == &marker));
        assert!(logs.len() <= 4097, "quota should bound captured calls");

        let quiet = host.compile("return true")?;
        host.execute(c, c.core.root, quiet)?;
        assert!(host.take_logs().is_empty());
        Ok(())
    })
}

#[test]
fn node_handle_marshal_hook_returns_external_token_record() -> Result<()> {
    run_ttree(|c, _, tree| {
        let host = c.script.host.clone();
        let mut runtime_cell = host.runtime.borrow_mut();
        let runtime = runtime_cell.as_mut().expect("finalized runtime");
        let mut marshaled = None;
        runtime
            .step_with_context(&mut (), &CallOptions::new(), |scope| {
                let value = ScopedValue::Userdata(scope.create_userdata(tree.a)?);
                marshaled = Some(scope.marshal(value)?);
                Ok(())
            })
            .map_err(|err| error::Error::script(err.to_string()))?;

        assert_eq!(
            marshaled.expect("marshaled value"),
            node_handle_marshal(&tree.a)
        );
        Ok(())
    })
}

#[test]
fn retained_node_handle_is_rejected_after_removal() -> Result<()> {
    run_ttree(|c, _, tree| {
        let host = c.script.host.clone();
        c.core.remove_subtree(tree.a)?;
        let origin = c.core.root;
        c.script.context_stack.push(origin);
        let mut runtime_cell = host.runtime.borrow_mut();
        let runtime = runtime_cell.as_mut().expect("finalized runtime");
        runtime
            .step_with_context(c, &CallOptions::new(), |scope| {
                let handle = scope.create_userdata(tree.a)?;
                let values = MultiValue::one(ScopedValue::Userdata(handle));
                let mut args = HostArgCursor::new(scope, values);
                let error = read_node_id(scope, &mut args, "node")
                    .expect_err("removed node handle should be rejected");
                assert!(error.script_fields().iter().any(|field| {
                    field.name == "kind"
                        && matches!(&field.value, OwnedValue::Bytes(value) if value == b"node_invalid")
                }));
                Ok(())
            })
            .map_err(|error| error::Error::script(error.to_string()))?;
        assert_eq!(c.script.context_stack.pop(), Some(origin));
        Ok(())
    })
}

#[test]
fn binding_replacement_releases_old_and_failed_callbacks() -> Result<()> {
    run_ttree(|c, _, _| {
        let host = c.script.host.clone();
        let install = host.compile(
            r#"canopy.bind({ key = "a", path = "", description = "First binding", action = function() local value = true end })"#,
        )?;
        host.execute(c, c.core.root, install)?;
        assert_eq!(host.state.borrow().closures.functions.len(), 1);

        let replace = host.compile(
            r#"canopy.bind({ key = "a", path = "", description = "Second binding", action = function() local value = false end })"#,
        )?;
        host.execute(c, c.core.root, replace)?;
        assert_eq!(host.state.borrow().closures.functions.len(), 1);

        let invalid =
            host.compile(r#"canopy.bind({ key = "a", path = "invalid-name", description = "Invalid path", action = function() end })"#)?;
        host.execute(c, c.core.root, invalid)
            .expect_err("invalid replacement path should fail");
        assert_eq!(host.state.borrow().closures.functions.len(), 1);

        let exhausted = host.compile("canopy.on_start(function() end)")?;
        host.state.borrow_mut().closures.next_function_id = u64::MAX;
        host.execute(c, c.core.root, exhausted)
            .expect_err("closure identifier exhaustion should fail");
        assert_eq!(host.state.borrow().closures.functions.len(), 1);
        Ok(())
    })
}

/// Return how many closures the script host holds.
fn stored_closures(canopy: &Canopy) -> usize {
    canopy.script.host.state.borrow().closures.functions.len()
}

#[test]
fn a_shared_callback_lives_until_its_last_binding_goes() -> Result<()> {
    let mut canopy = CanopyBuilder::new().build()?;
    let share = |canopy: &mut Canopy| -> Result<()> {
        canopy.eval_script(
            r#"
            canopy.bind({ key = "a", description = "Shared", action = function() canopy.log("ran") end })
            canopy.rebind("a", { "a", "b" })
            "#,
        )?;
        assert_eq!(stored_closures(canopy), 1);
        Ok(())
    };

    share(&mut canopy)?;
    canopy.eval_script(r#"canopy.assert(canopy.unbind_key("a") == 1)"#)?;
    assert_eq!(stored_closures(&canopy), 1, "b still runs it");
    canopy.key(None, 'b')?;
    assert_eq!(canopy.take_script_logs(), ["ran"]);
    canopy.eval_script(r#"canopy.assert(canopy.unbind_key("b") == 1)"#)?;
    assert_eq!(stored_closures(&canopy), 0);

    share(&mut canopy)?;
    canopy.eval_script("canopy.clear_bindings()")?;
    assert_eq!(stored_closures(&canopy), 0, "both bindings went at once");
    Ok(())
}

#[test]
fn a_failed_startup_releases_every_callback_that_it_stored() -> Result<()> {
    let mut canopy = CanopyBuilder::new()
        .configure(|setup| {
            setup.register_startup_script(
                "kept",
                r#"
                function setup()
                    canopy.bind({ key = "a", description = "Kept", action = function() canopy.log("kept") end })
                end
                "#,
            )?;
            setup.register_startup_script(
                "failing",
                r#"
                function setup()
                    canopy.bind({ key = "a", description = "New", action = function() end })
                    canopy.bind({ key = "b", description = "Replaced", action = function() end })
                    canopy.bind({ key = "b", description = "Removed", action = function() end })
                    canopy.unbind_key("b")
                    canopy.bind({ key = "c", description = "Bound", action = function() end })
                    error("startup failed")
                end
                "#,
            )
        })
        .build()?;
    assert!(
        canopy.turn(TurnInput::Prepare).is_err(),
        "the second script should fail"
    );
    assert_eq!(stored_closures(&canopy), 1);
    canopy.key(None, 'a')?;
    assert_eq!(canopy.take_script_logs(), ["kept"]);
    Ok(())
}

#[test]
fn script_identifier_exhaustion_is_reported() -> Result<()> {
    run_ttree(|c, _, _| {
        c.script.host.state.borrow_mut().scripts.next_script_id = u64::MAX;
        let error = c
            .script
            .host
            .compile("return true")
            .expect_err("script identifier exhaustion should fail");
        assert!(matches!(error, error::Error::Internal(_)));
        Ok(())
    })
}

/// Return how many scripts the script host keeps.
fn cached_scripts(host: &LuauHost) -> usize {
    host.state.borrow().scripts.scripts.len()
}

/// Return the bytes that the script VM holds.
fn vm_heap(canopy: &Canopy) -> usize {
    let runtime = canopy.script.host.runtime.borrow();
    runtime.as_ref().expect("a runtime").heap_used_bytes()
}

#[test]
fn an_evaluation_leaves_its_script_neither_in_the_cache_nor_in_the_vm() -> Result<()> {
    /// Size of the string that each evaluation holds as a constant.
    const TEXT_BYTES: usize = 256 * 1024;
    /// Evaluations that would hold 16 MiB together.
    const EVALUATIONS: usize = 64;

    let mut canopy = CanopyBuilder::new().build()?;
    let before = cached_scripts(&canopy.script.host);
    canopy.eval_script(
        r#"
        local text = "kept"
        canopy.bind({ key = "a", description = "Kept", action = function() print(text) end })
        "#,
    )?;
    canopy.eval_script("canopy.wait_for(function() return true end, 10)")?;
    assert!(canopy.eval_script("error('failed')").is_err());
    assert_eq!(cached_scripts(&canopy.script.host), before);

    let heap_before = vm_heap(&canopy);
    let text = "x".repeat(TEXT_BYTES);
    for index in 0..EVALUATIONS {
        // The VM holds equal strings once, so each evaluation has its own, in
        // a call that the compiler does not fold.
        canopy.eval_script(&format!("return select('#', '{index}{text}')"))?;
    }
    let growth = vm_heap(&canopy).saturating_sub(heap_before);
    // Ruau frees an old script in a major collection, which is due after 4 MiB
    // of growth (`GC_MAJOR_STEP_BYTES`). The bound of 8 MiB leaves room for it.
    assert!(
        growth < EVALUATIONS * TEXT_BYTES / 2,
        "the VM collects the scripts that ran: it grew by {growth} bytes"
    );

    canopy.key(None, 'a')?;
    assert_eq!(
        canopy.take_script_logs(),
        ["kept"],
        "a callback outlives the evaluation that bound it"
    );
    Ok(())
}

/// The start of an evaluation unloads its script, so while the evaluation waits
/// only its invocation keeps the code that it still has to run.
#[test]
fn a_parked_evaluation_keeps_its_code_and_its_module_across_a_collection() -> Result<()> {
    /// Size of a string that a callback allocates, which stands out in the size
    /// of the heap.
    const TEXT_BYTES: usize = 8 * 1024 * 1024;

    let modules = tempfile::tempdir().map_err(error::Error::app)?;
    fs::write(
        modules.path().join("counter.luau"),
        "local counter = { count = 40 }\nreturn counter\n",
    )
    .map_err(error::Error::app)?;
    let mut canopy = CanopyBuilder::new()
        .user_script_root(modules.path().to_owned(), ScriptTrust::TrustedLocal)
        .build()?;
    canopy.set_screen_size(Size::new(10, 2))?;
    canopy.eval_script(&format!(
        r#"
        local held = ""
        canopy.bind({{ key = "h", description = "Hold", action = function()
            held = string.rep("h", {TEXT_BYTES})
        end }})
        canopy.bind({{ key = "d", description = "Drop", action = function()
            held = string.rep("d", {TEXT_BYTES})
            held = ""
        end }})
        "#
    ))?;

    let parked = canopy.turn(TurnInput::StartEval(EvalRequest::new(
        r#"local counter = require("@user/counter")
counter.count += 1
canopy.wait_for(function() return canopy.input_count() >= 3 end)
local function late(): string return "a late constant" end
counter.count += 1
canopy.log(`{late()} {counter.count} {rawequal(require("@user/counter"), counter)}`)
error("raised late")"#,
    )))?;
    assert!(parked.completed.is_empty(), "the evaluation waits");

    let press = |canopy: &mut Canopy, key: char| {
        canopy.turn(TurnInput::Events(vec![Event::Key(key.into())]))
    };
    let before = vm_heap(&canopy);
    assert!(press(&mut canopy, 'h')?.completed.is_empty());
    let held = vm_heap(&canopy);
    assert!(held > before + TEXT_BYTES, "{before} {held}");
    // Ruau ends a step that grew the heap with a major collection
    // (`service_boundary_gc`), so this call frees the string that the last one
    // held.
    assert!(press(&mut canopy, 'd')?.completed.is_empty());
    let after = vm_heap(&canopy);
    assert!(
        after < before + TEXT_BYTES / 2,
        "a major collection runs while the evaluation waits: {before} {held} {after}"
    );

    let mut completed = press(&mut canopy, 'x')?.completed;
    for _ in 0..4 {
        if completed.is_empty() {
            completed = canopy.turn(TurnInput::Wake)?.completed;
        }
    }
    let outcome = completed.pop().expect("the evaluation resumes and ends");
    assert_eq!(
        outcome.logs,
        ["a late constant 42 true"],
        "a second `require` returns the same table"
    );
    let error = outcome.into_result().expect_err("the evaluation raises");
    assert!(
        error.to_string().starts_with("canopy:7: raised late"),
        "{error}"
    );
    Ok(())
}

#[test]
fn a_script_that_does_not_load_leaves_the_cache() -> Result<()> {
    let canopy = CanopyBuilder::new().build()?;
    let host = &canopy.script.host;
    let before = cached_scripts(host);
    // A VM that runs loads no script.
    let running = host.runtime.borrow_mut();
    for failed in [
        host.compile("return 1"),
        host.compile_startup_named("function setup() end", "late"),
    ] {
        let error = failed.expect_err("the script does not load");
        assert!(
            error.to_string().contains("cannot load a script"),
            "{error}"
        );
    }
    drop(running);
    assert_eq!(cached_scripts(host), before);
    host.compile("return 1")?;
    assert_eq!(cached_scripts(host), before + 1);
    Ok(())
}

#[test]
fn wait_for_returns_when_predicate_is_truthy() -> Result<()> {
    run_ttree(|c, _, _| {
        let value = c.eval_script("return canopy.wait_for(function() return true end, 10)")?;
        assert_eq!(value, ArgValue::Bool(true));
        Ok(())
    })
}

#[test]
fn advance_ends_a_toast_without_waiting() -> Result<()> {
    run_ttree(|c, _, _| {
        let value = c.eval_script(
            "canopy.notify('saved', { duration = 30 })\n\
             local live = function() return canopy.notices()[1].live end\n\
             canopy.assert(live(), 'the toast shows')\n\
             canopy.advance(31000)\n\
             return canopy.wait_for(function() return not live() end, 1000)",
        )?;
        assert_eq!(value, ArgValue::Bool(true));
        Ok(())
    })
}

#[test]
fn a_scripted_notice_takes_its_levels_duration_unless_it_names_one() -> Result<()> {
    run_ttree(|c, _, _| {
        let value = c.eval_script(
            "canopy.notify('broken', { level = 'error' })\n\
             canopy.notify('quick', { level = 'error', duration = 1 })\n\
             local live = function(i) return canopy.notices()[i].live end\n\
             canopy.advance(2000)\n\
             canopy.assert(live(1), 'an error shows past two seconds')\n\
             canopy.assert(not live(2), 'a named duration wins')\n\
             canopy.advance(4500)\n\
             return not live(1)",
        )?;
        assert_eq!(
            value,
            ArgValue::Bool(true),
            "an error ends after six seconds"
        );
        Ok(())
    })
}

#[test]
fn wait_for_timeout_surfaces_as_script_timeout() -> Result<()> {
    run_ttree(|c, _, _| {
        let error = c
            .eval_script("return canopy.wait_for(function() return false end, 1)")
            .expect_err("wait should time out");
        assert!(matches!(
            error,
            error::Error::ScriptTimeout { timeout_ms: 1, .. }
        ));
        Ok(())
    })
}

#[test]
fn a_failing_predicate_of_wait_for_keeps_its_error() -> Result<()> {
    run_ttree(|c, _, _| {
        let error = c
            .eval_script(
                "canopy.wait_for(function()\n    \
                 canopy.apply_fixture(\"none\")\n    \
                 return true\nend)",
            )
            .expect_err("the predicate fails");
        let error::Error::ScriptStructured { kind, message, .. } = &error else {
            panic!("{error:?}");
        };
        assert_eq!(*kind, error::ScriptErrorKind::NotFound, "{message}");
        assert!(
            message.starts_with("canopy:2: not found: fixture `none`"),
            "{message}"
        );
        // A script that catches the failure reads what the predicate threw.
        let code = c.eval_script(
            "local ok, thrown = pcall(function()\n    \
             return canopy.wait_for(function() error({ code = 7 }) end)\nend)\n\
             return if ok then nil else (thrown :: any).code",
        )?;
        assert_eq!(code, ArgValue::Int(7));
        Ok(())
    })
}

#[test]
fn a_timeout_names_the_line_that_waited() -> Result<()> {
    let helper = "local function shown()\n    canopy.wait_for(function() return false end)\nend\n";
    run_ttree(|c, _, _| {
        for (source, place) in [
            (
                "local n = 1\nreturn canopy.wait_for(function() return n == 2 end, 1)".to_owned(),
                ", waiting at canopy:2",
            ),
            (
                format!("{helper}shown()"),
                ", waiting at canopy:2, called from canopy:4",
            ),
            // A wait that is over is not where the script stopped.
            (
                "canopy.wait_for(function() return true end)\nwhile true do end".to_owned(),
                "",
            ),
            (
                "canopy.wait_for(function()\n    while true do end\nend)".to_owned(),
                ", waiting at canopy:1",
            ),
        ] {
            let own_limit = source.contains("end, 1)");
            let limit = if own_limit { 1 } else { 20 };
            let outcome = c.eval(EvalRequest {
                source: source.clone(),
                timeout: (!own_limit).then_some(Duration::from_millis(limit)),
            })?;
            let error = outcome.result.expect_err("the script should time out");
            assert_eq!(
                error.to_string(),
                format!("script evaluation exceeded {limit}ms{place}"),
                "{source}"
            );
        }
        Ok(())
    })
}

#[test]
fn tscript_bindings_carry_declaration_sites() -> Result<()> {
    run_ttree(|c, _, _| {
        let scr = c.script.host.compile(
            "canopy.bind({ key = \"z\", description = \"Test binding\", action = function() end })",
        )?;
        let host = c.script.host.clone();
        host.execute(c, c.core.root, scr)?;
        let check = c.script.host.compile(
            r#"
            for _, binding in canopy.bindings() do
                if binding.input == "z" then
                    local source = tostring(binding.source)
                    canopy.assert(
                        string.find(source, "script:", 1, true) ~= nil,
                        "binding source should carry the declaration site: " .. source
                    )
                    canopy.assert(binding.description == "Test binding", "description should be preserved")
                    return
                end
            end
            canopy.assert(false, "binding for z not found")
            "#,
        )?;
        host.execute(c, c.core.root, check)?;
        Ok(())
    })
}

#[test]
fn texecute() -> Result<()> {
    run_ttree(|c, _, tree| {
        let scr = c.script.host.compile(r#"bb_la.c_leaf()"#)?;
        let host = c.script.host.clone();
        host.execute(c, tree.b_a, scr)?;
        assert_eq!(get_state().path, ["bb_la.c_leaf()"]);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn truntime_error_returns_script_error() -> Result<()> {
    run_ttree(|c, _, tree| {
        let scr = c.script.host.compile(r#"canopy.assert(false, "boom")"#)?;
        let host = c.script.host.clone();
        let err = host.execute(c, tree.b_a, scr);
        assert!(matches!(
            err,
            Err(error::Error::ScriptStructured {
                kind: error::ScriptErrorKind::Canopy,
                ..
            })
        ));
        Ok(())
    })
}

#[test]
fn a_thrown_table_reports_its_fields() -> Result<()> {
    run_ttree(|c, _, _| {
        let long = "x".repeat(2_000);
        for (thrown, text) in [
            ("{ code = 1 }", "{ code = 1 }"),
            (
                "{ path = { \"a\", \"b\" }, lines = \"one\\ntwo\" }",
                r#"{ lines = "one\ntwo", path = { "a", "b" } }"#,
            ),
            // A function has no text of its own.
            ("{ run = print }", "table"),
        ] {
            let error = c
                .eval_script(&format!("error({thrown})"))
                .expect_err(thrown)
                .to_string();
            assert_eq!(
                error.lines().next(),
                Some(format!("canopy:1: {text}").as_str())
            );
        }
        let error = c
            .eval_script(&format!("error({{ text = \"{long}\" }})"))
            .expect_err("a long table")
            .to_string();
        let line = error.lines().next().unwrap_or_default();
        assert!(line.starts_with("canopy:1: { text = \"xxx"), "{line}");
        assert!(line.ends_with('…') && line.len() < 400, "{line}");
        Ok(())
    })
}

#[test]
fn the_traceback_of_a_script_stands_apart_from_its_message() -> Result<()> {
    run_ttree(|c, _, _| {
        let error = c
            .eval_script("local function inner() error(\"broken\") end\ninner()")
            .expect_err("the script fails");
        let error::Error::ScriptStructured {
            message, traceback, ..
        } = &error
        else {
            panic!("{error:?}");
        };
        assert_eq!(message, "canopy:1: broken");
        let traceback = traceback.as_deref().expect("a script that ran");
        assert!(traceback.contains("canopy:2"), "{traceback}");
        assert_eq!(error.message(), *message, "a notice shows the message");
        assert_eq!(error.to_string(), format!("{message}\n{traceback}"));
        Ok(())
    })
}

#[test]
fn script_context_stack_pops_after_runtime_error() -> Result<()> {
    run_ttree(|c, _, tree| {
        let scr = c.script.host.compile(r#"error("boom")"#)?;
        let host = c.script.host.clone();
        let err = host.execute(c, tree.a, scr);
        assert!(matches!(
            err,
            Err(error::Error::ScriptStructured {
                kind: error::ScriptErrorKind::Canopy,
                ..
            })
        ));
        assert!(c.script.context_stack.is_empty());
        Ok(())
    })
}

#[test]
fn script_check_positions_refer_to_the_callers_source() -> Result<()> {
    run_ttree(|c, _, _| {
        for (source, line) in [
            ("--!strict\nreturn unknownValue", 2),
            ("return unknownValue", 1),
        ] {
            let result = c.script.host.check_script("position.luau", source)?;
            let diagnostic = result.diagnostics().first().expect("unknown global");
            assert_eq!(
                (diagnostic.line, diagnostic.column),
                (line, 8),
                "{source:?}"
            );
        }
        Ok(())
    })
}

#[test]
fn regression_an_eval_reports_faults_at_the_callers_lines() -> Result<()> {
    run_ttree(|c, _, _| {
        for (directive, line) in [("", 2), ("--!strict\n", 3)] {
            let typed = format!("{directive}local one = 1\nlocal text: string = one");
            let outcome = c.eval(EvalRequest::new(typed))?;
            let lines: Vec<usize> = outcome.diagnostics.iter().map(|d| d.line).collect();
            assert_eq!(lines, [line], "{:?}", outcome.diagnostics);

            let raises = format!("{directive}local one = 1\nerror(\"boom\")");
            let error = c.eval(EvalRequest::new(raises))?.result.unwrap_err();
            assert!(
                error.to_string().contains(&format!("canopy:{line}: boom")),
                "{error}"
            );
        }
        Ok(())
    })
}

#[test]
fn tcheck_script_reports_type_errors() -> Result<()> {
    run_ttree(|c, _, _| {
        let result = c
            .script
            .host
            .check_script("tests/type-error.luau", "local value: string = 1")?;
        assert!(result.has_errors());
        assert!(
            result
                .diagnostics()
                .iter()
                .all(|diagnostic| diagnostic.source.as_deref() == Some("tests/type-error.luau"))
        );
        assert!(
            result
                .diagnostics()
                .iter()
                .all(|diagnostic| { diagnostic.line > 0 && diagnostic.column > 0 })
        );
        Ok(())
    })
}

#[test]
fn tcompile_rejects_type_errors_when_finalized() -> Result<()> {
    run_ttree(|c, _, _| {
        let err = c.script.host.compile("local value: string = 1");
        assert!(matches!(err, Err(error::Error::Parse(_))));
        Ok(())
    })
}

/// A repeated command owner used to check script argument and target contracts.
struct ScriptCallProbe {
    value: i64,
}

#[derive_commands]
impl ScriptCallProbe {
    #[command]
    fn identify(&self) -> i64 {
        self.value
    }

    #[command]
    fn echo(&self, options: ArgValue) -> ArgValue {
        options
    }

    #[command]
    fn count(&self, names: Vec<String>) -> i64 {
        names.into_iter().map(|_| 1).sum()
    }

    #[command]
    fn optional(&self, options: Option<ArgValue>) -> Option<ArgValue> {
        options
    }

    fn can_set(&self, _ctx: &dyn ViewContext) -> Result<commands::CommandStatus> {
        Ok(if self.value < 0 {
            commands::CommandStatus::Disabled("value is locked".to_string())
        } else {
            commands::CommandStatus::Enabled
        })
    }

    #[command(enabled = "can_set")]
    fn set_value(&mut self, value: i64) {
        self.value = value;
    }

    #[command]
    fn needs_mouse(&self, _mouse: mouse::MouseEvent) {}
}

impl Widget for ScriptCallProbe {
    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }
}

/// Construct two owners of the same command, with the second focused.
fn script_call_probes() -> Result<(Canopy, NodeId, NodeId)> {
    let mut canopy = CanopyBuilder::new()
        .configure(|setup| setup.add_commands::<ScriptCallProbe>())
        .build()?;
    let first = canopy.core.create_detached(ScriptCallProbe { value: 1 })?;
    let second = canopy.core.create_detached(ScriptCallProbe { value: 2 })?;
    canopy
        .core
        .set_children(canopy.core.root, vec![first, second])?;
    canopy.core.set_focus(second)?;
    Ok((canopy, first, second))
}

#[test]
fn explicit_script_targets_match_discovery_and_survive_owner_insertion() -> Result<()> {
    let (mut canopy, first, second) = script_call_probes()?;
    assert_eq!(
        canopy.eval_script(
            r#"
        local children = canopy.node_info(canopy.root()).children
        local first, second = children[1], children[2]
        assert(first and second)
        local identify = command.script_call_probe.identify()
        assert(canopy.run(identify) == 1)
        assert(canopy.run(identify, "focus") == 2)
        assert(canopy.run(identify, second) == 2)
        assert(canopy.run(identify) == 1)
        for _, info in canopy.commands(second) do
            if info.name == "identify" then
                local availability = info.availability
                assert(availability.available and availability.target == second)
                assert(availability.status == "enabled")
            end
        end
        for _, info in canopy.commands("focus") do
            assert(info.availability.target == second)
        end
        return canopy.run(identify, second)
    "#
        )?,
        ArgValue::Int(2)
    );
    let extra = canopy.core.create_detached(ScriptCallProbe { value: 3 })?;
    canopy
        .core
        .set_children(canopy.core.root, vec![extra, first, second])?;
    assert_eq!(
        canopy.eval_script(
            r#"
        local second = canopy.node_info(canopy.root()).children[3]
        assert(canopy.run(command.script_call_probe.identify()) == 3)
        return canopy.run(command.script_call_probe.identify(), second)
    "#
        )?,
        ArgValue::Int(2)
    );
    let error = canopy
        .eval_script(
            r#"
        return canopy.run(command.script_call_probe.identify(), canopy.root())
    "#,
        )
        .unwrap_err();
    assert!(matches!(
        error,
        error::Error::ScriptStructured {
            kind: error::ScriptErrorKind::WrongOwner,
            ..
        }
    ));
    Ok(())
}

#[test]
fn an_empty_script_table_is_the_list_or_the_map_that_the_command_declares() -> Result<()> {
    let (mut canopy, _, _) = script_call_probes()?;
    assert_eq!(
        canopy.eval_script(
            r#"
        local names: {string} = {}
        assert(canopy.run(command.script_call_probe.count(names), "focus") == 0)
        assert(canopy.run(command.script_call_probe.count({"a"}), "focus") == 1)
        assert(not pcall(function()
            return canopy.run(command.script_call_probe.count({a = "b"} :: any), "focus")
        end))
        return canopy.run(command.script_call_probe.echo({}), "focus")
    "#
        )?,
        ArgValue::Map(BTreeMap::new())
    );
    Ok(())
}

#[test]
fn script_arguments_do_not_infer_named_maps() -> Result<()> {
    let (mut canopy, _, _) = script_call_probes()?;
    assert_eq!(
        canopy.eval_script(
            r#"
        local probe = command.script_call_probe
        local empty: any = canopy.run(probe.echo({}))
        assert(next(empty) == nil)
        -- Arguments are positional: a single table is the first argument.
        local collision: any = canopy.run(probe.echo({options = "dark"}))
        assert(collision.options == "dark")
        local nested: any = canopy.run(probe.echo({options = {theme = "dark"}}))
        assert(nested.options.theme == "dark")
        assert(canopy.run(probe.optional()) == nil)
        local optional: any = canopy.run(probe.optional({theme = "light"}))
        assert(optional.theme == "light")
        local positional = script_call_probe.echo({options = "dark"})
        assert(positional.options == "dark")
        return true
    "#
        )?,
        ArgValue::Bool(true)
    );
    for source in [
        "(command :: any).script_call_probe.echo(1, 2)",
        "(command :: any).script_call_probe.count()",
        r#"(command :: any).script_call_probe.count({names = {"a"}})"#,
    ] {
        assert!(
            canopy.eval_script(source).is_err(),
            "accepted wrong arguments: {source}"
        );
    }
    Ok(())
}

#[test]
fn declarative_script_binding_exposes_arguments_phase_and_route_target() -> Result<()> {
    let (mut canopy, _, _) = script_call_probes()?;
    canopy.eval_script(
        r#"
        canopy.bind({
            key = "x",
            phase = "before_widget",
            description = "Set value",
            action = command.script_call_probe.set_value(7),
        })
        for _, binding in canopy.bindings() do
            if binding.input == "x" then
                assert(binding.action == "command")
                local command = binding.command
                assert(command and command.id == "script_call_probe::set_value")
                assert(command.arguments[1] == 7)
                assert(command.target.kind == "route" and command.target.node == nil)
                assert(binding.phase == "before_widget")
            end
        end
    "#,
    )?;
    canopy.key(None, 'x')?;
    assert_eq!(
        canopy
            .eval_script(r#"return canopy.run(command.script_call_probe.identify(), "focus")"#)?,
        ArgValue::Int(7)
    );
    // A mouse binding declares its phase the same way a key does.
    canopy.eval_script(
        r#"
        canopy.keymap({
            phase = "before_widget",
            {mouse = "LeftDown", description = "Early click", action = function() end},
        })
        for _, binding in canopy.bindings() do
            if binding.input == "LeftDown" then
                assert(binding.phase == "before_widget")
            end
        end
    "#,
    )?;
    Ok(())
}

#[test]
fn every_list_of_bindings_reports_the_same_command_record() -> Result<()> {
    let (mut canopy, _, second) = script_call_probes()?;
    for (key, target) in [
        ('a', None),
        ('b', Some(commands::CommandTarget::Exact(second))),
        ('c', Some(commands::CommandTarget::From(second))),
        ('d', Some(commands::CommandTarget::Focus)),
    ] {
        let mut call = ScriptCallProbe::call_set_value(7);
        call.target = target;
        canopy.core.input_map.bind(
            inputmap::InputSpec::Key(key.into()),
            inputmap::BindingOptions::new(inputmap::BindingTier::Default, "Set value"),
            call.into(),
        )?;
    }
    canopy.eval_script(
        r#"
        canopy.bind({ key = "e", description = "Opaque", action = function() end })
        local second = canopy.focused()
        local registered = {}
        for _, binding in canopy.bindings() do
            registered[binding.id] = binding
        end
        local kinds = {}
        local available = canopy.available_bindings().bindings
        canopy.assert(#available == 5, "every binding is effective, got " .. #available)
        for _, binding in available do
            local command = binding.command
            canopy.assert(
                (command == nil) == (binding.availability == nil),
                "a binding has an availability exactly when it runs a command"
            )
            local other = registered[binding.id].command
            if command == nil or other == nil then
                canopy.assert(binding.input == "e" and command == other, "the function is opaque")
                continue
            end
            canopy.assert(command.id == "script_call_probe::set_value" and command.id == other.id)
            canopy.assert(#command.arguments == 1 and command.arguments[1] == 7)
            canopy.assert(#other.arguments == 1 and other.arguments[1] == 7)
            canopy.assert(command.target.kind == other.target.kind)
            canopy.assert(command.target.node == other.target.node)
            kinds[binding.input] = command.target.kind
            local named = command.target.kind == "exact" or command.target.kind == "from"
            canopy.assert(command.target.node == if named then second else nil)
        end
        canopy.assert(
            kinds.a == "route" and kinds.b == "exact" and kinds.c == "from" and kinds.d == "focus",
            "each target policy has its name"
        )
        "#,
    )?;
    Ok(())
}

#[test]
fn a_bound_command_that_is_not_registered_is_unavailable() -> Result<()> {
    let mut canopy = CanopyBuilder::new().build()?;
    canopy.core.input_map.bind(
        inputmap::InputSpec::Key('x'.into()),
        inputmap::BindingOptions::new(inputmap::BindingTier::Default, "Identify"),
        ScriptCallProbe::call_identify().into(),
    )?;
    canopy.eval_script(
        r#"
        local binding = canopy.available_bindings(canopy.root()).bindings[1]
        local command, availability = binding.command, binding.availability
        assert(command and command.id == "script_call_probe::identify")
        assert(availability and not availability.available)
        assert(availability.target == nil and availability.status == nil)
        assert(#availability.missing_requirements == 0)
        "#,
    )?;
    Ok(())
}

#[test]
fn the_api_types_the_command_of_a_binding() -> Result<()> {
    let (canopy, _, _) = script_call_probes()?;
    let check = |source: &str| canopy.script.host.check_script("binding.luau", source);
    let read = |place: &str| {
        format!(
            "local binding = canopy.available_bindings().bindings[1]\n\
             local command, availability = binding.command, binding.availability\n\
             assert(command and availability)\n\
             local value: string? = {place}\n\
             return value"
        )
    };
    for place in [
        "command.id",
        "command.target.kind",
        "availability.status",
        "availability.disabled_reason",
        "availability.missing_requirements[1]",
    ] {
        let result = check(&read(place))?;
        assert!(!result.has_errors(), "{place}: {result:?}");
    }
    for place in [
        "binding.arguments",
        "command.status",
        "command.target",
        "availability.available",
        "availability.reason",
    ] {
        assert!(check(&read(place))?.has_errors(), "{place}");
    }
    Ok(())
}

#[test]
fn an_argument_error_names_its_place_in_the_argument() -> Result<()> {
    use error::ScriptErrorKind::{Canopy, Conversion, TypeMismatch};

    let mut canopy = CanopyBuilder::new().build()?;
    for (call, kind, message) in [
        (
            "canopy.set_motion({ max_fps = 0 })",
            Conversion,
            "`options.max_fps`: a rate is at least 1 sample a second, got 0",
        ),
        (
            "canopy.set_motion({ idle_ms = -1 })",
            Conversion,
            "`options.idle_ms`: a time is 0 or more, got -1",
        ),
        (
            r#"canopy.set_motion({ blink_ms = "soon" } :: any)"#,
            TypeMismatch,
            "`options.blink_ms`: expected f64, got String",
        ),
        (
            "canopy.set_motion({ speed = 2 } :: any)",
            Conversion,
            "`options`: unknown field `speed`; expected one of enabled, max_fps, idle_ms, blink_ms",
        ),
        (
            "canopy.set_motion(2 :: any)",
            TypeMismatch,
            "`options`: expected MotionOptions, got Int",
        ),
        (
            "(canopy.set_motion :: any)()",
            Canopy,
            "argument `options` is required",
        ),
        (
            r#"canopy.set_cursor_look("cursor", { color = "red" })"#,
            Conversion,
            "`look.color`: a color is #rrggbb, got `red`",
        ),
        (
            r#"canopy.set_cursor_look("cursor", { motion = "wobble" } :: any)"#,
            Conversion,
            "`look.motion`: unknown value `wobble`; expected one of steady, blink, pulse",
        ),
        (
            r#"canopy.notify("x", { level = "loud" } :: any)"#,
            Conversion,
            "`options.level`: unknown value `loud`; expected one of info, warning, error",
        ),
        (
            r#"canopy.notify("x", { duration = -1 })"#,
            Conversion,
            "`options.duration`: a time is 0 or more, got -1",
        ),
        (
            r#"canopy.send_key_checked("x", {} :: any)"#,
            Conversion,
            "`expectation.kind`: missing field",
        ),
        (
            r#"canopy.send_key_checked("x", { kind = "widget" })"#,
            Conversion,
            "`expectation`: the kind `widget` takes `node` and no other field",
        ),
        (
            r#"canopy.send_key_checked("x", { kind = "menu", binding = 1, node = canopy.root() })"#,
            Conversion,
            "`expectation`: the kind `menu` takes `binding` and no other field",
        ),
        (
            r#"canopy.send_key_checked("x", { kind = "unhandled", binding = 1 })"#,
            Conversion,
            "`expectation`: the kind `unhandled` takes no other field",
        ),
        (
            r#"canopy.send_key_checked("x", { kind = "binding", binding = -1 })"#,
            Conversion,
            "`expectation.binding`: value -1 out of range for u64",
        ),
    ] {
        let error = canopy.eval_script(call).expect_err(call);
        let error::Error::ScriptStructured {
            kind: got,
            message: text,
            ..
        } = &error
        else {
            panic!("{call}: {error:?}");
        };
        assert_eq!(*got, kind, "{call}: {text}");
        assert!(text.contains(message), "{call}: {text}");
    }
    assert!(
        canopy.notices().is_empty(),
        "a refused notice is not posted"
    );
    assert_eq!(canopy.motion(), MotionSettings::default());
    Ok(())
}

#[test]
fn bindings_can_hide_from_help_without_changing_discovery_or_dispatch() -> Result<()> {
    let (mut canopy, _, _) = script_call_probes()?;
    canopy.eval_script(
        r#"
        canopy.bind({
            key = "x",
            description = "Hidden command",
            show_in_help = false,
            action = command.script_call_probe.set_value(11),
        })
        canopy.keymap({
            show_in_help = false,
            {key = "y", description = "Hidden by keymap", action = command.script_call_probe.set_value(12)},
            {key = "z", description = "Visible override", show_in_help = true, action = function() end},
            {mouse = "LeftDown", description = "Hidden mouse", action = function() end},
        })
        canopy.keymap({
            {key = "v", description = "Visible default", action = function() end},
            {key = "w", description = "Hidden entry", show_in_help = false, action = function() end},
        })
        local expected = {x = false, y = false, z = true, v = true, w = false, LeftDown = false}
        for _, binding in canopy.bindings() do
            assert(binding.show_in_help == expected[binding.input])
        end
        local available = canopy.available_bindings()
        assert(#available.bindings == 5)
        assert(#available.mouse_bindings == 1)
        for _, binding in available.bindings do
            assert(binding.show_in_help == expected[binding.input])
        end
        assert(available.mouse_bindings[1].show_in_help == false)
        local before = #canopy.bindings()
        assert(not pcall(function()
            canopy.keymap({
                {key = "a", description = "First", action = function() end},
                {key = "b", description = "Bad flag", show_in_help = ("no" :: any), action = function() end},
            })
        end))
        assert(#canopy.bindings() == before, "invalid visibility must not install any entries")
        "#,
    )?;
    for (key, value) in [('x', 11), ('y', 12)] {
        canopy.key(None, key)?;
        assert_eq!(
            canopy.eval_script(
                r#"return canopy.run(command.script_call_probe.identify(), "focus")"#
            )?,
            ArgValue::Int(value)
        );
    }
    Ok(())
}

#[test]
fn availability_reports_key_and_mouse_bindings_in_separate_lists() -> Result<()> {
    let (mut canopy, _, _) = script_call_probes()?;
    canopy.eval_script(
        r#"
        canopy.bind({ key = "x", description = "Set value", action = command.script_call_probe.set_value(7) })
        canopy.keymap({
            phase = "before_widget",
            {
                mouse = "ctrl-LeftDown",
                description = "Set value",
                action = command.script_call_probe.set_value(7),
            },
        })
        canopy.keymap({{mouse = "ScrollUp", description = "Scroll", action = function() end}})

        local available = canopy.available_bindings()
        canopy.assert(#available.bindings == 1, "the key list holds the key")
        canopy.assert(available.bindings[1].input == "x", "the key reports its own spec")
        canopy.assert(available.bindings[1].tier == "default", "the key reports its tier")

        local mice = available.mouse_bindings
        canopy.assert(#mice == 2, "one winner per mouse input, got " .. #mice)
        canopy.assert(mice[1].input == "Ctrl+LeftDown", "got " .. mice[1].input)
        canopy.assert(mice[2].input == "ScrollUp", "the list orders by label")
        canopy.assert(mice[1].phase == "before_widget", "a mouse record carries its phase")
        canopy.assert(mice[1].command ~= nil, "a declarative record carries its command")
        canopy.assert(mice[2].command == nil, "a script callback stays opaque")
        canopy.assert(mice[1].route_path == available.focus_path, "the route is the focus route")
        for _, record in canopy.bindings() do
            if record.input == "Ctrl+LeftDown" then
                local command = record.command
                canopy.assert(command ~= nil and command.id == "script_call_probe::set_value")
            end
        end

    "#,
    )?;

    // The label a record reports is the spec a binding is written in.
    canopy.eval_script(
        r#"
        canopy.unbind_key("x", {})
        for _, binding in canopy.available_bindings().mouse_bindings do
            canopy.keymap({{mouse = binding.input, description = "Rebound", action = function() end}})
        end
        canopy.assert(#canopy.available_bindings().mouse_bindings == 2, "every label parsed back")
    "#,
    )?;
    Ok(())
}

#[test]
fn script_explains_routes_and_checks_dispatch() -> Result<()> {
    let (mut canopy, _, _) = script_call_probes()?;
    canopy.eval_script(
        r#"
        canopy.bind({ key = "x", description = "Set value", action = command.script_call_probe.set_value(7) })

        local explanation = canopy.explain_key("x")
        local outcome = explanation.outcome
        canopy.assert(outcome.kind == "binding", "the binding would run")
        canopy.assert(outcome.phase == "after_widget", "after the widget ignores the key")
        canopy.assert(outcome.action == "command", "the binding runs a command")
        canopy.assert(#explanation.steps == 1, "the walk stops at the winner")
        local step = explanation.steps[1]
        canopy.assert(step.accepts == false, "the widget declines the key")
        local selected = step.binding
        canopy.assert(selected ~= nil, "the step names a binding")
        if selected ~= nil then
            canopy.assert(selected.id == outcome.binding, "the step names the winner")
            canopy.assert(selected.phase == "after_widget", "the step names the phase")
        end
        canopy.assert(step.path == outcome.path, "the winner resolves at the step")

        local active = canopy.available_bindings()
        canopy.assert(active.bindings[1].id == outcome.binding, "discovery agrees with the analysis")
        local ok = pcall(function()
            canopy.send_key_checked("x", {kind = "unhandled"})
        end)
        canopy.assert(not ok, "a mismatched expectation is rejected")
        canopy.send_key_checked("x", {kind = "binding", binding = outcome.binding})
        "#,
    )?;
    Ok(())
}

#[test]
fn script_discovery_separates_disabled_state_and_missing_input() -> Result<()> {
    let (mut canopy, _, _) = script_call_probes()?;
    let ArgValue::Array(availability) = canopy.eval_script(
        r#"
        canopy.run(command.script_call_probe.set_value(-1), "focus")
        return canopy.commands("focus")
    "#,
    )?
    else {
        panic!("command discovery must return an array");
    };
    let find = |name: &str| {
        availability
            .iter()
            .find_map(|value| {
                let ArgValue::Map(fields) = value else {
                    return None;
                };
                if fields.get("name") != Some(&ArgValue::String(name.to_string())) {
                    return None;
                }
                let Some(ArgValue::Map(availability)) = fields.get("availability") else {
                    panic!("a command must report its availability");
                };
                Some(availability)
            })
            .expect("registered command must be present")
    };
    let disabled = find("set_value");
    assert_eq!(disabled.get("available"), Some(&ArgValue::Bool(true)));
    assert_eq!(
        disabled.get("status"),
        Some(&ArgValue::String("disabled".to_string()))
    );
    assert_eq!(
        disabled.get("disabled_reason"),
        Some(&ArgValue::String("value is locked".to_string()))
    );
    assert_eq!(
        disabled.get("missing_requirements"),
        Some(&ArgValue::Array(Vec::new()))
    );
    let missing_mouse = find("needs_mouse");
    assert_eq!(missing_mouse.get("available"), Some(&ArgValue::Bool(true)));
    assert_eq!(
        missing_mouse.get("status"),
        Some(&ArgValue::String("enabled".to_string()))
    );
    assert_eq!(
        missing_mouse.get("missing_requirements"),
        Some(&ArgValue::Array(vec![ArgValue::String(
            "mouse".to_string()
        )]))
    );
    assert!(matches!(
        canopy.eval_script(r#"return canopy.run(command.script_call_probe.set_value(1), "focus")"#),
        Err(error::Error::ScriptStructured {
            kind: error::ScriptErrorKind::DisabledCommand,
            ..
        }),
    ));
    assert!(matches!(
        canopy
            .eval_script(r#"return canopy.run(command.script_call_probe.needs_mouse(), "focus")"#),
        Err(error::Error::ScriptStructured {
            kind: error::ScriptErrorKind::MissingInjected,
            ..
        }),
    ));
    Ok(())
}

#[test]
fn the_api_comments_out_every_line_of_a_fixture_description() -> Result<()> {
    let canopy = CanopyBuilder::new()
        .configure(|setup| {
            setup.register_fixture(Fixture::new(
                "busy",
                "A full list.\nThe last row shows.",
                |_| Ok(()),
            ))
        })
        .build()?;
    let api = canopy.script_api()?;
    let (_, fixtures) = api.split_once("===== Fixtures =====\n").expect("fixtures");
    assert_eq!(fixtures, "-- busy: A full list.\n-- The last row shows.\n");
    Ok(())
}

#[test]
fn host_phases_run_once_in_order() -> Result<()> {
    let host = LuauHost::new();
    let commands = CommandSet::default();
    let owners = BTreeSet::new();
    let intents = IntentCatalog::default();
    let prepare = |host: &LuauHost| host.prepare_finalize(&commands, &owners, None, &[], &intents);
    let phase = |host: &LuauHost| match host.state.borrow().phase {
        HostPhase::Open => "open",
        HostPhase::Staged(_) => "staged",
        HostPhase::Ready(_) => "ready",
    };

    // Open: checks need a surface, and publishing needs a staged one.
    assert_eq!(phase(&host), "open");
    assert!(host.check_script("probe", "return 1").is_err());
    assert!(host.publish_finalize().is_err());
    assert_eq!(phase(&host), "open");

    // Staged: checks run, the runtime does not exist, and staging is once.
    prepare(&host)?;
    assert_eq!(phase(&host), "staged");
    assert!(host.check_script("probe", "return 1").is_ok());
    assert!(!host.is_finalized());
    assert!(prepare(&host).is_err());
    assert_eq!(phase(&host), "staged");

    // Ready: scripts load, and neither step runs again.
    host.publish_finalize()?;
    assert_eq!(phase(&host), "ready");
    assert!(host.is_finalized());
    assert!(host.compile("return 1").is_ok());
    assert!(prepare(&host).is_err());
    assert!(host.publish_finalize().is_err());
    assert_eq!(phase(&host), "ready");
    Ok(())
}
