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
