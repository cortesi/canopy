//! Stored command calls retain exact targets as the tree changes.

#[cfg(test)]
mod tests {
    use std::any::Any;

    use canopy::{
        Canopy, CanopyBuilder, Context, NodeId, NodeName, Register, TypedId, ViewContext, Widget,
        commands::{CommandNode, CommandStatus, CommandTarget},
        derive_commands,
        error::Result,
        geom::Size,
        input::{key, mouse},
        layout::{Direction, Layout},
        testing::harness::Harness,
    };
    use canopy_widgets::{
        Button, Dropdown, List, Picker, PickerList, Root, Selectable, Selector, Text,
    };

    struct App;

    impl Widget for App {
        fn layout(&self) -> Layout {
            Layout::fill().direction(Direction::Row)
        }
    }

    #[derive(Default)]
    struct Counter {
        presses: usize,
        rows: Vec<usize>,
    }

    #[derive_commands]
    impl Counter {
        fn can_press(&self, _ctx: &dyn ViewContext) -> Result<CommandStatus> {
            Ok(CommandStatus::Enabled)
        }

        #[command(enabled = "can_press")]
        fn press(&mut self) {
            self.presses += 1;
        }

        #[command]
        fn activate(&mut self, index: usize) {
            self.rows.push(index);
        }
    }

    impl Widget for Counter {
        fn name(&self) -> NodeName {
            NodeName::convert("counter")
        }

        fn layout(&self) -> Layout {
            Layout::fill()
        }
    }

    struct Setup {
        canopy: Canopy,
        app: TypedId<App>,
        first: TypedId<Counter>,
        second: TypedId<Counter>,
    }

    fn setup() -> Result<Setup> {
        let mut canopy = CanopyBuilder::new()
            .configure(|setup| {
                Root::register(setup)?;
                setup.add_commands::<Counter>()?;
                setup.add_commands::<Button>()
            })
            .build()?;
        let app = Root::new().install(&mut canopy, App)?;
        let (first, second) = canopy.with_context(app, |ctx| {
            let first = ctx.add_child(ctx.node_id(), Counter::default())?;
            let second = ctx.add_child(ctx.node_id(), Counter::default())?;
            Ok((first, second))
        })?;
        Ok(Setup {
            canopy,
            app,
            first,
            second,
        })
    }

    fn insert_owner(
        canopy: &mut Canopy,
        app: TypedId<App>,
        first: TypedId<Counter>,
        second: TypedId<Counter>,
    ) -> Result<TypedId<Counter>> {
        canopy.with_context(app, |ctx| {
            let extra = ctx.create_detached(Counter::default())?;
            ctx.set_children(
                ctx.node_id(),
                vec![extra.into(), first.into(), second.into()],
            )?;
            Ok(extra)
        })
    }

    #[test]
    fn button_retains_exact_target_and_can_target_its_containing_owner() -> Result<()> {
        let Setup {
            mut canopy,
            app,
            first,
            second,
        } = setup()?;
        let button = canopy.with_context(first, |ctx| {
            ctx.add_child(
                ctx.node_id(),
                Button::new("Press second").with_command(
                    Counter::call_press().with_target(CommandTarget::Exact(second.into())),
                ),
            )
        })?;
        canopy.with_root_context(|ctx| {
            ctx.dispatch_exact(button, &Button::call_press())?;
            Ok(())
        })?;
        let extra = insert_owner(&mut canopy, app, first, second)?;
        canopy.with_root_context(|ctx| {
            ctx.dispatch_exact(button, &Button::call_press())?;
            ctx.detach(button)?;
            ctx.attach(second, button)?;
            // The button is active while its containing owner checks
            // eligibility.
            ctx.dispatch_exact(button, &Button::call_press())?;
            Ok(())
        })?;
        canopy.with_root_view(|ctx| {
            for id in [first, extra] {
                ctx.with_widget(id, |counter: &Counter| {
                    assert_eq!(counter.presses, 0);
                    Ok(())
                })?;
            }
            ctx.with_widget(second, |counter: &Counter| {
                assert_eq!(counter.presses, 3);
                Ok(())
            })
        })
    }

    #[test]
    fn list_retains_exact_target_and_row_index_after_owner_insertion() -> Result<()> {
        let Setup {
            mut canopy,
            app,
            first,
            second,
        } = setup()?;
        let row = canopy.with_context(first, |ctx| {
            let list = ctx.add_child(
                ctx.node_id(),
                List::<Text>::new().with_on_activate(
                    Counter::spec_activate()
                        .call()
                        .with_target(CommandTarget::Exact(second.into())),
                ),
            )?;
            let row = ctx.with_widget_mut(list, |list: &mut List<Text>, ctx| {
                list.append(ctx, Text::new("Activate"))
            })?;
            Ok(row)
        })?;
        let mut harness = Harness::from_canopy(canopy, Size::new(60, 8))?;
        for insert in [false, true] {
            if insert {
                insert_owner(&mut harness.canopy, app, first, second)?;
            }
            harness.render()?;
            let location = harness.canopy.with_root_view(|ctx| {
                let view = ctx.view_of(row).expect("row view");
                view.outer.tl
            });
            for action in [mouse::Action::Down, mouse::Action::Up] {
                harness.mouse(mouse::MouseEvent {
                    action,
                    button: mouse::Button::Left,
                    modifiers: key::Empty,
                    location,
                })?;
            }
        }
        harness.canopy.with_root_view(|ctx| {
            for child in ctx.children_of(app) {
                ctx.with_widget_dyn(child, |widget| {
                    let counter = (widget as &dyn Any).downcast_ref::<Counter>().unwrap();
                    if child == NodeId::from(second) {
                        assert_eq!(counter.rows, vec![0, 0]);
                    } else {
                        assert!(counter.rows.is_empty());
                    }
                    Ok(())
                })?;
            }
            Ok(())
        })
    }

