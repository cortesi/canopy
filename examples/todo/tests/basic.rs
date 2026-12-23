//! End-to-end keyboard interaction tests for the Todo example.

#[cfg(test)]
mod tests {
    use std::{any::TypeId, iter};

    use anyhow::{Context as _, Result as AnyResult, anyhow};
    use canopy::{
        commands::ArgValue,
        error::{Error, Result, ScriptErrorKind},
        geom::Size,
        input::key::KeyCode,
        script::EvalRequest,
        testing::harness::Harness,
    };
    use canopy_widgets::{Input, List};
    use musq::{Musq, sql};
    use todo::{TodoEntry, create_app, store::Store};

    fn add(h: &mut Harness, text: &str) -> Result<()> {
        h.key('a')?;
        for ch in text.chars() {
            h.key(ch)?;
        }
        h.key(KeyCode::Enter)
    }

    fn del_first(h: &mut Harness) -> Result<()> {
        h.key('g')?;
        h.key('d')
    }

    fn del_no_nav(h: &mut Harness) -> Result<()> {
        h.key('d')
    }

    fn list_len(h: &mut Harness) -> usize {
        h.canopy
            .with_root_context(|ctx| {
                ctx.with_unique_descendant::<List<TodoEntry, i64>, _>(|list, _| Ok(list.len()))
            })
            .expect("list node missing")
    }

    /// Build an app over a fresh in-memory database.
    fn app() -> AnyResult<(Harness, Store)> {
        let store = Store::open(":memory:")?;
        let canopy = create_app(store.clone(), None)?;
        let mut h = Harness::from_canopy(canopy, Size::new(100, 100))?;
        h.render()?;
        Ok((h, store))
    }

    #[test]
    fn add_item_via_script() -> AnyResult<()> {
        let (mut h, store) = app()?;

        h.key('a')?;
        h.key('h')?;
        h.key('i')?;
        h.key(KeyCode::Enter)?;
        assert_eq!(list_len(&mut h), 1);
        let todos = store.todos()?;
        assert_eq!(todos.len(), 1);
        assert_eq!(todos[0].item.trim(), "hi");
        Ok(())
    }

    #[test]
    fn regression_a_second_accept_adds_nothing() -> AnyResult<()> {
        let (mut h, store) = app()?;
        h.key('a')?;
        h.key('h')?;
        h.key('i')?;
        // The first Enter closes the prompt, so the second finds it closed.
        h.keys([KeyCode::Enter, KeyCode::Enter])?;
        assert_eq!(store.todos()?.len(), 1);
        assert_eq!(list_len(&mut h), 1);
        Ok(())
    }

    #[test]
    fn an_empty_enter_and_an_escape_close_the_prompt_and_add_nothing() -> AnyResult<()> {
        let (mut h, store) = app()?;
        for keys in [
            [KeyCode::Enter].as_slice(),
            &[KeyCode::Char('x'), KeyCode::Esc],
        ] {
            h.key('a')?;
            assert!(modal_focused(&h));
            h.keys(keys.iter().copied())?;
            assert!(!modal_focused(&h), "{keys:?} closes the prompt");
            assert!(store.todos()?.is_empty(), "{keys:?} adds nothing");
        }
        h.key('a')?;
        h.render()?;
        assert!(!h.tbuf().contains_text("x"), "the next prompt is empty");
        Ok(())
    }

    #[test]
    fn the_open_prompt_keeps_its_text_until_a_fixture_clears_it() -> AnyResult<()> {
        let (mut h, _store) = app()?;
        h.canopy.apply_fixture("modal_open")?;
        h.type_text("eggs")?;
        h.script("todo.enter_item()")?;
        assert!(h.tbuf().contains_text("eggs"), "it is open already");
        h.canopy.apply_fixture("modal_open")?;
        h.render()?;
        assert!(modal_focused(&h));
        assert!(!h.tbuf().contains_text("eggs"));
        Ok(())
    }

    #[test]
    fn add_item_with_char_newline() -> AnyResult<()> {
        let (mut h, _store) = app()?;

        h.key('a')?;
        h.key('h')?;
        h.key('i')?;
        // A raw newline is not the modal's confirm key, so nothing is added.
        h.key('\n')?;
        assert_eq!(list_len(&mut h), 0);
        Ok(())
    }

