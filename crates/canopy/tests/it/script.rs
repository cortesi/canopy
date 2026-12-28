//! Luau scripting framework and command integration tests.

#[cfg(test)]
mod tests {
    use std::{cell::Cell, fs, path::Path, rc::Rc, time::Duration};

    use canopy::{
        Canopy, CanopyBuilder, Context, EventOutcome, NodeId, Register, ScriptRecord, Setup,
        ViewContext, Widget,
        commands::{ArgValue, CommandTarget},
        derive_commands,
        error::{Error, Result, ScriptErrorKind},
        geom::{Line, Size},
        input::{
            BindingAction, BindingOptions, BindingPhase, BindingTier, Event, FrameworkBindingGroup,
            ModalOptions, NavIntent, key::Key, mouse,
        },
        layout::{Layout, LayoutOverride},
        render::Render,
        runtime::TurnInput,
        script::{EvalRequest, ScriptOrigin, ScriptTrust},
        testing::{backend::TestRender, harness::Harness},
    };
    use tempfile::TempDir;

    struct ApiLeaf {
        value: i32,
    }

    #[derive_commands]
    impl ApiLeaf {
        fn new() -> Self {
            Self { value: 0 }
        }

        #[command]
        fn set(&mut self, value: i32) {
            self.value = value;
        }

        /// Add to the value, and keep the sum for
        /// the next call. A negative amount subtracts.
        #[command]
        fn add(&mut self, amount: i32) {
            self.value += amount;
        }

        #[command]
        fn get(&self) -> i32 {
            self.value
        }
    }

    impl Widget for ApiLeaf {
        fn render(&mut self, frame: &mut Render, _ctx: &dyn ViewContext) -> Result<()> {
            frame.text("default", Line::new(0, 0, 8), &self.value.to_string())?;
            Ok(())
        }

