//! Command dispatch, argument, and error integration tests.

#[cfg(test)]
mod tests {
    use std::{any::Any, cell::RefCell, collections::BTreeMap, marker::PhantomData};

    use canopy::{
        Canopy, CanopyBuilder, CommandEnum, Context, ContextExt, NodeId, NodeName, Setup, TypedId,
        ViewContext, ViewContextExt, Widget,
        commands::{
            ArgValue, CommandArgs, CommandError, CommandNode, CommandResolution, CommandStatus,
            CommandTarget, CommandType, FromArgValue, ToArgValue,
        },
        derive_commands,
        error::{Error, Result, ScriptErrorKind},
        input::Event,
        testing::harness::Harness,
    };

    /// Run `f` against the root context of an empty application.
    fn with_ctx<R>(f: impl FnOnce(&mut dyn Context) -> R) -> R {
        CanopyBuilder::new()
            .build()
            .expect("an empty application builds")
            .with_root_context(|ctx| Ok(f(ctx)))
            .expect("root context is available")
    }

    // Test helper to record command calls
    thread_local! {
        static STATE_PATH: RefCell<Vec<String>> = const { RefCell::new(vec![]) };
    }

    fn state_path() -> Vec<String> {
        STATE_PATH.with(|s| s.borrow().clone())
    }

    fn reset_state() {
        STATE_PATH.with(|s| s.borrow_mut().clear());
    }

    struct TestLeaf;

    #[derive_commands]
    impl TestLeaf {
        #[command]
        fn c_leaf(&self, _c: &mut dyn Context) {
            STATE_PATH.with(|s| {
                s.borrow_mut().push(format!("{}.c_leaf()", self.name()));
            });
        }
    }

    impl Widget for TestLeaf {}

    struct TestBranch;

    #[derive_commands]
    impl TestBranch {
        #[command]
        fn c_branch(&self, _c: &mut dyn Context) {
            STATE_PATH.with(|s| {
                s.borrow_mut().push(format!("{}.c_branch()", self.name()));
            });
        }
    }

    impl Widget for TestBranch {}

    #[test]
    fn test_command_dispatch() -> Result<()> {
        reset_state();

        let mut canopy = CanopyBuilder::new()
            .configure(|setup| setup.add_commands::<TestLeaf>())
            .build()?;
        let branch_id = canopy.with_root_context(|context| {
            let leaf_id = context.create_detached(TestLeaf)?;
            let branch_id = context.create_detached(TestBranch)?;
            context.set_children(branch_id.into(), vec![leaf_id.into()])?;
            context.set_children(context.node_id(), vec![branch_id.into()])?;
            Ok(branch_id)
        })?;

        let call = TestLeaf::call_c_leaf();
        let result = canopy.with_context(branch_id, |context| Ok(context.dispatch(&call)))??;

        assert_eq!(result, ArgValue::Null);
        assert_eq!(state_path(), vec!["test_leaf.c_leaf()"]);

        Ok(())
    }

    #[test]
    fn duplicate_command_ids_are_deduplicated() -> Result<()> {
        reset_state();

        let mut canopy = CanopyBuilder::new()
            .configure(|setup| {
                setup.add_commands::<TestLeaf>()?;
                setup.add_commands::<TestLeaf>()
            })
            .build()?;

        let branch_id = canopy.with_root_context(|context| {
            let leaf_id = context.create_detached(TestLeaf)?;
            let branch_id = context.create_detached(TestBranch)?;
            context.set_children(branch_id.into(), vec![leaf_id.into()])?;
            context.set_children(context.node_id(), vec![branch_id.into()])?;
            Ok(branch_id)
        })?;

        let call = TestLeaf::call_c_leaf();
        let result = canopy.with_context(branch_id, |context| Ok(context.dispatch(&call)))??;
        assert_eq!(result, ArgValue::Null);
        assert_eq!(state_path(), vec!["test_leaf.c_leaf()"]);

        Ok(())
    }