    #[test]
    fn add_item_via_pty() -> AnyResult<()> {
        let (mut h, _store) = app()?;

        add(&mut h, "item_one")?;
        add(&mut h, "item_two")?;
        add(&mut h, "item_three")?;
        assert_eq!(list_len(&mut h), 3);
        del_first(&mut h)?;
        assert!(h.tbuf().contains_text("item_two"));
        del_first(&mut h)?;
        del_first(&mut h)?;
        assert_eq!(list_len(&mut h), 0);
        Ok(())
    }

    #[test]
    fn single_item_add_remove() -> AnyResult<()> {
        let (mut h, _store) = app()?;

        add(&mut h, "solo")?;
        assert_eq!(list_len(&mut h), 1);
        del_first(&mut h)?;
        assert_eq!(list_len(&mut h), 0);
        Ok(())
    }

    #[test]
    fn an_empty_list_keeps_the_focus_and_the_keys() -> AnyResult<()> {
        /// Return the type of the node that has the focus.
        fn focused(h: &Harness) -> Option<TypeId> {
            h.canopy
                .with_root_view(|ctx| ctx.type_id_of(ctx.focused_node()?))
        }
        let list = Some(TypeId::of::<List<TodoEntry, i64>>());
        let (mut h, _store) = app()?;
        assert_eq!(focused(&h), list, "an application without todos");
        add(&mut h, "solo")?;
        assert_eq!(focused(&h), Some(TypeId::of::<TodoEntry>()));
        h.key('d')?;
        assert_eq!(focused(&h), list, "the last todo is gone");
        add(&mut h, "again")?;
        assert_eq!(list_len(&mut h), 1);
        assert_eq!(focused(&h), Some(TypeId::of::<TodoEntry>()));
        for fixture in ["empty", "modal_open", "empty"] {
            h.canopy.apply_fixture(fixture)?;
            h.render()?;
            assert_eq!(focused(&h) == list, fixture == "empty", "{fixture}");
        }
        Ok(())
    }

    #[test]
    fn a_new_item_has_the_selection_and_the_focus() -> AnyResult<()> {
        let (mut h, _store) = app()?;
        for text in ["one", "two", "three"] {
            add(&mut h, text)?;
            let focus = h.canopy.with_root_view(|ctx| ctx.focused_node());
            let (item, shown) = h.canopy.with_root_context(|ctx| {
                let item = ctx.with_unique_descendant::<List<TodoEntry, i64>, _>(|list, _| {
                    Ok(list.selected_item())
                })?;
                let item = item.ok_or_else(|| Error::NotFound("a selected item".into()))?;
                let shown =
                    ctx.with_widget(item, |entry: &TodoEntry| Ok(entry.text().to_owned()))?;
                Ok((item, shown))
            })?;
            assert_eq!(shown, text);
            assert_eq!(focus, Some(item.into()), "{text}");
        }
        // The list scrolls to an item that arrives past its last visible row.
        h.canopy.set_screen_size(Size::new(40, 6))?;
        h.render()?;
        for text in ["four", "five", "six"] {
            add(&mut h, text)?;
            assert!(h.tbuf().contains_text(text), "{text}");
        }
        Ok(())
    }

    #[test]
    fn delete_after_moving_focus() -> AnyResult<()> {
        let (mut h, _store) = app()?;
        add(&mut h, "first")?;
        add(&mut h, "second")?;
        h.key('j')?;
        h.key('d')?;
        assert_eq!(list_len(&mut h), 1);
        assert!(h.tbuf().contains_text("first"));
        Ok(())
    }

    #[test]
    fn delete_middle_keeps_rest() -> AnyResult<()> {
        let (mut h, _store) = app()?;
        add(&mut h, "first")?;
        add(&mut h, "second")?;
        add(&mut h, "third")?;
        h.key('j')?;
        h.key('j')?;
        h.key('d')?;
        assert_eq!(list_len(&mut h), 2);
        Ok(())
    }

    #[test]
    fn delete_first_without_nav() -> AnyResult<()> {
        let (mut h, _store) = app()?;
        add(&mut h, "a1")?;
        add(&mut h, "a2")?;
        add(&mut h, "a3")?;
        del_no_nav(&mut h)?;
        del_no_nav(&mut h)?;
        assert_eq!(list_len(&mut h), 1);
        Ok(())
    }

    #[test]
    fn focus_moves_with_navigation() -> AnyResult<()> {
        let (mut h, store) = app()?;
        add(&mut h, "one")?;
        add(&mut h, "two")?;
        // A step down and back up returns the selection to where it started, so
        // the delete removes the same item it would have without
        // navigating.
        h.key('j')?;
        h.key('k')?;
        h.key('d')?;
        assert_eq!(list_len(&mut h), 1);
        let todos = store.todos()?;
        assert_eq!(todos.len(), 1);
        assert!(todos[0].item.contains("two"));
        Ok(())
    }

