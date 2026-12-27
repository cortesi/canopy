//! Mounted frame geometry through measurement, placement, and resize.

use super::anchor::anchored;
use crate::{
    core::world::{
        Core,
        test_support::{LayoutWidget, TestWidget, attach_root_child, fixed_leaf},
    },
    error::Result,
    geom::{Rect, Size},
    layout::{Constraint, Direction, Edges, FrameInsets, FrameMode, Layout, LayoutOverride},
};

const MODES: [FrameMode; 3] = [FrameMode::Glyphs, FrameMode::Gutters, FrameMode::Precise];

fn sizes() -> [Size; 5] {
    [
        Size::new(60, 12),
        Size::new(4, 3),
        Size::new(2, 2),
        Size::new(1, 1),
        Size::new(60, 12),
    ]
}

fn tracked() -> FrameInsets {
    FrameInsets {
        vertical: true,
        horizontal: true,
        header: true,
        ..FrameInsets::outline()
    }
}

#[test]
fn measured_dialog_restores_slots_and_overridden_padding_after_resize() -> Result<()> {
    let mut core = Core::new();
    let base = Layout::column().padding(Edges::all(4)).frame(tracked());
    let dialog = core.create_detached(LayoutWidget(base))?;
    let (widget, measured) = TestWidget::new(|c| c.clamp(Size::new(26, 6)));
    let body = core.create_detached(widget)?;
    core.set_children(dialog, vec![body])?;
    attach_root_child(&mut core, dialog)?;
    let padding = Edges::symmetric(1, 2);
    core.set_layout_override(dialog, LayoutOverride::new().padding(padding))?;
    for mode in MODES {
        core.frame_mode = mode;
        for size in sizes() {
            measured.lock().unwrap().clear();
            core.update_layout(size)?;
            core.validate_invariants()?;
            let view = core.nodes[dialog].view;
            let frame = view.frame.unwrap();
            assert_eq!(
                frame,
                tracked().resolve(view.outer_rect_local(), padding, mode)
            );
            assert_eq!(frame.content, view.view_rect_local());
            assert_eq!(view.content, core.nodes[body].view.outer);
            assert!(!frame.content.is_empty());
            assert!(size.rect().contains_rect(frame.outer));
            assert_eq!(core.nodes[dialog].base_layout, base);
            if size.w == 60 {
                assert_eq!(frame.content.size(), Size::new(26, 6));
                assert_eq!(
                    frame.outer.size(),
                    match mode {
                        FrameMode::Glyphs => Size::new(32, 10),
                        FrameMode::Gutters => Size::new(31, 10),
                        FrameMode::Precise => Size::new(30, 9),
                    }
                );
            }
            assert!(measured.lock().unwrap().iter().any(|constraints| {
                constraints.frame_mode == mode
                    && constraints.width == Constraint::Exact(frame.content.w)
            }));
        }
        core.set_hidden(dialog, true)?;
        core.update_layout(Size::new(10, 10))?;
        assert!(core.nodes[dialog].view.frame.is_none());
        core.set_hidden(dialog, false)?;
    }
    Ok(())
}

#[test]
fn anchor_uses_resolved_area_once_and_survives_tight_resizes() -> Result<()> {
    let mut core = Core::new();
    core.set_layout_of(core.root, Layout::fill().direction(Direction::Stack))?;
    let field = fixed_leaf(&mut core, 6, 1)?;
    let popup = core.create_detached(LayoutWidget(Layout::fill().frame(tracked())))?;
    let list = fixed_leaf(&mut core, 8, 3)?;
    core.set_layout_override(list, LayoutOverride::fill())?;
    core.set_children(popup, vec![list])?;
    core.set_children(core.root, vec![field, popup])?;
    core.set_layout_anchor(popup, Some(field))?;
    let padding = Edges::new(1, 1, 0, 2);
    core.set_layout_override(popup, LayoutOverride::new().padding(padding))?;
    for mode in MODES {
        core.frame_mode = mode;
        for size in sizes() {
            core.update_layout(size)?;
            core.validate_invariants()?;
            let area = tracked().resolve(size.rect(), padding, mode).content;
            let anchor = core.nodes[field].view.outer.intersect_rect(size.rect());
            let place = anchored(area, anchor, Size::new(8, 3));
            let view = core.nodes[popup].view;
            assert_eq!(view.frame.unwrap().content, place);
            assert_eq!(view.view_rect_local(), place);
            assert_eq!(core.nodes[list].view.outer, view.content);
        }
    }
    Ok(())
}