    #[test]
    fn node_dispatch_reports_no_target() -> Result<()> {
        let mut canopy = CanopyBuilder::new()
            .configure(|setup| setup.add_commands::<TestLeaf>())
            .build()?;
        let call = TestLeaf::call_c_leaf();

        let err = canopy
            .with_root_context(|context| Ok(context.dispatch(&call)))?
            .unwrap_err();
        let owner_name = TestLeaf::spec_c_leaf().owner;

        assert!(matches!(
            err,
            CommandError::NoTarget { ref id, ref owner }
                if id == call.id.0 && owner == owner_name
        ));

        Ok(())
    }

    #[test]
    fn command_resolver_matches_dispatch_targets() -> Result<()> {
        let mut canopy = CanopyBuilder::new()
            .configure(|setup| {
                setup.add_commands::<TestLeaf>()?;
                setup.add_commands::<TestBranch>()
            })
            .build()?;
        let (first_leaf, branch_id) = canopy.with_root_context(|context| {
            let first_leaf = context.create_detached(TestLeaf)?;
            let second_leaf = context.create_detached(TestLeaf)?;
            let branch_id = context.create_detached(TestBranch)?;
            context.set_children(
                branch_id.into(),
                vec![first_leaf.into(), second_leaf.into()],
            )?;
            context.set_children(context.node_id(), vec![branch_id.into()])?;
            Ok((first_leaf, branch_id))
        })?;

        let availability = canopy.command_availability(CommandTarget::From(branch_id.into()))?;
        let leaf_availability = availability
            .iter()
            .find(|availability| availability.spec.id == TestLeaf::spec_c_leaf().id)
            .expect("leaf command availability");
        assert_eq!(
            leaf_availability.resolution,
            Some(CommandResolution::Subtree {
                target: first_leaf.into()
            })
        );

        let availability = canopy.command_availability(CommandTarget::From(first_leaf.into()))?;
        let branch_availability = availability
            .iter()
            .find(|availability| availability.spec.id == TestBranch::spec_c_branch().id)
            .expect("branch command availability");
        assert_eq!(
            branch_availability.resolution,
            Some(CommandResolution::Ancestor {
                target: branch_id.into()
            })
        );

        Ok(())
    }

    #[derive(Debug, Clone, PartialEq, CommandEnum)]
    enum Mode {
        Fast,
        Slow,
        ExtraFast,
    }

    #[test]
    fn command_enum_round_trip() {
        assert_eq!(
            Mode::Fast.to_arg_value(),
            ArgValue::String("fast".to_string())
        );
        assert_eq!(
            Mode::ExtraFast.to_arg_value(),
            ArgValue::String("extra_fast".to_string())
        );
        for (name, expected) in [
            ("slow", Mode::Slow),
            ("Slow", Mode::Slow),
            ("extra_fast", Mode::ExtraFast),
            ("EXTRA_FAST", Mode::ExtraFast),
        ] {
            let decoded = Mode::from_arg_value(&ArgValue::String(name.to_string())).unwrap();
            assert_eq!(decoded, expected);
        }
    }

    #[test]
    fn command_enum_unknown_variant_errors() {
        let err = Mode::from_arg_value(&ArgValue::String("turbo".to_string())).unwrap_err();
        assert!(matches!(err, CommandError::Conversion { .. }));
    }

    #[test]
    fn u32_encodes_as_uint() {
        let value = (123u32).to_arg_value();
        assert!(matches!(value, ArgValue::UInt(_)));
        let back = u32::from_arg_value(&value).expect("u32 round-trip from ArgValue::UInt");
        assert_eq!(back, 123);
    }

    struct Tester {
        scroll: usize,
        hits: usize,
        last_event: Option<Event>,
    }

    #[derive_commands]
    impl Tester {
        fn new() -> Self {
            Self {
                scroll: 0,
                hits: 0,
                last_event: None,
            }
        }

        #[command]
        fn set_scroll(&mut self, _ctx: &mut dyn Context, scroll_count: usize) {
            self.scroll = scroll_count;
        }

        #[command]
        fn needs_event(&mut self, event: Event) {
            self.last_event = Some(event);
            self.hits += 1;
        }
    }

    #[test]
    fn positional_arity_mismatch() {
        let mut tester = Tester::new();
        let args = CommandArgs::default();
        let err = with_ctx(|ctx| {
            (Tester::spec_set_scroll().invoke)(&mut tester as &mut dyn Any, ctx, &args)
        })
        .unwrap_err();

        assert!(matches!(
            err,
            CommandError::ArityMismatch {
                expected: 1,
                got: 0
            }
        ));
    }

