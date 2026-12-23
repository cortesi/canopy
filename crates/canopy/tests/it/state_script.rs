//! The state of the running application that scripts set and read back: its
//! motion, cursor looks, theme, and mode, and the fixtures that they apply.

#[cfg(test)]
mod tests {
    use canopy::{
        Canopy, CanopyBuilder, ViewContext, Widget,
        commands::{ArgValue, ScriptEnum},
        derive_commands,
        error::{Error, Result, ScriptErrorKind},
        geom::{Line, Size},
        layout::Layout,
        render::{MotionSettings, Render},
        runtime::TurnInput,
        script::Fixture,
        style::themes::{self, Theme},
    };

    /// One line of text.
    struct Sign(&'static str);

    #[derive_commands]
    impl Sign {}

    impl Widget for Sign {
        fn layout(&self) -> Layout {
            Layout::fill()
        }

        fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
            render.text("text", Line::new(0, 0, ctx.view().content.w), self.0)
        }
    }

    /// Show `start`, and register the fixtures of the tests.
    fn app() -> Result<Canopy> {
        let mut canopy = CanopyBuilder::new()
            .configure(|setup| {
                setup.add_commands::<Sign>()?;
                setup.register_fixture(Fixture::new("pair", "A sign with a child", |canopy| {
                    canopy.replace_root(Sign("pair"))?;
                    canopy.with_root_context(|ctx| {
                        ctx.add_child(ctx.node_id(), Sign("child")).map(|_| ())
                    })
                }))?;
                setup.register_fixture(Fixture::new("nested", "Evaluate a script", |canopy| {
                    canopy.replace_root(Sign("nested"))?;
                    canopy.eval_script("return 1").map(|_| ())
                }))
            })
            .build()?;
        canopy.replace_root(Sign("start"))?;
        canopy.set_screen_size(Size::new(8, 2))?;
        canopy.turn(TurnInput::Prepare)?;
        Ok(canopy)
    }

    /// Return the names of the nodes from `node` down, each with its depth.
    fn tree(canopy: &mut Canopy) -> Result<ArgValue> {
        canopy.eval_script(
            r#"
            local found: { string } = {}
            local function visit(node: NodeId, depth: number)
                local info = canopy.node_info(node)
                table.insert(found, `{depth} {info.name}`)
                for _, child in info.children do
                    visit(child, depth + 1)
                end
            end
            visit(canopy.root(), 0)
            table.insert(found, canopy.screen_text())
            return found
            "#,
        )
    }

    /// Run a script that asserts, in the strict mode.
    fn check(canopy: &mut Canopy, source: &str) -> Result<()> {
        canopy
            .eval_script(&format!("--!strict\n{source}"))
            .map(|_| ())
    }

    #[test]
    fn motion_reads_back_what_a_script_sets() -> Result<()> {
        let mut canopy = app()?;
        check(
            &mut canopy,
            r#"
            local start = canopy.motion()
            canopy.assert(start.enabled == true, "motion starts on")
            canopy.assert(start.max_fps == 30, "the default rate")
            canopy.assert(start.idle_ms == 300000, "the default pause")
            canopy.assert(start.blink_ms == 10000, "the default pause of the cursor")
            canopy.set_motion({ enabled = false, max_fps = 12, idle_ms = 333 })
            local set = canopy.motion()
            canopy.assert(set.enabled == false and set.max_fps == 12, "both are set")
            canopy.assert(set.idle_ms == 333, "the time is set")
            canopy.assert(set.blink_ms == 10000, "an omitted field keeps its value")
            canopy.set_motion(start)
            "#,
        )?;
        assert_eq!(
            canopy.motion(),
            Default::default(),
            "a read can be set again"
        );
        Ok(())
    }

    #[test]
    fn a_script_can_set_the_least_rate_of_motion_that_it_reads() -> Result<()> {
        let mut canopy = app()?;
        canopy.set_motion(MotionSettings {
            max_fps: 0,
            ..MotionSettings::default()
        });
        check(
            &mut canopy,
            r#"
            local start = canopy.motion()
            canopy.assert(start.max_fps == 1, "no rate counts as the least one")
            canopy.set_motion(start)
            "#,
        )
    }

    #[test]
    fn a_cursor_look_reads_back_what_a_script_sets() -> Result<()> {
        let mut canopy = app()?;
        check(
            &mut canopy,
            r##"
            local start = canopy.cursor_look("cursor/vi/insert")
            canopy.assert(start.shape ~= nil and start.color ~= nil and start.motion ~= nil, "every field is set")
            canopy.set_cursor_look("cursor/vi/insert", { color = "#ff0000", motion = "pulse" })
            local set = canopy.cursor_look("cursor/vi/insert")
            canopy.assert(set.color == "#ff0000" and set.motion == "pulse", "both are set")
            canopy.assert(set.shape == start.shape, "an omitted field keeps its value")
            canopy.set_theme("dracula")
            canopy.assert(canopy.cursor_look("cursor/vi/insert").color == "#ff0000", "a theme keeps it")
            -- A role without a look of its own shows as its parent does.
            canopy.assert(canopy.cursor_look("cursor/vi/insert/own").color == "#ff0000", "the parent role")
            "##,
        )
    }