#[test]
fn flex_panes_share_a_slot_only_when_visible_and_adjacent() -> Result<()> {
    let mut core = Core::new();
    let insets = FrameInsets {
        columns: true,
        vertical: true,
        ..FrameInsets::outline()
    };
    let row = core.create_detached(LayoutWidget(
        Layout::fill().direction(Direction::Row).frame(insets),
    ))?;
    let panes = (0..4)
        .map(|_| core.create_detached(LayoutWidget(Layout::fill())))
        .collect::<Result<Vec<_>>>()?;
    core.set_children(row, panes.clone())?;
    core.set_hidden(panes[1], true)?;
    attach_root_child(&mut core, row)?;
    for mode in MODES {
        core.frame_mode = mode;
        for size in sizes() {
            core.update_layout(size)?;
            core.validate_invariants()?;
            let view = core.nodes[row].view;
            let frame = view.frame.unwrap();
            assert_eq!(frame.content, view.view_rect_local());
            let mut width = 0;
            let mut boxes = Vec::new();
            for child in &panes {
                let body = core.nodes[*child]
                    .view
                    .outer
                    .intersect_rect(size.rect())
                    .unwrap_or(Rect::ZERO);
                let pane = frame.pane(body);
                if !body.is_empty() {
                    assert_eq!(pane.content, body);
                    width += body.w;
                    boxes.push(pane.outer);
                } else {
                    assert!(pane.outer.is_empty());
                }
            }
            assert_eq!(boxes.len(), 3.min(size.w as usize));
            if size.w == 60 {
                let cost = match mode {
                    FrameMode::Glyphs => 4,
                    FrameMode::Gutters => 3,
                    FrameMode::Precise => 0,
                };
                assert_eq!(width, 60 - cost);
                assert_eq!(
                    boxes[0].right(),
                    boxes[1].tl.x + u32::from(mode == FrameMode::Glyphs)
                );
            } else {
                assert_eq!(width, size.w);
            }
        }
        core.set_layout_override(row, LayoutOverride::new().gap(2).padding(Edges::all(1)))?;
        core.update_layout(Size::new(60, 12))?;
        let frame = core.nodes[row].view.frame.unwrap();
        assert_eq!(frame.gap, frame.padding.horizontal() + 2);
        core.set_layout_override(row, LayoutOverride::new())?;
    }
    Ok(())
}

#[test]
fn framed_natural_width_and_wrapping_use_the_same_reservations() -> Result<()> {
    let mut core = Core::new();
    core.set_layout_of(core.root, Layout::fill().center_natural(true))?;
    let row = core.create_detached(LayoutWidget(Layout::row().frame(FrameInsets {
        columns: true,
        vertical: true,
        ..FrameInsets::outline()
    })))?;
    let a = fixed_leaf(&mut core, 3, 1)?;
    let b = fixed_leaf(&mut core, 6, 1)?;
    core.set_children(row, vec![a, b])?;
    attach_root_child(&mut core, row)?;
    for (mode, width) in [
        (FrameMode::Glyphs, 12),
        (FrameMode::Gutters, 11),
        (FrameMode::Precise, 9),
    ] {
        core.frame_mode = mode;
        core.update_layout(Size::new(20, 5))?;
        let rect = core.nodes[row].rect;
        assert_eq!(rect.w, width);
        assert_eq!(rect.tl.x, (20 - width) / 2);
    }
    Ok(())
}
