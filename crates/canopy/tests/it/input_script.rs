//! The text that a script finds on the screen, and the keys, pastes, and mouse
//! inputs that it sends.

#[cfg(test)]
mod tests {
    use std::mem;

    use canopy::{
        Context, EventOutcome, NodeId, ViewContext, Widget,
        commands::ArgValue,
        derive_commands,
        error::{Error, Result, ScriptErrorKind},
        geom::{Line, Rect},
        input::{
            Event,
            key::{Key, KeyCode},
            mouse::{Action, Mouse},
        },
        layout::{Layout, LayoutOverride, MeasureOverflow},
        render::Render,
        testing::harness::Harness,
    };

    /// A pane that shows one line of text, and keeps the input that it gets.
    #[derive(Default)]
    struct Pane {
        /// The text of the first row.
        text: String,
        /// Whether a press hides the pane.
        vanishes: bool,
        /// Each input in order, a mouse input with its cell in the pane.
        seen: Vec<String>,
    }

    #[derive_commands]
    impl Pane {
        /// Replace the text.
        #[command]
        fn show(&mut self, text: String) {
            self.text = text;
        }
    }

    impl Widget for Pane {
        fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
            render.text("text", Line::new(0, 0, ctx.view().content.w), &self.text)
        }

        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            true
        }

        fn accepts_key(&self, _key: Key, _ctx: &dyn ViewContext) -> bool {
            true
        }

        fn on_key(&mut self, key: Key, _ctx: &mut dyn Context) -> Result<()> {
            if key.key == KeyCode::Char('!') {
                return Err(Error::Internal("the pane broke".into()));
            }
            self.seen.push(key.to_string());
            Ok(())
        }

        fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
            match event {
                Event::Mouse(mouse) if mouse.action != Action::Leave => {
                    let (x, y) = (mouse.location.x, mouse.location.y);
                    self.seen.push(format!("{} {x},{y}", Mouse::from(*mouse)));
                    if self.vanishes {
                        ctx.set_hidden(ctx.node_id(), true)?;
                    }
                }
                Event::Paste(text) => self.seen.push(format!("paste {text:?}")),
                _ => return Ok(EventOutcome::Ignore),
            }
            Ok(EventOutcome::Handle)
        }
    }

    /// Two panes of ten by five cells, side by side.
    #[derive(Default)]
    struct Board {
        /// The left pane.
        left: Option<NodeId>,
    }

    #[derive_commands]
    impl Board {
        /// Hide the left pane.
        #[command]
        fn hide(&self, ctx: &mut dyn Context) -> Result<()> {
            ctx.set_hidden(self.left()?, true).map(|_| ())
        }

        /// Detach the left pane.
        #[command]
        fn detach(&self, ctx: &mut dyn Context) -> Result<()> {
            ctx.detach(self.left()?)
        }

        /// Remove the left pane.
        #[command]
        fn remove(&self, ctx: &mut dyn Context) -> Result<()> {
            ctx.remove_subtree(self.left()?)
        }

        /// Return the left pane.
        fn left(&self) -> Result<NodeId> {
            self.left
                .ok_or_else(|| Error::Invalid("no left pane".into()))
        }
    }

    impl Widget for Board {
        fn layout(&self) -> Layout {
            Layout::row()
        }

        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            let left = ctx.add_child(ctx.node_id(), Pane::default())?;
            let right = ctx.add_child(ctx.node_id(), Pane::default())?;
            ctx.set_layout_override(left, LayoutOverride::fill())?;
            ctx.set_layout_override(right, LayoutOverride::fill())?;
            ctx.set_focus(left)?;
            self.left = Some(left.into());
            Ok(())
        }
    }

    /// Mount a board on a screen of 20 by 5 cells, and return its panes.
    fn board() -> Result<(Harness, NodeId, NodeId)> {
        let mut harness = Harness::builder(Board::default())
            .configure(|setup| {
                setup.add_commands::<Board>()?;
                setup.add_commands::<Pane>()
            })
            .size(20, 5)
            .build()?;
        harness.render()?;
        let [left, right] = harness.find_nodes("board/pane")?[..] else {
            panic!("a board has two panes");
        };
        Ok((harness, left, right))
    }

    /// Return the input that a pane got since the last call.
    fn seen(harness: &mut Harness, pane: NodeId) -> Vec<String> {
        harness.with_widget(pane, |pane: &mut Pane| mem::take(&mut pane.seen))
    }

    #[test]
    fn a_click_takes_a_point_a_rectangle_or_a_node() -> Result<()> {
        let (mut harness, left, right) = board()?;
        harness.script("canopy.send_click({ x = 1, y = 3 })")?;
        assert_eq!(seen(&mut harness, left), ["LeftDown 1,3", "LeftUp 1,3"]);

        // The middle of an even width is the cell before the center line.
        harness.script("canopy.send_click({ x = 12, y = 0, w = 4, h = 3 })")?;
        assert_eq!(seen(&mut harness, right), ["LeftDown 3,1", "LeftUp 3,1"]);

        harness.script(r#"canopy.send_click(canopy.find_nodes("board/pane")[1])"#)?;
        assert_eq!(seen(&mut harness, left), ["LeftDown 4,2", "LeftUp 4,2"]);
        assert!(seen(&mut harness, right).is_empty());

        // Only the part of an area that shows counts.
        harness.script("canopy.send_click({ x = 16, y = 2, w = 100, h = 100 })")?;
        assert_eq!(seen(&mut harness, right), ["LeftDown 7,3", "LeftUp 7,3"]);
        Ok(())
    }

    #[test]
    fn a_click_on_text_that_a_script_finds_reaches_it() -> Result<()> {
        let (mut harness, _left, right) = board()?;
        harness.with_widget(right, |pane: &mut Pane| pane.text = "ab save".into());
        harness.script(r#"canopy.send_click(assert(canopy.find_text("save")))"#)?;
        assert_eq!(seen(&mut harness, right), ["LeftDown 4,0", "LeftUp 4,0"]);
        Ok(())
    }

    #[test]
    fn a_drag_goes_from_one_place_to_another() -> Result<()> {
        let (mut harness, left, right) = board()?;
        harness.script(
            r#"
            local panes = canopy.find_nodes("board/pane")
            canopy.send_drag(panes[1], panes[2])
            "#,
        )?;
        assert_eq!(seen(&mut harness, left), ["LeftDown 4,2"]);
        assert_eq!(seen(&mut harness, right), ["LeftDrag 4,2", "LeftUp 4,2"]);
        Ok(())
    }

    #[test]
    fn a_mouse_input_is_any_spec_that_a_binding_takes() -> Result<()> {
        let (mut harness, left, _right) = board()?;
        harness.script(
            r#"
            local marks = 0
            canopy.bind({
                mouse = "ctrl-LeftDown",
                phase = "before_widget",
                description = "Mark",
                action = function() marks += 1 end,
            })
            local at = { x = 2, y = 1 }
            canopy.send_mouse("LeftDown", at)
            canopy.assert(marks == 0, "a press without the modifier does not reach the binding")
            canopy.send_mouse("ctrl-LeftDown", at)
            canopy.assert(marks == 1, "the modifier reaches the binding")
            for _, spec in { "MiddleDrag", "Moved", "RightUp", "ScrollUp", "shift+ScrollRight" } do
                canopy.send_mouse(spec, at)
            end
            "#,
        )?;
        assert_eq!(
            seen(&mut harness, left),
            [
                "LeftDown 2,1",
                "MiddleDrag 2,1",
                "Moved 2,1",
                "RightUp 2,1",
                "ScrollUp 2,1",
                "Shift+ScrollRight 2,1",
            ]
        );
        for (spec, reason) in [
            ("Leave", "the pointer leaving a node runs no binding"),
            ("LeftClick", "unknown mouse action: LeftClick"),
            ("", "input specification cannot be empty"),
        ] {
            let error = harness
                .script(&format!("canopy.send_mouse({spec:?}, {{ x = 0, y = 0 }})"))
                .expect_err(spec);
            assert!(error.to_string().contains(reason), "{spec}: {error}");
        }
        assert!(seen(&mut harness, left).is_empty());
        Ok(())
    }

    #[test]
    fn a_place_is_read_once_so_a_release_stays_on_the_pressed_cell() -> Result<()> {
        let (mut harness, left, _right) = board()?;
        harness.with_widget(left, |pane: &mut Pane| pane.vanishes = true);
        harness.script(r#"canopy.send_click(canopy.find_nodes("board/pane")[1])"#)?;
        // The release goes to whatever lies there once the press hid the pane.
        assert_eq!(seen(&mut harness, left), ["LeftDown 4,2"]);
        Ok(())
    }

    #[test]
    fn a_place_that_does_not_show_is_an_error_that_says_why() -> Result<()> {
        for (how, kind, reason) in [
            ("hide", ScriptErrorKind::Invalid, "is hidden"),
            ("detach", ScriptErrorKind::NodeDetached, "is detached"),
            ("remove", ScriptErrorKind::InvalidNode, "no longer valid"),
        ] {
            let (mut harness, left, right) = board()?;
            let error = harness
                .script(&format!(
                    r#"
                    local pane = canopy.find_nodes("board/pane")[1]
                    board.{how}()
                    canopy.send_click(pane)
                    "#
                ))
                .expect_err(how);
            assert_eq!(error.script_kind(), kind, "{how}: {error}");
            assert!(error.to_string().contains(reason), "{how}: {error}");
            assert!(seen(&mut harness, right).is_empty(), "{how}");
            if how != "remove" {
                assert!(seen(&mut harness, left).is_empty(), "{how}");
            }
        }

        let (mut harness, left, _right) = board()?;
        for (at, reason) in [
            ("{ x = 1, y = 1, w = 0, h = 2 }", "the rectangle is empty"),
            (
                "{ x = 20, y = 0, w = 5, h = 5 }",
                "the rectangle is off the screen",
            ),
            ("{ x = 4294967295, y = 0 }", "4294967295"),
        ] {
            for call in [
                format!("canopy.send_click({at})"),
                format!("canopy.send_mouse(\"Moved\", {at})"),
                format!("canopy.send_drag({{ x = 1, y = 1 }}, {at})"),
            ] {
                let error = harness.script(&call).expect_err(&call);
                assert_eq!(error.script_kind(), ScriptErrorKind::Invalid, "{call}");
                assert!(error.to_string().contains(reason), "{call}: {error}");
            }
        }
        // A drag with one wrong place sends nothing.
        assert!(seen(&mut harness, left).is_empty());
        Ok(())
    }

    /// A frame of ten cells on a wider screen, which cuts its panes.
    struct Frame {
        /// The width of the first pane.
        before: u32,
        /// The width of the second pane.
        width: u32,
    }

    impl Widget for Frame {
        fn layout(&self) -> Layout {
            Layout::row()
                .fixed_width(10)
                .fixed_height(1)
                .overflow_x(MeasureOverflow::Unbounded)
        }

        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            for (text, width) in [("", self.before), ("one two three", self.width)] {
                let text = text.to_string();
                let pane = ctx.add_child(
                    ctx.node_id(),
                    Pane {
                        text,
                        ..Pane::default()
                    },
                )?;
                ctx.set_layout_override(
                    pane,
                    LayoutOverride::new().fixed_width(width).fixed_height(1),
                )?;
            }
            Ok(())
        }
    }

    /// Mount a frame on a screen of 40 by 1 cells, and return its second pane.
    fn frame(before: u32, width: u32) -> Result<(Harness, NodeId)> {
        let mut harness = Harness::builder(Frame { before, width })
            .size(40, 1)
            .build()?;
        harness.render()?;
        let pane = harness.find_nodes("frame/pane")?[1];
        Ok((harness, pane))
    }

    #[test]
    fn a_node_is_the_part_of_it_that_its_ancestors_show() -> Result<()> {
        let (mut harness, pane) = frame(4, 30)?;
        harness.script(
            r#"
            local pane = canopy.find_nodes("frame/pane")[2]
            canopy.send_click(pane)
            canopy.assert(canopy.shows("one", pane), "the part in the frame shows")
            canopy.assert(not canopy.shows("three", pane), "the part past the frame does not")
            canopy.assert(canopy.screen_text(pane) == "one tw", canopy.screen_text(pane))
            "#,
        )?;
        assert_eq!(seen(&mut harness, pane), ["LeftDown 2,0", "LeftUp 2,0"]);

        for (before, width, reason) in [
            (12, 5, "the content of node /frame/pane is off the screen"),
            (4, 0, "the content of node /frame/pane is empty"),
        ] {
            let (mut harness, pane) = frame(before, width)?;
            let error = harness
                .script(r#"canopy.send_click(canopy.find_nodes("frame/pane")[2])"#)
                .expect_err(reason);
            assert_eq!(error.script_kind(), ScriptErrorKind::Invalid, "{error}");
            assert!(error.to_string().contains(reason), "{reason}: {error}");
            assert!(seen(&mut harness, pane).is_empty(), "{reason}");
        }
        Ok(())
    }

    #[test]
    fn text_types_one_key_for_each_character() -> Result<()> {
        let (mut harness, left, _right) = board()?;
        harness.script(r#"canopy.send_text("Hi é\r\n\t界\n")"#)?;
        assert_eq!(
            seen(&mut harness, left),
            ["H", "i", "Space", "é", "Enter", "Tab", "界", "Enter"]
        );
        harness.script(r#"canopy.send_text("")"#)?;
        assert!(seen(&mut harness, left).is_empty());

        // The keys take the route of any other key.
        harness.script(
            r#"
            local saved = 0
            canopy.bind({
                key = "s",
                phase = "before_widget",
                description = "Save",
                action = function() saved += 1 end,
            })
            canopy.send_text("ask")
            canopy.assert(saved == 1, "a binding takes its key")
            "#,
        )?;
        assert_eq!(seen(&mut harness, left), ["a", "k"]);
        Ok(())
    }

    #[test]
    fn an_error_stops_typed_text_after_the_keys_before_it() -> Result<()> {
        let (mut harness, left, _right) = board()?;
        let error = harness
            .script(r#"canopy.send_text("ab!cd")"#)
            .expect_err("the pane fails on the third key");
        assert_eq!(error.script_kind(), ScriptErrorKind::Internal, "{error}");
        assert_eq!(seen(&mut harness, left), ["a", "b"]);
        Ok(())
    }

    #[test]
    fn a_paste_is_one_event() -> Result<()> {
        let (mut harness, left, _right) = board()?;
        harness.script(r#"canopy.send_paste("one\ntwo\n")"#)?;
        assert_eq!(seen(&mut harness, left), [r#"paste "one\ntwo\n""#]);
        Ok(())
    }

    #[test]
    fn a_script_finds_the_cells_of_a_text() -> Result<()> {
        let (mut harness, _left, _right) = board()?;
        harness.script(
            r#"
            local panes = canopy.find_nodes("board/pane")
            local left, right = panes[1], panes[2]
            local function finds(text: string, within: (Rect | NodeId)?): string
                local at = canopy.find_text(text, within)
                canopy.assert(canopy.shows(text, within) == (at ~= nil), "shows agrees with find_text")
                return if at == nil then "nothing" else `{at.x},{at.y},{at.w},{at.h}`
            end
            local function expect(found: string, expected: string)
                canopy.assert(found == expected, `found {found}, expected {expected}`)
            end

            -- The search prepares the change first.
            canopy.run(command.pane.show("a界b界a"), left)
            canopy.run(command.pane.show("Save b"), right)

            -- A wide character is two cells.
            expect(finds("b"), "3,0,1,1")
            expect(finds("界"), "1,0,2,1")
            expect(finds("界a"), "4,0,3,1")
            expect(finds("Save"), "10,0,4,1")
            expect(finds("save"), "nothing")
            expect(finds("Cancel"), "nothing")

            -- A node and a rectangle limit the search.
            expect(finds("b", left), "3,0,1,1")
            expect(finds("b", right), "15,0,1,1")
            expect(finds("Save", left), "nothing")
            expect(finds("界", { x = 2, y = 0, w = 18, h = 5 }), "4,0,2,1")
            expect(finds("Save", { x = 10, y = -2, w = 100, h = 100 }), "10,0,4,1")
            expect(finds("Save", { x = 0, y = 1, w = 20, h = 4 }), "nothing")
            expect(finds("Save", { x = 30, y = 0, w = 20, h = 4 }), "nothing")
            expect(finds("Save", { x = 0, y = 0, w = 0, h = 4 }), "nothing")

            "#,
        )
    }

    #[test]
    fn a_node_that_does_not_show_holds_no_text() -> Result<()> {
        for how in ["hide", "detach"] {
            let (mut harness, left, right) = board()?;
            harness.with_widget(left, |pane: &mut Pane| pane.text = "left".into());
            harness.with_widget(right, |pane: &mut Pane| pane.text = "left behind".into());
            harness.script(&format!(
                r#"
                local pane = canopy.find_nodes("board/pane")[1]
                canopy.assert(canopy.shows("left", pane), "the pane shows its text")
                board.{how}()
                canopy.assert(canopy.shows("left"), "the other pane takes the cells")
                canopy.assert(not canopy.shows("left", pane), "the pane shows nothing")
                canopy.assert(canopy.screen_text(pane) == "", "and has no text")
                "#
            ))?;
        }
        Ok(())
    }

    #[test]
    fn a_text_to_find_is_one_line_and_not_empty() -> Result<()> {
        let (mut harness, _left, _right) = board()?;
        for call in [
            r#"canopy.find_text("")"#,
            r#"canopy.shows("")"#,
            r#"canopy.find_text("one\ntwo")"#,
            r#"canopy.shows("one\r")"#,
        ] {
            let error = harness.script(call).expect_err(call);
            assert_eq!(error.script_kind(), ScriptErrorKind::Invalid, "{call}");
        }
        let error = harness
            .script(
                r#"
                local pane = canopy.find_nodes("board/pane")[1]
                board.remove()
                canopy.shows("a", pane)
                "#,
            )
            .expect_err("a removed node is no area");
        assert_eq!(error.script_kind(), ScriptErrorKind::InvalidNode, "{error}");
        Ok(())
    }

    #[test]
    fn a_found_text_is_a_rectangle_record() -> Result<()> {
        let (mut harness, left, _right) = board()?;
        harness.with_widget(left, |pane: &mut Pane| pane.text = "ab".into());
        let found = harness
            .canopy
            .eval_script(r#"return canopy.find_text("b")"#)?;
        let ArgValue::Map(found) = found else {
            panic!("a rectangle is a record, got {found:?}");
        };
        assert_eq!(found.get("x"), Some(&ArgValue::Int(1)));
        assert_eq!(harness.locate("b"), Some(Rect::new(1, 0, 1, 1)));
        Ok(())
    }
}