    #[test]
    fn a_script_sets_each_stock_theme_by_name() -> Result<()> {
        let mut canopy = app()?;
        let ground = |canopy: &mut Canopy, theme: Theme| -> Result<_> {
            canopy.eval_script(&format!("canopy.set_theme({:?})", theme.name()))?;
            Ok(canopy.palette().bg)
        };
        for &theme in Theme::ALL {
            assert_eq!(ground(&mut canopy, theme)?, theme.palette().bg, "{theme:?}");
        }
        assert_eq!(ground(&mut canopy, Theme::Dracula)?, themes::dracula().bg);
        let error = canopy
            .eval_script(r#"canopy.set_theme("neon" :: any)"#)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(
                "parameter `theme`: unknown value `neon`; expected one of default_dark, dracula, \
                 gruvbox_dark, solarized_dark, solarized_light"
            ),
            "{error}"
        );
        Ok(())
    }

    #[test]
    fn no_mode_is_nil() -> Result<()> {
        let mut canopy = app()?;
        check(
            &mut canopy,
            r#"
            canopy.assert(canopy.mode() == nil, "no mode is active")
            canopy.enter_mode("insert")
            canopy.assert(canopy.mode() == "insert", "the mode is active")
            "#,
        )?;
        assert_eq!(canopy.mode(), Some("insert"));
        canopy.eval_script(r#"canopy.leave_mode("insert")"#)?;
        assert_eq!(canopy.mode(), None);
        Ok(())
    }

    #[test]
    fn a_script_applies_a_fixture_as_the_application_does() -> Result<()> {
        let mut native = app()?;
        native.apply_fixture("pair")?;
        let mut scripted = app()?;
        assert_eq!(scripted.applied_fixture(), None);
        scripted.eval_script(r#"canopy.apply_fixture("pair")"#)?;
        assert_eq!(scripted.applied_fixture(), Some("pair"));
        let applied = tree(&mut native)?;
        assert_ne!(applied, tree(&mut app()?)?);
        assert_eq!(tree(&mut scripted)?, applied);
        Ok(())
    }

    #[test]
    fn a_script_goes_on_after_a_fixture_that_replaces_the_root() -> Result<()> {
        let mut canopy = app()?;
        check(
            &mut canopy,
            r#"
            canopy.apply_fixture("pair")
            -- The first poll parks the script until the next frame.
            local polls = 0
            canopy.wait_for(function()
                polls += 1
                return polls > 1
            end, 5000)
            canopy.assert(#canopy.node_info(canopy.root()).children == 1, "the fixture holds")
            "#,
        )
    }

    #[test]
    fn an_unknown_fixture_is_an_error_that_lists_the_names() -> Result<()> {
        let mut canopy = app()?;
        let before = tree(&mut canopy)?;
        let error = canopy
            .eval_script(r#"canopy.apply_fixture("pairs")"#)
            .unwrap_err();
        assert_eq!(error.script_kind(), ScriptErrorKind::NotFound);
        let names = "fixture `pairs`; the fixtures are nested, pair";
        assert!(error.to_string().contains(names), "{error}");
        assert_eq!(tree(&mut canopy)?, before);
        assert_eq!(canopy.applied_fixture(), None);

        let mut bare = CanopyBuilder::new().build()?;
        let error = bare.apply_fixture("pair").unwrap_err();
        assert!(matches!(error, Error::NotFound(_)));
        let none = "fixture `pair`; the application registers none";
        assert!(error.to_string().contains(none), "{error}");
        Ok(())
    }

    #[test]
    fn a_fixture_of_a_script_cannot_evaluate_and_keeps_what_it_did() -> Result<()> {
        let mut canopy = app()?;
        check(
            &mut canopy,
            r#"
            local ok, failure = pcall(function()
                canopy.apply_fixture("nested")
            end)
            canopy.assert(not ok, "the fixture fails")
            canopy.assert((failure :: any).kind == "script_busy", tostring(failure))
            canopy.assert(canopy.shows("nested"), "what the fixture did stays")
            "#,
        )?;
        assert_eq!(canopy.applied_fixture(), None);
        Ok(())
    }

    /// Every parameter that takes a node says so, and every parameter that
    /// limits a read to a part of the screen has one name.
    #[test]
    fn a_parameter_that_takes_a_node_is_named_for_it() -> Result<()> {
        let mut canopy = app()?;
        let api = canopy.script_api()?;
        for part in [
            "node_info: (node: NodeId) -> NodeInfo,",
            "set_focus: (node: NodeId) -> boolean,",
            "diagnostic_dump: (node: NodeId?) -> string,",
            "available_bindings: (node: NodeId?) -> BindingSnapshot,",
            "menu_bindings: (menu: string, node: NodeId?) -> {AvailableBinding},",
            "explain_key: (key: string, node: NodeId?) -> KeyRouteExplanation,",
        ] {
            assert!(api.contains(part), "{part}: {api}");
        }
        assert!(api.contains("screen_text: (within: "), "{api}");
        for call in ["canopy.node_info", "canopy.set_focus"] {
            let error = canopy
                .eval_script(&format!("({call} :: any)()"))
                .unwrap_err()
                .to_string();
            assert!(error.contains("argument `node` is required"), "{error}");
        }
        Ok(())
    }
}