    #[test]
    fn type_mismatch_reports_param() {
        let mut tester = Tester::new();
        let args = CommandArgs::Positional(vec![ArgValue::String("bad".to_string())]);
        let err = with_ctx(|ctx| {
            (Tester::spec_set_scroll().invoke)(&mut tester as &mut dyn Any, ctx, &args)
        })
        .unwrap_err();

        assert!(matches!(
            err,
            CommandError::TypeMismatch { ref param, expected, ref got }
                if param == "scroll_count" && expected == "usize" && got == "String"
        ));
    }

    #[test]
    fn unknown_named_args_error() {
        let mut tester = Tester::new();
        let mut map = BTreeMap::new();
        map.insert("unknown".to_string(), ArgValue::Int(1));
        let args = CommandArgs::Named(map);
        let err = with_ctx(|ctx| {
            (Tester::spec_set_scroll().invoke)(&mut tester as &mut dyn Any, ctx, &args)
        })
        .unwrap_err();

        assert!(matches!(
            err,
            CommandError::UnknownNamedArg { ref name, .. } if name == "unknown"
        ));
    }

    #[test]
    fn normalized_named_args_bind() {
        let mut tester = Tester::new();
        let mut map = BTreeMap::new();
        map.insert("Scroll-Count".to_string(), ArgValue::Int(3));
        let args = CommandArgs::Named(map);
        let out = with_ctx(|ctx| {
            (Tester::spec_set_scroll().invoke)(&mut tester as &mut dyn Any, ctx, &args)
        })
        .unwrap();

        assert_eq!(out, ArgValue::Null);
        assert_eq!(tester.scroll, 3);
    }

    #[test]
    fn missing_injected_value_errors() {
        let mut tester = Tester::new();
        let args = CommandArgs::default();
        let err = with_ctx(|ctx| {
            (Tester::spec_needs_event().invoke)(&mut tester as &mut dyn Any, ctx, &args)
        })
        .unwrap_err();

        assert!(matches!(
            err,
            CommandError::MissingInjected { ref param, expected }
                if param == "event" && expected == "Event"
        ));
        assert_eq!(tester.hits, 0);
    }
    struct TargetCounter {
        count: i64,
        enabled: bool,
    }

    #[derive_commands]
    impl TargetCounter {
        fn can_increment(&self, _ctx: &dyn ViewContext) -> Result<CommandStatus> {
            Ok(if self.enabled {
                CommandStatus::Enabled
            } else {
                CommandStatus::Disabled("counter paused".into())
            })
        }

        #[command(enabled = "can_increment")]
        fn increment(&mut self, amount: i64) {
            self.count += amount;
        }
    }