    #[test]
    fn delete_first_keeps_second_visible() -> AnyResult<()> {
        let (mut h, store) = app()?;
        add(&mut h, "first")?;
        add(&mut h, "second")?;
        h.key('g')?; // Go to first item
        h.key('d')?; // Delete first item

        // After deletion, we still have one item
        assert_eq!(list_len(&mut h), 1);

        // Check that the database still has the right item
        let todos = store.todos()?;
        assert_eq!(todos.len(), 1);
        assert!(todos[0].item.contains("second"));
        Ok(())
    }

    fn records(store: &Store) -> AnyResult<Vec<(i64, String)>> {
        Ok(store
            .todos()?
            .into_iter()
            .map(|row| (row.id, row.item))
            .collect())
    }

    fn list_state(h: &mut Harness) -> Result<(usize, Option<usize>)> {
        h.canopy.with_root_context(|ctx| {
            ctx.with_unique_descendant::<List<TodoEntry, i64>, _>(|list, _| {
                Ok((list.len(), list.selected_index()))
            })
        })
    }

    fn modal_focused(h: &Harness) -> bool {
        h.canopy.with_root_view(|ctx| {
            ctx.focused_node()
                .is_some_and(|node| ctx.type_id_of(node) == Some(TypeId::of::<Input>()))
        })
    }

    /// Build an app with some items.
    fn app_with_items() -> AnyResult<(Harness, Store)> {
        let (mut h, store) = app()?;
        h.canopy.apply_fixture("with_items")?;
        h.render()?;
        Ok((h, store))
    }

    /// Open the command palette, and return its rows, with one space between
    /// their words.
    fn open_palette(h: &mut Harness) -> AnyResult<Vec<String>> {
        h.script("root.toggle_palette()")?;
        let request = r#"return canopy.screen_text(canopy.find_node("**/palette_list"))"#;
        let text = h.canopy.eval(EvalRequest::new(request))?.into_result()?;
        let ArgValue::String(text) = text else {
            return Err(anyhow!("the palette shows no text: {text:?}"));
        };
        let words = |line: &str| line.split_whitespace().collect::<Vec<_>>().join(" ");
        Ok(text.lines().map(words).collect())
    }

    #[test]
    fn the_palette_offers_what_the_todo_named_when_no_key_is_bound() -> AnyResult<()> {
        let (mut h, _store) = app_with_items()?;
        h.script("canopy.clear_bindings()")?;
        let mut rows = open_palette(&mut h)?;
        // These depend on the features of the build.
        rows.retain(|row| !row.ends_with("Developer tools"));
        assert_eq!(
            rows,
            [
                "Show key bindings Help",
                "Show notices Help",
                "Open options Options",
                "Add item Todo",
                "Delete item Todo",
            ]
        );

        // The options panel is open already, so nothing offers to open it.
        h.script("root.toggle_palette()")?;
        h.script("options.open()")?;
        let rows = open_palette(&mut h)?;
        assert!(!rows.iter().any(|row| row.contains("options")), "{rows:?}");
        Ok(())
    }

    #[test]
    fn no_command_of_the_palette_parts_the_list_from_the_store() -> AnyResult<()> {
        let (mut h, _store) = app_with_items()?;
        let rows = open_palette(&mut h)?;
        assert!(
            rows.iter().any(|row| row.contains("Delete item")),
            "{rows:?}"
        );
        for (index, row) in rows.iter().enumerate() {
            let (mut h, store) = app_with_items()?;
            assert_eq!(open_palette(&mut h)?, rows);
            h.keys(iter::repeat_n(KeyCode::Down, index))?;
            h.key(KeyCode::Enter)?;
            h.render()?;
            assert_eq!(list_len(&mut h), store.todos()?.len(), "after {row}");
        }
        Ok(())
    }

    #[test]
    fn two_apps_keep_commands_isolated() -> AnyResult<()> {
        let (mut first, first_store) = app()?;
        let (mut second, second_store) = app()?;

        add(&mut first, "first app")?;
        add(&mut second, "second app")?;
        add(&mut first, "first extra")?;
        del_first(&mut second)?;
        assert_eq!(
            records(&first_store)?
                .iter()
                .map(|(_, text)| text.as_str())
                .collect::<Vec<_>>(),
            ["first app", "first extra"]
        );
        assert!(records(&second_store)?.is_empty());
        assert_eq!(list_state(&mut first)?, (2, Some(1)));
        assert_eq!(list_state(&mut second)?, (0, None));
        assert!(first.tbuf().contains_text("first app"));
        assert!(first.tbuf().contains_text("first extra"));
        assert!(!modal_focused(&first));
        assert!(!modal_focused(&second));

        Ok(())
    }

