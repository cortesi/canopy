//! Core mutators schedule publication independently of facade entry points.

use super::Core;
use crate::{
    ChangeOutcome, ChangeSet, Invalidation, Widget,
    core::context::CoreContext,
    error::Result,
    geom::Point,
    layout::{LayoutOverride, ScrollOp},
    style::{effects, themes},
};

struct Leaf;
impl Widget for Leaf {}

#[test]
fn focus_visibility_and_layout_changes_mark_only_changed_setters() -> Result<()> {
    let mut core = Core::new();
    let leaf = core.create_detached(Leaf)?;
    core.attach(core.root, leaf)?;
    core.changes = ChangeSet::default();
    assert_eq!(core.set_focus(leaf)?, ChangeOutcome::Changed);
    assert!(core.changes.level() >= Some(Invalidation::Paint));
    core.changes = ChangeSet::default();
    assert_eq!(core.set_focus(leaf)?, ChangeOutcome::Unchanged);
    assert!(!core.changes.is_pending());
    assert_eq!(core.set_hidden(leaf, false)?, ChangeOutcome::Unchanged);
    assert!(!core.changes.is_pending());
    core.set_hidden(leaf, true)?;
    assert_eq!(core.changes.level(), Some(Invalidation::Layout));
    core.changes = ChangeSet::default();
    core.set_layout_override(leaf, LayoutOverride::new().fixed_height(2))?;
    assert_eq!(core.changes.level(), Some(Invalidation::Layout));
    core.changes = ChangeSet::default();
    core.set_layout_override(leaf, LayoutOverride::new().fixed_height(2))?;
    assert!(!core.changes.is_pending());
    Ok(())
}

#[test]
fn an_effect_marks_paint_unless_its_key_holds_nothing_to_remove() -> Result<()> {
    let mut core = Core::new();
    let leaf = core.create_detached(Leaf)?;
    core.attach(core.root, leaf)?;
    core.changes = ChangeSet::default();
    core.set_effect(leaf, "dim", None)?;
    assert!(!core.changes.is_pending(), "nothing to remove");
    for effect in [Some(effects::brightness(0.5)), None] {
        core.set_effect(leaf, "dim", effect)?;
        assert_eq!(core.changes.level(), Some(Invalidation::Paint));
        core.changes = ChangeSet::default();
    }
    core.set_effect(leaf, "dim", None)?;
    assert!(!core.changes.is_pending(), "already removed");
    Ok(())
}

#[test]
fn native_style_and_scroll_changes_mark_publication() -> Result<()> {
    let mut core = Core::new();
    let root = core.root;
    core.nodes[root].content_size = (1, 1).into();
    core.nodes[root].canvas = (10, 10).into();
    core.changes = ChangeSet::default();
    assert!(
        CoreContext::new(&mut core, root)
            .scroll(ScrollOp::To(Point { x: 2, y: 3 }))
            .changed()
    );
    assert_eq!(core.changes.level(), Some(Invalidation::Layout));
    core.changes = ChangeSet::default();
    assert!(
        !CoreContext::new(&mut core, root)
            .scroll(ScrollOp::To(Point { x: 2, y: 3 }))
            .changed()
    );
    assert!(!core.changes.is_pending());
    CoreContext::new(&mut core, root).set_theme(themes::default_dark());
    assert!(core.changes.level() >= Some(Invalidation::Paint));
    Ok(())
}