    /// A list row that takes the focus. Each `KIND` is a row type of its own.
    struct Row<const KIND: usize>;

    impl<const KIND: usize> Widget for Row<KIND> {
        fn layout(&self) -> Layout {
            Layout::column().flex_horizontal(1).fixed_height(1)
        }

        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            true
        }

        fn name(&self) -> NodeName {
            NodeName::convert("row")
        }
    }

    impl<const KIND: usize> Selectable for Row<KIND> {
        fn set_selected(&mut self, _selected: bool) {}
    }

    #[test]
    fn a_generic_widget_has_the_name_that_owns_its_commands() -> Result<()> {
        /// Compare the name of `widget` with the owner of each of its commands.
        fn check<W: Widget + CommandNode>(widget: &W) {
            assert!(!W::commands().is_empty());
            for command in W::commands() {
                assert_eq!(widget.name(), command.owner);
            }
        }
        check(&Selector::new(vec![String::new()]));
        check(&Dropdown::new(vec![String::new()])?);
        check(&List::<Row<0>>::new());
        check(&Picker::<String>::new());
        check(&PickerList::<String>::new());
        Ok(())
    }

    /// Mount a list with three rows of one type.
    fn add_list<const KIND: usize>(ctx: &mut dyn Context) -> Result<TypedId<List<Row<KIND>>>> {
        let list = ctx.add_child(ctx.node_id(), List::<Row<KIND>>::new())?;
        ctx.with_widget_mut(list, |list: &mut List<Row<KIND>>, ctx| {
            for _ in 0..3 {
                list.append(ctx, Row::<KIND>)?;
            }
            Ok(())
        })?;
        Ok(list)
    }

    /// Return the index of the row that a list selects.
    fn selected<const KIND: usize>(
        harness: &mut Harness,
        list: TypedId<List<Row<KIND>>>,
    ) -> Option<usize> {
        harness.with_widget(list, |list: &mut List<Row<KIND>>| list.selected_index())
    }

    #[test]
    fn lists_and_selectors_of_two_item_types_answer_in_one_application() -> Result<()> {
        let mut harness = Harness::builder(App)
            .register::<List<Row<0>>>()
            .register::<List<Row<1>>>()
            .register::<Selector<String>>()
            .register::<Selector<&'static str>>()
            .script(
                "keys",
                r#"
                canopy.keymap({
                    path = "list",
                    { key = "j", description = "Next row", action = command.list.select_by(1) },
                })
                canopy.keymap({
                    path = "selector",
                    { key = "j", description = "Next", action = command.selector.select_by(1) },
                    {
                        key = "Enter",
                        description = "Choose",
                        action = function()
                            selector.choose()
                        end,
                    },
                })
                "#,
            )
            .size(60, 8)
            .build()?;
        let (first, second, owned, borrowed) = harness.canopy.with_root_context(|ctx| {
            let items = ["one", "two", "three"];
            Ok((
                add_list::<0>(ctx)?,
                add_list::<1>(ctx)?,
                ctx.add_child(
                    ctx.node_id(),
                    Selector::new(items.map(String::from).to_vec()),
                )?,
                ctx.add_child(ctx.node_id(), Selector::new(items.to_vec()))?,
            ))
        })?;
        harness.render()?;

        for (presses, list) in [(1, NodeId::from(first)), (2, second.into())] {
            harness.canopy.with_root_context(|ctx| {
                let row = ctx.children_of(list)[0];
                ctx.set_focus(row).map(|_| ())
            })?;
            for _ in 0..presses {
                harness.key('j')?;
            }
        }
        assert_eq!(selected(&mut harness, first), Some(1));
        assert_eq!(selected(&mut harness, second), Some(2));

        for (presses, selector) in [(1, NodeId::from(owned)), (2, borrowed.into())] {
            harness
                .canopy
                .with_root_context(|ctx| ctx.set_focus(selector).map(|_| ()))?;
            for _ in 0..presses {
                harness.key('j')?;
            }
            harness.key(key::KeyCode::Enter)?;
        }
        harness.with_widget(owned, |selector: &mut Selector<String>| {
            assert_eq!(selector.chosen_index(), Some(1));
        });
        harness.with_widget(borrowed, |selector: &mut Selector<&'static str>| {
            assert_eq!(selector.chosen_index(), Some(2));
        });
        assert_eq!(harness.canopy.notices(), []);
        Ok(())
    }
}
