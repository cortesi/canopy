use canopy::ViewContext;

use super::*;
use crate::editor::VisualMode;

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
    let changes: [fn(&mut Editor); 4] = [
        |editor| editor.set_text("abcdefgh"),
        |editor| editor.start_search_prompt(SearchDirection::Forward),
        |editor| {
            let config = editor.config().clone();
            editor.set_config(config.with_interaction(Interaction::Display));
        },
        // Regression: the drag went on in the text editor, and put its hidden
        // vi state in visual mode.
        |editor| {
            let config = editor.config().clone();
            editor.set_config(config.with_mode(EditMode::Text));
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

/// The text of the pointer cases of vi, with words, punctuation, blanks, wide
/// characters, and an empty line.
const VI_TEXT: &str = "one two_x, (a+b) -->end\n\nfoo  bar\nx界界y é.z\nlast line";

/// One pointer gesture in vi mode, and what Neovim makes of it. `(x, y)` is a
/// cell, and a position is `(line, column)` in chars.
struct Gesture {
    /// What the gesture does.
    name: &'static str,
    /// The keys before it.
    keys: &'static str,
    /// The cells that the button goes down on, up on again after each but the
    /// last.
    presses: &'static [(i32, i32)],
    /// The cells that the pointer moves to with the button down.
    drags: &'static [(i32, i32)],
    /// The mode after it.
    mode: ViMode,
    /// The anchor and the cursor after it.
    ends: ((usize, usize), (usize, usize)),
}

#[test]
fn the_pointer_selects_in_vi_mode_as_in_vim() {
    use mouse::Action::{Down, Drag, Up};

    const NORMAL: ViMode = ViMode::Normal;
    const CHARS: ViMode = ViMode::Visual(VisualMode::Character);
    const LINES: ViMode = ViMode::Visual(VisualMode::Line);

    // Neovim 0.12.2 gives these outcomes with its default options.
    #[rustfmt::skip]
    let gestures = [
        Gesture { name: "a click", keys: "", presses: &[(4, 0)], drags: &[], mode: NORMAL, ends: ((0, 4), (0, 4)) },
        Gesture { name: "a click past the line", keys: "", presses: &[(30, 2)], drags: &[], mode: NORMAL, ends: ((2, 7), (2, 7)) },
        Gesture { name: "a click in visual mode", keys: "vll", presses: &[(9, 0)], drags: &[], mode: NORMAL, ends: ((0, 9), (0, 9)) },
        Gesture { name: "a drag in one cell", keys: "", presses: &[(4, 0)], drags: &[(4, 0)], mode: NORMAL, ends: ((0, 4), (0, 4)) },
        Gesture { name: "a drag to the right", keys: "", presses: &[(4, 0)], drags: &[(6, 0)], mode: CHARS, ends: ((0, 4), (0, 6)) },
        Gesture { name: "a drag to the left", keys: "", presses: &[(6, 0)], drags: &[(4, 0)], mode: CHARS, ends: ((0, 6), (0, 4)) },
        Gesture { name: "a drag there and back", keys: "", presses: &[(4, 0)], drags: &[(6, 0), (4, 0)], mode: CHARS, ends: ((0, 4), (0, 4)) },
        Gesture { name: "a drag past the line", keys: "", presses: &[(4, 0)], drags: &[(35, 0)], mode: CHARS, ends: ((0, 4), (0, 23)) },
        Gesture { name: "a drag from past the line", keys: "", presses: &[(30, 2)], drags: &[(5, 2)], mode: CHARS, ends: ((2, 7), (2, 5)) },
        Gesture { name: "a drag all past the line", keys: "", presses: &[(30, 2)], drags: &[(25, 2)], mode: CHARS, ends: ((2, 7), (2, 8)) },
        Gesture { name: "a drag to an empty line", keys: "", presses: &[(4, 0)], drags: &[(5, 1)], mode: CHARS, ends: ((0, 4), (1, 0)) },
        Gesture { name: "a drag below the text", keys: "", presses: &[(4, 0)], drags: &[(5, 7)], mode: CHARS, ends: ((0, 4), (4, 5)) },
        Gesture { name: "a drag into a wide character", keys: "", presses: &[(0, 3)], drags: &[(2, 3)], mode: CHARS, ends: ((3, 0), (3, 1)) },
        Gesture { name: "a drag from a wide character", keys: "", presses: &[(2, 3)], drags: &[(4, 3)], mode: CHARS, ends: ((3, 1), (3, 2)) },
        Gesture { name: "a drag in a wide character", keys: "", presses: &[(1, 3)], drags: &[(2, 3)], mode: CHARS, ends: ((3, 1), (3, 1)) },
        Gesture { name: "a drag in line selection", keys: "V", presses: &[(9, 0)], drags: &[(2, 2)], mode: CHARS, ends: ((0, 9), (2, 2)) },
        Gesture { name: "two clicks on a word", keys: "", presses: &[(5, 0); 2], drags: &[], mode: CHARS, ends: ((0, 4), (0, 8)) },
        Gesture { name: "two clicks on operators", keys: "", presses: &[(18, 0); 2], drags: &[], mode: CHARS, ends: ((0, 17), (0, 19)) },
        Gesture { name: "two clicks on blanks", keys: "", presses: &[(3, 2); 2], drags: &[], mode: CHARS, ends: ((2, 3), (2, 4)) },
        Gesture { name: "two clicks on an empty line", keys: "", presses: &[(3, 1); 2], drags: &[], mode: CHARS, ends: ((1, 0), (1, 0)) },
        Gesture { name: "two clicks past the line", keys: "", presses: &[(30, 2); 2], drags: &[], mode: CHARS, ends: ((2, 5), (2, 7)) },
        Gesture { name: "two clicks on wide characters", keys: "", presses: &[(1, 3); 2], drags: &[], mode: CHARS, ends: ((3, 1), (3, 2)) },
        Gesture { name: "two clicks on one letter", keys: "", presses: &[(7, 3); 2], drags: &[], mode: CHARS, ends: ((3, 5), (3, 5)) },
        Gesture { name: "words to the right", keys: "", presses: &[(1, 0); 2], drags: &[(5, 0)], mode: CHARS, ends: ((0, 0), (0, 8)) },
        Gesture { name: "words to the left", keys: "", presses: &[(5, 0); 2], drags: &[(1, 0)], mode: CHARS, ends: ((0, 8), (0, 0)) },
        Gesture { name: "three clicks", keys: "", presses: &[(5, 0); 3], drags: &[], mode: LINES, ends: ((0, 5), (0, 5)) },
        Gesture { name: "lines downward", keys: "", presses: &[(5, 0); 3], drags: &[(3, 2)], mode: LINES, ends: ((0, 5), (2, 3)) },
    ];
    let at = |(line, column)| TextPosition::new(line, column);
    for gesture in gestures {
        let name = gesture.name;
        let config = EditorConfig::new()
            .with_mode(EditMode::Vi)
            .with_wrap(WrapMode::None);
        let mut harness = build_harness(VI_TEXT, config, 40, 8);
        harness.keys(gesture.keys.chars()).unwrap();
        for (index, &(x, y)) in gesture.presses.iter().enumerate() {
            if index > 0 {
                send(&mut harness, &[(Up, x, y)]);
            }
            send(&mut harness, &[(Down, x, y)]);
        }
        for &(x, y) in gesture.drags {
            send(&mut harness, &[(Drag, x, y)]);
        }
        let ends = Selection::new(at(gesture.ends.0), at(gesture.ends.1));
        assert_eq!(editor_selection(&mut harness), ends, "{name}");
        let mode = with_editor(&mut harness, |editor| editor.vi_mode());
        assert_eq!(mode, Some(gesture.mode), "{name}");
        // The release changes nothing.
        send(&mut harness, &[(Up, 0, 0)]);
        assert_eq!(editor_selection(&mut harness), ends, "{name}");
    }
}

#[test]
fn a_vertical_move_keeps_to_the_column_of_the_pointer() {
    use mouse::Action::{Down, Up};

    // Neovim keeps to the cell of the click, also past the end of the line.
    for (wrap, text, key, cursor) in [
        (WrapMode::None, "ab\nabcdefgh", 'j', TextPosition::new(1, 6)),
        (WrapMode::None, "ab\nabcdefgh", 'V', TextPosition::new(1, 6)),
        // The rows are `ab`, `abcdefgh`, and `ijk`.
        (
            WrapMode::Soft,
            "ab\nabcdefghijk",
            'j',
            TextPosition::new(1, 6),
        ),
        (
            WrapMode::Soft,
            "abcdefghijk\nabcdefgh",
            'j',
            TextPosition::new(1, 6),
        ),
    ] {
        let config = EditorConfig::new().with_mode(EditMode::Vi).with_wrap(wrap);
        let mut harness = build_harness(text, config, 8, 4);
        let row = i32::from(text.starts_with("abc"));
        send(&mut harness, &[(Down, 6, row), (Up, 6, row)]);
        harness.key(key).unwrap();
        if key == 'V' {
            harness.key('j').unwrap();
        }
        assert_eq!(
            editor_cursor(&mut harness),
            cursor,
            "{wrap:?} {text:?} {key}"
        );
    }
}

#[test]
fn an_operator_takes_what_the_pointer_selected() {
    use mouse::Action::{Down, Drag, Up};

    // Regression: `d` waited for a motion, and the selection stayed.
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("one two_x end", config, 20, 2);
    send(&mut harness, &[(Down, 4, 0), (Drag, 6, 0), (Up, 6, 0)]);
    harness.key('d').unwrap();
    assert_eq!(editor_text(&mut harness), "one _x end");
}

#[test]
fn a_drag_in_insert_mode_keeps_the_mode() {
    use mouse::Action::{Down, Drag, Up};

    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("one two", config, 20, 2);
    harness.key('i').unwrap();
    send(&mut harness, &[(Down, 0, 0), (Drag, 3, 0), (Up, 3, 0)]);
    with_editor(&mut harness, |editor| {
        assert_eq!(editor.vi_mode(), Some(ViMode::Insert));
        assert_eq!(editor.selection().range(), first_line(0, 3));
    });
}

#[test]
fn the_pointer_changes_nothing_while_a_prompt_asks() {
    use mouse::Action::{Down, Drag, Up};

    // Regression: a press moved the cursor that the search starts from.
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("one two one", config, 20, 2);
    for key in ['/', 'v'] {
        harness.key(key).unwrap();
        let before = editor_selection(&mut harness);
        send(&mut harness, &[(Down, 6, 0), (Drag, 9, 0), (Up, 9, 0)]);
        assert_eq!(editor_selection(&mut harness), before);
        with_editor(&mut harness, |editor| {
            assert_eq!(editor.vi_mode(), Some(ViMode::Normal));
            assert!(editor.prompt.is_some());
        });
    }
}

#[test]
fn a_range_of_insert_mode_ends_with_it() {
    use mouse::Action::{Down, Drag, Up};

    // Regression: Esc, or an undo of typing over the range, left the range
    // selected in normal mode, and the next typed character replaced it.
    for (keys, undoes) in [("", false), ("X", true)] {
        let config = EditorConfig::new().with_mode(EditMode::Vi);
        let mut harness = build_harness("one two", config, 20, 2);
        harness.key('i').unwrap();
        send(&mut harness, &[(Down, 0, 0), (Drag, 3, 0), (Up, 3, 0)]);
        harness.keys(keys.chars()).unwrap();
        harness.key(key::KeyCode::Esc).unwrap();
        if undoes {
            harness.key('u').unwrap();
        }
        assert_eq!(
            editor_selection(&mut harness),
            Selection::caret(TextPosition::new(0, 3)),
            "{keys:?}"
        );
        harness.keys(['i', 'Y']).unwrap();
        assert_eq!(editor_text(&mut harness), "oneY two", "{keys:?}");
    }
}
