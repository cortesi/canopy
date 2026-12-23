use canopy::{
    Register,
    desktop::Clip,
    error::Result,
    geom::Size,
    input::key::Key,
    testing::{harness::Harness, luau::assert_typechecks},
};
use canopy_widgets::TableView;

use super::{Mount, root_harness};
use crate::table::{TableGym, binding_setup};

fn gym() -> Result<Harness> {
    root_harness(
        TableGym::new(),
        |builder| binding_setup(builder.configure(TableGym::register)),
        Size::new(80, 24),
        Mount::Wrap,
    )
}
#[test]
fn table_gym_has_no_per_cell_nodes_and_survives_tiny_layouts() -> Result<()> {
    let mut harness = gym()?;
    assert_eq!(harness.find_nodes("**/table_body")?.len(), 1);
    let first = harness.canopy.snapshot().unwrap().nodes.len();
    for _ in 0..10 {
        harness.key('a')?;
    }
    harness.render()?;
    assert_eq!(
        harness.canopy.snapshot().unwrap().nodes.len(),
        first,
        "appended rows create no widget nodes"
    );
    for size in [
        Size::new(40, 12),
        Size::new(1, 1),
        Size::new(0, 0),
        Size::new(110, 36),
    ] {
        harness.canopy.set_screen_size(size)?;
        harness.render()?;
    }
    Ok(())
}
#[test]
fn the_shared_keys_move_the_cursor_of_the_table() -> Result<()> {
    let mut harness = gym()?;
    let cursor = |harness: &mut Harness| {
        harness.with_unique(|table: &mut TableView, _| Ok(table.cursor_index()))
    };
    let last = harness
        .with_unique(|table: &mut TableView, _| Ok(table.table().data().columns().len()))?
        - 1;
    for (key, expected) in [
        ("j", (1, 0)),
        ("Right", (1, 1)),
        ("k", (0, 1)),
        ("Down", (1, 1)),
        ("g", (0, 1)),
        // The table's own keys take the ends of a row.
        ("End", (0, last)),
        ("Home", (0, 0)),
    ] {
        harness.key(Key::parse_spec(key)?)?;
        harness.render()?;
        assert_eq!(cursor(&mut harness)?, Some(expected), "after {key}");
    }
    Ok(())
}
#[test]
fn help_lists_the_keys_of_the_table() -> Result<()> {
    let mut harness = gym()?;
    harness.script("canopy.send_key('Ctrl+g')\ncanopy.send_key('/')")?;
    for key in "select col".chars() {
        harness.key(key)?;
    }
    harness.render()?;
    assert!(
        harness.tbuf().contains_text("Select column"),
        "{}",
        harness.screen()
    );
    Ok(())
}
#[test]
fn activation_records_full_value_without_a_copy() -> Result<()> {
    let mut harness = gym()?;
    harness.script("local gym = canopy.find_node('**/table_gym')\nif not gym then error('table gym missing') end\ncanopy.run(command.table_gym.cursor(1, 6), gym)\ncanopy.send_key('Enter')\ncanopy.prepare()")?;
    harness.with_unique(|gym: &mut TableGym, ctx| {
        let state = gym.state(ctx)?;
        assert_eq!(state.activations, 1);
        assert!(state.detail.len() > 2000);
        assert!(state.detail.contains("tabs\tand newlines\n"));
        Ok(())
    })?;
    assert!(harness.canopy.desktop_log().copied.is_empty());
    harness.key('y')?;
    let copied = harness.canopy.desktop_log().copied.last();
    let copied = copied.and_then(Clip::text).expect("a copied text");
    assert!(copied.contains("tabs\tand newlines\n"), "{copied}");
    Ok(())
}
#[test]
fn the_declared_state_is_the_record_that_a_script_reads() -> Result<()> {
    let mut harness = gym()?;
    let source = |field: &str| {
        format!(
            "local gym = assert(canopy.find_node('**/table_gym'))
            local value: number? = canopy.run(command.table_gym.state(), gym).{field}
            canopy.assert(value == 1)"
        )
    };
    let script = source("row");
    assert_typechecks(&mut harness.canopy, "state.luau", &script)?;
    harness.script(&script)?;
    for wrong in ["row_key", "roww"] {
        let checked = harness.canopy.check_script("wrong.luau", &source(wrong))?;
        assert!(checked.has_errors(), "{wrong} has no error");
    }
    Ok(())
}
