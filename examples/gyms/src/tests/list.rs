use canopy::{
    NodeId, Register,
    error::{Error, Result},
    geom::Size,
    input::key::Key,
    testing::harness::Harness,
    tree::FocusScope,
};
use canopy_widgets::{Columns, List};

use super::{Mount, root_harness};
use crate::list::{ListEntry, ListGym, binding_setup};

/// Build a harness around a registered list gym.
fn listgym() -> Result<Harness> {
    Harness::builder(ListGym::new())
        .register::<ListGym>()
        .build()
}

fn list_len(harness: &mut Harness) -> Result<usize> {
    harness.with_root_widget_context(|_root: &mut ListGym, ctx| {
        ctx.with_unique_descendant::<List<ListEntry>, _>(|list, _| Ok(list.len()))
    })
}

fn list_selected_index(harness: &mut Harness) -> Result<Option<usize>> {
    harness.with_root_widget_context(|_root: &mut ListGym, ctx| {
        ctx.with_unique_descendant::<List<ListEntry>, _>(|list, _| Ok(list.selected_index()))
    })
}

fn column_count(harness: &mut Harness) -> Result<usize> {
    harness.with_root_widget_context(|_root: &mut ListGym, ctx| {
        ctx.with_unique_descendant::<Columns, _>(|_columns, ctx| {
            Ok(ctx.children_of(ctx.node_id()).len())
        })
    })
}

fn list_count(harness: &mut Harness) -> Result<usize> {
    harness.with_root_widget_context(|_root: &mut ListGym, ctx| {
        Ok(ctx.descendants::<List<ListEntry>>(ctx.root_id()).count())
    })
}

fn focused_list_index(harness: &mut Harness) -> Result<Option<usize>> {
    harness.with_root_widget_context(|_root: &mut ListGym, ctx| {
        Ok(ctx
            .descendants::<List<ListEntry>>(ctx.node_id())
            .position(|id| ctx.is_on_focus_path(id)))
    })
}

/// Focus the first entry of the list at `index`.
fn focus_list(harness: &mut Harness, index: usize) -> Result<()> {
    harness.with_root_widget_context(|_root: &mut ListGym, ctx| {
        let list = ctx
            .descendants::<List<ListEntry>>(ctx.node_id())
            .nth(index)
            .ok_or_else(|| Error::NotFound(format!("list {index}")))?;
        ctx.focus_first(FocusScope::Node(list.into())).map(|_| ())
    })
}

#[test]
fn test_listgym_initial_state() -> Result<()> {
    let mut harness = listgym()?;
    harness.render()?;

    let len = list_len(&mut harness)?;
    assert_eq!(len, 10);

    Ok(())
}

#[test]
fn test_harness_script_with_list_navigation() -> Result<()> {
    let mut harness = listgym()?;
    harness.render()?;

    let initial_selected = list_selected_index(&mut harness)?;

    // Navigate using list commands (these are loaded by the List type).
    harness.script("list.select_last()")?;

    let selected = list_selected_index(&mut harness)?;

    assert!(selected > initial_selected);

    Ok(())
}

#[test]
fn the_shared_keys_move_in_a_list_and_between_the_columns() -> Result<()> {
    let mut harness = root_harness(
        ListGym::new(),
        |builder| binding_setup(builder.configure(ListGym::register)),
        Size::new(80, 24),
        Mount::Wrap,
    )?;
    let state = |harness: &mut Harness| {
        harness.with_unique(|_: &mut ListGym, ctx| {
            let lists: Vec<_> = ctx.descendants::<List<ListEntry>>(ctx.node_id()).collect();
            let focused = lists.iter().position(|list| ctx.is_on_focus_path(*list));
            let focused = focused.expect("a list has the focus");
            let row = ctx.with_widget(lists[focused], |list: &List<ListEntry>| {
                Ok(list.selected_index())
            })?;
            Ok((focused, row))
        })
    };
    // The keys reach the list without a click or a Tab.
    for (key, expected) in [
        ("j", (0, Some(1))),
        ("G", (0, Some(9))),
        ("k", (0, Some(8))),
        ("g", (0, Some(0))),
        ("s", (1, Some(0))),
        ("Down", (1, Some(1))),
        ("Tab", (0, Some(0))),
        ("BackTab", (1, Some(1))),
    ] {
        harness.key(Key::parse_spec(key)?)?;
        harness.render()?;
        assert_eq!(state(&mut harness)?, expected, "after {key}");
    }
    Ok(())
}