    impl Widget for TargetCounter {
        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            true
        }
    }

    #[test]
    fn exact_from_and_focus_targets_share_discovery_and_recheck_status() -> Result<()> {
        let mut app = CanopyBuilder::new()
            .configure(|setup| setup.add_commands::<TargetCounter>())
            .build()?;
        let (first, second) = app.with_root_context(|ctx| {
            let first = ctx.add_child(
                ctx.node_id(),
                TargetCounter {
                    count: 0,
                    enabled: true,
                },
            )?;
            let second = ctx.add_child(
                ctx.node_id(),
                TargetCounter {
                    count: 0,
                    enabled: true,
                },
            )?;
            ctx.set_focus(second.into())?;
            Ok((first, second))
        })?;
        let call = TargetCounter::call_increment(2);
        for (target, expected) in [
            (CommandTarget::From(app.root_id()), first),
            (CommandTarget::Focus, second),
            (CommandTarget::Exact(second.into()), second),
        ] {
            let availability = app.command_availability(target)?;
            let command = availability
                .iter()
                .find(|entry| entry.spec.id == call.id)
                .unwrap();
            assert_eq!(
                command.resolution.map(CommandResolution::target),
                Some(expected.into())
            );
            assert_eq!(command.status, Some(CommandStatus::Enabled));
            let call = call.clone().with_target(target);
            app.with_root_context(|ctx| Ok(ctx.dispatch(&call)?))?;
        }
        // A call without a target resolves from the dispatching node.
        app.with_context(second, |ctx| Ok(ctx.dispatch(&call)?))?;
        app.with_root_context(|ctx| {
            ctx.update(first, |counter: &mut TargetCounter| {
                assert_eq!(counter.count, 2)
            })?;
            ctx.update(second, |counter: &mut TargetCounter| {
                assert_eq!(counter.count, 6);
                counter.enabled = false;
            })
        })?;
        let exact = call
            .clone()
            .with_target(CommandTarget::Exact(second.into()));
        app.with_root_view(|ctx| {
            assert_eq!(
                ctx.command_status(&exact)?,
                CommandStatus::Disabled("counter paused".into())
            );
            Ok::<_, Error>(())
        })?;
        let err = app
            .with_root_context(|ctx| Ok(ctx.dispatch(&exact)))?
            .unwrap_err();
        assert!(matches!(err, CommandError::Disabled { reason, .. } if reason == "counter paused"));
        let err = app
            .with_root_context(|ctx| Ok(ctx.dispatch_exact(ctx.root_id(), &call)))?
            .unwrap_err();
        assert!(matches!(err, CommandError::WrongOwner { .. }));
        app.with_root_context(|ctx| ctx.remove_subtree(second.into()))?;
        let err = app
            .with_root_context(|ctx| Ok(ctx.dispatch(&exact)))?
            .unwrap_err();
        assert!(matches!(err, CommandError::InvalidNode { .. }));
        Ok(())
    }

    /// A counter whose node name its parent chooses.
    struct NamedCounter {
        /// Name of the node.
        name: &'static str,
        /// How often the counter was bumped.
        count: i64,
    }

    #[derive_commands]
    impl NamedCounter {
        fn new(name: &'static str) -> Self {
            Self { name, count: 0 }
        }

        /// Count once more, and return the count.
        #[command]
        fn bump(&mut self) -> i64 {
            self.count += 1;
            self.count
        }
    }

    impl Widget for NamedCounter {
        fn name(&self) -> NodeName {
            NodeName::convert(self.name)
        }

        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            true
        }
    }

    /// A widget with a command of its own, whose node takes the name of
    /// another widget's owner.
    struct Impostor;

    #[derive_commands]
    impl Impostor {
        /// Do nothing.
        #[command]
        fn idle(&self) {}
    }

    impl Widget for Impostor {
        fn name(&self) -> NodeName {
            NodeName::convert("named_counter")
        }
    }

    /// Build an application with the commands of the counter and its impostor.
    fn named_app() -> Result<Canopy> {
        CanopyBuilder::new()
            .configure(|setup| {
                setup.add_commands::<NamedCounter>()?;
                setup.add_commands::<Impostor>()
            })
            .build()
    }

    #[test]
    fn a_command_reaches_its_widget_whatever_the_node_is_called() -> Result<()> {
        let mut app = named_app()?;
        let counter = app.with_root_context(|ctx| {
            let counter = ctx.add_child(ctx.node_id(), NamedCounter::new("renamed"))?;
            ctx.set_focus(counter.into())?;
            Ok(counter)
        })?;
        let call = NamedCounter::call_bump();
        for (count, target) in [
            CommandTarget::Exact(counter.into()),
            CommandTarget::From(app.root_id()),
            CommandTarget::Focus,
        ]
        .into_iter()
        .enumerate()
        {
            let availability = app.command_availability(target)?;
            let listed = availability
                .iter()
                .find(|entry| entry.spec.id == call.id)
                .expect("the command is listed");
            assert_eq!(
                listed.resolution.map(CommandResolution::target),
                Some(counter.into()),
                "{target:?}"
            );
            let bumped =
                app.with_root_context(|ctx| Ok(ctx.dispatch(&call.clone().with_target(target))?))?;
            assert_eq!(bumped, ArgValue::Int(count as i64 + 1), "{target:?}");
        }

        let bumped = app.eval_script(
            r#"
            local node = assert(canopy.find_node("**/renamed"))
            assert(canopy.target("named_counter") == node)
            canopy.call_exact(node, "named_counter::bump")
            canopy.call_from(node, "named_counter::bump")
            canopy.call_focus("named_counter::bump")
            return named_counter.bump()
            "#,
        )?;
        assert_eq!(bumped, ArgValue::Int(7));
        Ok(())
    }

    #[test]
    fn a_renamed_widget_takes_no_command_while_it_is_hidden() -> Result<()> {
        let mut app = named_app()?;
        let call = NamedCounter::call_bump();
        app.with_root_context(|ctx| {
            let counter = ctx.add_child(ctx.node_id(), NamedCounter::new("renamed"))?;
            ctx.set_hidden(counter.into(), true)?;
            assert!(matches!(
                ctx.dispatch(&call),
                Err(CommandError::NoTarget { .. })
            ));
            // An exact target names its node outright.
            assert_eq!(ctx.dispatch_exact(counter.into(), &call)?, ArgValue::Int(1));
            Ok(())
        })
    }

    #[test]
    fn a_node_named_after_another_owner_does_not_take_its_commands() -> Result<()> {
        let mut app = named_app()?;
        let call = NamedCounter::call_bump();
        app.with_root_context(|ctx| {
            let impostor = ctx.add_child(ctx.node_id(), Impostor)?;
            ctx.add_child(ctx.node_id(), NamedCounter::new("renamed"))?;
            assert!(matches!(
                ctx.dispatch_exact(impostor.into(), &call),
                Err(CommandError::WrongOwner { .. })
            ));
            assert_eq!(ctx.dispatch(&call)?, ArgValue::Int(1));
            ctx.dispatch_exact(impostor.into(), &Impostor::call_idle())?;
            Ok(())
        })
    }

    /// The items of a [`Tray`].
    trait Item: 'static {
        /// What the tray holds.
        const KIND: &'static str;
        /// How many items the tray holds.
        const HELD: i64;
    }

    struct Cup;

    impl Item for Cup {
        const KIND: &'static str = "cup";
        const HELD: i64 = 100;
    }

    struct Plate;

    impl Item for Plate {
        const KIND: &'static str = "plate";
        const HELD: i64 = 3;
    }

    /// A widget that is generic over its items, so each item type is a widget
    /// type with commands of its own.
    struct Tray<T> {
        /// How many items were taken.
        taken: i64,
        item: PhantomData<T>,
    }

    #[derive_commands]
    impl<T: Item> Tray<T> {
        fn new() -> Self {
            Self {
                taken: 0,
                item: PhantomData,
            }
        }

        fn can_take(&self, _ctx: &dyn ViewContext) -> Result<CommandStatus> {
            Ok(if self.taken < T::HELD {
                CommandStatus::Enabled
            } else {
                CommandStatus::Disabled(format!("no {} is left", T::KIND))
            })
        }

        /// Take items, and return what they are and how many were taken.
        #[command(enabled = "can_take")]
        fn take(&mut self, count: i64) -> String {
            self.taken += count;
            format!("{} {}", T::KIND, self.taken)
        }
    }

    impl<T: Item> Widget for Tray<T> {
        fn name(&self) -> NodeName {
            NodeName::convert("tray")
        }

        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            true
        }
    }

    /// Register the commands of a tray of cups and a tray of plates.
    fn add_trays(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Tray<Cup>>()?;
        setup.add_commands::<Tray<Plate>>()
    }

    /// Return how many items were taken from the tray at `node`.
    fn taken<T: Item>(app: &Canopy, node: TypedId<Tray<T>>) -> Result<i64> {
        app.with_root_view(|ctx| ctx.with_widget(node, |tray: &Tray<T>| Ok(tray.taken)))
    }

    #[test]
    fn each_item_type_of_a_widget_takes_its_own_commands() -> Result<()> {
        let mut app = CanopyBuilder::new().configure(add_trays).build()?;
        let (cups, plates) = app.with_root_context(|ctx| {
            let cups = ctx.add_child(ctx.node_id(), Tray::<Cup>::new())?;
            let plates = ctx.add_child(ctx.node_id(), Tray::<Plate>::new())?;
            ctx.set_focus(plates.into())?;
            Ok((cups, plates))
        })?;
        let (cups, plates) = (NodeId::from(cups), NodeId::from(plates));
        // The types share one identifier and one contract.
        assert_eq!(Tray::<Cup>::call_take(1), Tray::<Plate>::call_take(1));
        let call = Tray::<Cup>::call_take(1);
        for (target, node, taken) in [
            (CommandTarget::Exact(cups), cups, "cup 1"),
            (CommandTarget::Exact(plates), plates, "plate 1"),
            (CommandTarget::From(cups), cups, "cup 2"),
            (CommandTarget::From(plates), plates, "plate 2"),
            // The search meets the cups first.
            (CommandTarget::From(app.root_id()), cups, "cup 3"),
            (CommandTarget::Focus, plates, "plate 3"),
        ] {
            let availability = app.command_availability(target)?;
            let listed = availability
                .iter()
                .find(|entry| entry.spec.id == call.id)
                .expect("the command is listed");
            assert_eq!(
                listed.resolution.map(CommandResolution::target),
                Some(node),
                "{target:?}"
            );
            assert_eq!(listed.status, Some(CommandStatus::Enabled), "{target:?}");
            let result =
                app.with_root_context(|ctx| Ok(ctx.dispatch(&call.clone().with_target(target))?))?;
            assert_eq!(result, ArgValue::String(taken.into()), "{target:?}");
        }

        // Each type judges its own state.
        app.with_root_context(|ctx| {
            let exact = |node| call.clone().with_target(CommandTarget::Exact(node));
            assert_eq!(ctx.command_status(&exact(cups))?, CommandStatus::Enabled);
            assert_eq!(
                ctx.command_status(&exact(plates))?,
                CommandStatus::Disabled("no plate is left".into())
            );
            assert!(matches!(
                ctx.dispatch(&exact(plates)),
                Err(CommandError::Disabled { reason, .. }) if reason == "no plate is left"
            ));
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn posts_bindings_and_scripts_reach_each_item_type_of_a_widget() -> Result<()> {
        let mut harness = Harness::builder(Tray::<Cup>::new())
            .configure(add_trays)
            .script(
                "trays",
                r#"
                canopy.keymap({
                    path = "tray",
                    { key = "t", description = "Take one", action = command.tray.take(1) },
                    {
                        key = "u",
                        description = "Take one from a script",
                        action = function()
                            tray.take(1)
                        end,
                    },
                })
                "#,
            )
            .size(10, 4)
            .build()?;
        let (cups, plates) = harness.canopy.with_root_context(|ctx| {
            let cups = ctx.add_child(ctx.node_id(), Tray::<Cup>::new())?;
            let plates = ctx.add_child(ctx.node_id(), Tray::<Plate>::new())?;
            Ok((cups, plates))
        })?;
        for node in [cups.into(), plates.into()] {
            harness.canopy.with_root_context(|ctx| {
                ctx.set_focus(node)?;
                ctx.post(&Tray::<Cup>::call_take(1).with_target(CommandTarget::Exact(node)))
            })?;
            harness.key('t')?;
        }
        assert_eq!(taken(&harness.canopy, cups)?, 2);
        assert_eq!(taken(&harness.canopy, plates)?, 2);

        harness.canopy.with_root_context(|ctx| {
            ctx.set_focus(plates.into())?;
            Ok(())
        })?;
        harness.key('u')?;
        assert_eq!(taken(&harness.canopy, plates)?, 3);
        assert_eq!(harness.canopy.notices(), []);

        let results = harness.canopy.eval_script(
            r#"
            local trays = canopy.find_nodes("*/tray")
            local cups = trays[1]
            return {
                canopy.call_exact(cups, "tray::take", 1),
                canopy.call_from(cups, "tray::take", 1),
                canopy.call_named("tray::take", { count = 1 }, { kind = "exact", node = cups }),
            }
            "#,
        )?;
        assert_eq!(
            results,
            ArgValue::Array(
                ["cup 3", "cup 4", "cup 5"]
                    .map(|taken| ArgValue::String(taken.into()))
                    .into()
            )
        );
        Ok(())
    }

    #[test]
    fn a_widget_of_an_unregistered_type_takes_no_command() -> Result<()> {
        let mut app = CanopyBuilder::new()
            .configure(|setup| setup.add_commands::<Tray<Cup>>())
            .build()?;
        let call = Tray::<Cup>::call_take(1);
        let plates =
            app.with_root_context(|ctx| ctx.add_child(ctx.node_id(), Tray::<Plate>::new()))?;
        // The node has the name of the owner, but no definition of the command
        // takes its widget.
        for target in [
            CommandTarget::Exact(plates.into()),
            CommandTarget::From(app.root_id()),
        ] {
            let call = call.clone().with_target(target);
            let error = app
                .with_root_context(|ctx| Ok(ctx.dispatch(&call)))?
                .unwrap_err();
            assert!(
                matches!(error, CommandError::UnregisteredType { node, .. } if node == plates.into()),
                "{target:?}: {error}"
            );
            assert!(error.to_string().contains("registered no commands"));
            assert_eq!(
                app.with_root_view(|ctx| ctx.command_status(&call))?,
                CommandStatus::Disabled(error.to_string())
            );
        }
        let error = app
            .eval_script(r#"return tray.take(1)"#)
            .expect_err("no tray takes the command");
        assert!(matches!(
            error,
            Error::ScriptStructured {
                kind: ScriptErrorKind::UnregisteredType,
                ..
            }
        ));
        assert_eq!(
            app.eval_script(r#"return canopy.target("tray")"#)?,
            ArgValue::Null
        );

        // A search passes it, and ends at a tray that takes the command.
        app.with_root_context(|ctx| {
            ctx.add_child(ctx.node_id(), Tray::<Cup>::new())?;
            assert_eq!(ctx.dispatch(&call)?, ArgValue::String("cup 1".into()));
            Ok(())
        })?;
        assert_eq!(taken(&app, plates)?, 0);
        Ok(())
    }

    #[test]
    fn a_binding_passes_a_widget_of_an_unregistered_type() -> Result<()> {
        let script = r#"
            canopy.keymap({
                path = "tray",
                { key = "t", description = "Take one", action = command.tray.take(1) },
            })
            "#;
        let mut harness = Harness::builder(Tray::<Cup>::new())
            .configure(|setup| setup.add_commands::<Tray<Cup>>())
            .script("trays", script)
            .size(10, 4)
            .build()?;
        let plates = harness.canopy.with_root_context(|ctx| {
            let plates = ctx.add_child(ctx.node_id(), Tray::<Plate>::new())?;
            ctx.set_focus(plates.into())?;
            Ok(plates)
        })?;
        // The binding matches at the plates, and its command goes to the cups.
        harness.key('t')?;
        assert_eq!(taken(&harness.canopy, plates)?, 0);
        harness.with_root_widget(|cups: &mut Tray<Cup>| assert_eq!(cups.taken, 1));

        // With no other tray, the binding is dormant and the key does nothing.
        let mut harness = Harness::builder(Tray::<Plate>::new())
            .configure(|setup| setup.add_commands::<Tray<Cup>>())
            .script("trays", script)
            .size(10, 4)
            .build()?;
        harness.key('t')?;
        harness.with_root_widget(|plates: &mut Tray<Plate>| assert_eq!(plates.taken, 0));
        assert_eq!(harness.canopy.notices(), []);
        Ok(())
    }

    /// A widget with a number, which each number type decodes for itself.
    struct Meter<N> {
        value: Option<N>,
    }

    #[derive_commands]
    impl<N: CommandType + FromArgValue + ToArgValue + Copy + 'static> Meter<N> {
        /// Set the number.
        #[command]
        fn set(&mut self, value: N) {
            self.value = Some(value);
        }
    }

    impl<N: 'static> Widget for Meter<N> {
        fn name(&self) -> NodeName {
            NodeName::convert("meter")
        }
    }

    #[test]
    fn an_argument_converts_as_the_type_of_the_target_takes_it() -> Result<()> {
        let mut app = CanopyBuilder::new()
            .configure(|setup| {
                setup.add_commands::<Meter<u8>>()?;
                setup.add_commands::<Meter<u32>>()
            })
            .build()?;
        let (small, large) = app.with_root_context(|ctx| {
            let small = ctx.add_child(ctx.node_id(), Meter::<u8> { value: None })?;
            let large = ctx.add_child(ctx.node_id(), Meter::<u32> { value: None })?;
            Ok((small, large))
        })?;
        let call = Meter::<u32>::call_set(300);
        app.with_root_context(|ctx| {
            let exact = |node| call.clone().with_target(CommandTarget::Exact(node));
            ctx.dispatch(&exact(large.into()))?;
            assert!(matches!(
                ctx.dispatch(&exact(small.into())),
                Err(CommandError::Conversion { .. })
            ));
            ctx.post(&exact(large.into()))?;
            assert!(matches!(
                ctx.post(&exact(small.into())),
                Err(Error::Command(CommandError::Conversion { .. }))
            ));
            ctx.with_widget(large, |meter: &Meter<u32>| {
                assert_eq!(meter.value, Some(300));
                Ok(())
            })
        })?;

        // A constructor has no target yet, so it takes what any type takes.
        app.eval_script(r#"command.meter.set(300)"#)?;
        let error = app
            .eval_script(r#"command.meter.set(-1)"#)
            .expect_err("no meter takes a negative number");
        assert!(matches!(
            error,
            Error::ScriptStructured {
                kind: ScriptErrorKind::Conversion,
                ..
            }
        ));
        Ok(())
    }

    /// Trays whose commands do not agree with those of the generic one.
    mod other {
        use canopy::{Widget, derive_commands};

        /// Takes a float.
        pub mod parameter {
            use super::*;

            pub struct Tray;

            #[derive_commands]
            impl Tray {
                /// Take items, and return what they are and how many were
                /// taken.
                #[command]
                fn take(&self, count: f64) -> String {
                    count.to_string()
                }
            }

            impl Widget for Tray {}
        }

        /// Returns nothing.
        pub mod result {
            use super::*;

            pub struct Tray;

            #[derive_commands]
            impl Tray {
                /// Take items, and return what they are and how many were
                /// taken.
                #[command]
                fn take(&self, _count: i64) {}
            }

            impl Widget for Tray {}
        }

        /// Documents the command in other words, and has one more.
        pub mod documentation {
            use super::*;

            pub struct Tray;

            #[derive_commands]
            impl Tray {
                /// Fill the tray.
                #[command]
                fn fill(&self) {}

                /// Take from this tray.
                #[command]
                fn take(&self, count: i64) -> String {
                    count.to_string()
                }
            }

            impl Widget for Tray {}
        }
    }

    #[test]
    fn types_that_share_a_command_must_agree_on_its_contract() -> Result<()> {
        /// Build an application with the commands of a tray of cups and of `T`.
        fn build_with<T: CommandNode + 'static>() -> Result<Canopy> {
            CanopyBuilder::new()
                .configure(|setup| {
                    setup.add_commands::<Tray<Cup>>()?;
                    setup.add_commands::<T>()
                })
                .build()
        }

        build_with::<Tray<Cup>>()?;
        build_with::<Tray<Plate>>()?;
        for refused in [
            build_with::<other::parameter::Tray>(),
            build_with::<other::result::Tray>(),
            build_with::<other::documentation::Tray>(),
        ] {
            assert!(matches!(
                refused.err(),
                Some(Error::Command(CommandError::ConflictingCommand { id })) if id == "tray::take"
            ));
        }

        // A refused type registers none of its commands.
        let mut app = CanopyBuilder::new()
            .configure(|setup| {
                setup.add_commands::<Tray<Cup>>()?;
                setup
                    .add_commands::<other::documentation::Tray>()
                    .expect_err("the documentation differs");
                Ok(())
            })
            .build()?;
        let commands = app.command_availability(CommandTarget::Focus)?;
        assert_eq!(
            commands
                .iter()
                .map(|entry| entry.spec.id.0)
                .collect::<Vec<_>>(),
            ["tray::take"]
        );
        let error = app
            .with_root_context(|ctx| {
                let refused = ctx.add_child(ctx.node_id(), other::documentation::Tray)?;
                Ok(ctx.dispatch_exact(refused.into(), &Tray::<Cup>::call_take(1)))
            })?
            .unwrap_err();
        assert!(matches!(error, CommandError::UnregisteredType { .. }));
        Ok(())
    }
}