    #[test]
    fn two_apps_keep_all_fixtures_isolated() -> AnyResult<()> {
        let (mut first, first_store) = app()?;
        let (mut second, second_store) = app()?;
        add(&mut first, "first app")?;
        add(&mut second, "second app")?;

        // Apply every fixture to both apps while preserving the other app's
        // state.
        for fixture in ["modal_open", "empty", "with_items"] {
            let second_rows = records(&second_store)?;
            let second_list = list_state(&mut second)?;
            let second_modal = modal_focused(&second);
            first.canopy.apply_fixture(fixture)?;
            first.render()?;
            assert_eq!(records(&second_store)?, second_rows);
            assert_eq!(list_state(&mut second)?, second_list);
            assert_eq!(modal_focused(&second), second_modal);
            let count = if fixture == "empty" { 0 } else { 3 };
            assert_eq!(first_store.todos()?.len(), count);
            assert_eq!(list_state(&mut first)?, (count, (count != 0).then_some(0)));
            assert_eq!(modal_focused(&first), fixture == "modal_open");

            let first_rows = records(&first_store)?;
            let first_list = list_state(&mut first)?;
            let first_modal = modal_focused(&first);
            second.canopy.apply_fixture(fixture)?;
            second.render()?;
            assert_eq!(records(&first_store)?, first_rows);
            assert_eq!(list_state(&mut first)?, first_list);
            assert_eq!(modal_focused(&first), first_modal);
            assert_eq!(records(&second_store)?, first_rows);
            assert_eq!(list_state(&mut second)?, first_list);
            assert_eq!(modal_focused(&second), fixture == "modal_open");
        }

        Ok(())
    }

    #[test]
    fn other_app_fixture_preserves_pending_modal_input() -> AnyResult<()> {
        let (mut first, first_store) = app()?;
        let (mut second, second_store) = app()?;
        first.canopy.apply_fixture("with_items")?;
        first.render()?;
        first.key('a')?;
        first.key('x')?;
        second.canopy.apply_fixture("empty")?;
        second.render()?;
        assert!(modal_focused(&first));
        assert!(!modal_focused(&second));
        first.key(KeyCode::Enter)?;
        assert_eq!(first_store.todos()?.last().unwrap().item, "x");
        assert_eq!(list_state(&mut first)?, (4, Some(3)));
        assert!(second_store.todos()?.is_empty());
        assert_eq!(list_state(&mut second)?, (0, None));
        Ok(())
    }

    #[tokio::test]
    async fn regression_a_store_failure_is_an_application_error() -> AnyResult<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("todo.db");
        let pool = Musq::new().create_if_missing(true).open(&path).await?;
        // The store keeps a table that exists, so every query of an item
        // fails.
        sql!("CREATE TABLE todo (id INTEGER PRIMARY KEY)")?
            .execute(&pool)
            .await?;
        pool.close().await;
        let store = Store::open(path.to_str().context("a UTF-8 path")?)?;
        let error = create_app(store, None)
            .err()
            .context("the app needs the store")?;
        let error = error.downcast::<Error>()?;
        assert_eq!(error.script_kind(), ScriptErrorKind::App, "{error}");
        Ok(())
    }

    #[test]
    fn delete_eligibility_tracks_selection_and_is_rechecked() -> AnyResult<()> {
        use canopy::commands::{CommandArgs, CommandCall, CommandError, CommandId, CommandStatus};

        let (mut harness, store) = app()?;
        let call = CommandCall {
            id: CommandId("todo::delete_item"),
            args: CommandArgs::default(),
            target: None,
        };
        let status = harness
            .canopy
            .with_root_view(|ctx| ctx.command_status(&call))?;
        assert_eq!(status, CommandStatus::Disabled("No item selected".into()));
        add(&mut harness, "one")?;
        let status = harness
            .canopy
            .with_root_view(|ctx| ctx.command_status(&call))?;
        assert_eq!(status, CommandStatus::Enabled);
        harness.canopy.apply_fixture("empty")?;
        let error = harness
            .canopy
            .with_root_context(|ctx| Ok(ctx.dispatch(&call)))?
            .unwrap_err();
        assert!(matches!(error, CommandError::Disabled { .. }));
        assert!(store.todos()?.is_empty());
        Ok(())
    }
}
