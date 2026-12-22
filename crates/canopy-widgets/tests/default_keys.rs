//! The keys that an application takes with `nav.default_bindings()` and the
//! default bindings of the inline widgets.

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use canopy::{
        Register, Widget,
        error::Result,
        input::key::Key,
        testing::harness::{Harness, HarnessBuilder},
    };
    use canopy_widgets::{
        Columns, DiffView, Selector, TableReader, Tabs, Text,
        diff::DiffModel,
        table::{TableColumn, TableData, TableRow},
    };

    /// Start an application of `root` that takes the navigation keys and the
    /// default bindings of `owner`.
    fn taking<W: Widget + Register + 'static>(root: W, owner: &str) -> HarnessBuilder<W> {
        Harness::builder(root).register::<W>().script(
            "keys",
            format!("nav.default_bindings()\n{owner}.default_bindings()"),
        )
    }

    /// Press the keys of `specs`, and render.
    fn press(harness: &mut Harness, specs: &[&str]) -> Result<()> {
        for spec in specs {
            harness.key(Key::parse_spec(spec)?)?;
        }
        harness.render()
    }

    /// Return a text of ten lines that takes the focus.
    fn page() -> Text {
        let lines: Vec<_> = (0..10).map(|line| format!("line {line}")).collect();
        Text::new(lines.join("\n")).with_focusable(true)
    }

    #[test]
    fn a_selector_moves_with_the_navigation_keys_and_chooses_with_enter_or_space() -> Result<()> {
        let items = ["one", "two", "three"].map(String::from).to_vec();
        let mut harness = taking(Selector::new(items), "selector")
            .size(20, 5)
            .build()?;
        let state = |harness: &mut Harness| {
            harness.with_root_widget(|selector: &mut Selector<String>| {
                (selector.selected_index(), selector.chosen_index())
            })
        };
        for (key, expected) in [
            ("j", (Some(1), None)),
            ("Enter", (Some(1), Some(1))),
            ("G", (Some(2), Some(1))),
            ("Space", (Some(2), Some(2))),
            ("Home", (Some(0), Some(2))),
        ] {
            press(&mut harness, &[key])?;
            assert_eq!(state(&mut harness), expected, "after {key}");
        }
        Ok(())
    }

    #[test]
    fn ctrl_with_a_page_key_cycles_the_tabs() -> Result<()> {
        let mut harness = taking(Tabs::new(), "tabs").size(20, 4).build()?;
        let first = harness.with_root_widget_context(|tabs: &mut Tabs, ctx| {
            let first = tabs.add_tab(ctx, "One", page())?;
            tabs.add_tab(ctx, "Two", page())?;
            tabs.add_tab(ctx, "Three", page())?;
            ctx.set_focus(first)?;
            Ok(first)
        })?;
        harness.render()?;
        let active =
            |harness: &mut Harness| harness.with_root_widget(|tabs: &mut Tabs| tabs.active());
        for (key, expected) in [
            ("ctrl-PageDown", 1),
            ("ctrl-PageUp", 0),
            ("ctrl-PageUp", 2),
            ("ctrl-PageDown", 0),
            ("PageDown", 0),
        ] {
            press(&mut harness, &[key])?;
            assert_eq!(active(&mut harness), expected, "after {key}");
        }
        let scroll = harness
            .canopy
            .with_root_view(|ctx| ctx.view_of(first).expect("the first page shows").scroll.y);
        assert!(scroll > 0, "the plain key scrolls the page");
        Ok(())
    }

    #[test]
    fn tab_moves_between_columns() -> Result<()> {
        let mut harness = taking(Columns::new(), "columns").size(24, 4).build()?;
        let panes = harness.with_root_widget_context(|_: &mut Columns, ctx| {
            let owner = ctx.node_id();
            let panes = [ctx.add_child(owner, page())?, ctx.add_child(owner, page())?];
            ctx.set_focus(panes[0])?;
            Ok(panes)
        })?;
        harness.render()?;
        for (key, pane) in [("Tab", 1), ("Tab", 0), ("BackTab", 1), ("BackTab", 0)] {
            press(&mut harness, &[key])?;
            let focused = harness.canopy.with_root_view(|ctx| ctx.focused_node());
            assert_eq!(focused, Some(panes[pane].into()), "after {key}");
        }
        Ok(())
    }

    #[test]
    fn the_brackets_step_between_the_changes_of_a_diff() -> Result<()> {
        let old: String = (0..40).map(|line| format!("line {line}\n")).collect();
        let new = old
            .replace("line 12\n", "twelve\n")
            .replace("line 30\n", "thirty\n");
        let view = DiffView::new(DiffModel::from_texts(old, new));
        let mut harness = taking(view, "diff_view").size(30, 5).build()?;
        harness.render()?;
        let scroll = |harness: &mut Harness| {
            harness.with_root_widget_context(|_: &mut DiffView, ctx| Ok(ctx.view().scroll.y))
        };
        press(&mut harness, &["]"])?;
        let first = scroll(&mut harness)?;
        assert!(first > 0, "the first change is below the first rows");
        press(&mut harness, &["]"])?;
        assert!(scroll(&mut harness)? > first, "the second is further down");
        press(&mut harness, &["["])?;
        assert_eq!(scroll(&mut harness)?, first);
        Ok(())
    }

    /// Build a reader of a table of 20 rows whose five columns are wider than
    /// the view.
    fn reader() -> Result<Harness> {
        let labels = ["Alpha", "Bravo", "Charlie", "Delta", "Echo"];
        let data = TableData::new(
            "table",
            1,
            labels
                .iter()
                .map(|label| TableColumn::new(*label, *label))
                .collect(),
            (0..20)
                .map(|row| {
                    let cells = labels.iter().map(|label| format!("{label}{row}").into());
                    TableRow::new(row.to_string(), cells.collect())
                })
                .collect(),
        )
        .expect("a valid table");
        let mut harness = taking(TableReader::new(Arc::new(data)), "table_reader")
            .script(
                "host",
                r#"canopy.bind({ key = "Escape", description = "Leave", action = command.table_reader.move_cursor(3, 0) })"#,
            )
            .size(24, 8)
            .build()?;
        harness.render()?;
        Ok(harness)
    }

    #[test]
    fn i_enters_and_leaves_the_cells_of_a_table_reader() -> Result<()> {
        let mut harness = reader()?;
        let state = |harness: &mut Harness| {
            harness.with_root_widget_context(|reader: &mut TableReader, ctx| {
                Ok((reader.cursor(), ctx.view().scroll.y))
            })
        };
        for (key, expected) in [
            ("j", (None, 1)),
            ("i", (Some((1, 0)), 1)),
            ("j", (Some((2, 0)), 1)),
            ("l", (Some((2, 1)), 1)),
            // The reader binds no Escape, so the key of the host runs.
            ("Escape", (Some((5, 1)), 1)),
            ("i", (None, 1)),
            ("j", (None, 2)),
        ] {
            press(&mut harness, &[key])?;
            assert_eq!(state(&mut harness)?, expected, "after {key}");
        }
        Ok(())
    }

    #[test]
    fn capitals_page_through_the_columns_of_a_table_reader() -> Result<()> {
        let mut harness = reader()?;
        let first = |harness: &mut Harness| {
            harness.with_root_widget(|reader: &mut TableReader| reader.first_column())
        };
        for (key, expected) in [("H", 0), ("L", 1), ("L", 2), ("H", 1)] {
            press(&mut harness, &[key])?;
            assert_eq!(first(&mut harness), expected, "after {key}");
        }
        Ok(())
    }
}
