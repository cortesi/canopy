use canopy::ViewContext;

use super::*;

/// A host that takes the pointer events that its editor leaves.
struct PointerHost {
    /// The editor, until it mounts.
    editor: Option<Editor>,
    /// The events that reached the host.
    left: Vec<mouse::Action>,
}

impl Widget for PointerHost {
    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }

    fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if let Some(editor) = self.editor.take() {
            let editor = ctx.add_child(ctx.node_id(), editor)?;
            ctx.set_layout_override(editor, LayoutOverride::fill())?;
        }
        Ok(())
    }

    fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        let Event::Mouse(mouse) = event else {
            return Ok(EventOutcome::Ignore);
        };
        if mouse.action == mouse::Action::Down {
            ctx.set_focus(ctx.node_id())?;
        }
        self.left.push(mouse.action);
        Ok(EventOutcome::Handle)
    }
}

/// Send left-button events to `harness`, and render after each.
fn send(harness: &mut Harness, events: &[(mouse::Action, i32, i32)]) {
    for &(action, x, y) in events {
        harness
            .mouse(mouse::MouseEvent {
                location: PointI32 { x, y },
                ..mouse_event(action, 0, 0)
            })
            .unwrap();
        harness.render().unwrap();
    }
}

#[test]
fn a_display_editor_leaves_the_pointer_to_its_parent() {
    // Regression: a click focused the editor, which declines the focus, and a
    // drag selected its text.
    use mouse::Action::{Down, Drag, Up};

    for (interaction, left) in [
        (Interaction::Display, vec![Down, Drag, Up]),
        (Interaction::View, Vec::new()),
    ] {
        let config = EditorConfig::new().with_interaction(interaction);
        let host = PointerHost {
            editor: Some(Editor::new("hello", config)),
            left: Vec::new(),
        };
        let mut harness = Harness::builder(host).size(10, 1).build().unwrap();
        harness.render().unwrap();
        send(&mut harness, &[(Down, 1, 0), (Drag, 3, 0), (Up, 3, 0)]);
        let seen = harness.with_root_widget(|host: &mut PointerHost| host.left.clone());
        assert_eq!(seen, left, "{interaction:?}");
        let (at_host, selected) = harness
            .with_root_widget_context(|_: &mut PointerHost, ctx| {
                let editor = ctx.children_of(ctx.node_id())[0];
                let selected =
                    ctx.with_widget(editor, |editor: &Editor| Ok(!editor.selection().is_empty()))?;
                Ok((ctx.focused_node() == Some(ctx.node_id()), selected))
            })
            .unwrap();
        let display = interaction == Interaction::Display;
        assert_eq!((at_host, selected), (display, !display), "{interaction:?}");
    }
}

/// Build an editor of 20 numbered lines, `mode` its edit mode, that shows
/// three rows inside a margin of one cell.
fn framed(mode: EditMode) -> Harness {
    let config = EditorConfig::new().with_mode(mode);
    let mut harness = build_harness(&numbered(20), config, 12, 5);
    harness
        .with_root_widget_context(|_: &mut EditorHost, ctx| {
            ctx.set_layout_override(ctx.node_id(), LayoutOverride::fill().padding(Edges::all(1)))
        })
        .unwrap();
    harness.render().unwrap();
    harness
}

/// Return whether the editor drags, and whether it holds the pointer.
fn drags_and_holds(harness: &mut Harness) -> (bool, bool) {
    harness
        .with_root_widget_context(|_: &mut EditorHost, ctx| {
            ctx.with_slot::<EditorSlot, _>(ctx.node_id(), |editor, ctx| {
                Ok((editor.selection_drag_active(), ctx.has_mouse_capture()))
            })
        })
        .unwrap()
}

#[test]
fn a_drag_goes_on_outside_the_editor_and_scrolls() {
    // Regression: the editor lost the pointer at its edge, and a release
    // outside left the drag open, so the next drag event over the editor
    // selected.
    use mouse::Action::{Down, Drag, Up};

    let mut harness = framed(EditMode::Text);
    send(&mut harness, &[(Down, 2, 2)]);
    assert_eq!(drags_and_holds(&mut harness), (true, true));
    // The row below the editor is the line below its last one.
    for scroll in 1..=3 {
        send(&mut harness, &[(Drag, 2, 4)]);
        assert_eq!(editor_view_scroll(&mut harness).y, scroll);
    }
    let selected = editor_selection(&mut harness);
    assert_eq!(
        selected,
        Selection::new(TextPosition::new(1, 1), TextPosition::new(5, 1))
    );
    send(&mut harness, &[(Up, 2, 4)]);
    assert_eq!(drags_and_holds(&mut harness), (false, false));
    send(&mut harness, &[(Drag, 2, 2)]);
    assert_eq!(editor_selection(&mut harness), selected);

    // Above the editor, a drag scrolls back.
    send(&mut harness, &[(Down, 2, 2), (Drag, 2, 0), (Drag, 2, 0)]);
    assert_eq!(editor_view_scroll(&mut harness).y, 1);
    send(&mut harness, &[(Up, 2, 0)]);
    assert_eq!(drags_and_holds(&mut harness), (false, false));
}

#[test]
fn a_drag_ends_when_another_node_takes_the_pointer() {
    let mut harness = framed(EditMode::Text);
    send(&mut harness, &[(mouse::Action::Down, 2, 2)]);
    harness
        .with_root_widget_context(|_: &mut EditorHost, ctx| ctx.capture_mouse())
        .unwrap();
    harness.render().unwrap();
    assert_eq!(drags_and_holds(&mut harness), (false, false));
}

#[test]
fn a_drag_that_the_editor_ends_gives_the_pointer_back() {
    let changes: [fn(&mut Editor); 3] = [
        |editor| editor.set_text("abcdefgh"),
        |editor| editor.start_search_prompt(SearchDirection::Forward),
        |editor| {
            let config = editor.config().clone();
            editor.set_config(config.with_interaction(Interaction::Display));
        },
    ];
    for (index, change) in changes.into_iter().enumerate() {
        let mut harness = framed(EditMode::Vi);
        send(&mut harness, &[(mouse::Action::Down, 2, 2)]);
        with_editor(&mut harness, change);
        send(&mut harness, &[(mouse::Action::Drag, 5, 1)]);
        assert_eq!(drags_and_holds(&mut harness), (false, false), "{index}");
        assert!(editor_selection(&mut harness).is_empty(), "{index}");
    }
}
