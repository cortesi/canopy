//! The commands that a script runs with `canopy.run`, on each kind of target.

#[cfg(test)]
mod tests {
    use canopy::{
        Context, NodeId, ViewContext, Widget,
        commands::{ArgValue, CommandStatus},
        derive_commands,
        error::{Error, Result, ScriptErrorKind},
        input::{key::KeyCode, mouse::MouseEvent},
        layout::{Layout, LayoutOverride},
        testing::harness::Harness,
    };

    /// A lamp that counts how often it was lit.
    #[derive(Default)]
    struct Lamp {
        /// How often the lamp was lit.
        lit: i64,
        /// Whether the lamp takes the focus.
        focusable: bool,
    }

    #[derive_commands]
    impl Lamp {
        /// Light the lamp, and return how often it was lit.
        #[command]
        fn light(&mut self, times: i64) -> i64 {
            self.lit += times;
            self.lit
        }

        /// Return the node of the lamp.
        #[command]
        fn node(&self, ctx: &dyn ViewContext) -> NodeId {
            ctx.node_id()
        }

        /// Return a name for the lamp when it is lit.
        #[command]
        fn title(&self) -> Option<String> {
            (self.lit > 0).then(|| format!("lit {}", self.lit))
        }

        /// Return whether the lamp was lit.
        #[command]
        fn is_lit(&self) -> bool {
            self.lit > 0
        }

        /// Forget how often the lamp was lit.
        #[command]
        fn reset(&mut self) {
            self.lit = 0;
        }

        fn can_burn(&self, _ctx: &dyn ViewContext) -> Result<CommandStatus> {
            Ok(CommandStatus::Disabled("no oil".into()))
        }

        /// Burn the oil.
        #[command(enabled = "can_burn")]
        fn burn(&self) {}

        /// Return the column that a mouse event points at.
        #[command]
        fn column(&self, event: MouseEvent) -> i32 {
            event.location.x
        }

        /// Detach the lamp, and return how often it was lit.
        #[command]
        fn leave(&self, ctx: &mut dyn Context) -> Result<i64> {
            ctx.detach(ctx.node_id())?;
            Ok(self.lit)
        }

        /// Remove the lamp after the dispatch, and return how often it was lit.
        #[command]
        fn discard(&self, ctx: &mut dyn Context) -> Result<i64> {
            ctx.remove_after_dispatch(ctx.node_id())?;
            Ok(self.lit)
        }

        /// Return a record of the lamp without a declared type.
        #[command]
        fn report(&self) -> ArgValue {
            ArgValue::Map([("lit".to_string(), ArgValue::Int(self.lit))].into())
        }
    }