#[test]
fn test_listgym_adds_and_deletes_columns() -> Result<()> {
    let mut harness = listgym()?;
    harness.render()?;

    let initial_cols = column_count(&mut harness)?;

    harness.script("list_gym.add_column()")?;
    let after_add = column_count(&mut harness)?;
    assert_eq!(after_add, initial_cols + 1);

    harness.script("list_gym.delete_column()")?;
    let after_delete = column_count(&mut harness)?;
    assert_eq!(after_delete, initial_cols);

    Ok(())
}

#[test]
fn test_listgym_add_item_command() -> Result<()> {
    let mut harness = listgym()?;
    harness.render()?;

    let before = list_len(&mut harness)?;
    harness.script("list_gym.add_item()")?;
    assert_eq!(list_len(&mut harness)?, before + 1);

    harness.script("list_gym.add_column()")?;
    harness.script("list_gym.add_item()")?;

    Ok(())
}

#[test]
fn test_listgym_tabs_between_columns() -> Result<()> {
    let mut harness = listgym()?;
    harness.render()?;

    harness.script("list_gym.add_column()")?;
    harness.render()?;
    let lists = list_count(&mut harness)?;
    assert_eq!(lists, 2);
    assert_eq!(focused_list_index(&mut harness)?, Some(1));

    harness.script("columns.focus_column(1)")?;
    assert_eq!(focused_list_index(&mut harness)?, Some(0));

    harness.script("columns.focus_column(-1)")?;
    assert_eq!(focused_list_index(&mut harness)?, Some(1));

    Ok(())
}

#[test]
fn a_new_column_follows_the_focused_one_and_takes_focus() -> Result<()> {
    let mut harness = listgym()?;
    harness.render()?;
    harness.script("list_gym.add_column()")?;
    harness.render()?;
    focus_list(&mut harness, 0)?;
    let first = harness.with_root_widget_context(|_root: &mut ListGym, ctx| {
        Ok(NodeId::from(
            ctx.descendants::<List<ListEntry>>(ctx.node_id())
                .nth(1)
                .expect("second list"),
        ))
    })?;

    harness.script("list_gym.add_column()")?;
    harness.render()?;
    assert_eq!(list_count(&mut harness)?, 3);
    assert_eq!(focused_list_index(&mut harness)?, Some(1));
    let moved = harness.with_root_widget_context(|_root: &mut ListGym, ctx| {
        Ok(NodeId::from(
            ctx.descendants::<List<ListEntry>>(ctx.node_id())
                .nth(2)
                .expect("third list"),
        ))
    })?;
    assert_eq!(moved, first, "the old second column moves right");
    Ok(())
}

#[test]
fn removing_any_column_leaves_focus_on_a_neighbor() -> Result<()> {
    for (removed, expected) in [(0, 0), (1, 1), (2, 1)] {
        let mut harness = listgym()?;
        harness.render()?;
        harness.script("list_gym.add_column()")?;
        harness.script("list_gym.add_column()")?;
        harness.render()?;
        focus_list(&mut harness, removed)?;

        harness.script("list_gym.delete_column()")?;
        harness.render()?;
        assert_eq!(list_count(&mut harness)?, 2, "removing column {removed}");
        assert_eq!(
            focused_list_index(&mut harness)?,
            Some(expected),
            "removing column {removed}"
        );
    }

    let mut harness = listgym()?;
    harness.render()?;
    focus_list(&mut harness, 0)?;
    harness.script("list_gym.delete_column()")?;
    harness.render()?;
    assert_eq!(column_count(&mut harness)?, 0);
    assert_eq!(focused_list_index(&mut harness)?, None);
    harness.script("columns.focus_column(1)")?;
    Ok(())
}