        fn on_event(&mut self, event: &Event, _ctx: &mut dyn Context) -> Result<EventOutcome> {
            match event {
                Event::Mouse(mouse::MouseEvent {
                    action: mouse::Action::Down,
                    button: mouse::Button::Left,
                    ..
                }) => {
                    self.value = 21;
                    Ok(EventOutcome::Handle)
                }
                Event::Mouse(mouse::MouseEvent {
                    action: mouse::Action::ScrollDown,
                    ..
                }) => {
                    self.value = 22;
                    Ok(EventOutcome::Handle)
                }
                Event::Mouse(mouse::MouseEvent {
                    action: mouse::Action::Drag,
                    ..
                }) => {
                    self.value = 23;
                    Ok(EventOutcome::Handle)
                }
                Event::Mouse(mouse::MouseEvent {
                    action: mouse::Action::ScrollRight,
                    ..
                }) => {
                    self.value = 24;
                    Ok(EventOutcome::Handle)
                }
                _ => Ok(EventOutcome::Ignore),
            }
        }

        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            true
        }
    }

    impl Register for ApiLeaf {
        fn register(setup: &mut Setup) -> Result<()> {
            setup.add_commands::<Self>()
        }
    }

    struct ApiRoot;

    impl Widget for ApiRoot {
        fn layout(&self) -> Layout {
            Layout::row()
        }

        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            let left = ctx.add_child(ctx.node_id(), ApiLeaf::new())?;
            let right = ctx.add_child(ctx.node_id(), ApiLeaf::new())?;
            ctx.set_layout_override(left, LayoutOverride::fill())?;
            ctx.set_layout_override(right, LayoutOverride::fill())?;
            ctx.set_focus(left)?;
            Ok(())
        }
    }

    impl Register for ApiRoot {
        fn register(setup: &mut Setup) -> Result<()> {
            ApiLeaf::register(setup)
        }
    }

    fn leaf_ids(harness: &Harness) -> Vec<NodeId> {
        harness
            .find_nodes("api_root/api_leaf")
            .expect("valid path filter")
    }

    fn leaf_values(harness: &mut Harness) -> Vec<i32> {
        leaf_ids(harness)
            .into_iter()
            .map(|node| harness.with_widget::<ApiLeaf, _>(node, |leaf| leaf.value))
            .collect()
    }

    /// Return a temporary directory that removes itself when the test ends.
    fn test_dir() -> TempDir {
        tempfile::tempdir().expect("create test directory")
    }

    fn write_script(path: &Path, source: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create script parent");
        }
        fs::write(path, source).expect("write script");
    }

    /// Start an application that registers [`ApiLeaf`] and mounts one leaf
    /// under the root.
    fn leaf_builder() -> CanopyBuilder {
        CanopyBuilder::new()
            .configure(ApiLeaf::register)
            .assemble(|canopy| {
                canopy.with_root_context(|context| {
                    let leaf = context.create_detached(ApiLeaf::new())?;
                    context.set_children(context.node_id(), vec![leaf.into()])
                })
            })
    }

    fn raw_canopy_with_leaf() -> Result<Canopy> {
        leaf_builder().build()
    }

    /// Return how many journal entries came from startup sources.
    fn startup_runs(canopy: &Canopy) -> usize {
        canopy
            .script_journal()
            .iter()
            .filter(|entry| matches!(entry.origin, ScriptOrigin::Startup(_)))
            .count()
    }

    #[test]
    fn framework_functions_are_available_from_luau() -> Result<()> {
        let mut harness = Harness::builder(ApiRoot)
            .register::<ApiRoot>()
            .size(20, 5)
            .build()?;
        harness.render()?;

        harness.script(
            r#"
            local root = canopy.root()
            local root_info = canopy.node_info(root)
            canopy.assert(root_info.name == "api_root", "root node should expose the widget name")
            canopy.assert(root_info.parent == nil, "root should not have a parent")

            local leaves = canopy.find_nodes("api_root/api_leaf")
            canopy.assert(#leaves == 2, "expected two focusable leaves")
            local first = leaves[1]
            local second = leaves[2]

            canopy.assert(
                canopy.find_node("api_root/api_leaf") == first,
                "find_node should return the first matching leaf"
            )
            canopy.assert(canopy.node_info(first).parent == root, "leaf parent should be the root")

            local children = root_info.children
            canopy.assert(#children == 2, "root should expose both children")
            canopy.assert(children[1] == first, "first child should match the first leaf")
            canopy.assert(children[2] == second, "second child should match the second leaf")

            canopy.assert(canopy.focused() ~= nil, "a leaf should be focused after mount")
            canopy.set_focus(first)
            canopy.assert(canopy.focused() == first, "focus should move to the first leaf")
            canopy.assert(api_leaf.get() == 0, "focused dispatch should hit the first leaf")

            canopy.run(command.api_leaf.set(9), second)
            canopy.assert(canopy.run(command.api_leaf.get(), second) == 9, "run should target a node")
            canopy.assert(api_leaf.get() == 0, "focused dispatch should remain on the first leaf")

            canopy.set_focus(second)
            canopy.assert(canopy.focused() == second, "focus should move to the second leaf")

            canopy.move_focus("prev")
            canopy.assert(canopy.focused() == first, "focus_prev should move back to the first leaf")
            canopy.move_focus("next")
            canopy.assert(canopy.focused() == second, "focus_next should move to the second leaf")
            canopy.set_focus(first)
            canopy.move_focus("right")
            canopy.assert(canopy.focused() == second, "focus_dir right should move to the second leaf")

            canopy.send_click({ x = 1, y = 1 })
            canopy.assert(
                canopy.run(command.api_leaf.get(), first) == 21,
                "send_click should dispatch a left click to the target node"
            )
            canopy.send_mouse("ScrollDown", { x = 1, y = 1 })
            canopy.assert(
                canopy.run(command.api_leaf.get(), first) == 22,
                "send_mouse should dispatch a scroll event to the target node"
            )
            canopy.send_mouse("ScrollRight", { x = 1, y = 1 })
            canopy.assert(
                canopy.run(command.api_leaf.get(), first) == 24,
                "send_mouse should dispatch horizontal wheel steps"
            )
            canopy.send_drag({ x = 1, y = 1 }, { x = 2, y = 1 })
            canopy.assert(
                canopy.run(command.api_leaf.get(), first) == 23,
                "send_drag should press, drag, and release"
            )
        "#,
        )?;

        assert_eq!(leaf_values(&mut harness), vec![23, 9]);
        Ok(())
    }

    #[test]
    fn luau_bindings_replace_unbind_and_clear_correctly() -> Result<()> {
        let mut harness = Harness::builder(ApiRoot)
            .register::<ApiRoot>()
            .size(20, 5)
            .build()?;
        harness.render()?;

        harness.canopy.eval_script(
            r#"
            local leaves = canopy.find_nodes("api_root/api_leaf")
            canopy.set_focus(leaves[1])

            canopy.bind({ key = "x", description = "old", action = function() api_leaf.set(3) end })
            canopy.bind({ key = "x", description = "new", action = function() api_leaf.set(7) end })

            local short_lived = canopy.bind({ key = "u", description = "Short-lived binding", action = function() api_leaf.set(99) end })
            canopy.assert(canopy.unbind(short_lived) == 1, "bind returns what unbind takes")
            canopy.assert(canopy.unbind(short_lived[1]) == 0, "a removed binding is no error")
            canopy.assert(canopy.unbind({}) == 0)
        "#,
        )?;

        harness.script(r#"canopy.send_key("x")"#)?;
        assert_eq!(leaf_values(&mut harness), vec![7, 0]);

        harness.script(r#"canopy.send_key("u")"#)?;
        assert_eq!(leaf_values(&mut harness), vec![7, 0]);

        harness.canopy.eval_script(
            r#"
            canopy.bind({ key = "z", description = "Set value", action = function() api_leaf.set(15) end })
            canopy.assert(canopy.unbind_key("z") == 1)
            canopy.assert(canopy.unbind_key("z") == 0, "an unbound key is no error")
        "#,
        )?;
        harness.script(r#"canopy.send_key("z")"#)?;
        assert_eq!(leaf_values(&mut harness), vec![7, 0]);

        harness.canopy.eval_script(
            r#"
            canopy.bind({ key = "c", description = "Set value", action = function() api_leaf.set(21) end })
            canopy.clear_bindings()
        "#,
        )?;
        harness.script(r#"canopy.send_key("c")"#)?;
        assert_eq!(leaf_values(&mut harness), vec![7, 0]);

        Ok(())
    }

    #[test]
    fn command_values_bind_keys_and_mouse_and_report_their_arguments() -> Result<()> {
        let mut harness = Harness::builder(ApiRoot)
            .register::<ApiRoot>()
            .size(20, 5)
            .build()?;
        harness.render()?;
        harness.canopy.eval_script(
            r#"
            local leaves = canopy.find_nodes("api_root/api_leaf")
            canopy.set_focus(leaves[1])
            local ids = canopy.bind({ key = "x", description = "Set three", action = command.api_leaf.set(3) })
            canopy.keymap({ { mouse = "ScrollUp", description = "Set five", action = command.api_leaf.set(5) } })
            local found = false
            for _, binding in canopy.bindings() do
                if binding.id == ids[1] then
                    local bound = binding.command
                    found = binding.action == "command"
                        and bound ~= nil
                        and bound.id == "api_leaf::set"
                        and bound.arguments[1] == 3
                        and binding.phase == "after_widget"
                end
            end
            canopy.assert(found, "a command binding reports its command and arguments")
            canopy.assert(
                tostring(command.api_leaf.set(3)) == "api_leaf::set(3)",
                "a CommandCall prints its command and arguments"
            )
            canopy.assert(command.api_leaf.set(3) == command.api_leaf.set(3), "equal calls compare equal")
            "#,
        )?;
        harness.script(r#"canopy.send_key("x")"#)?;
        assert_eq!(leaf_values(&mut harness), vec![3, 0]);
        harness.script(r#"canopy.send_mouse("ScrollUp", { x = 1, y = 1 })"#)?;
        assert_eq!(leaf_values(&mut harness), vec![5, 0]);
        Ok(())
    }

    #[test]
    fn command_constructors_reject_bad_arguments_before_any_binding_installs() -> Result<()> {
        let mut harness = Harness::builder(ApiRoot)
            .register::<ApiRoot>()
            .size(20, 5)
            .build()?;
        harness.render()?;
        let runtime_type = harness
            .canopy
            .eval_script(
                r#"
                local bad: any = "oops"
                canopy.bind({ key = "x", description = "Bad", action = command.api_leaf.set(bad) })
                "#,
            )
            .expect_err("a string argument for a number parameter must fail");
        assert!(
            runtime_type.to_string().contains("type mismatch"),
            "{runtime_type}"
        );
        let runtime_arity = harness
            .canopy
            .eval_script(
                r#"
                local set: any = command.api_leaf.set
                canopy.bind({ key = "x", description = "Bad", action = set() })
                "#,
            )
            .expect_err("a missing argument must fail");
        assert!(
            runtime_arity.to_string().contains("arity mismatch"),
            "{runtime_arity}"
        );
        for source in [
            // The typechecker rejects a wrong literal argument.
            r#"canopy.bind({ key = "x", description = "Bad", action = command.api_leaf.set("1") })"#,
            // An owner function call runs at once and returns no action.
            r#"canopy.bind({ key = "x", description = "Bad", action = api_leaf.get() })"#,
            // bind_command no longer exists.
            r#"canopy.bind_command("x", { description = "Old" }, "api_leaf::set", 1)"#,
            // An action must be a CommandCall or a function.
            r#"local bad: any = "api_leaf::set"
               canopy.bind({ key = "x", description = "Bad", action = bad })"#,
        ] {
            harness
                .canopy
                .eval_script(source)
                .expect_err("invalid binding action should fail");
        }
        harness.script(r#"canopy.send_key("x")"#)?;
        assert_eq!(leaf_values(&mut harness), vec![0, 0]);
        Ok(())
    }

    #[test]
    fn owner_named_command_fails_api_finalization() -> Result<()> {
        struct Command;

        #[derive_commands]
        impl Command {
            #[command]
            fn run(&self) {}
        }

        impl Widget for Command {}

        let Err(error) = CanopyBuilder::new()
            .configure(|setup| setup.add_commands::<Command>())
            .build()
        else {
            panic!("an owner named command collides with the command global");
        };
        assert!(error.to_string().contains("reserved"), "{error}");
        Ok(())
    }

    #[test]
    fn keymap_installs_every_entry_in_order() -> Result<()> {
        let mut harness = Harness::builder(ApiRoot)
            .register::<ApiRoot>()
            .size(20, 5)
            .build()?;
        harness.render()?;
        harness.canopy.eval_script(
            r#"
            local leaves = canopy.find_nodes("api_root/api_leaf")
            canopy.set_focus(leaves[1])
            local ids = canopy.keymap({
                {
                    key = { "a", "b" },
                    mouse = "ScrollUp",
                    description = "Set one",
                    action = command.api_leaf.set(1),
                },
                { key = "c", description = "Set two", action = function() api_leaf.set(2) end },
            })
            canopy.assert(#ids == 4, "one binding per key and mouse spec")
            for index = 2, #ids do
                canopy.assert(ids[index] > ids[index - 1], "ids follow entry order")
            end
            local sources = {}
            local inputs = {}
            for _, binding in canopy.bindings() do
                for _, id in ids do
                    if binding.id == id then
                        table.insert(sources, binding.source)
                        table.insert(inputs, binding.input)
                    end
                end
            end
            canopy.assert(#sources == 4, "every binding is reported")
            for _, source in sources do
                canopy.assert(source == sources[1], "every binding records the keymap call site")
            end
            canopy.assert(inputs[3] == "ScrollUp", "key bindings come before mouse bindings")
            canopy.assert(#canopy.keymap({}) == 0, "an empty keymap installs nothing")
            "#,
        )?;
        harness.script(r#"canopy.send_key("c")"#)?;
        assert_eq!(leaf_values(&mut harness), vec![2, 0]);
        harness.script(r#"canopy.send_key("b")"#)?;
        assert_eq!(leaf_values(&mut harness), vec![1, 0]);
        harness.script(r#"canopy.send_key("c")"#)?;
        harness.script(r#"canopy.send_mouse("ScrollUp", { x = 1, y = 1 })"#)?;
        assert_eq!(leaf_values(&mut harness), vec![1, 0]);

        // A later keymap replaces an earlier binding with the same selector.
        harness.canopy.eval_script(
            r#"
            canopy.keymap({
                { key = "a", description = "Set nine", action = command.api_leaf.set(9) },
            })
            "#,
        )?;
        harness.script(r#"canopy.send_key("a")"#)?;
        assert_eq!(leaf_values(&mut harness), vec![9, 0]);

        // A keymap puts key and mouse entries in the same phase.
        harness.canopy.eval_script(
            r#"
            canopy.keymap({
                phase = "before_widget",
                { key = "e", description = "Set three", action = command.api_leaf.set(3) },
                { mouse = "ScrollDown", description = "Set four", action = command.api_leaf.set(4) },
            })
            for _, binding in canopy.bindings() do
                if binding.input == "e" or binding.input == "ScrollDown" then
                    canopy.assert(
                        binding.phase == "before_widget",
                        "every entry takes the keymap's phase"
                    )
                end
            end
            "#,
        )?;
        harness.script(r#"canopy.send_mouse("ScrollDown", { x = 1, y = 1 })"#)?;
        assert_eq!(leaf_values(&mut harness), vec![4, 0]);
        Ok(())
    }

    #[test]
    fn keymap_rejects_invalid_input_and_installs_nothing() -> Result<()> {
        let mut harness = Harness::builder(ApiRoot)
            .register::<ApiRoot>()
            .size(20, 5)
            .build()?;
        harness.render()?;
        harness.canopy.eval_script(
            r#"
            local leaves = canopy.find_nodes("api_root/api_leaf")
            canopy.set_focus(leaves[1])
            "#,
        )?;
        for (source, expected) in [
            (
                r#"canopy.keymap({ mdoe = "preview", { key = "x", description = "Set", action = command.api_leaf.set(1) } })"#,
                "",
            ),
            (
                r#"canopy.keymap({ { key = "x", mosue = "ScrollUp", description = "Set", action = command.api_leaf.set(1) } })"#,
                "keymap entry 1 has an unknown field `mosue`",
            ),
            (
                r#"canopy.keymap({ { description = "Set", action = command.api_leaf.set(1) } })"#,
                "keymap entry 1 has neither `key` nor `mouse`",
            ),
            (
                r#"canopy.keymap({ { key = {}, description = "Set", action = command.api_leaf.set(1) } })"#,
                "is an empty array",
            ),
            (
                r#"canopy.keymap({ { key = "Ctrl+", description = "Set", action = command.api_leaf.set(1) } })"#,
                "invalid key spec",
            ),
            (
                r#"canopy.keymap({
                    { key = "x", description = "A", action = command.api_leaf.set(1) },
                    { key = "x", description = "B", action = command.api_leaf.set(2) },
                })"#,
                "keymap entry 2 binds `x` more than once",
            ),
            (
                r#"canopy.keymap({
                    { key = "x", action = command.api_leaf.add(1) },
                    { key = "y", action = command.api_leaf.set(1) },
                })"#,
                "keymap entry 2 needs a `description`",
            ),
            (
                r#"canopy.keymap({ { key = "x", action = function() end } })"#,
                "keymap entry 1 needs a `description`",
            ),
            (
                r#"canopy.keymap({ { key = "x", action = canopy.menu("sets") } })"#,
                "keymap entry 1 needs a `description`",
            ),
            (
                r#"canopy.bind({ key = "x", action = function() end })"#,
                "binding needs a `description`",
            ),
            (
                r#"canopy.keymap({ tier = "global", path = "api_root", { key = "x", description = "Set", action = command.api_leaf.set(1) } })"#,
                "anchored",
            ),
            (
                r#"canopy.keymap({ path = {}, { key = "x", description = "Set", action = command.api_leaf.set(1) } })"#,
                "keymap `path` is an empty array",
            ),
            (
                r#"canopy.keymap({ path = { "a/", "b/", "a/" }, { key = "x", description = "Set", action = command.api_leaf.set(1) } })"#,
                "keymap `path` lists `a/` more than once",
            ),
            (
                r#"canopy.keymap({ path = { "a/", "**b" }, { key = "x", description = "Set", action = command.api_leaf.set(1) } })"#,
                "**b",
            ),
            (
                r#"canopy.keymap({
                    { key = "x", description = "Set", action = command.api_leaf.set(1) },
                    { mouse = "ScrollUp", description = "Up", action = "canopy.nav.up" },
                })"#,
                "keymap entry 2 is invalid",
            ),
            (
                r#"local bad: any = "api_leaf::set"
                   canopy.keymap({ { key = "x", description = "Set", action = bad } })"#,
                "keymap entry 1 uses unregistered intent `api_leaf::set`",
            ),
            (
                r#"local bad: any = "oops"
                   canopy.keymap({ { key = "x", description = "Set", action = command.api_leaf.set(bad) } })"#,
                "type mismatch",
            ),
            (
                r#"local entries: any = { { key = "x", description = "Set", action = command.api_leaf.set(1) } }
                   entries[3] = entries[1]
                   canopy.keymap(entries)"#,
                "dense array",
            ),
        ] {
            let error = harness
                .canopy
                .eval_script(source)
                .expect_err("invalid keymap should fail");
            assert!(error.to_string().contains(expected), "{source}: {error}");
            harness.canopy.eval_script(
                r#"
                for _, binding in canopy.bindings() do
                    canopy.assert(binding.tier == "framework", "nothing is bound")
                end
                "#,
            )?;
        }
        harness.script(r#"canopy.send_key("x")"#)?;
        harness.script(r#"canopy.send_mouse("ScrollUp", { x = 1, y = 1 })"#)?;
        assert_eq!(leaf_values(&mut harness), vec![0, 0]);
        Ok(())
    }

    /// Log each binding of `ids` in id order, as its path, input, and
    /// description.
    const LOG_BINDINGS: &str = r#"
        local function log_bindings(ids: { number })
            for _, id in ids do
                for _, binding in canopy.bindings() do
                    if binding.id == id then
                        canopy.log(binding.path .. " " .. binding.input .. " " .. binding.description)
                    end
                end
            end
        end
    "#;

    /// Run a script that logs, and return the lines that it logged.
    fn logged(harness: &mut Harness, source: &str) -> Result<Vec<String>> {
        let outcome = harness
            .canopy
            .eval(EvalRequest::new(format!("{LOG_BINDINGS}\n{source}")))?;
        let logs = outcome.logs.clone();
        outcome.into_result()?;
        Ok(logs)
    }

    #[test]
    fn each_path_of_an_array_takes_its_own_bindings() -> Result<()> {
        let mut harness = Harness::builder(ApiRoot)
            .register::<ApiRoot>()
            .size(20, 5)
            .build()?;
        harness.render()?;
        let bound = logged(
            &mut harness,
            r#"
            log_bindings(canopy.keymap({
                path = { "**/api_leaf/", "api_root/" },
                { key = { "a", "b" }, mouse = "ScrollUp", description = "Set one", action = command.api_leaf.set(1) },
                { key = "c", description = "Set two", action = function() api_leaf.set(2) end },
            }))
            log_bindings(canopy.bind({
                path = { "stage/", "side/" },
                key = "d",
                mouse = { "LeftDown", "ScrollUp" },
                description = "Set three",
                action = command.api_leaf.set(3),
            }))
            "#,
        )?;
        assert_eq!(
            bound,
            [
                "**/api_leaf/ a Set one",
                "**/api_leaf/ b Set one",
                "**/api_leaf/ ScrollUp Set one",
                "api_root/ a Set one",
                "api_root/ b Set one",
                "api_root/ ScrollUp Set one",
                "**/api_leaf/ c Set two",
                "api_root/ c Set two",
                "stage/ d Set three",
                "stage/ LeftDown Set three",
                "stage/ ScrollUp Set three",
                "side/ d Set three",
                "side/ LeftDown Set three",
                "side/ ScrollUp Set three",
            ]
        );
        harness.script(r#"canopy.send_key("c")"#)?;
        assert_eq!(leaf_values(&mut harness), vec![2, 0]);
        Ok(())
    }

    #[test]
    fn a_global_binding_needs_no_path_under_a_root_of_any_name() -> Result<()> {
        let mut harness = Harness::builder(ApiRoot)
            .register::<ApiRoot>()
            .size(20, 5)
            .build()?;
        harness.render()?;
        let bound = logged(
            &mut harness,
            r#"
            log_bindings(canopy.bind({
                key = "x",
                tier = "global",
                description = "Set six",
                action = command.api_leaf.set(6),
            }))
            "#,
        )?;
        assert_eq!(bound, ["/**/ x Set six"]);
        harness.script(r#"canopy.send_key("x")"#)?;
        assert_eq!(leaf_values(&mut harness), vec![6, 0]);
        Ok(())
    }

    #[test]
    fn a_command_and_an_intent_describe_their_own_bindings() -> Result<()> {
        let mut harness = Harness::builder(ApiRoot)
            .register::<ApiRoot>()
            .size(20, 5)
            .build()?;
        harness.render()?;
        let bound = logged(
            &mut harness,
            r#"
            log_bindings(canopy.keymap({
                { key = "a", action = command.api_leaf.add(1) },
                { key = "b", action = "canopy.nav.up" },
                { key = "c", description = "Add two", action = command.api_leaf.add(2) },
            }))
            "#,
        )?;
        assert_eq!(
            bound,
            [
                " a Add to the value, and keep the sum for the next call",
                " b Move the selection or view up one row",
                " c Add two",
            ]
        );
        Ok(())
    }

    #[test]
    fn a_selector_keeps_the_bindings_of_a_mode_apart() -> Result<()> {
        let mut harness = Harness::builder(ApiRoot)
            .register::<ApiRoot>()
            .size(20, 5)
            .build()?;
        harness.render()?;
        let kept = logged(
            &mut harness,
            r#"
            local add = command.api_leaf.add(1)
            local function bind_all()
                canopy.clear_bindings()
                return {
                    canopy.bind({ key = "d", mouse = "ScrollUp", action = add })[1],
                    canopy.bind({ key = "d", path = "a/", action = add })[1],
                    canopy.bind({ key = "d", tier = "global", action = add })[1],
                    canopy.bind({ key = "d", mouse = "ScrollUp", mode = "menu", action = add })[1],
                }
            end
            local ids = bind_all()
            canopy.assert(canopy.unbind_key("d") == 3)
            log_bindings(ids)
            bind_all()
            canopy.assert(canopy.unbind_key("d", { mode = "menu" }) == 1)
            canopy.assert(canopy.unbind_key("d", { tier = "global" }) == 1)
            canopy.assert(canopy.unbind_key("d", { tier = "default", path = "a/" }) == 1)
            canopy.assert(canopy.unbind_key("d", { path = "b/" }) == 0)
            canopy.assert(canopy.unbind_key("d", { path = "" }) == 1)
            canopy.assert(canopy.unbind_key("d") == 0)
            canopy.assert(canopy.unbind_mouse("ScrollUp") == 1)
            canopy.assert(canopy.unbind_mouse("ScrollUp", { mode = "menu" }) == 1)
            canopy.assert(#canopy.bindings() == 0)
            "#,
        )?;
        assert_eq!(
            kept,
            [" d Add to the value, and keep the sum for the next call"]
        );
        for (source, expected) in [
            (
                r#"canopy.unbind_key("d", { mode = "menu", tier = "global" })"#,
                "takes `mode` or `tier`, not both",
            ),
            (
                r#"local tier: any = "framework"
                   canopy.unbind_key("d", { tier = tier })"#,
                "unknown binding tier",
            ),
            (r#"canopy.unbind_mouse("d")"#, "mouse"),
        ] {
            let error = harness
                .canopy
                .eval_script(source)
                .expect_err("an invalid selector should fail");
            assert!(error.to_string().contains(expected), "{source}: {error}");
        }
        Ok(())
    }

    /// Build an application with framework keys on its leaves: `Escape` and `j`
    /// in the group `test.dialog`, and `d` in `test.extra`.
    fn framework_harness() -> Result<Harness> {
        Harness::builder(ApiRoot)
            .register::<ApiRoot>()
            .configure(|setup| {
                setup
                    .keys(FrameworkBindingGroup::new("test.dialog"), "**/api_leaf/**/")
                    .key("Escape", "Close", ApiLeaf::call_set(0))
                    .key("j", "Down", NavIntent::Down)
                    .bind()?;
                setup
                    .keys(FrameworkBindingGroup::new("test.extra"), "**/api_leaf/**/")
                    .key("d", "Delete", ApiLeaf::call_set(-1))
                    .bind()
            })
            .size(20, 5)
            .build()
    }

    #[test]
    fn a_rebind_moves_the_bindings_of_a_key_and_returns_their_ids() -> Result<()> {
        let mut harness = framework_harness()?;
        harness.render()?;
        let logs = logged(
            &mut harness,
            r#"
            local old = canopy.keymap({
                path = { "**/api_leaf/", "api_root/" },
                phase = "before_widget",
                { key = "d", description = "Set five", action = function() api_leaf.set(5) end },
            })
            local menu = canopy.bind({ key = "d", mode = "menu", description = "In a menu", action = command.api_leaf.set(6) })
            local function record(id: number): BindingInfo?
                for _, binding in canopy.bindings() do
                    if binding.id == id then
                        return binding
                    end
                end
                return nil
            end
            local before = record(old[1])
            local moved = canopy.rebind("d", { "x", "y" })
            log_bindings(moved)
            log_bindings(menu)
            canopy.assert(record(old[1]) == nil, "an old id is dead")
            local after = record(moved[1])
            assert(before and after)
            canopy.assert(after.phase == "before_widget")
            canopy.assert(after.tier == "default")
            canopy.assert(after.source ~= before.source, "the source is the script that moved it")
            log_bindings(canopy.rebind("d", "F2", { group = "test.extra" }))
            log_bindings(canopy.rebind("Escape", { "Escape", "q" }, { group = "test.dialog", path = "**/api_leaf/**/" }))
            canopy.clear_bindings()
            canopy.assert(#canopy.bindings() == 4, "the moved framework keys stay")
            "#,
        )?;
        assert_eq!(
            logs,
            [
                "**/api_leaf/ x Set five",
                "**/api_leaf/ y Set five",
                "api_root/ x Set five",
                "api_root/ y Set five",
                " d In a menu",
                "**/api_leaf/**/ F2 Delete",
                "**/api_leaf/**/ Esc Close",
                "**/api_leaf/**/ q Close",
            ]
        );
        Ok(())
    }

    #[test]
    fn a_failed_rebind_reports_why_and_moves_nothing() -> Result<()> {
        let mut harness = framework_harness()?;
        harness.render()?;
        harness.script(
            r#"
            canopy.bind({ key = "a", description = "Add", action = command.api_leaf.add(1) })
            canopy.bind({ key = "x", path = "log/", description = "Cut", action = command.api_leaf.set(1) })
            canopy.bind({ key = "a", path = "log/", description = "Append", action = command.api_leaf.set(2) })
            "#,
        )?;
        let bindings = r#"
            local out = {}
            for _, binding in canopy.bindings() do
                table.insert(out, binding.id .. " " .. binding.input)
            end
            return table.concat(out, ", ")
        "#;
        let before = harness.canopy.eval_script(bindings)?;
        for (call, expected) in [
            (r#""NoSuchKey", "x""#, "unknown key"),
            (r#""a", "NoSuchKey""#, "unknown key"),
            (r#""a", {}"#, "`to` is an empty array"),
            (r#""a", { "y", "y" }"#, "cannot move to y twice"),
            (
                r#""a", "x""#,
                "x is bound to 'Cut' at path `log/`; unbind it first",
            ),
            (
                r#""a", "y", { path = "tree/" }"#,
                "no binding of a matches path `tree/`",
            ),
            (
                r#""d", "y""#,
                "no binding of d; it is bound in group test.extra",
            ),
            (
                r#""a", "y", { group = "test.dialog" }"#,
                "no binding of a in group test.dialog",
            ),
            (
                r#""a", "y", { group = "dialog" }"#,
                "unknown framework group `dialog`; the groups are test.dialog, test.extra",
            ),
            (
                r#""d", "y", { group = "test.extra", mode = "menu" }"#,
                "takes no `mode` and no `tier`",
            ),
            (
                r#""d", "y", { group = "test.extra", tier = "global" }"#,
                "takes no `mode` and no `tier`",
            ),
            (
                r#""a", "y", { mode = "menu", tier = "global" }"#,
                "takes `mode` or `tier`, not both",
            ),
            (
                r#""Escape", "F10", { group = "test.dialog" }"#,
                r#"Escape is the way out of group test.dialog; keep it, as in { "Escape", "F10" }"#,
            ),
            (
                r#""d", "Escape", { group = "test.extra" }"#,
                "no framework key moves onto it",
            ),
        ] {
            let error = harness
                .canopy
                .eval_script(&format!("canopy.rebind({call})"))
                .expect_err("the move should fail");
            assert!(error.to_string().contains(expected), "{call}: {error}");
            assert_eq!(harness.canopy.eval_script(bindings)?, before, "{call}");
        }
        let error = harness
            .canopy
            .eval_script(r#"canopy.rebind("a", "y", { pth = "log/" } :: any)"#)
            .expect_err("an unknown field should fail");
        assert!(error.to_string().contains("unknown field `pth`"), "{error}");
        Ok(())
    }

    #[test]
    fn a_binding_can_move_its_own_key_as_it_runs() -> Result<()> {
        let mut harness = Harness::builder(ApiRoot)
            .register::<ApiRoot>()
            .size(20, 5)
            .build()?;
        harness.render()?;
        harness.script(
            r#"
            canopy.bind({ key = "a", description = "Move on", action = function()
                canopy.rebind("a", "b")
                api_leaf.add(1)
            end })
            "#,
        )?;
        harness.key('a')?;
        assert_eq!(leaf_values(&mut harness), [1, 0], "the call finishes");
        harness.key('a')?;
        assert_eq!(leaf_values(&mut harness), [1, 0], "the old key is free");
        // Both keys now run the function, and its move of `a` fails while the
        // other binding holds `b`.
        harness.script(r#"canopy.rebind("b", { "a", "b" })"#)?;
        harness.key('b')?;
        assert_eq!(
            leaf_values(&mut harness),
            [1, 0],
            "the call stops at its move"
        );
        harness.script(r#"canopy.unbind_key("b")"#)?;
        harness.key('a')?;
        assert_eq!(leaf_values(&mut harness), [2, 0], "the callback lives on");
        Ok(())
    }

    #[test]
    fn a_failed_startup_puts_back_the_framework_keys_that_it_moved() -> Result<()> {
        let mut canopy = leaf_builder()
            .configure(|setup| {
                setup
                    .keys(FrameworkBindingGroup::new("test.dialog"), "**/api_leaf/**/")
                    .key("j", "Down", NavIntent::Down)
                    .bind()?;
                setup.register_startup_script(
                    "failing",
                    r#"
                    function setup()
                        canopy.rebind("j", "n", { group = "test.dialog" })
                        canopy.assert(#canopy.rebind("n", { "n", "m" }, { group = "test.dialog" }) == 2)
                        error("startup failed")
                    end
                    "#,
                )
            })
            .build()?;
        assert!(
            canopy.turn(TurnInput::Prepare).is_err(),
            "startup execution should fail"
        );
        canopy.eval_script(
            r#"
            local bindings = canopy.bindings()
            canopy.assert(#bindings == 1)
            canopy.assert(bindings[1].input == "j")
            "#,
        )?;
        Ok(())
    }

    #[test]
    fn binding_contract_rejects_missing_or_obsolete_options() -> Result<()> {
        let mut harness = Harness::builder(ApiRoot)
            .register::<ApiRoot>()
            .size(20, 5)
            .build()?;
        harness.render()?;
        for source in [
            r#"canopy.bind("a", { description = "Positional" }, function() end)"#,
            r#"canopy.bind({ description = "No input", action = function() end })"#,
            r#"canopy.bind({ key = "a", description = "No action" })"#,
            r#"canopy.bind({ key = "a", path = {}, description = "No path", action = function() end })"#,
            r#"canopy.bind({ key = "a", action = function() end })"#,
            r#"canopy.bind({ key = "a", description = " ", action = function() end })"#,
            r#"canopy.bind({ key = "a", description = "A", mode = "insert", tier = "global", action = function() end })"#,
            r#"canopy.bind({ key = "a", description = "A", tier = "other", action = function() end })"#,
            r#"canopy.bind_with("a", {}, function() end)"#,
            r#"canopy.bind_mouse("LeftDown", { description = "Removed" }, function() end)"#,
        ] {
            harness
                .canopy
                .eval_script(source)
                .expect_err("invalid binding contract should fail");
        }
        Ok(())
    }

    #[test]
    fn script_registry_reports_framework_records_but_cannot_remove_them() -> Result<()> {
        let bound = Rc::new(Cell::new(None));
        let record = Rc::clone(&bound);
        let mut harness = Harness::builder(ApiRoot)
            .register::<ApiRoot>()
            .configure(move |setup| {
                let group = FrameworkBindingGroup::new("test.framework");
                let id = setup.bind(
                    Key::parse_spec("F1")?,
                    BindingOptions {
                        show_in_help: true,
                        path: Some("/api_root/**/".parse()?),
                        tier: BindingTier::Framework(group),
                        description: "Framework action".to_string(),
                        source: None,
                        phase: Some(BindingPhase::AfterWidget),
                    },
                    BindingAction::Command(ApiLeaf::call_get()),
                )?;
                record.set(Some(id));
                Ok(())
            })
            .size(20, 5)
            .build()?;
        let id = bound.get().expect("the framework binding was installed");
        harness.render()?;

        harness.canopy.eval_script(&format!(
            r#"
            local found = false
            for _, binding in canopy.bindings() do
                if binding.id == {} then
                    found = binding.tier == "framework"
                        and binding.group == "test.framework"
                        and binding.action == "command"
                        and binding.description == "Framework action"
                end
            end
            canopy.assert(found, "framework binding metadata should be complete")
            "#,
            id.as_u64()
        ))?;
        let error = harness
            .canopy
            .eval_script(&format!(
                r#"
                local ids = canopy.bind({{ key = "x", description = "Kept", action = function() end }})
                table.insert(ids, {})
                canopy.unbind(ids)
                "#,
                id.as_u64()
            ))
            .expect_err("scripts must not remove framework records");
        assert!(error.to_string().contains("framework-owned"));
        harness.canopy.eval_script(
            r#"
            canopy.assert(#canopy.bindings() == 2, "a framework id in the list keeps the others")
            canopy.assert(canopy.unbind_key("F1") == 0, "a selector never matches a framework binding")
            "#,
        )?;
        Ok(())
    }

    #[test]
    fn stored_callback_prints_use_fresh_call_options() -> Result<()> {
        let mut harness = Harness::builder(ApiRoot)
            .register::<ApiRoot>()
            .size(20, 5)
            .build()?;
        harness.render()?;
        harness
            .canopy
            .eval_script(r#"canopy.bind({ key = "p", description = "Print callback", action = function() print("callback print") end })"#)?;
        let _ = harness.canopy.take_script_logs();

        harness.key('p')?;
        assert_eq!(
            harness.canopy.take_script_logs(),
            vec!["callback print".to_string()]
        );
        Ok(())
    }

    #[test]
    fn script_find_rejects_invalid_path_filters() -> Result<()> {
        let mut harness = Harness::builder(ApiRoot)
            .register::<ApiRoot>()
            .size(20, 5)
            .build()?;
        harness.render()?;

        let err = harness
            .script(r#"canopy.find_node("api-root")"#)
            .expect_err("invalid path filter should fail");
        assert!(err.to_string().contains("api-root"));

        Ok(())
    }

    #[test]
    fn luau_nested_callbacks_can_unbind_and_dispatch() -> Result<()> {
        let mut harness = Harness::builder(ApiRoot)
            .register::<ApiRoot>()
            .size(20, 5)
            .build()?;
        harness.render()?;

        harness.canopy.eval_script(
            r#"
            local leaves = canopy.find_nodes("api_root/api_leaf")
            canopy.set_focus(leaves[1])

            local nested = 0
            nested = canopy.bind({ key = "n", description = "Nested callback", action = function()
                canopy.unbind(nested)
                canopy.run(command.api_leaf.set(41), leaves[2])
            end })

            local outer = 0
            outer = canopy.bind({ key = "o", description = "Outer callback", action = function()
                canopy.send_key("n")
                api_leaf.set(17)
                canopy.unbind(outer)
            end })
        "#,
        )?;

        harness.script(r#"canopy.send_key("o")"#)?;
        assert_eq!(leaf_values(&mut harness), vec![17, 41]);

        harness.script(
            r#"
            canopy.send_key("o")
            canopy.send_key("n")
        "#,
        )?;
        assert_eq!(leaf_values(&mut harness), vec![17, 41]);

        Ok(())
    }

    #[test]
    fn luau_can_switch_modes() -> Result<()> {
        let mut harness = Harness::builder(ApiRoot)
            .register::<ApiRoot>()
            .size(20, 5)
            .build()?;

        harness.canopy.eval_script(
            r#"
            canopy.enter_mode("insert")
            canopy.assert(canopy.mode() == "insert", "entering should switch the mode")
            canopy.enter_mode("palette")
            canopy.assert(canopy.mode() == "palette", "the newest mode is on top")
            canopy.enter_mode("insert")
            canopy.assert(canopy.mode() == "insert", "entering an active mode moves it to the top")
            local modes = canopy.active_modes()
            canopy.assert(#modes == 2, "one name appears once")
            canopy.assert(modes[1] == "insert" and modes[2] == "palette", "the newest mode comes first")
            canopy.leave_mode("palette")
            canopy.leave_mode("palette")
            canopy.assert(canopy.mode() == "insert", "leaving works from any position, and twice")
            canopy.leave_mode("insert")
            canopy.assert(canopy.mode() == nil, "leaving the last mode returns to the default")
        "#,
        )?;

        assert_eq!(harness.canopy.mode(), None);
        Ok(())
    }

    #[test]
    fn luau_observation_helpers_expose_runtime_state() -> Result<()> {
        let mut harness = Harness::builder(ApiRoot)
            .register::<ApiRoot>()
            .size(20, 5)
            .build()?;
        harness.render()?;

        harness.canopy.eval_script(
            r##"
            canopy.send_key("x")

            canopy.prepare()
            local frame = canopy.snapshot()
            assert(frame)
            local cells = frame.cells
            canopy.assert(#cells > 0, "screen cells should include rows")
            canopy.assert(cells[1][1].fg:sub(1, 1) == "#", "cell fg should be RGB text")

            local region = canopy.screen_text({x = 0, y = 0, w = 8, h = 1})
            canopy.assert(type(region) == "string", "screen region should be text")

            local leaves = canopy.find_nodes("api_root/api_leaf")
            canopy.assert(canopy.screen_text(leaves[1]):find("0") ~= nil, "a node target should crop text")

            local trace = canopy.route_trace()
            canopy.assert(#trace > 0, "route trace should record the injected key")

            local dump = canopy.diagnostic_dump(leaves[1])
            canopy.assert(dump:find("node tree") ~= nil, "diagnostic dump should include the tree")

            local help = canopy.available_bindings()
            canopy.assert(help.focus ~= nil, "help snapshot should include focus")
            canopy.assert(type(help.bindings) == "table", "help snapshot should include bindings")

            local api = canopy.api()
            canopy.assert(api:find("declare canopy") ~= nil, "api text should be script-visible")
        "##,
        )?;

        assert_eq!(harness.canopy.script_journal().len(), 1);
        harness.canopy.eval_script(
            r#"
            local journal = canopy.script_journal()
            canopy.assert(#journal == 1, "previous eval should be journaled")
            canopy.assert(journal[1].ok, "previous eval should have succeeded")
            canopy.assert(#journal[1].assertions > 0, "journal should preserve assertions")
        "#,
        )?;
        assert_eq!(harness.canopy.script_journal().len(), 2);

        Ok(())
    }

    #[test]
    fn script_journal_is_bounded_with_monotonic_ids() -> Result<()> {
        let mut canopy = raw_canopy_with_leaf()?;
        canopy.set_script_journal_limit(2);
        canopy.eval_script("api_leaf.set(1)")?;
        canopy.eval_script("api_leaf.set(2)")?;
        canopy.eval_script("api_leaf.set(3)")?;

        let journal = canopy.script_journal();
        assert_eq!(journal.len(), 2);
        assert_eq!(journal[0].id, 2);
        assert_eq!(journal[1].id, 3);
        Ok(())
    }

    #[test]
    fn nested_evaluations_keep_outer_diagnostics_and_journal_deltas() -> Result<()> {
        let mut canopy = leaf_builder()
            .configure(|setup| {
                setup.register_default_bindings("api_leaf", r#"canopy.log("from bindings")"#)
            })
            .build()?;
        canopy.eval_script(
            r#"
            canopy.log("outer before")
            api_leaf.default_bindings()
            canopy.log("outer after")
        "#,
        )?;

        let journal = canopy.script_journal();
        assert_eq!(journal.len(), 2);
        let nested = &journal[0];
        assert_eq!(nested.origin.to_string(), "default-bindings:api_leaf");
        assert_eq!(nested.logs, vec!["from bindings".to_string()]);
        let outer = &journal[1];
        assert_eq!(outer.origin.to_string(), "eval");
        assert_eq!(
            outer.logs,
            vec![
                "outer before".to_string(),
                "from bindings".to_string(),
                "outer after".to_string(),
            ]
        );
        Ok(())
    }

    #[test]
    fn startup_scripts_layer_app_user_and_project_modules() -> Result<()> {
        let dir = test_dir();
        let root = dir.path();
        let user_root = root.join("user");
        let project_root = root.join("work/.canopy");
        write_script(
            &user_root.join("keymap.luau"),
            r#"
            local M = {}
            function M.apply()
                api_leaf.set(api_leaf.get() + 2)
            end
            return M
        "#,
        );
        write_script(
            &user_root.join("keymap.d.luau"),
            r#"
            declare module: {
                apply: () -> (),
            }
        "#,
        );
        write_script(
            &user_root.join("init.luau"),
            r#"
            local keymap = require("@user/keymap")

            function setup()
                keymap.apply()
            end
        "#,
        );
        write_script(
            &project_root.join("project.luau"),
            r#"
            local M = {}
            function M.apply()
                api_leaf.set(api_leaf.get() + 30)
            end
            return M
        "#,
        );
        write_script(
            &project_root.join("project.d.luau"),
            r#"
            declare module: {
                apply: () -> (),
            }
        "#,
        );
        write_script(
            &project_root.join("init.luau"),
            r#"
            local project = require("@project/project")

            function setup()
                project.apply()
            end
        "#,
        );

        let mut canopy = leaf_builder()
            .user_script_root(user_root, ScriptTrust::TrustedLocal)
            .project_script_root(project_root, ScriptTrust::TrustedLocal)
            .configure(|setup| {
                setup.register_startup_script(
                    "app",
                    r#"
            function setup()
                api_leaf.set(1)
            end
        "#,
                )
            })
            .build()?;

        canopy.turn(TurnInput::Prepare)?;
        assert_eq!(startup_runs(&canopy), 3);
        assert_eq!(
            canopy.eval_script("return api_leaf.get()")?,
            ArgValue::Int(33)
        );
        canopy.turn(TurnInput::Prepare)?;
        assert_eq!(startup_runs(&canopy), 3, "startup runs once");

        Ok(())
    }

    /// A default configuration that binds two keys, one through a global
    /// function of its own.
    const DEFAULTS: &str = r#"
        function step()
            api_leaf.add(1)
        end

        function setup()
            canopy.log("defaults")
            canopy.keymap({
                { key = "a", description = "Add", action = command.api_leaf.add(10) },
                { key = "s", description = "Step", action = step },
            })
        end
    "#;

    /// Build an application over `defaults`, and prepare its first frame with
    /// `init` as the configuration of the user. Return the failure of that
    /// frame too.
    fn configured(defaults: &'static str, init: &str) -> Result<(Canopy, Result<()>)> {
        let dir = test_dir();
        write_script(&dir.path().join("init.luau"), init);
        let mut canopy = leaf_builder()
            .configure(move |setup| setup.register_default_config(defaults))
            .user_script_root(dir.path().to_owned(), ScriptTrust::TrustedLocal)
            .build()?;
        let prepared = canopy.turn(TurnInput::Prepare).map(|_| ());
        Ok((canopy, prepared.map_err(Error::from)))
    }

    #[test]
    fn a_failure_of_a_users_script_starts_with_its_place_and_its_reason() -> Result<()> {
        // Each body runs on line 4 of the configuration.
        for (body, reason) in [
            (r#"error("no such theme")"#, "no such theme"),
            // The place of the caller counts, and an error can have none.
            (r#"error("no such theme", 0)"#, "no such theme"),
            ("error({ code = 1 })", "{ code = 1 }"),
            (r#"helper()"#, "helped"),
            (
                "local none: any = nil; none.x = 1",
                "attempt to index nil with 'x'",
            ),
            (
                "(command.api_leaf.set :: any)(true)",
                "type mismatch for parameter `value`: expected i32, got Bool",
            ),
            (
                r#"canopy.apply_fixture("none")"#,
                "not found: fixture `none`",
            ),
            (r#"canopy.on_start(function() error("late") end)"#, "late"),
            (
                "canopy.on_start(function() error({ code = 1 }) end)",
                "{ code = 1 }",
            ),
            (
                r#"canopy.on_start(function() canopy.apply_fixture("none") end)"#,
                "not found: fixture `none`",
            ),
        ] {
            let init = format!(
                "function helper()\n    error(\"helped\", 2)\nend\nfunction setup() {body} end"
            );
            let (mut canopy, prepared) = configured(DEFAULTS, &init)?;
            // The functions of `on_start` wait for a screen.
            canopy.set_screen_size(Size::new(20, 5))?;
            let started = prepared.and_then(|()| Ok(canopy.turn(TurnInput::Prepare)?));
            let Err(error) = started else {
                panic!("{body}: the configuration fails");
            };
            let error = error.to_string();
            let (place, text) = error
                .split_once("init.luau:4: ")
                .unwrap_or_else(|| panic!("{body}: {error}"));
            assert!(Path::new(place).is_absolute(), "{body}: {error}");
            assert!(text.starts_with(reason), "{body}: {error}");
            assert!(!error.contains("NodeId("), "{body}: {error}");
        }
        Ok(())
    }

    /// Return the input and the description of each binding, in one text.
    fn bound_keys(canopy: &mut Canopy) -> Result<ArgValue> {
        canopy.eval_script(
            r#"
            local keys = {}
            for _, binding in canopy.bindings() do
                table.insert(keys, `{binding.input} {binding.description}`)
            end
            table.sort(keys)
            return table.concat(keys, ", ")
            "#,
        )
    }

    #[test]
    fn the_configuration_of_the_user_runs_the_defaults_and_then_changes_them() -> Result<()> {
        // Both scripts have a global function `step`, and each keeps its own.
        let (mut canopy, prepared) = configured(
            DEFAULTS,
            r#"
            function step()
                api_leaf.add(100)
            end

            function setup()
                canopy.default_config()
                canopy.rebind("a", "b")
                canopy.bind({ key = "c", description = "Leap", action = step })
            end
            "#,
        )?;
        prepared?;
        assert_eq!(
            bound_keys(&mut canopy)?,
            ArgValue::String("b Add, c Leap, s Step".into())
        );
        let journal = canopy.script_journal();
        assert_eq!(journal[0].origin.to_string(), "startup:default_config");
        assert_eq!(journal[0].source, DEFAULTS);
        assert_eq!(journal[0].logs, ["defaults"]);
        assert_eq!(journal[1].origin.to_string(), "startup:@user");

        // The defaults run in a live evaluation too. They bind their keys
        // again, a moved one included, and leave the others alone.
        canopy.eval_script("canopy.default_config(); canopy.default_config()")?;
        assert_eq!(
            bound_keys(&mut canopy)?,
            ArgValue::String("a Add, b Add, c Leap, s Step".into())
        );

        canopy.eval_script(r#"canopy.send_key("s"); canopy.send_key("c")"#)?;
        assert_eq!(
            canopy.eval_script("return api_leaf.get()")?,
            ArgValue::Int(101)
        );
        Ok(())
    }

    #[test]
    fn a_configuration_that_does_not_run_the_defaults_binds_nothing() -> Result<()> {
        let (mut canopy, prepared) = configured(DEFAULTS, "function setup() end")?;
        prepared?;
        assert_eq!(bound_keys(&mut canopy)?, ArgValue::String(String::new()));
        Ok(())
    }

    #[test]
    fn an_error_in_the_defaults_fails_the_configuration_that_runs_them() -> Result<()> {
        const FAILING: &str = r#"
            function setup()
                canopy.bind({ key = "a", action = command.api_leaf.add(1) })
                error("no such key")
            end
        "#;
        let (mut canopy, prepared) = configured(
            FAILING,
            r#"
            function setup()
                canopy.bind({ key = "b", action = command.api_leaf.add(1) })
                canopy.default_config()
            end
            "#,
        )?;
        let error = prepared.expect_err("the defaults fail").to_string();
        assert!(error.contains("no such key"), "{error}");
        assert_eq!(bound_keys(&mut canopy)?, ArgValue::String(String::new()));

        // The failure ended the run, so the defaults can run again.
        for _ in 0..2 {
            let error = canopy
                .eval_script("canopy.default_config()")
                .expect_err("the defaults fail again")
                .to_string();
            assert!(error.contains("no such key"), "{error}");
        }
        Ok(())
    }

    #[test]
    fn the_defaults_cannot_run_themselves() -> Result<()> {
        const CYCLE: &str = "function setup() canopy.default_config() end";
        let (_, prepared) = configured(CYCLE, CYCLE)?;
        let error = prepared.expect_err("the cycle is refused").to_string();
        assert!(
            error.contains("the default configuration cannot run itself"),
            "{error}"
        );
        Ok(())
    }

    #[test]
    fn an_application_has_one_default_configuration_or_none() -> Result<()> {
        let error = raw_canopy_with_leaf()?
            .eval_script("canopy.default_config()")
            .expect_err("the application registers none")
            .to_string();
        assert!(
            error.contains("this application registers no default configuration"),
            "{error}"
        );

        let register = |second: &'static str| {
            leaf_builder()
                .configure(|setup| setup.register_default_config(DEFAULTS))
                .configure(move |setup| setup.register_default_config(second))
                .build()
                .map(|_| ())
        };
        register(DEFAULTS)?;
        let error = register("function setup() end").expect_err("the sources differ");
        assert!(error.to_string().contains("already registered"), "{error}");
        Ok(())
    }

    #[test]
    fn an_invalid_default_configuration_fails_the_build_although_nothing_runs_it() {
        for (source, message) in [
            ("function setup() canopy.no_such() end", "no_such"),
            ("api_leaf.set(1)", "Required global 'setup'"),
        ] {
            let Err(error) = configured(source, "function setup() end") else {
                panic!("the build accepted {source}");
            };
            let error = error.to_string();
            assert!(error.contains("startup/default_config"), "{error}");
            assert!(error.contains(message), "{error}");
        }
    }

    #[test]
    fn startup_scripts_require_setup_global() -> Result<()> {
        let Err(error) = leaf_builder()
            .configure(|setup| setup.register_startup_script("app", "api_leaf.set(1)"))
            .build()
        else {
            panic!("startup script without setup should fail typechecking");
        };
        assert!(
            error
                .to_string()
                .contains("startup/app:0:0: Required global 'setup'"),
            "{error}"
        );
        Ok(())
    }

    #[test]
    fn startup_failure_releases_registered_callbacks() -> Result<()> {
        let mut canopy = leaf_builder()
            .configure(|setup| {
                setup.register_startup_script(
                    "failing",
                    r#"
            function setup()
                canopy.bind({ key = "x", description = "Set value", action = function() api_leaf.set(99) end })
                error("startup failed")
            end
        "#,
                )
            })
            .build()?;

        assert!(
            canopy.turn(TurnInput::Prepare).is_err(),
            "startup execution should fail"
        );
        canopy.eval_script(r#"canopy.send_key("x")"#)?;
        assert_eq!(
            canopy.eval_script("return api_leaf.get()")?,
            ArgValue::Int(0)
        );
        Ok(())
    }

    #[test]
    fn a_failed_startup_keeps_earlier_scripts_and_restores_prior_registrations() -> Result<()> {
        let mut canopy = leaf_builder()
            .configure(|setup| {
                setup.register_startup_script(
                    "first",
                    r#"
            function setup()
                api_leaf.set(1)
                canopy.bind({ key = "x", description = "Set value", action = function() api_leaf.set(7) end })
            end
        "#,
                )?;
                setup.register_startup_script(
                    "second",
                    r#"
            function setup()
                api_leaf.set(api_leaf.get() + 10)
                canopy.bind({ key = "x", description = "Set value", action = function() api_leaf.set(99) end })
                canopy.on_start(function() api_leaf.set(88) end)
                error("second failed")
            end
        "#,
                )
            })
            .build()?;

        assert!(
            canopy.turn(TurnInput::Prepare).is_err(),
            "second startup should fail"
        );
        assert_eq!(
            canopy.eval_script("return api_leaf.get()")?,
            ArgValue::Int(11),
            "native effects of the failed script are not rolled back"
        );

        canopy.eval_script(r#"canopy.send_key("x")"#)?;
        assert_eq!(
            canopy.eval_script("return api_leaf.get()")?,
            ArgValue::Int(7),
            "the failed script's binding is rolled back"
        );

        let mut render = TestRender::new();
        canopy.set_screen_size(Size::new(10, 1))?;
        canopy.render(&mut render)?;
        assert_eq!(
            canopy.eval_script("return api_leaf.get()")?,
            ArgValue::Int(7),
            "the failed script's start hook never runs"
        );
        assert_eq!(startup_runs(&canopy), 2, "startup is attempted once");
        Ok(())
    }

    #[test]
    fn script_module_declarations_must_conform() -> Result<()> {
        let dir = test_dir();
        let root = dir.path();
        let project_root = root.join("work/.canopy");
        write_script(
            &project_root.join("settings.luau"),
            r#"
            return { value = "wrong" }
        "#,
        );
        write_script(
            &project_root.join("settings.d.luau"),
            r#"
            declare module: {
                value: number,
            }
        "#,
        );

        let build = || {
            leaf_builder()
                .project_script_root(project_root.clone(), ScriptTrust::TrustedLocal)
                .build()
        };
        let Err(err) = build() else {
            panic!("mismatched declaration should fail finalization");
        };
        assert!(err.to_string().contains("settings.d.luau"));

        write_script(
            &project_root.join("settings.d.luau"),
            r#"
            declare module: {
                value: string,
            }
        "#,
        );
        assert!(build()?.script_api().is_ok());

        Ok(())
    }

    #[test]
    fn config_loads_named_files_with_relative_requires() -> Result<()> {
        let dir = test_dir();
        let root = dir.path();
        let project_root = root.join("work/.canopy");
        write_script(
            &project_root.join("lib.luau"),
            r#"
            return { value = 44 }
        "#,
        );
        let config = project_root.join("main.luau");
        write_script(
            &config,
            r#"
            local lib = require("./lib")
            canopy.bind({ key = "x", description = "Set value", action = function() api_leaf.set(lib.value) end })
        "#,
        );

        // Config runs before assembly, so it binds rather than calling the
        // leaf directly.
        let mut canopy = leaf_builder()
            .project_script_root(project_root.clone(), ScriptTrust::TrustedLocal)
            .script_file(config)
            .build()?;

        canopy.eval_script(r#"canopy.send_key("x")"#)?;
        assert_eq!(
            canopy.eval_script("return api_leaf.get()")?,
            ArgValue::Int(44)
        );

        write_script(&project_root.join("lib.luau"), "return { value = 45 }");
        assert!(
            canopy
                .invalidate_script_modules(Some("@project"))?
                .is_some()
        );
        canopy.eval_script(r#"canopy.send_key("x")"#)?;
        assert_eq!(
            canopy.eval_script("return api_leaf.get()")?,
            ArgValue::Int(44),
            "invalidation clears the bindings the config installed"
        );
        assert_eq!(
            canopy.eval_script(r#"return require("@project/lib").value"#)?,
            ArgValue::Int(45),
            "invalidation reloads the module source"
        );

        Ok(())
    }

    /// Payload used to prove structural command argument declarations.
    #[derive(Debug, Clone, ScriptRecord)]
    struct Payload {
        /// Count that the test reads back.
        count: usize,
    }

    /// Self-referential payload used to prove declaration recursion terminates.
    #[derive(Debug, Clone, ScriptRecord)]
    struct TreePayload {
        /// Node label.
        label: String,
        /// Child subtrees.
        children: Vec<Self>,
    }

    struct ScriptTarget {
        value: usize,
        payload_value: usize,
        last_payload: Option<Payload>,
        tree_label: Option<String>,
    }

    #[derive_commands]
    impl ScriptTarget {
        fn new() -> Self {
            Self {
                value: 0,
                payload_value: 0,
                last_payload: None,
                tree_label: None,
            }
        }

        #[command]
        fn set(&mut self, _ctx: &mut dyn Context, count: usize) {
            self.value = count;
        }

        #[command]
        fn set_optional(&mut self, count: Option<usize>) {
            self.value = count.unwrap_or(99);
        }

        #[command]
        fn set_payload(&mut self, _ctx: &mut dyn Context, payload: Payload) {
            let Payload { count } = payload;
            self.payload_value = count;
            self.last_payload = Some(payload);
        }

        #[command]
        fn set_tree(&mut self, tree: TreePayload) {
            self.value = tree.children.len();
            self.tree_label = Some(tree.label);
        }
    }

    impl Widget for ScriptTarget {}

    impl Register for ScriptTarget {
        fn register(setup: &mut Setup) -> Result<()> {
            setup.add_commands::<Self>()?;
            Ok(())
        }
    }

    #[test]
    fn script_helpers_dispatch_commands() -> Result<()> {
        let mut harness = Harness::builder(ScriptTarget::new())
            .register::<ScriptTarget>()
            .size(10, 1)
            .build()?;

        harness.script(r#"canopy.run(command.script_target.set(7))"#)?;
        harness.with_root_widget::<ScriptTarget, _>(|target| {
            assert_eq!(target.value, 7);
        });

        harness.script(r#"script_target.set(12)"#)?;
        harness.with_root_widget::<ScriptTarget, _>(|target| {
            assert_eq!(target.value, 12);
        });

        harness.script(r#"canopy.run(command.script_target.set(13), canopy.root())"#)?;
        harness.with_root_widget::<ScriptTarget, _>(|target| {
            assert_eq!(target.value, 13);
        });

        harness.script(r#"script_target.set(9)"#)?;
        harness.with_root_widget::<ScriptTarget, _>(|target| {
            assert_eq!(target.value, 9);
        });

        harness.script(r#"script_target.set(5)"#)?;
        harness.with_root_widget::<ScriptTarget, _>(|target| {
            assert_eq!(target.value, 5);
        });

        harness.script(r#"script_target.set_optional()"#)?;
        harness.with_root_widget::<ScriptTarget, _>(|target| {
            assert_eq!(target.value, 99);
        });

        harness.script(r#"canopy.run(command.script_target.set_optional(14))"#)?;
        harness.with_root_widget::<ScriptTarget, _>(|target| {
            assert_eq!(target.value, 14);
        });

        harness.script(r#"script_target.set_payload({ count = 3 })"#)?;
        harness.with_root_widget::<ScriptTarget, _>(|target| {
            assert_eq!(target.payload_value, 3);
        });

        harness.script(r#"script_target.set_payload({ count = 4 })"#)?;
        harness.with_root_widget::<ScriptTarget, _>(|target| {
            assert_eq!(target.payload_value, 4);
        });

        let err = harness
            .script("canopy.run(command.script_target.set({ foo = 11 } :: any))")
            .expect_err("a table for a number is a structured script error");
        let Error::ScriptStructured { kind, command, .. } = err else {
            panic!("expected structured script error, got {err:?}");
        };
        assert_eq!(kind, ScriptErrorKind::TypeMismatch);
        assert_eq!(command, None);

        // A point past the coordinate range is an argument that the script
        // got wrong.
        for call in [
            "canopy.send_click({ x = 4294967295, y = 0 })",
            "canopy.send_mouse(\"ScrollDown\", { x = 0, y = 4294967295 })",
            "canopy.send_drag({ x = 0, y = 0 }, { x = 4294967295, y = 0 })",
        ] {
            let err = harness.script(call).expect_err(call);
            assert_eq!(err.script_kind(), ScriptErrorKind::Invalid, "{call}");
        }

        Ok(())
    }

    #[test]
    fn command_discovery_reports_contract_and_availability() -> Result<()> {
        let mut harness = Harness::builder(ScriptTarget::new())
            .register::<ScriptTarget>()
            .register::<ApiLeaf>()
            .size(10, 1)
            .build()?;

        let command = harness.canopy.eval_script(
            r#"
            local found: any = nil
            for _, command in ipairs(canopy.commands()) do
                if command.owner == "script_target" and command.name == "set" then
                    found = command
                end
            end
            return found
            "#,
        )?;
        let ArgValue::Map(command) = command else {
            panic!("command metadata is a record");
        };
        assert_eq!(
            command.get("ret"),
            Some(&ArgValue::String("()".to_string()))
        );
        let Some(ArgValue::Map(availability)) = command.get("availability") else {
            panic!("a command reports its availability: {command:?}");
        };
        assert_eq!(availability.get("available"), Some(&ArgValue::Bool(true)));
        let Some(ArgValue::Map(target)) = availability.get("target") else {
            panic!("command target should be an external node token: {command:?}");
        };
        assert_eq!(
            target.get("type"),
            Some(&ArgValue::String("NodeId".to_string()))
        );
        assert!(matches!(target.get("token"), Some(ArgValue::String(_))));

        let resolved = harness
            .canopy
            .eval_script(r#"return canopy.target("script_target") ~= nil"#)?;
        assert_eq!(resolved, ArgValue::Bool(true));

        let forged_node = harness.canopy.eval_script(
            r#"
            local forged: any = 1
            local ok, err = pcall(function()
                canopy.node_info(forged)
            end)
            local detail: any = err
            return { ok = ok, kind = detail.kind, expected = detail.expected }
            "#,
        )?;
        let ArgValue::Map(forged_node) = forged_node else {
            panic!("structured node error is a record");
        };
        assert_eq!(forged_node.get("ok"), Some(&ArgValue::Bool(false)));
        assert_eq!(
            forged_node.get("kind"),
            Some(&ArgValue::String("type_mismatch".to_string()))
        );
        assert_eq!(
            forged_node.get("expected"),
            Some(&ArgValue::String("NodeId".to_string()))
        );

        let error = harness.canopy.eval_script(
            r#"
            local ok, err = pcall(function()
                canopy.run(command.api_leaf.get())
            end)
            local detail: any = err
            return { ok = ok, kind = detail.kind, command = detail.command }
            "#,
        )?;
        let ArgValue::Map(error) = error else {
            panic!("structured error is a record");
        };
        assert_eq!(error.get("ok"), Some(&ArgValue::Bool(false)));
        assert_eq!(
            error.get("kind"),
            Some(&ArgValue::String("no_target".to_string()))
        );
        assert_eq!(
            error.get("command"),
            Some(&ArgValue::String("api_leaf::get".to_string()))
        );

        let payload_param = harness.canopy.eval_script(
            r#"
            for _, command in ipairs(canopy.commands()) do
                if command.name == "set_payload" then
                    return command.params[1]
                end
            end
            error("missing command")
            "#,
        )?;
        let ArgValue::Map(payload_param) = payload_param else {
            panic!("parameter metadata is a record");
        };
        assert_eq!(
            payload_param.get("luau_type"),
            Some(&ArgValue::String("Payload".to_string()))
        );

        Ok(())
    }

    /// Payload that only a hidden command takes.
    #[derive(Clone, Copy, ScriptRecord)]
    struct HiddenPayload {
        count: i32,
    }

    /// Host of an event, with a command that nobody else calls.
    #[derive(Default)]
    struct Listener {
        heard: i32,
    }

    #[derive_commands]
    impl Listener {
        /// Group of the framework key that runs a hidden command.
        const GROUP: FrameworkBindingGroup = FrameworkBindingGroup::new("listener");

        /// Hear seven, as a framework key asks.
        #[command(hidden)]
        fn hear_seven(&mut self) {
            self.heard += 7;
        }

        /// Take the value of an event.
        #[command(hidden)]
        fn heard(&mut self, payload: HiddenPayload) {
            self.heard += payload.count;
        }

        /// Forget what the host heard.
        #[command(label = "Start again", group = "Tests")]
        fn reset(&mut self) {
            self.heard = 0;
        }

        /// Return what the host heard.
        #[command]
        fn heard_so_far(&self) -> i32 {
            self.heard
        }
    }

    impl Widget for Listener {}

    impl Register for Listener {
        fn register(setup: &mut Setup) -> Result<()> {
            setup.add_commands::<Self>()?;
            setup
                .keys(Self::GROUP, "**/")
                .key("s", "Hear seven", Self::call_hear_seven())
                .bind()?;
            setup.add_commands::<AllHidden>()
        }
    }

    /// Owner whose only command is hidden.
    struct AllHidden;

    #[derive_commands]
    impl AllHidden {
        /// Do nothing.
        #[command(hidden)]
        fn quiet(&self) {}
    }

    impl Widget for AllHidden {}

    #[test]
    fn a_hidden_command_runs_for_rust_and_has_no_place_in_the_script_api() -> Result<()> {
        let mut harness = Harness::builder(Listener::default())
            .register::<Listener>()
            .size(10, 1)
            .build()?;

        let api = harness.canopy.script_api()?.to_string();
        assert!(api.contains("heard_so_far"), "{api}");
        for absent in ["heard:", "HiddenPayload", "all_hidden", "quiet"] {
            assert!(!api.contains(absent), "`{absent}` is in the API:\n{api}");
        }
        harness.script(
            r#"
            local listener_table: any = listener
            canopy.assert(listener_table.heard == nil, "the owner has no function")
            local constructors: any = command
            canopy.assert(constructors.listener.reset ~= nil)
            canopy.assert(constructors.listener.heard == nil, "there is no constructor")
            canopy.assert(constructors.all_hidden == nil, "an owner of hidden commands has none")
            for _, info in canopy.commands() do
                canopy.assert(info.name ~= "heard" and info.name ~= "quiet", info.name)
            end
            "#,
        )?;

        harness.canopy.with_root_context(|ctx| {
            let callback = Listener::callback_heard(ctx);
            ctx.post(&callback.call(HiddenPayload { count: 2 }))?;
            ctx.dispatch(&Listener::call_heard(HiddenPayload { count: 3 }))?;
            Ok(())
        })?;
        harness.with_root_widget::<Listener, _>(|listener| assert_eq!(listener.heard, 5));

        let known = harness
            .canopy
            .command_availability(CommandTarget::From(harness.canopy.root_id()))?;
        // The application sees a hidden command, also one that no node on the
        // route can take.
        for (spec, resolves) in [
            (Listener::spec_heard(), true),
            (AllHidden::spec_quiet(), false),
        ] {
            let found = known.iter().find(|command| command.spec.id == spec.id);
            let found = found.expect("the application sees a hidden command");
            assert!(found.spec.hidden, "{}", spec.id.0);
            assert_eq!(found.resolution.is_some(), resolves, "{}", spec.id.0);
        }
        Ok(())
    }

    #[test]
    fn a_framework_key_runs_a_hidden_command() -> Result<()> {
        let mut harness = Harness::builder(Listener::default())
            .register::<Listener>()
            .register::<ApiLeaf>()
            .size(10, 1)
            .build()?;
        harness.with_root_widget_context(|_: &mut Listener, ctx| {
            let root = ctx.node_id();
            let modal = ctx.add_child(root, ApiLeaf::new())?;
            let options = ModalOptions::new(root, modal, modal);
            ctx.open_modal(options.with_groups([Listener::GROUP]))
        })?;
        harness.key('s')?;
        harness.with_root_widget::<Listener, _>(|listener| assert_eq!(listener.heard, 7));
        Ok(())
    }

    #[test]
    fn the_typechecker_refuses_a_hidden_command() -> Result<()> {
        let mut harness = Harness::builder(Listener::default())
            .register::<Listener>()
            .size(10, 1)
            .build()?;
        for (call, refused) in [
            ("listener.reset()", false),
            ("canopy.run(command.listener.reset())", false),
            ("listener.hear_seven()", true),
            ("canopy.run(command.listener.hear_seven())", true),
            ("listener.heard({ count = 1 })", true),
            ("canopy.run(command.listener.heard({ count = 1 }))", true),
            ("all_hidden.quiet()", true),
            ("canopy.run(command.all_hidden.quiet())", true),
        ] {
            let source = format!("--!strict\n{call}");
            let checked = harness.canopy.check_script("hidden.luau", &source)?;
            assert_eq!(checked.has_errors(), refused, "{call}: {checked:?}");
            assert_eq!(harness.canopy.eval_script(&source).is_err(), refused);
        }
        harness.with_root_widget::<Listener, _>(|listener| assert_eq!(listener.heard, 0));
        Ok(())
    }

    #[test]
    fn a_command_carries_the_words_that_name_it() -> Result<()> {
        let mut harness = Harness::builder(Listener::default())
            .register::<Listener>()
            .size(10, 1)
            .build()?;
        harness.script(
            r#"
            local found: { [string]: CommandInfo } = {}
            for _, info in canopy.commands() do
                found[info.name] = info
            end
            local reset = assert(found.reset)
            canopy.assert(reset.label == "Start again" and reset.group == "Tests")
            local read = assert(found.heard_so_far)
            canopy.assert(read.label == nil and read.group == "Listener")
            "#,
        )
    }

    #[test]
    fn script_diagnostics_capture_logs_and_assertions() -> Result<()> {
        let mut harness = Harness::builder(ScriptTarget::new())
            .register::<ScriptTarget>()
            .size(10, 1)
            .build()?;

        let outcome = harness.canopy.eval(EvalRequest::new(
            r#"canopy.log("hello"); canopy.assert(true, "ok"); return 7"#,
        ))?;
        assert_eq!(outcome.logs, vec!["hello"]);
        let assertions = outcome.assertions.clone();
        assert_eq!(outcome.into_result()?, ArgValue::Int(7));
        assert!(
            harness.canopy.take_script_logs().is_empty(),
            "evaluation output stays on its outcome"
        );
        assert_eq!(assertions.len(), 1);
        assert!(assertions[0].passed);
        assert_eq!(assertions[0].message, "ok");

        Ok(())
    }

    #[test]
    fn on_start_hooks_run_during_preparation_after_geometry() -> Result<()> {
        let mut harness = Harness::builder(ScriptTarget::new())
            .register::<ScriptTarget>()
            .size(10, 1)
            .build()?;

        harness
            .canopy
            .eval_script("canopy.on_start(function() script_target.set(21) end)")?;
        // Synchronous eval drives its final preparation before returning.
        harness.render()?;
        harness.with_root_widget::<ScriptTarget, _>(|target| {
            assert_eq!(target.value, 21);
        });

        harness.render()?;
        harness.with_root_widget::<ScriptTarget, _>(|target| {
            assert_eq!(target.value, 21);
        });

        Ok(())
    }

    #[test]
    fn a_result_of_a_callback_is_dropped_unread() -> Result<()> {
        // The type of a callback returns nothing, so a cast lets the value past
        // the checker. None of these values has a form outside the script.
        for value in ["print", "{ print }", "{ [{}] = 1 }"] {
            let mut harness = Harness::builder(ScriptTarget::new())
                .register::<ScriptTarget>()
                .size(10, 1)
                .build()?;
            harness.canopy.eval_script(&format!(
                r#"
                canopy.on_start((function()
                    script_target.set(1)
                    return {value}
                end) :: any)
                canopy.bind({{
                    key = "x",
                    description = "Set",
                    action = (function()
                        script_target.set(2)
                        return {value}
                    end) :: any,
                }})
                "#
            ))?;
            harness.render()?;
            harness.with_root_widget::<ScriptTarget, _>(|target| {
                assert_eq!(target.value, 1, "{value}");
            });
            harness.key('x')?;
            harness.with_root_widget::<ScriptTarget, _>(|target| {
                assert_eq!(target.value, 2, "{value}");
            });
            assert_eq!(harness.canopy.notices(), [], "{value}");
        }
        Ok(())
    }

    #[test]
    fn failing_on_start_hook_releases_drained_and_newly_queued_hooks() -> Result<()> {
        let mut harness = Harness::builder(ScriptTarget::new())
            .register::<ScriptTarget>()
            .size(10, 1)
            .build()?;
        harness
            .canopy
            .eval_script(
                r#"
            canopy.on_start(function() script_target.set(1) end)
            canopy.on_start(function()
                canopy.on_start(function() script_target.set(4) end)
                error("hook failed")
            end)
            canopy.on_start(function() script_target.set(3) end)
        "#,
            )
            .expect_err("second hook should fail during evaluation preparation");
        harness.with_root_widget::<ScriptTarget, _>(|target| {
            assert_eq!(target.value, 1);
        });

        harness.render()?;
        harness.with_root_widget::<ScriptTarget, _>(|target| {
            assert_eq!(target.value, 1);
        });
        Ok(())
    }

    #[test]
    fn on_start_runs_in_the_frame_that_its_own_evaluation_prepares() -> Result<()> {
        for (call, shown) in [
            ("canopy.prepare()", 7),
            ("canopy.screen_text()", 7),
            ("canopy.capture()", 7),
            ("canopy.shot('start')", 7),
            ("canopy.assert(canopy.shows('7'))", 7),
            // The click lands after the frame, and sets the leaf to 21.
            ("canopy.send_click({ x = 0, y = 0 })", 21),
        ] {
            let mut harness = Harness::builder(ApiLeaf::new())
                .register::<ApiLeaf>()
                .size(8, 1)
                .build()?;
            let outcome = harness.canopy.eval(EvalRequest::new(format!(
                "canopy.on_start(function()\n\
                     canopy.log('start')\n\
                     api_leaf.set(7)\n\
                 end)\n\
                 {call}\n\
                 canopy.log(canopy.screen_text())\n\
                 canopy.prepare()\n\
                 return api_leaf.get()"
            )))?;
            let logs: Vec<_> = outcome.logs.iter().map(|line| line.trim()).collect();
            assert_eq!(
                logs,
                ["start".to_owned(), shown.to_string()],
                "{call}: {:?}",
                outcome.result
            );
            assert_eq!(
                outcome.into_result()?,
                ArgValue::Int(shown),
                "{call}: the evaluation completes"
            );
        }
        Ok(())
    }

    #[test]
    fn a_failing_on_start_in_its_own_evaluation_raises_and_releases_the_rest() -> Result<()> {
        let hooks = r#"canopy.on_start(function() api_leaf.add(1) end)
canopy.on_start(function()
    canopy.on_start(function() api_leaf.add(10) end)
    error("hook failed")
end)
canopy.on_start(function() api_leaf.add(100) end)
"#;
        let mut harness = Harness::builder(ApiLeaf::new())
            .register::<ApiLeaf>()
            .size(8, 1)
            .build()?;
        let error = harness
            .canopy
            .eval_script(&format!("{hooks}canopy.prepare()"))
            .expect_err("the hook fails the call that runs it");
        assert!(
            error.to_string().starts_with("canopy:4: hook failed"),
            "{error}"
        );
        let caught = harness.canopy.eval_script(&format!(
            "{hooks}local ok = pcall(canopy.prepare)\n\
             canopy.prepare()\n\
             return `{{ok}} {{api_leaf.get()}}`"
        ))?;
        assert_eq!(caught, ArgValue::String("false 2".into()));
        harness.render()?;
        assert_eq!(
            harness.canopy.eval_script("return api_leaf.get()")?,
            ArgValue::Int(2),
            "no released hook runs later"
        );
        Ok(())
    }

    #[test]
    fn an_on_start_function_can_register_another_and_prepare_a_frame() -> Result<()> {
        let nested = r#"
            canopy.on_start(function()
                api_leaf.set(1)
                canopy.on_start(function() api_leaf.set(api_leaf.get() + 1) end)
                canopy.prepare()
                api_leaf.set(api_leaf.get() * 10)
            end)
        "#;
        // The frame at the end of the evaluation runs the first, and then the
        // frame that the evaluation prepares.
        for prepare in ["", "canopy.prepare()"] {
            let mut harness = Harness::builder(ApiLeaf::new())
                .register::<ApiLeaf>()
                .size(8, 1)
                .build()?;
            harness.canopy.eval_script(&format!("{nested}{prepare}"))?;
            harness.render()?;
            assert_eq!(
                harness.canopy.eval_script("return api_leaf.get()")?,
                ArgValue::Int(20),
                "`{prepare}`"
            );
        }
        Ok(())
    }

    #[test]
    fn an_on_start_function_that_prepares_itself_again_ends_in_an_error() -> Result<()> {
        let mut harness = Harness::builder(ApiLeaf::new())
            .register::<ApiLeaf>()
            .size(8, 1)
            .build()?;
        harness
            .canopy
            .eval_script(
                "local function again()\n\
                     canopy.on_start(again)\n\
                     canopy.prepare()\n\
                 end\n\
                 again()",
            )
            .expect_err("the nested frames have a limit");
        assert_eq!(harness.canopy.eval_script("return 1")?, ArgValue::Int(1));
        Ok(())
    }

    /// Build an application whose first startup script registers a function
    /// that adds 1, and whose second runs `body`.
    fn startup_after_a_hook(body: &'static str) -> Result<Canopy> {
        let mut canopy = leaf_builder()
            .configure(move |setup| {
                setup.register_startup_script(
                    "first",
                    "function setup() canopy.on_start(function() api_leaf.add(1) end) end",
                )?;
                setup.register_startup_script("second", body)
            })
            .build()?;
        canopy.set_screen_size(Size::new(8, 1))?;
        Ok(canopy)
    }

    #[test]
    fn a_startup_script_that_prepares_runs_each_on_start_function_once() -> Result<()> {
        let mut canopy = startup_after_a_hook(
            r#"
            function setup()
                canopy.on_start(function() api_leaf.add(10) end)
                canopy.prepare()
                canopy.assert(api_leaf.get() == 11, "the frame ran both functions")
                canopy.on_start(function() api_leaf.add(100) end)
            end
            "#,
        )?;
        canopy.turn(TurnInput::Prepare)?;
        canopy.turn(TurnInput::Prepare)?;
        assert_eq!(
            canopy.eval_script("return api_leaf.get()")?,
            ArgValue::Int(111)
        );
        Ok(())
    }

    #[test]
    fn a_failed_startup_script_puts_back_no_on_start_function_that_ran() -> Result<()> {
        let mut canopy = startup_after_a_hook(
            r#"
            function setup()
                canopy.prepare()
                canopy.on_start(function() api_leaf.add(100) end)
                error("second failed")
            end
            "#,
        )?;
        let Err(error) = canopy.turn(TurnInput::Prepare) else {
            panic!("the second startup script fails");
        };
        assert!(error.to_string().contains("second failed"), "{error}");
        if let Err(error) = canopy.turn(TurnInput::Prepare) {
            panic!("the next frame fails: {error}");
        }
        assert_eq!(
            canopy.eval_script("return api_leaf.get()")?,
            ArgValue::Int(1)
        );
        Ok(())
    }

    #[test]
    fn a_timeout_inside_a_nested_call_names_the_limit_of_the_evaluation() -> Result<()> {
        let nested = [
            "canopy.on_start(function() while true do end end) canopy.prepare()",
            "api_leaf.set(1) canopy.default_config()",
            "api_leaf.default_bindings()",
            "canopy.bind({ key = 'z', description = 'Loop', action = function() \
                 while true do end \
             end }) \
             canopy.send_key('z')",
        ];
        let mut found = Vec::new();
        for source in nested {
            let mut canopy = leaf_builder()
                .configure(|setup| {
                    // The first frame runs the default configuration too.
                    setup.register_default_config(
                        "function setup() while api_leaf.get() == 1 do end end",
                    )?;
                    setup.register_default_bindings("api_leaf", "while true do end")
                })
                .build()?;
            canopy.set_screen_size(Size::new(8, 1))?;
            let outcome = canopy.eval(EvalRequest {
                source: source.into(),
                timeout: Some(Duration::from_millis(50)),
            })?;
            let error = outcome.into_result().expect_err(source);
            assert_eq!(error.script_kind(), ScriptErrorKind::Timeout, "{source}");
            found.push(error.to_string());
            found.extend(
                canopy
                    .script_journal()
                    .iter()
                    .filter_map(|entry| entry.error.clone()),
            );
        }
        // The journal holds the evaluation, and before it the nested run of the
        // default configuration or of the default bindings.
        assert_eq!(found, ["script evaluation exceeded 50ms"; 10]);
        Ok(())
    }

    #[test]
    fn recursive_command_arg_declarations_terminate() -> Result<()> {
        let canopy = CanopyBuilder::new()
            .configure(ScriptTarget::register)
            .build()?;

        let api = canopy.script_api()?;
        assert_eq!(api.matches("export type TreePayload").count(), 1);
        assert!(api.contains("children: {TreePayload}"));
        Ok(())
    }
    #[test]
    fn screen_regions_clamp_signed_dimensions() -> Result<()> {
        let mut harness = Harness::builder(ApiRoot)
            .register::<ApiRoot>()
            .size(20, 5)
            .build()?;
        harness.render()?;
        harness.script(
            r#"
            for _, size in {{-1, 1}, {1, -1}, {0, 1}, {1, 0}} do
                canopy.assert(canopy.screen_text({x = 0, y = 0, w = size[1], h = size[2]}) == "")
            end
            local screen = canopy.screen_text()
            canopy.assert(canopy.screen_text({x = 0, y = 0, w = 20, h = 5}) == screen)
            canopy.assert(canopy.screen_text({x = 0, y = 0, w = 5000000000, h = 5000000000}) == screen)
            canopy.assert(canopy.screen_text({x = -1, y = -1, w = 21, h = 6}) == screen)
            canopy.assert(canopy.screen_text({x = 30, y = 30, w = 10, h = 10}) == "")
            canopy.assert(canopy.screen_text({x = 0, y = 0, w = 1, h = 1}) == "0")
        "#,
        )
    }

    #[test]
    fn node_info_declarations_match_runtime_records() -> Result<()> {
        let mut harness = Harness::builder(ApiRoot)
            .register::<ApiRoot>()
            .size(20, 5)
            .build()?;
        let source = r#"
            local function visit(node: NodeId)
                local info = canopy.node_info(node)
                local name: string = info.name
                for _, child in info.children do
                    canopy.assert(canopy.node_info(child).parent == node)
                    visit(child)
                end
            end
            visit(canopy.root())
        "#;
        let checked = harness.canopy.check_script("node-info.luau", source)?;
        assert!(!checked.has_errors(), "{:?}", checked.diagnostics());
        harness.script(source)?;
        Ok(())
    }
}