    impl Widget for Lamp {
        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            self.focusable
        }
    }

    /// Two lamps side by side.
    struct Room {
        /// Whether the lamps take the focus.
        focusable: bool,
        /// The first lamp.
        first: Option<NodeId>,
    }

    #[derive_commands]
    impl Room {
        /// Hide the first lamp.
        #[command]
        fn hide(&self, ctx: &mut dyn Context) -> Result<()> {
            ctx.set_hidden(self.first()?, true).map(|_| ())
        }

        /// Detach the first lamp.
        #[command]
        fn detach(&self, ctx: &mut dyn Context) -> Result<()> {
            ctx.detach(self.first()?)
        }

        /// Remove the first lamp.
        #[command]
        fn remove(&self, ctx: &mut dyn Context) -> Result<()> {
            ctx.remove_subtree(self.first()?)
        }

        /// Return the first lamp.
        fn first(&self) -> Result<NodeId> {
            self.first
                .ok_or_else(|| Error::Invalid("no first lamp".into()))
        }
    }

    impl Widget for Room {
        fn layout(&self) -> Layout {
            Layout::row()
        }

        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            let mut lamp = || -> Result<NodeId> {
                let lamp = Lamp {
                    focusable: self.focusable,
                    ..Lamp::default()
                };
                let node = ctx.add_child(ctx.node_id(), lamp)?;
                ctx.set_layout_override(node, LayoutOverride::fill())?;
                Ok(node.into())
            };
            self.first = Some(lamp()?);
            let second = lamp()?;
            if self.focusable {
                ctx.set_focus(second)?;
            }
            Ok(())
        }
    }

    /// Mount a room on a screen of 20 by 5 cells. The second lamp has the
    /// focus when the lamps take it.
    fn room(focusable: bool) -> Result<Harness> {
        let mut harness = Harness::builder(Room {
            focusable,
            first: None,
        })
        .configure(|setup| {
            setup.add_commands::<Room>()?;
            setup.add_commands::<Lamp>()
        })
        .size(20, 5)
        .build()?;
        harness.render()?;
        Ok(harness)
    }

    /// Run a script on the lamps `first` and `second`, and return its result.
    fn eval(harness: &mut Harness, source: &str) -> Result<ArgValue> {
        harness.canopy.eval_script(&format!(
            "local lamps = canopy.find_nodes(\"room/lamp\")\n\
             local first, second = lamps[1], lamps[2]\n\
             {source}"
        ))
    }

    /// Return the error of a script on the lamps, and the fields that a script
    /// reads from it.
    fn failure(harness: &mut Harness, source: &str) -> (Error, String) {
        let error = eval(harness, source).expect_err(source);
        let seen = eval(
            harness,
            &format!(
                "local _, caught = pcall(function() {source} end)\n\
                 local detail: any = caught\n\
                 return `{{detail.kind}} {{detail.command}} {{detail.owner}}`"
            ),
        );
        match seen {
            Ok(ArgValue::String(seen)) => (error, seen),
            other => panic!("{source}: the fields of the error, got {other:?}"),
        }
    }

    #[test]
    fn the_result_has_the_type_that_the_command_returns() -> Result<()> {
        let mut harness = room(true)?;
        let mut check = |source: &str| {
            harness.canopy.check_script(
                "run.luau",
                &format!(
                    "--!strict\n\
                     local lamp = assert(canopy.find_node(\"room/lamp\"))\n\
                     local function on<T>(call: CommandCall & {{ read result: T }}): T\n\
                     return canopy.run(call, lamp)\n\
                     end\n\
                     {source}\n"
                ),
            )
        };
        for source in [
            "local lit: number = canopy.run(command.lamp.light(1), lamp)",
            "local lit: number = canopy.run(command.lamp.light(1), \"focus\")",
            "local lit: number = canopy.run(command.lamp.light(1))",
            "local lit: number = on(command.lamp.light(1))",
            "local on: boolean = lamp ~= nil and canopy.run(command.lamp.is_lit())",
            "local on: boolean = canopy.run(command.lamp.is_lit()) == true and lamp ~= nil",
            "local title: string? = canopy.run(command.lamp.title())",
            "local node: NodeId = on(command.lamp.node())",
            "local nothing: nil = canopy.run(command.lamp.reset())",
            "canopy.run(command.lamp.reset())",
            "local report: any = canopy.run(command.lamp.report())\nlocal lit: number = report.lit",
            "canopy.bind({ key = \"x\", action = command.lamp.light(1) })",
            "local key: string? = canopy.key_for(command.lamp.light(1))",
            "local infos: {CommandInfo} = canopy.commands(lamp)",
            "local infos: {CommandInfo} = canopy.commands(\"focus\")",
            "local infos: {CommandInfo} = canopy.commands()",
        ] {
            let result = check(source)?;
            assert_eq!(result.diagnostics(), [], "{source}");
        }
        for source in [
            "local lit: string = canopy.run(command.lamp.light(1))",
            "local lit: string = on(command.lamp.light(1))",
            "local title: string = canopy.run(command.lamp.title())",
            "local nothing: number = canopy.run(command.lamp.reset())",
            "canopy.run(command.lamp.light(\"once\"))",
            "canopy.run(command.lamp.light(1), \"focs\")",
            "canopy.run(command.lamp.light(1), { kind = \"focus\" })",
            "canopy.run(\"lamp::light\")",
            "canopy.commands(\"root\")",
        ] {
            assert!(check(source)?.has_errors(), "accepted {source}");
        }
        Ok(())
    }

    #[test]
    fn a_node_runs_the_command_itself() -> Result<()> {
        let mut harness = room(true)?;
        // A hidden node and a detached one are still the nodes that the script
        // names. A search skips both.
        let lit = eval(
            &mut harness,
            r#"
            local light = command.lamp.light(1)
            local results = { canopy.run(light, first) }
            room.hide()
            table.insert(results, canopy.run(light, first))
            table.insert(results, canopy.run(light))
            room.detach()
            table.insert(results, canopy.run(light, first))
            return results
            "#,
        )?;
        assert_eq!(lit, ArgValue::Array([1, 2, 1, 3].map(ArgValue::Int).into()));
        Ok(())
    }

    #[test]
    fn a_command_that_returns_nothing_gives_nil() -> Result<()> {
        let mut harness = room(true)?;
        let result = eval(
            &mut harness,
            r#"
            canopy.run(command.lamp.light(2), first)
            canopy.assert(canopy.run(command.lamp.title(), first) == "lit 2")
            canopy.assert(canopy.run(command.lamp.reset(), first) == nil)
            return canopy.run(command.lamp.title(), first)
            "#,
        )?;
        assert_eq!(result, ArgValue::Null);
        Ok(())
    }

    #[test]
    fn focus_is_the_focus_at_the_call_or_the_root() -> Result<()> {
        let mut harness = room(true)?;
        eval(
            &mut harness,
            r#"
            local node = command.lamp.node()
            canopy.assert(canopy.run(node, "focus") == second, "the second lamp has the focus")
            canopy.set_focus(first)
            canopy.assert(canopy.run(node, "focus") == first, "the call reads the focus")
            "#,
        )?;
        let mut harness = room(false)?;
        eval(
            &mut harness,
            r#"
            canopy.assert(canopy.focused() == nil, "nothing takes the focus")
            canopy.assert(
                canopy.run(command.lamp.node(), "focus") == first,
                "the search starts at the root"
            )
            "#,
        )?;
        Ok(())
    }

    #[test]
    fn a_call_without_a_target_starts_at_the_origin_of_the_script() -> Result<()> {
        let mut harness = room(true)?;
        eval(
            &mut harness,
            r#"
            canopy.assert(canopy.run(command.lamp.node()) == first, "an evaluation starts at the root")
            canopy.assert(lamp.node() == first, "as an owner function does")
            canopy.bind({
                key = "x",
                path = "room/lamp",
                description = "Light the lamp of the route",
                action = function() canopy.run(command.lamp.light(1)) end,
            })
            "#,
        )?;
        harness.key('x')?;
        assert_eq!(harness.canopy.notices(), []);
        let titles = eval(
            &mut harness,
            r#"
            return {
                canopy.run(command.lamp.title(), first) or "dark",
                canopy.run(command.lamp.title(), second) or "dark",
            }
            "#,
        )?;
        assert_eq!(
            titles,
            ArgValue::Array(
                ["dark", "lit 1"]
                    .map(|title| ArgValue::String(title.into()))
                    .into()
            )
        );
        Ok(())
    }

    #[test]
    fn a_call_that_cannot_run_says_why() -> Result<()> {
        let mut harness = room(true)?;
        for (source, kind, seen) in [
            (
                "canopy.run(command.room.hide(), first)",
                ScriptErrorKind::WrongOwner,
                "wrong_owner room::hide room",
            ),
            (
                "canopy.run(command.lamp.burn(), first)",
                ScriptErrorKind::DisabledCommand,
                "command_disabled lamp::burn nil",
            ),
            (
                "canopy.run(command.lamp.column(), first)",
                ScriptErrorKind::MissingInjected,
                "missing_injected nil nil",
            ),
        ] {
            let (error, fields) = failure(&mut harness, source);
            assert_eq!(error.script_kind(), kind, "{source}: {error}");
            assert_eq!(fields, seen, "{source}: {error}");
        }
        let (error, _) = failure(&mut harness, "canopy.run(command.lamp.burn(), first)");
        assert!(error.to_string().contains("no oil"), "{error}");

        // No lamp is left in the tree, so a search finds no owner.
        eval(&mut harness, "room.remove()")?;
        let error = harness
            .canopy
            .eval_script(
                r#"
                canopy.set_focus(canopy.root())
                local last = assert(canopy.find_node("room/lamp"))
                canopy.run(command.lamp.leave(), last)
                canopy.run(command.lamp.node())
                "#,
            )
            .expect_err("no lamp is left");
        assert_eq!(error.script_kind(), ScriptErrorKind::NoTarget, "{error}");
        Ok(())
    }

    #[test]
    fn a_removed_node_takes_no_command() -> Result<()> {
        for call in [
            "canopy.run(command.lamp.node(), first)",
            "canopy.commands(first)",
        ] {
            let mut harness = room(true)?;
            let error = eval(&mut harness, &format!("room.remove()\n{call}")).expect_err(call);
            assert_eq!(
                error.script_kind(),
                ScriptErrorKind::InvalidNode,
                "{call}: {error}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_node_that_its_command_detaches_still_returns() -> Result<()> {
        let mut harness = room(true)?;
        let result = eval(
            &mut harness,
            r#"
            canopy.run(command.lamp.light(3), first)
            local lit = canopy.run(command.lamp.leave(), first)
            canopy.assert(#canopy.find_nodes("room/lamp") == 1, "the lamp left the tree")
            return lit
            "#,
        )?;
        assert_eq!(result, ArgValue::Int(3));
        Ok(())
    }

    #[test]
    fn a_node_that_its_command_removes_still_returns() -> Result<()> {
        let mut harness = room(true)?;
        let result = eval(
            &mut harness,
            r#"
            canopy.run(command.lamp.light(3), first)
            return canopy.run(command.lamp.discard(), first)
            "#,
        )?;
        assert_eq!(result, ArgValue::Int(3));
        let left = eval(&mut harness, "return #lamps")?;
        assert_eq!(left, ArgValue::Int(1), "the lamp is gone");
        Ok(())
    }

    #[test]
    fn a_command_gets_the_event_of_the_running_binding() -> Result<()> {
        let mut harness = room(true)?;
        let column = eval(
            &mut harness,
            r#"
            local column = -1
            canopy.bind({
                mouse = "LeftDown",
                description = "Read the column",
                action = function() column = canopy.run(command.lamp.column(), second) end,
            })
            canopy.send_mouse("LeftDown", { x = 13, y = 2 })
            return column
            "#,
        )?;
        assert_eq!(harness.canopy.notices(), []);
        assert_eq!(column, ArgValue::Int(3));
        Ok(())
    }

    #[test]
    fn a_target_is_a_node_or_the_focus() -> Result<()> {
        let mut harness = room(true)?;
        for target in [
            r#""focs""#,
            r#"{ kind = "focus" }"#,
            "7",
            "false",
            "command.lamp.reset()",
        ] {
            for call in [
                format!("canopy.run(command.lamp.light(1), ({target}) :: any)"),
                format!("canopy.commands(({target}) :: any)"),
            ] {
                let error = eval(&mut harness, &call).expect_err(&call);
                assert!(
                    error
                        .to_string()
                        .contains(r#"target must be a node or "focus""#),
                    "{call}: {error}"
                );
            }
        }
        for call in [r#""lamp::light""#, "first", "nil"] {
            let call = format!("canopy.run(({call}) :: any)");
            let error = eval(&mut harness, &call).expect_err(&call);
            assert_eq!(
                error.script_kind(),
                ScriptErrorKind::TypeMismatch,
                "{call}: {error}"
            );
            assert!(error.to_string().contains("CommandCall"), "{error}");
        }
        assert_eq!(
            eval(&mut harness, "return canopy.run(command.lamp.title())")?,
            ArgValue::Null,
            "no refused call ran"
        );
        Ok(())
    }

    #[test]
    fn a_listing_reports_what_a_call_would_find() -> Result<()> {
        for focusable in [true, false] {
            let mut harness = room(focusable)?;
            eval(
                &mut harness,
                r#"
                local function listed(name: string, target: (NodeId | "focus")?): CommandStatusInfo
                    for _, info in canopy.commands(target) do
                        if info.owner .. "." .. info.name == name then return info.availability end
                    end
                    error(`{name} is not listed`)
                end
                local function agrees(target: (NodeId | "focus")?)
                    local found = canopy.run(command.lamp.node(), target)
                    canopy.assert(listed("lamp.node", target).target == found, "one node")
                    local burn = listed("lamp.burn", target)
                    canopy.assert(burn.status == "disabled" and burn.disabled_reason == "no oil")
                end
                agrees()
                agrees("focus")
                agrees(first)
                agrees(second)
                local hide = listed("room.hide", second)
                canopy.assert(not hide.available and hide.target == nil, "a lamp is no room")
                room.hide()
                agrees()
                agrees(first)
                "#,
            )?;
        }
        Ok(())
    }

    #[test]
    fn a_run_from_a_key_reaches_the_focus() -> Result<()> {
        let mut harness = room(true)?;
        eval(
            &mut harness,
            r#"
            canopy.bind({
                key = "Enter",
                description = "Light the lamp with the focus",
                action = function() canopy.run(command.lamp.light(1), "focus") end,
            })
            "#,
        )?;
        harness.key(KeyCode::Enter)?;
        assert_eq!(harness.canopy.notices(), []);
        assert_eq!(
            eval(
                &mut harness,
                "return canopy.run(command.lamp.title(), second)"
            )?,
            ArgValue::String("lit 1".into())
        );
        Ok(())
    }
}
