use canopy::{Register, error::Result, geom::Size, input::key::Key, testing::harness::Harness};
use canopy_widgets::List;

use super::{Mount, root_harness};
use crate::intervals::{CounterItem, Intervals, binding_setup};

#[test]
fn the_shared_keys_move_through_the_counters() -> Result<()> {
    let mut harness = root_harness(
        Intervals::new(),
        |builder| binding_setup(builder.configure(Intervals::register)),
        Size::new(40, 24),
        Mount::Wrap,
    )?;
    let selected = |harness: &mut Harness| {
        harness.with_unique(|list: &mut List<CounterItem>, _| Ok(list.selected_index()))
    };
    for _ in 0..3 {
        harness.key('a')?;
    }
    harness.key('g')?;
    assert_eq!(selected(&mut harness)?, Some(0));
    for (key, expected) in [("j", 1), ("Up", 0), ("G", 2), ("Home", 0)] {
        harness.key(Key::parse_spec(key)?)?;
        harness.render()?;
        assert_eq!(selected(&mut harness)?, Some(expected), "after {key}");
    }
    Ok(())
}
