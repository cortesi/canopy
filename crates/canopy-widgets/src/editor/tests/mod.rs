use std::{
    cell::RefCell,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use canopy::{
    CanopyBuilder, Context, EventOutcome, Register, Setup, Widget, buf, derive_commands,
    error::Result,
    geom::{Point, PointI32, Rect, Size},
    input::{Event, key, mouse},
    layout::{Edges, LayoutOverride, ScrollAxis, ScrollMark, ScrollOp},
    runtime::{TurnInput, WidgetSemantics},
    style::{AttrSet, Color, Paint, PartialStyle, Style, effects, themes},
    testing::{ManualClock, harness::Harness},
    tree::{FocusDirection, FocusScope},
};

use super::{
    search::{PromptState, SearchDirection, find_matches},
    vi::{ViMode, VisualMode},
    widget::prompt_text,
};
use crate::{
    Editor,
    click::DEFAULT_THRESHOLD,
    editor::{EditMode, EditorConfig, Interaction, LineNumbers, MARK_STYLE, WrapMode},
    highlight::{HighlightSpan, Highlighter},
    regex_search::SearchQuery,
    scrollbar::ScrollbarGlyphs,
    semantics_test_support::published,
    text_buffer::{Selection, TextPosition, TextRange},
    view_search::{self, Keep, SearchStatus, Searchable},
};

/// Keys in Vim notation, and the application that runs them.
mod keys;
/// Operator-pending commands, standalone edits, finds, and text objects.
mod operators;
/// The pointer: clicks, drags, and the capture that a drag holds.
mod pointer;
/// Insert sessions and text entry.
mod session;
/// Visual mode.
mod visual;

canopy::slot!(EditorSlot: Editor);

/// Host widget that mounts an editor as its only child.
struct EditorHost {
    /// Initial text contents.
    text: String,
    /// Editor configuration.
    config: EditorConfig,
    /// Number of times the host command was triggered.
    binding_hits: usize,
}

#[derive_commands]
impl EditorHost {
    /// Construct a new host for the editor.
    fn new(text: &str, config: EditorConfig) -> Self {
        Self {
            text: text.to_string(),
            config,
            binding_hits: 0,
        }
    }

    /// Record a binding invocation on the host.
    #[command]
    fn record_binding(&mut self, _ctx: &mut dyn Context) {
        self.binding_hits = self.binding_hits.saturating_add(1);
    }

    /// Return the number of binding hits recorded on the host.
    fn binding_hits(&self) -> usize {
        self.binding_hits
    }
}

impl Widget for EditorHost {
    fn on_mount(&mut self, c: &mut dyn Context) -> Result<()> {
        let editor = Editor::new(self.text.clone(), self.config.clone());
        let editor_id = c.add_slot::<EditorSlot>(c.node_id(), editor)?;
        c.set_layout_override(c.node_id(), LayoutOverride::fill())?;
        c.set_layout_override(editor_id, LayoutOverride::fill())?;
        Ok(())
    }
}

impl Register for EditorHost {
    fn register(setup: &mut Setup) -> Result<()> {
        Editor::register(setup)?;
        setup.add_commands::<Self>()?;
        Ok(())
    }
}

fn build_harness(text: &str, config: EditorConfig, width: u32, height: u32) -> Harness {
    build_harness_on(text, config, width, height, None)
}

/// Build the harness of [`build_harness`], on `clock` if one is given.
fn build_harness_on(
    text: &str,
    config: EditorConfig,
    width: u32,
    height: u32,
    clock: Option<Arc<ManualClock>>,
) -> Harness {
    let host = EditorHost::new(text, config);
    let mut builder = Harness::builder(host)
        .register::<EditorHost>()
        .size(width, height);
    if let Some(clock) = clock {
        builder = builder.clock(clock);
    }
    let mut harness = builder.build().expect("Failed to build harness");
    harness.render().expect("Failed to render");
    harness
        .with_root_widget_context(|_root: &mut EditorHost, ctx| {
            ctx.focus_first(FocusScope::Current)?;
            Ok(())
        })
        .expect("Failed to focus editor");
    harness.render().expect("Failed to render");
    harness
}

fn with_editor<R>(harness: &mut Harness, f: impl FnOnce(&mut Editor) -> R) -> R {
    harness
        .with_root_widget_context(|_root: &mut EditorHost, ctx| {
            ctx.with_slot::<EditorSlot, _>(ctx.node_id(), |editor, _| Ok(f(editor)))
        })
        .expect("editor missing")
}

fn host_binding_hits(harness: &mut Harness) -> usize {
    harness.with_root_widget(|root: &mut EditorHost| root.binding_hits())
}

fn editor_text(harness: &mut Harness) -> String {
    with_editor(harness, |editor| editor.buffer().text())
}

fn editor_cursor(harness: &mut Harness) -> TextPosition {
    with_editor(harness, |editor| editor.buffer().cursor())
}

fn editor_selection(harness: &mut Harness) -> Selection {
    with_editor(harness, |editor| editor.buffer().selection())
}

/// Return the primary cursor of the last frame, relative to the editor's
/// content.
fn editor_cursor_location(harness: &mut Harness) -> Point {
    let screen = harness
        .canopy
        .snapshot()
        .expect("published frame")
        .cursors
        .first()
        .filter(|cursor| cursor.primary)
        .expect("cursor missing")
        .location;
    let origin = harness
        .with_root_widget_context(|_root: &mut EditorHost, ctx| {
            ctx.with_slot::<EditorSlot, _>(ctx.node_id(), |_editor, ctx| Ok(ctx.view().content.tl))
        })
        .expect("editor missing");
    Point {
        x: screen.x - u32::try_from(origin.x).expect("editor on screen"),
        y: screen.y - u32::try_from(origin.y).expect("editor on screen"),
    }
}

fn editor_view_scroll(harness: &mut Harness) -> Point {
    harness
        .with_root_widget_context(|_root: &mut EditorHost, ctx| {
            ctx.with_slot::<EditorSlot, _>(ctx.node_id(), |_editor, ctx| Ok(ctx.view().scroll))
        })
        .expect("editor missing")
}

fn scroll_editor_to(harness: &mut Harness, x: u32, y: u32) {
    harness
        .with_root_widget_context(|_root: &mut EditorHost, ctx| {
            ctx.with_slot::<EditorSlot, _>(ctx.node_id(), |_editor, ctx| {
                ctx.scroll(ScrollOp::To(Point { x, y }));
                Ok(())
            })
        })
        .expect("editor missing");
}

fn mouse_event(action: mouse::Action, x: u32, y: u32) -> mouse::MouseEvent {
    mouse::MouseEvent {
        offset: None,
        action,
        button: mouse::Button::Left,
        modifiers: key::Empty,
        location: PointI32::try_from(Point { x, y }).expect("test points fit"),
    }
}

/// Key specs that exercise the editor's handling across its modes.
const CAPTURE_KEYS: &[&str] = &[
    "a",
    "q",
    "z",
    "i",
    "d",
    "h",
    "G",
    "x",
    "y",
    "p",
    "P",
    "$",
    "?",
    "2",
    "esc",
    "enter",
    "backspace",
    "delete",
    "left",
    "right",
    "up",
    "down",
    "home",
    "end",
    "pageup",
    "pagedown",
    "tab",
    "f1",
    "ctrl-r",
    "ctrl-a",
    "ctrl-g",
    "alt-x",
];

/// Return the keys of [`CAPTURE_KEYS`] that an editor accepts after the keys of
/// `setup`.
fn accepted_keys(mode: EditMode, interaction: Interaction, setup: &str) -> Vec<&'static str> {
    let config = EditorConfig::new()
        .with_mode(mode)
        .with_interaction(interaction);
    let mut editor = Editor::new("alpha\nbeta", config);
    keys::drive(&mut editor, setup);
    keys::in_root(|ctx| {
        Ok(CAPTURE_KEYS
            .iter()
            .copied()
            .filter(|spec| {
                let key = key::Key::parse_spec(spec).expect("valid key spec");
                editor.accepts_key(key, ctx)
            })
            .collect())
    })
}

#[test]
fn byte_offsets_place_the_cursor() {
    let mut harness = build_harness("one\r\ntwo é\nthree", EditorConfig::new(), 20, 4);
    let position = with_editor(&mut harness, |editor| editor.position_of_offset(9));
    assert_eq!(position, TextPosition::new(1, 4));
    harness
        .with_root_widget_context(|_: &mut EditorHost, ctx| {
            ctx.with_slot::<EditorSlot, _>(ctx.node_id(), |editor, ctx| {
                editor.set_cursor(ctx, position);
                Ok(())
            })
        })
        .unwrap();
    assert_eq!(editor_cursor(&mut harness), position);
    let offset = with_editor(&mut harness, |editor| {
        editor.offset_of_position(editor.cursor())
    });
    assert_eq!(offset, 9);
}

#[test]
fn each_mode_accepts_its_own_keys() {
    let (text, vi) = (EditMode::Text, EditMode::Vi);
    let (edit, view) = (Interaction::Edit, Interaction::View);
    let arrows = "left right up down";
    let chars = "a q z i d h G x y p P $ ? 2";
    for (mode, interaction, setup, expected) in [
        (
            text,
            edit,
            "",
            format!("{chars} enter backspace delete {arrows} home end"),
        ),
        (text, view, "", format!("{arrows} home end")),
        (
            vi,
            edit,
            "",
            format!("a i d h G x y p P $ ? {arrows} ctrl-r"),
        ),
        (vi, view, "", format!("h G y $ ? {arrows}")),
        (
            vi,
            edit,
            "i",
            format!("{chars} esc enter backspace delete {arrows}"),
        ),
        (vi, edit, "v", format!("a i d h G x y $ ? esc {arrows}")),
        (vi, view, "v", format!("a i h G y $ ? esc {arrows}")),
        (vi, edit, "/", format!("{chars} esc enter backspace")),
    ] {
        assert_eq!(
            accepted_keys(mode, interaction, setup),
            expected.split(' ').collect::<Vec<_>>(),
            "{mode:?} mode, {interaction:?}, after {setup:?}"
        );
    }
}

#[test]
fn a_waiting_prefix_takes_every_key() {
    // Regression: a chord, a function key, or an arrow that completed nothing
    // passed to the host.
    let normal = ["d", "dg", "di", "df", "g", "f", "r"];
    let visual = ["vg", "vf", "vr", "vi"];
    for prefix in normal.into_iter().chain(visual) {
        assert_eq!(
            accepted_keys(EditMode::Vi, Interaction::Edit, prefix),
            CAPTURE_KEYS,
            "after {prefix}"
        );
        // A key that completes nothing ends the prefix, and does nothing else.
        for spec in ["ctrl-s", "alt-x", "f1", "pagedown", "tab", "esc"] {
            let probe = key::Key::parse_spec(spec).expect("valid key spec");
            let mut editor = Editor::new("alpha", EditorConfig::new().with_mode(EditMode::Vi));
            keys::drive(&mut editor, prefix);
            let mode = editor.vi_mode();
            keys::in_root(|ctx| {
                assert!(editor.prefix_waits(ctx), "after {prefix}");
                editor.on_key(probe, ctx)?;
                assert!(!editor.prefix_waits(ctx), "{spec} after {prefix}");
                Ok(())
            });
            assert_eq!(editor.vi_mode(), mode, "{spec} after {prefix}");
            assert_eq!(editor.text(), "alpha", "{spec} after {prefix}");
            assert_eq!(
                editor.cursor(),
                TextPosition::new(0, 0),
                "{spec} after {prefix}"
            );
        }
    }
}

#[test]
fn a_prefix_that_outlives_its_editable_text_still_takes_its_key() {
    for prefix in ["r", "d", "vr"] {
        let config = EditorConfig::new().with_mode(EditMode::Vi);
        let mut editor = Editor::new("alpha", config.clone());
        keys::drive(&mut editor, prefix);
        editor.set_config(config.with_interaction(Interaction::View));
        let accepts = keys::in_root(|ctx| Ok(editor.accepts_key('w'.into(), ctx)));
        assert!(accepts, "{prefix}");
        keys::drive(&mut editor, "w");
        assert_eq!(editor.vi.pending, None, "{prefix}");
        assert_eq!(editor.text(), "alpha", "{prefix}");
    }
}

#[test]
fn render_with_line_numbers() {
    let config = EditorConfig::new().with_line_numbers(LineNumbers::Absolute);
    let mut harness = build_harness("hi\nok", config, 6, 2);
    harness.render().unwrap();
    harness.tbuf().assert_matches(buf!["1 hi  " "2 ok  "]);
}

#[test]
fn a_display_only_editor_marks_no_current_line_number() {
    for focusable in [true, false] {
        let config = EditorConfig::new()
            .with_line_numbers(LineNumbers::Absolute)
            .with_interaction(if focusable {
                Interaction::Edit
            } else {
                Interaction::Display
            });
        let mut harness = build_harness("hi\nok", config, 6, 2);
        harness.render().unwrap();
        let plain = harness
            .canopy
            .style()
            .resolve("editor/line-number")
            .fg
            .solid_color()
            .expect("the gutter color is solid");
        let current = harness
            .canopy
            .style()
            .resolve("editor/line-number/current")
            .fg
            .solid_color()
            .expect("the current gutter color is solid");
        assert_ne!(plain, current, "the two gutter styles differ");
        let first = harness.buf().get(Point { x: 0, y: 0 }).unwrap().style.fg;
        let expected = if focusable { current } else { plain };
        assert_eq!(
            first, expected,
            "the first line number carries the current accent only when focusable={focusable}"
        );
    }
}

#[test]
fn the_revision_rises_with_every_change_and_never_repeats() {
    let mut harness = build_harness("one", EditorConfig::new(), 20, 6);
    let start = with_editor(&mut harness, |editor| editor.revision());
    harness.key(key::KeyCode::Char('x')).expect("key dispatch");
    let typed = with_editor(&mut harness, |editor| editor.revision());
    assert!(typed > start, "typing raises the revision");
    let undone = with_editor(&mut harness, |editor| {
        assert!(editor.undo_edit(), "the typing undoes");
        editor.revision()
    });
    assert!(undone > typed, "an undo raises the revision");
    let replaced = with_editor(&mut harness, |editor| {
        editor.set_text("one");
        editor.revision()
    });
    assert!(
        replaced > undone,
        "new text continues the revisions of the old, so no revision repeats"
    );
}

#[test]
fn a_published_text_has_a_new_revision_and_no_marks() {
    // Regression: each prepared text had revision 0, so a revision repeated,
    // and the marks of the old text showed on the new one.
    let mut harness = build_harness("one", EditorConfig::new(), 20, 2);
    for text in ["two", "six"] {
        let prepared = Editor::prepare_view(text, EditorConfig::new(), 20);
        with_editor(&mut harness, |editor| {
            editor.set_marks(vec![first_line(0, 3)]);
            let before = editor.revision();
            editor.publish_view(prepared, true);
            assert!(editor.revision() > before, "{text}");
            assert_eq!(editor.marks(), [], "{text}");
            assert!(
                editor
                    .layout
                    .metrics_for(&editor.buffer, editor.wrap(20))
                    .is_some(),
                "the prepared layout serves the text"
            );
        });
    }
}

/// Text that every read-only check must leave untouched.
const READ_ONLY_TEXT: &str = "alpha\nbeta\ngamma";

/// Drive `keys` against an editor and return its contents and revision.
fn drive(mode: EditMode, read_only: bool, keys: &[key::KeyCode]) -> (String, u64) {
    let config = EditorConfig::new()
        .with_mode(mode)
        .with_interaction(if read_only {
            Interaction::View
        } else {
            Interaction::Edit
        });
    let mut harness = build_harness(READ_ONLY_TEXT, config, 20, 6);
    for code in keys {
        harness.key(*code).expect("key dispatch");
    }
    with_editor(&mut harness, |editor| {
        (editor.buffer().text(), editor.buffer().revision())
    })
}

#[test]
fn read_only_text_mode_ignores_every_edit_key() {
    let mut keys = vec![
        key::KeyCode::Enter,
        key::KeyCode::Backspace,
        key::KeyCode::Delete,
        key::KeyCode::Tab,
    ];
    keys.extend("xyz".chars().map(key::KeyCode::Char));
    let (text, revision) = drive(EditMode::Text, true, &keys);
    assert_eq!(text, READ_ONLY_TEXT);
    assert_eq!(revision, 0, "a read-only buffer records no edit");

    let (edited, _) = drive(EditMode::Text, false, &keys);
    assert_ne!(
        edited, READ_ONLY_TEXT,
        "the same keys edit a writable buffer, so the check above means something"
    );
}

#[test]
fn read_only_vi_mode_ignores_every_edit_command() {
    // Deletes, changes, puts, opens, joins, indents, insert entry, and undo.
    let sequence = "xXddDCccSsppPoOJ>><<rzi!\u{1b}aA!u";
    let mut keys: Vec<key::KeyCode> = sequence.chars().map(key::KeyCode::Char).collect();
    keys.push(key::KeyCode::Esc);
    keys.push(key::KeyCode::Backspace);
    keys.push(key::KeyCode::Delete);

    let (text, revision) = drive(EditMode::Vi, true, &keys);
    assert_eq!(text, READ_ONLY_TEXT);
    assert_eq!(revision, 0, "a read-only buffer records no edit");

    let (edited, _) = drive(EditMode::Vi, false, &keys);
    assert_ne!(
        edited, READ_ONLY_TEXT,
        "the same keys edit a writable buffer, so the check above means something"
    );
}

#[test]
fn read_only_editor_can_decline_focus() {
    let config = EditorConfig::new().with_interaction(Interaction::Display);
    let harness = build_harness(READ_ONLY_TEXT, config, 20, 6);
    let focused = harness.canopy.with_root_view(|view| view.focused_node());
    assert!(focused.is_none(), "an unfocusable editor is skipped");
}

#[test]
fn vi_x_deletes_forward_and_yanks_for_put() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("abc", config, 10, 2);
    harness.key('x').unwrap();
    assert_eq!(editor_text(&mut harness), "bc");
    harness.key('p').unwrap();
    assert_eq!(editor_text(&mut harness), "bac");
}

#[test]
fn soft_wrap_renders_each_segment_once() {
    let config = EditorConfig::new().with_wrap(WrapMode::Soft);
    // The last column of an editor that accepts focus holds the caret.
    let mut harness = build_harness("abcdefghij", config, 5, 3);
    harness.render().unwrap();
    harness.tbuf().assert_matches(buf!["abcd " "efgh " "ij   "]);
}

#[test]
fn soft_wrap_keeps_words_whole() {
    let config = EditorConfig::new().with_wrap(WrapMode::Soft);
    let mut harness = build_harness("the quick brown fox", config, 11, 2);
    harness.render().unwrap();
    harness
        .tbuf()
        .assert_matches(buf!["the quick  " "brown fox  "]);
}

#[test]
fn a_display_editor_wraps_at_its_full_width() {
    let config = EditorConfig::new().with_interaction(Interaction::Display);
    let mut harness = build_harness("abcdefghij", config, 5, 2);
    harness.render().unwrap();
    harness.tbuf().assert_matches(buf!["abcde" "fghij"]);
}

#[test]
fn the_caret_after_a_word_at_the_edge_stays_on_screen() {
    let mut harness = build_harness("", EditorConfig::new(), 6, 3);
    harness.keys(['h', 'e', 'l', 'l', 'o']).unwrap();
    harness.render().unwrap();
    assert_eq!(editor_cursor_location(&mut harness), Point { x: 5, y: 0 });
    // The space hangs on the first row, and the caret waits where the next
    // word goes.
    harness.key(' ').unwrap();
    harness.render().unwrap();
    assert_eq!(editor_cursor_location(&mut harness), Point { x: 0, y: 1 });
    harness.key('w').unwrap();
    harness.render().unwrap();
    assert_eq!(editor_cursor_location(&mut harness), Point { x: 1, y: 1 });
    harness
        .tbuf()
        .assert_matches(buf!["hello " "w     " "      "]);
}

#[test]
fn row_moves_and_clicks_stop_before_the_blank_that_ends_a_row() {
    let config = EditorConfig::new().with_mode(EditMode::Text);
    let mut harness = build_harness("hello world", config, 9, 2);
    harness.key(key::KeyCode::End).unwrap();
    harness.key(key::KeyCode::Up).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 5));
    harness.key(key::KeyCode::Down).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 11));
    harness
        .mouse(mouse_event(mouse::Action::Down, 8, 0))
        .unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 5));
    harness.mouse(mouse_event(mouse::Action::Up, 8, 0)).unwrap();
    harness
        .mouse(mouse_event(mouse::Action::Down, 8, 1))
        .unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 11));
}

#[test]
fn vi_display_moves_follow_word_wrapped_rows() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    // Width 9 (text width 8): "hello ", "world ", "foo" on line 0; "next" on
    // line 1.
    let mut harness = build_harness("hello world foo\nnext", config, 9, 4);
    harness.key('j').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 6));
    harness.key('j').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 12));
    harness.key('j').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(1, 0));
    harness.key('k').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 12));
    harness.key(key::KeyCode::Up).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 6));
    harness.key(key::KeyCode::Down).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 12));

    // gj and gk jump by logical lines across the wrapped paragraph.
    harness.keys(['g', 'k']).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 12));
    harness.keys(['g', 'j']).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(1, 4));
    harness.keys(['g', 'k']).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 12));
}

#[test]
fn vi_jk_keeps_row_goal_through_short_rows_and_blank_lines() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    // Width 11 (text width 10): "abcdefghij", "kl", "", "abcdefghij", "kl".
    let mut harness = build_harness("abcdefghijkl\n\nabcdefghijkl", config, 11, 5);
    for _ in 0..7 {
        harness.key('l').unwrap();
    }
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 7));
    harness.key('j').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 12));
    harness.key('j').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(1, 0));
    harness.key('j').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(2, 7));
    harness.key('k').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(1, 0));
    harness.key('k').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 12));
    harness.key('k').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 7));
}

#[test]
fn vi_row_edge_motions_g0_gcaret_gdollar_follow_wrapped_rows() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    // Width 7 (text width 6):
    // Row 0: "      " (0..6, all blanks)
    // Row 1: "  ab  " (6..12)
    // Row 2: "cd"     (12..14)
    let mut harness = build_harness("        ab  cd", config, 7, 3);
    harness.keys(['g', '^']).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 5));
    harness.keys(['g', '0']).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 0));

    harness.key('j').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 6));
    harness.keys(['g', '^']).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 8));
    harness.keys(['g', '0']).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 6));
    // 0 and ^ stay logical.
    harness.key('0').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 0));
    harness.key('^').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 8));

    // g$ sticks to display-row ends on subsequent j/k moves.
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    // Width 8 (text width 7): "alpha ", "beta", "gamma ", "delta".
    let mut harness = build_harness("alpha beta\ngamma delta", config, 8, 4);
    harness.keys(['g', '$']).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 5));
    harness.key('j').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 10));
    harness.key('j').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(1, 5));
    harness.key('j').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(1, 11));

    // $ moves to the logical line end and also sticks to row ends on j/k.
    harness.keys(['g', 'g', '0', '$']).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 10));
    harness.key('k').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 5));
    harness.key('j').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 10));
    harness.key('j').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(1, 5));
}

#[test]
fn vi_visual_char_uses_display_rows_and_visual_line_uses_logical_lines() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    // Width 9 (text width 8): "hello ", "world ", "foo" on line 0; "next" on
    // line 1.
    let mut harness = build_harness("hello world foo\nnext", config, 9, 4);
    harness.keys(['v', 'j']).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 6));
    assert_eq!(
        with_editor(&mut harness, |e| e.selection().range()),
        TextRange::new(TextPosition::new(0, 0), TextPosition::new(0, 7))
    );
    // gj jumps to the next logical line in visual character mode.
    harness.keys(['g', 'j']).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(1, 4));
    harness.key(key::KeyCode::Esc).unwrap();

    // g$ in visual character mode selects to the end of the display row and
    // deletes only that row without recording ToLineEnd.
    harness.keys(['g', 'g', '0', 'v', 'g', '$', 'd']).unwrap();
    assert_eq!(editor_text(&mut harness), "world foo\nnext");

    // In visual line mode, j and Down move by logical lines.
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("hello world foo\nsecond line\nthird", config, 9, 6);
    harness.keys(['V', 'j']).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(1, 0));
    assert_eq!(
        with_editor(&mut harness, |e| e.selection().range()),
        TextRange::new(TextPosition::new(0, 0), TextPosition::new(1, 11))
    );
    harness.key(key::KeyCode::Down).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(2, 0));
}

#[test]
fn vi_insert_arrows_move_by_display_rows() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("abcdefghijklmnopqrstuvwxy", config, 11, 3);
    harness.key('A').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 25));
    harness.key(key::KeyCode::Up).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 15));
    harness.key(key::KeyCode::Up).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 5));
    harness
        .keys([key::KeyCode::Down, key::KeyCode::Down])
        .unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 25));
}

#[test]
fn vi_row_moves_at_edges_and_hanging_blanks_stay_well_behaved() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    // Width 6 (text width 5): "hello   " hangs past width 5; "world" is row 1.
    let mut harness = build_harness("hello   world", config, 6, 3);
    harness.keys(['$', 'k', 'k']).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 5));
    harness.keys(['j', 'j']).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 13));

    // Unwrapped editors fall back to logical lines cleanly.
    let config = EditorConfig::new()
        .with_mode(EditMode::Vi)
        .with_wrap(WrapMode::None);
    let mut harness = build_harness("abcdef\nxy\n123456", config, 4, 3);
    harness.keys(['g', '$', 'j']).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(1, 2));
    harness.key('j').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(2, 6));
    harness.keys(['g', '0']).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(2, 0));
}

#[test]
fn the_gutter_and_the_caret_column_narrow_the_wrap() {
    let config = EditorConfig::new().with_line_numbers(LineNumbers::Absolute);
    // Two gutter columns and the caret column leave five for text.
    let mut harness = build_harness("one two three", config, 8, 3);
    harness.render().unwrap();
    harness
        .tbuf()
        .assert_matches(buf!["1 one   " "1 two   " "1 three "]);
}

#[test]
fn visual_indent_of_three_wrapped_lines_keeps_layout() {
    let config = EditorConfig::new()
        .with_mode(EditMode::Vi)
        .with_wrap(WrapMode::Soft);
    let mut harness = build_harness("aaaaaa\nbbbbbb\ncccccc", config, 7, 6);
    harness.keys(['V', 'j', 'j', '>']).unwrap();
    harness.render().unwrap();
    harness.tbuf().assert_matches(buf![
        "    aa "
        "aaaa   "
        "    bb "
        "bbbb   "
        "    cc "
        "cccc   "
    ]);
}

#[test]
fn set_text_rebuilds_the_layout_cache() {
    let mut harness = build_harness("a", EditorConfig::new(), 10, 4);
    harness.render().unwrap();
    with_editor(&mut harness, |editor| editor.set_text("one\ntwo\nthree"));
    harness.render().unwrap();
    harness
        .tbuf()
        .assert_matches(buf!["one       " "two       " "three     " "          "]);
}

#[test]
fn text_entry_inserts_and_backspaces() {
    let config = EditorConfig::new().with_mode(EditMode::Text);
    let mut harness = build_harness("", config, 10, 2);
    harness.type_text("hi").unwrap();
    harness.key(key::KeyCode::Backspace).unwrap();
    assert_eq!(editor_text(&mut harness), "h");
}

#[test]
fn vi_insert_mode_inserts_text() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("", config, 10, 2);
    harness.key('i').unwrap();
    harness.type_text("hi").unwrap();
    harness.key(key::KeyCode::Esc).unwrap();
    assert_eq!(editor_text(&mut harness), "hi");
}

/// Binds `spec` on the editor to the host's recording command.
fn bind_to_host(harness: &mut Harness, spec: &str) {
    harness
        .canopy
        .eval_script(&format!(
            r#"canopy.bind({{ key = "{spec}", path = "editor", description = "Record", action = command.editor_host.record_binding() }})"#
        ))
        .unwrap();
}

/// Binds Ctrl-X to the clear intent, as an application does.
fn bind_clear(harness: &mut Harness) {
    harness
        .canopy
        .eval_script(
            r#"canopy.bind({ key = "ctrl-x", description = "Clear", action = "canopy.clear" })"#,
        )
        .unwrap();
}

#[test]
fn the_clear_intent_clears_the_text_as_one_edit() {
    let mut harness = build_harness("alpha\nbeta", EditorConfig::new(), 20, 4);
    bind_clear(&mut harness);
    harness.type_text("x").unwrap();
    harness
        .key(key::Key::parse_spec("ctrl-x").unwrap())
        .unwrap();
    assert_eq!(editor_text(&mut harness), "");
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 0));

    // Undo restores the text, and the typing before the clear is an edit
    // of its own.
    with_editor(&mut harness, Editor::undo_edit);
    assert_eq!(editor_text(&mut harness), "xalpha\nbeta");
    with_editor(&mut harness, Editor::undo_edit);
    assert_eq!(editor_text(&mut harness), "alpha\nbeta");
}

#[test]
fn the_clear_intent_passes_a_read_only_editor() {
    let config = EditorConfig::new().with_interaction(Interaction::View);
    let mut harness = build_harness("alpha", config, 20, 2);
    bind_clear(&mut harness);
    bind_to_host(&mut harness, "ctrl-x");
    harness
        .key(key::Key::parse_spec("ctrl-x").unwrap())
        .unwrap();
    assert_eq!(editor_text(&mut harness), "alpha");
    assert_eq!(host_binding_hits(&mut harness), 1);
}

#[test]
fn the_clear_intent_clears_an_open_prompt_before_the_text() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("alpha", config, 20, 2);
    bind_clear(&mut harness);
    harness.key('/').unwrap();
    harness.type_text("al").unwrap();
    harness
        .key(key::Key::parse_spec("ctrl-x").unwrap())
        .unwrap();
    assert_eq!(editor_text(&mut harness), "alpha");
    assert!(with_editor(&mut harness, |editor| matches!(
        &editor.prompt,
        Some(PromptState::Search { query, .. }) if query.is_empty()
    )));
}

#[test]
fn the_clear_intent_keeps_insert_mode_and_ends_visual_mode() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("alpha", config, 20, 2);
    bind_clear(&mut harness);
    harness.key('i').unwrap();
    harness.type_text("hi").unwrap();
    harness
        .key(key::Key::parse_spec("ctrl-x").unwrap())
        .unwrap();
    harness.type_text("yo").unwrap();
    assert_eq!(editor_text(&mut harness), "yo");
    assert_eq!(
        with_editor(&mut harness, |editor| editor.vi_mode()),
        Some(ViMode::Insert)
    );

    // The typing after the clear is an edit of its own.
    harness.key(key::KeyCode::Esc).unwrap();
    with_editor(&mut harness, Editor::undo_edit);
    assert_eq!(editor_text(&mut harness), "");

    with_editor(&mut harness, |editor| editor.set_text("alpha"));
    harness.key('v').unwrap();
    harness
        .key(key::Key::parse_spec("ctrl-x").unwrap())
        .unwrap();
    assert_eq!(editor_text(&mut harness), "");
    assert_eq!(
        with_editor(&mut harness, |editor| editor.vi_mode()),
        Some(ViMode::Normal)
    );
}

#[test]
fn the_clear_intent_ends_a_waiting_prefix() {
    // Regression: the prefix outlived the text, and took the next key.
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("alpha", config, 20, 2);
    bind_clear(&mut harness);
    harness.key('d').unwrap();
    harness.key(key::Ctrl + 'x').unwrap();
    harness.key('i').unwrap();
    harness.type_text("w").unwrap();
    assert_eq!(editor_text(&mut harness), "w");
}

#[test]
fn enter_reaches_the_bindings_when_it_adds_no_line() {
    let config = EditorConfig::new().with_enter_newline(false);
    let mut harness = build_harness("", config, 10, 2);
    bind_to_host(&mut harness, "enter");
    harness.type_text("hi").unwrap();
    harness.key(key::KeyCode::Enter).unwrap();
    assert_eq!(editor_text(&mut harness), "hi");
    assert_eq!(host_binding_hits(&mut harness), 1);
}

#[test]
fn escape_in_normal_mode_reaches_the_bindings_unless_it_has_work() {
    let mut harness = build_harness("ab", EditorConfig::new().with_mode(EditMode::Vi), 10, 2);
    bind_to_host(&mut harness, "esc");
    // Insert mode takes Esc to return to normal mode.
    harness.key('i').unwrap();
    harness.key(key::KeyCode::Esc).unwrap();
    assert_eq!(host_binding_hits(&mut harness), 0);
    // Esc clears a pending prefix, so the next key starts afresh.
    harness.key('d').unwrap();
    harness.key(key::KeyCode::Esc).unwrap();
    assert_eq!(host_binding_hits(&mut harness), 0);
    harness.key('l').unwrap();
    assert_eq!(editor_text(&mut harness), "ab");
    // With nothing to do, Esc reaches the host.
    harness.key(key::KeyCode::Esc).unwrap();
    assert_eq!(host_binding_hits(&mut harness), 1);
}

#[test]
fn a_chord_between_two_keys_of_an_operator_deletes_nothing() {
    // Regression: the chord ran the host's binding.
    let mut harness = build_harness(
        "one\ntwo",
        EditorConfig::new().with_mode(EditMode::Vi),
        10,
        2,
    );
    bind_to_host(&mut harness, "ctrl-s");
    harness.key('d').unwrap();
    harness.key(key::Ctrl + 's').unwrap();
    harness.key('d').unwrap();
    assert_eq!(editor_text(&mut harness), "one\ntwo");
    assert_eq!(host_binding_hits(&mut harness), 0);
    // With no prefix, the chord is the host's.
    harness.key(key::KeyCode::Esc).unwrap();
    harness.key(key::Ctrl + 's').unwrap();
    assert_eq!(host_binding_hits(&mut harness), 1);
}

#[test]
fn a_click_between_two_keys_of_an_operator_deletes_nothing() {
    // Regression: the second key deleted the line of the click.
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("one\ntwo", config, 10, 2);
    harness.key('d').unwrap();
    harness
        .mouse(mouse_event(mouse::Action::Down, 0, 1))
        .unwrap();
    harness.mouse(mouse_event(mouse::Action::Up, 0, 1)).unwrap();
    harness.key('d').unwrap();
    assert_eq!(editor_text(&mut harness), "one\ntwo");
}

/// Prefixes of normal and of visual mode, each after the keys that enter its
/// mode.
const PREFIXES: &[(&str, &str)] = &[
    ("", "d"),
    ("", "dg"),
    ("", "di"),
    ("", "df"),
    ("", "y"),
    ("", "g"),
    ("", "f"),
    ("", "r"),
    ("v", "g"),
    ("v", "f"),
    ("v", "r"),
    ("v", "i"),
];

#[test]
fn a_command_of_the_host_ends_a_waiting_prefix() {
    // Regression: the prefix outlived the command, so `d`, a chord that the
    // host takes first, and `w` deleted a word.
    let chord = Event::Key(key::Ctrl + 's');
    let click = Event::Mouse(mouse::MouseEvent {
        button: mouse::Button::Right,
        ..mouse_event(mouse::Action::Down, 0, 0)
    });
    for command in [chord, click] {
        for &(mode, prefix) in PREFIXES {
            // Return the state of the editor after `prefix`, the command of
            // the host, and `w`.
            let run = |prefix: &str| {
                let config = EditorConfig::new().with_mode(EditMode::Vi);
                let mut harness = build_harness("alpha beta gamma", config, 20, 2);
                harness
                    .canopy
                    .eval_script(
                        r#"
canopy.keymap({
    path = "editor",
    phase = "before_widget",
    { key = "ctrl-s", description = "Record", action = command.editor_host.record_binding() },
    { mouse = "RightDown", description = "Record", action = command.editor_host.record_binding() },
})
"#,
                    )
                    .unwrap();
                for key in mode.chars().chain(prefix.chars()) {
                    harness.key(key).unwrap();
                }
                harness
                    .canopy
                    .turn(TurnInput::Events(vec![command.clone()]))
                    .unwrap();
                assert_eq!(host_binding_hits(&mut harness), 1, "{command:?}");
                harness.key('w').unwrap();
                with_editor(&mut harness, |editor| {
                    (editor.text(), editor.selection(), editor.vi_mode())
                })
            };
            assert_eq!(run(prefix), run(""), "{command:?} after {mode}{prefix}");
        }
    }
}

/// A call of the host, which is no input.
type HostCall = fn(&mut Editor, &mut dyn Context);

/// The calls of the host that change the text or move the cursor.
const HOST_CALLS: &[(&str, HostCall)] = &[
    ("replace", |editor, ctx| {
        let start = TextPosition::new(0, 0);
        editor.replace(ctx, TextRange::new(start, start), "zero ");
    }),
    ("set_text", |editor, _| editor.set_text("new words here")),
    ("set_cursor", |editor, ctx| {
        editor.set_cursor(ctx, TextPosition::new(0, 6));
    }),
    ("set_selection", |editor, _| {
        editor.set_selection(Selection::caret(TextPosition::new(0, 6)));
    }),
    ("move_cursor", |editor, ctx| {
        editor.move_cursor(ctx, FocusDirection::Right);
    }),
    ("search", |editor, ctx| editor.search(ctx, "gamma".into())),
    ("undo", |editor, ctx| editor.undo(ctx)),
    ("redo", |editor, ctx| editor.redo(ctx)),
];

#[test]
fn a_host_call_that_changes_the_text_or_the_cursor_ends_a_waiting_prefix() {
    // Regression: the call is no input, so the prefix outlived it: `d`, a
    // replace from a poll, and `w` deleted a word of the new text.
    for (name, call) in HOST_CALLS {
        for &(mode, prefix) in PREFIXES {
            // Return the state of the editor after `prefix`, the call, and
            // `w`.
            let run = |prefix: &str| {
                let config = EditorConfig::new().with_mode(EditMode::Vi);
                let mut editor = Editor::new("alpha beta gamma delta", config);
                // One edit to undo, and one to redo.
                keys::drive(&mut editor, "xxu");
                keys::drive(&mut editor, mode);
                keys::drive(&mut editor, prefix);
                keys::in_root(|ctx| {
                    call(&mut editor, ctx);
                    assert!(!editor.prefix_waits(ctx), "{name} after {mode}{prefix}");
                    Ok(())
                });
                keys::drive(&mut editor, "w");
                (editor.text(), editor.selection(), editor.vi_mode())
            };
            assert_eq!(run(prefix), run(""), "{name} after {mode}{prefix}");
        }
    }
}

#[test]
fn a_view_that_keeps_the_text_before_its_cursor_keeps_a_waiting_prefix() {
    // A reader publishes each part of a stream this way, and `gg` must work
    // while the text grows.
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut editor = Editor::new("one\ntwo", config.clone());
    keys::drive(&mut editor, "jg");
    let selection = editor.selection();
    editor.publish_view(Editor::prepare_view("one\ntwo\nthree", config, 20), true);
    editor.set_selection(selection);
    keys::drive(&mut editor, "g");
    assert_eq!(editor.cursor(), TextPosition::new(0, 0));
}

#[test]
fn a_script_of_the_host_sends_a_whole_command() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("alpha beta", config, 20, 2);
    harness
        .canopy
        .eval_script(
            r#"
canopy.keymap({
    path = "editor",
    phase = "before_widget",
    { key = "ctrl-s", description = "Delete a word", action = function()
        canopy.send_key("d")
        canopy.send_key("w")
    end },
    { key = "ctrl-t", description = "Half a command", action = function()
        canopy.send_key("d")
    end },
})
"#,
        )
        .unwrap();
    harness.key(key::Ctrl + 't').unwrap();
    harness.key('w').unwrap();
    assert_eq!(editor_text(&mut harness), "alpha beta");
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 6));
    harness.key('0').unwrap();
    harness.key(key::Ctrl + 's').unwrap();
    assert_eq!(editor_text(&mut harness), "beta");
}

#[test]
fn the_pointer_moves_while_a_prefix_waits() {
    // Regression: a move of the pointer over the editor dropped the prefix.
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("alpha beta", config, 20, 2);
    harness.key('d').unwrap();
    harness
        .mouse(mouse::MouseEvent {
            button: mouse::Button::None,
            ..mouse_event(mouse::Action::Moved, 3, 0)
        })
        .unwrap();
    harness.key('w').unwrap();
    assert_eq!(editor_text(&mut harness), "beta");
}

#[test]
fn the_pointer_moves_between_typed_characters() {
    // Regression: a move of the pointer over the editor split the undo step.
    let config = EditorConfig::new().with_mode(EditMode::Text);
    let mut harness = build_harness("", config, 20, 2);
    harness.key('a').unwrap();
    harness
        .mouse(mouse::MouseEvent {
            button: mouse::Button::None,
            ..mouse_event(mouse::Action::Moved, 3, 0)
        })
        .unwrap();
    harness.key('b').unwrap();
    assert_eq!(editor_text(&mut harness), "ab");
    with_editor(&mut harness, Editor::undo_edit);
    assert_eq!(editor_text(&mut harness), "");
}

#[test]
fn a_paste_or_a_wheel_step_ends_a_waiting_prefix() {
    let paste = Event::Paste("x".into());
    let wheel = Event::Mouse(mouse::MouseEvent {
        button: mouse::Button::None,
        ..mouse_event(mouse::Action::ScrollDown, 0, 0)
    });
    for event in [paste, wheel] {
        let config = EditorConfig::new().with_mode(EditMode::Vi);
        let mut harness = build_harness("alpha beta", config, 20, 2);
        harness.key('d').unwrap();
        harness
            .canopy
            .turn(TurnInput::Events(vec![event.clone()]))
            .unwrap();
        harness.key('w').unwrap();
        assert_eq!(editor_text(&mut harness), "alpha beta", "{event:?}");
    }
}

/// Paste `text`, as a terminal does.
fn paste(harness: &mut Harness, text: &str) {
    let paste = Event::Paste(text.into());
    harness
        .canopy
        .turn(TurnInput::Events(vec![paste]))
        .expect("a paste");
}

/// Return what the open prompt of the editor shows.
fn shown_prompt(harness: &mut Harness) -> Option<String> {
    with_editor(harness, |editor| editor.prompt.as_ref().map(prompt_text))
}

#[test]
fn a_prompt_takes_a_paste_as_one_line() {
    // Regression: the search and replace prompts read keys alone.
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("a one two b", config, 40, 2);
    harness.key('/').unwrap();
    paste(&mut harness, "one\r\ntwo\u{7}");
    assert_eq!(shown_prompt(&mut harness).as_deref(), Some("/one two"));
    harness.key(key::KeyCode::Enter).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 2));

    harness.key('R').unwrap();
    paste(&mut harness, "one two");
    harness.key(key::KeyCode::Enter).unwrap();
    paste(&mut harness, "y\nq");
    harness.key(key::KeyCode::Enter).unwrap();
    // The confirmation reads letters as answers, and a paste is none.
    paste(&mut harness, "a");
    assert_eq!(editor_text(&mut harness), "a one two b");
    harness.key('y').unwrap();
    assert_eq!(editor_text(&mut harness), "a y q b");
}

#[test]
fn a_paste_outside_insert_mode_changes_nothing_and_says_so() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    for (keys, mode) in [
        ("", ViMode::Normal),
        ("d", ViMode::Normal),
        ("v", ViMode::Visual(VisualMode::Character)),
        ("V", ViMode::Visual(VisualMode::Line)),
    ] {
        let mut harness = build_harness("alpha\nbeta", config.clone(), 20, 2);
        harness.type_text(keys).unwrap();
        paste(&mut harness, "dd\nix");
        assert_eq!(editor_text(&mut harness), "alpha\nbeta", "{keys:?}");
        assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 0));
        assert_eq!(
            with_editor(&mut harness, |editor| editor.vi_mode()),
            Some(mode)
        );
        let notices = harness.canopy.notices().iter();
        let notices: Vec<_> = notices.map(|notice| notice.message.as_str()).collect();
        assert_eq!(
            notices,
            ["Not pasted: a vi editor takes text in insert mode"]
        );
    }

    let mut harness = build_harness("", config, 20, 3);
    harness.key('i').unwrap();
    paste(&mut harness, "dd\nix");
    assert_eq!(editor_text(&mut harness), "dd\nix");
    assert!(harness.canopy.notices().is_empty());
}

#[test]
fn a_modified_enter_never_adds_a_line() {
    for mode in [EditMode::Text, EditMode::Vi] {
        let mut harness = build_harness("", EditorConfig::new().with_mode(mode), 10, 3);
        bind_to_host(&mut harness, "ctrl-enter");
        if mode == EditMode::Vi {
            harness.key('i').unwrap();
        }
        harness.type_text("a").unwrap();
        harness.key(key::Ctrl + key::KeyCode::Enter).unwrap();
        assert_eq!(editor_text(&mut harness), "a", "{mode:?}");
        assert_eq!(host_binding_hits(&mut harness), 1, "{mode:?}");
        harness.key(key::KeyCode::Enter).unwrap();
        assert_eq!(editor_text(&mut harness), "a\n", "{mode:?}");
    }
}

#[test]
fn insert_takes_text_only_while_the_editor_edits() {
    let mut text = build_harness("", EditorConfig::new(), 10, 3);
    text.canopy.eval_script("editor.insert('a\\nb')").unwrap();
    assert_eq!(editor_text(&mut text), "a\nb");

    let mut vi = build_harness("", EditorConfig::new().with_mode(EditMode::Vi), 10, 3);
    vi.canopy.eval_script("editor.insert('x')").unwrap();
    assert_eq!(editor_text(&mut vi), "", "normal mode takes no text");
    vi.key('i').unwrap();
    vi.canopy.eval_script("editor.insert('x')").unwrap();
    assert_eq!(editor_text(&mut vi), "x");
}

#[test]
fn set_vi_mode_moves_between_modes() {
    let mut text = build_harness("", EditorConfig::new(), 10, 2);
    with_editor(&mut text, |editor| {
        assert_eq!(editor.vi_mode(), None);
        editor.set_vi_mode(ViMode::Insert);
        assert_eq!(editor.vi_mode(), None, "a text editor has no vi mode");
    });

    let mut vi = build_harness("", EditorConfig::new().with_mode(EditMode::Vi), 10, 2);
    with_editor(&mut vi, |editor| {
        assert_eq!(editor.vi_mode(), Some(ViMode::Normal));
        editor.set_vi_mode(ViMode::Insert);
    });
    vi.type_text("hi").unwrap();
    with_editor(&mut vi, |editor| {
        assert_eq!(editor.vi_mode(), Some(ViMode::Insert));
        editor.set_vi_mode(ViMode::Normal);
        assert_eq!(editor.vi_mode(), Some(ViMode::Normal));
    });
    vi.key('.').unwrap();
    assert_eq!(
        editor_text(&mut vi),
        "hihi",
        "leaving insert mode records the insert"
    );
}

/// Return the role of the primary cursor after a render.
fn cursor_role(harness: &mut Harness) -> String {
    harness.render().unwrap();
    harness
        .canopy
        .snapshot()
        .expect("published frame")
        .cursors
        .first()
        .filter(|cursor| cursor.primary)
        .expect("cursor missing")
        .role
        .clone()
}

#[test]
fn the_cursor_names_the_editing_mode() {
    use canopy::render::cursor;

    let mut text = build_harness("ab", EditorConfig::new(), 10, 2);
    assert_eq!(cursor_role(&mut text), cursor::TEXT);

    let mut vi = build_harness("ab", EditorConfig::new().with_mode(EditMode::Vi), 10, 2);
    assert_eq!(cursor_role(&mut vi), cursor::VI_NORMAL);
    vi.key('i').unwrap();
    assert_eq!(cursor_role(&mut vi), cursor::VI_INSERT);
    vi.key(key::KeyCode::Esc).unwrap();
    vi.key('v').unwrap();
    assert_eq!(cursor_role(&mut vi), cursor::VI_VISUAL);
}

#[test]
fn vi_word_motions_cross_lines() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("one\ntwo", config, 10, 3);
    harness.keys(['g', 'g']).unwrap();
    harness.key('w').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(1, 0));
    harness.key('b').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 0));
}

#[test]
fn vi_search_sets_the_column_vertical_moves_keep() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("one target\nabcdefghij", config, 20, 3);
    harness.keys(['g', 'g']).unwrap();
    harness.key('/').unwrap();
    harness.type_text("target").unwrap();
    harness.key(key::KeyCode::Enter).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 4));
    harness.key('j').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(1, 4));
}

#[test]
fn vi_word_end_moves_past_current_word_end() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("one two\nthree", config, 10, 3);
    harness.keys(['g', 'g']).unwrap();
    harness.key('e').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 2));
    harness.key('e').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 6));
    harness.key('e').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(1, 4));
}

#[test]
fn vi_yank_put_linewise() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("one\ntwo", config, 10, 3);
    harness.keys(['g', 'g', 'y', 'y', 'p']).unwrap();
    assert_eq!(editor_text(&mut harness), "one\none\ntwo");
}

#[test]
fn preferred_column_survives_vertical_moves() {
    let config = EditorConfig::new().with_mode(EditMode::Text);
    let mut harness = build_harness("abcd\na\nabcd", config, 10, 3);
    harness
        .keys([
            key::KeyCode::Right,
            key::KeyCode::Right,
            key::KeyCode::Right,
        ])
        .unwrap();
    harness.key(key::KeyCode::Down).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(1, 1));
    harness.key(key::KeyCode::Down).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(2, 3));
}

#[test]
fn text_arrows_move_by_display_rows() {
    let config = EditorConfig::new().with_mode(EditMode::Text);
    let mut harness = build_harness("abcdefghijklmnopqrstuvwxy", config, 11, 3);
    harness.key(key::KeyCode::End).unwrap();
    harness.key(key::KeyCode::Up).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 15));
    harness.key(key::KeyCode::Up).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 5));
    harness
        .keys([key::KeyCode::Down, key::KeyCode::Down])
        .unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 25));
}

#[test]
fn row_moves_keep_their_column_and_their_row() {
    let config = EditorConfig::new().with_mode(EditMode::Text);
    let mut harness = build_harness("abcdefghijkl\nab\nabcdefghijkl", config, 11, 5);
    for _ in 0..7 {
        harness.key(key::KeyCode::Right).unwrap();
    }
    // The short rows clamp the cursor, and the next long row restores its
    // column.
    harness.key(key::KeyCode::Down).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 12));
    harness.key(key::KeyCode::Down).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(1, 2));
    harness.key(key::KeyCode::Down).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(2, 7));

    // The end of a full row shows at the start of the next row, so the
    // cursor stops on the last grapheme of the row instead.
    let config = EditorConfig::new().with_mode(EditMode::Text);
    let mut harness = build_harness("abcdefghijklmnopqrst", config, 11, 3);
    harness.key(key::KeyCode::End).unwrap();
    harness.key(key::KeyCode::Up).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 9));
    harness.key(key::KeyCode::Down).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 20));
}

#[test]
fn history_arrows_reach_the_bindings_at_the_edges_of_text() {
    let config = EditorConfig::new().with_history_arrows(true);
    let mut harness = build_harness("abcdefghijklmno\nxy", config, 11, 4);
    bind_to_host(&mut harness, "up");
    bind_to_host(&mut harness, "down");
    // The first line takes two rows, so Down moves twice before it leaves
    // the text.
    harness.key(key::KeyCode::Down).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 10));
    harness.key(key::KeyCode::Down).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(1, 0));
    assert_eq!(host_binding_hits(&mut harness), 0);
    harness.key(key::KeyCode::Down).unwrap();
    assert_eq!(host_binding_hits(&mut harness), 1);
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(1, 0));
    harness.keys([key::KeyCode::Up, key::KeyCode::Up]).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 0));
    assert_eq!(host_binding_hits(&mut harness), 1);
    harness.key(key::KeyCode::Up).unwrap();
    assert_eq!(host_binding_hits(&mut harness), 2);

    // Without history arrows, the editor keeps the arrows at the edges.
    let mut harness = build_harness("ab", EditorConfig::new(), 10, 2);
    bind_to_host(&mut harness, "up");
    harness.key(key::KeyCode::Up).unwrap();
    assert_eq!(host_binding_hits(&mut harness), 0);
}

#[test]
fn history_arrows_reach_the_bindings_in_vi_normal_mode_only() {
    let config = EditorConfig::new()
        .with_mode(EditMode::Vi)
        .with_history_arrows(true);
    let mut harness = build_harness("one\ntwo", config, 10, 3);
    bind_to_host(&mut harness, "up");
    bind_to_host(&mut harness, "down");
    // Normal mode gives the arrows to the history, and j and k move.
    harness.key(key::KeyCode::Down).unwrap();
    assert_eq!(host_binding_hits(&mut harness), 1);
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 0));
    harness.key('j').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(1, 0));
    harness.key(key::KeyCode::Up).unwrap();
    assert_eq!(host_binding_hits(&mut harness), 2);
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(1, 0));
    // Insert mode keeps the arrows, also at the edges of the text.
    harness.key('i').unwrap();
    harness.key(key::KeyCode::Up).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 0));
    harness.key(key::KeyCode::Up).unwrap();
    assert_eq!(host_binding_hits(&mut harness), 2);
}

#[test]
fn set_cursor_clamps_to_the_end_of_the_text() {
    let mut harness = build_harness("one\ntwo", EditorConfig::new(), 10, 3);
    harness
        .with_root_widget_context(|_root: &mut EditorHost, ctx| {
            ctx.with_slot::<EditorSlot, _>(ctx.node_id(), |editor, ctx| {
                editor.set_cursor(ctx, TextPosition::new(usize::MAX, usize::MAX));
                Ok(())
            })
        })
        .unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(1, 3));
    assert_eq!(
        with_editor(&mut harness, |editor| editor.cursor()),
        TextPosition::new(1, 3)
    );
}

#[test]
fn visual_line_delete_removes_lines() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("one\ntwo\nthree", config, 10, 3);
    harness.keys(['g', 'g', 'V', 'j', 'd']).unwrap();
    assert_eq!(editor_text(&mut harness), "three");
}

#[test]
fn vi_delete_line_continues_at_eof_with_scroll() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("one\ntwo\nthree\n", config, 6, 2);
    harness.key('G').unwrap();
    harness.key('k').unwrap();
    harness.keys(['d', 'd']).unwrap();
    assert_eq!(editor_text(&mut harness), "one\ntwo\n");
    harness.keys(['d', 'd']).unwrap();
    assert_eq!(editor_text(&mut harness), "one\ntwo");
    harness.keys(['d', 'd']).unwrap();
    assert_eq!(editor_text(&mut harness), "one");
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 0));
}

#[test]
fn search_replace_all() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("foo bar foo", config, 20, 2);
    harness.key('R').unwrap();
    harness.type_text("foo").unwrap();
    harness.key(key::KeyCode::Enter).unwrap();
    harness.type_text("baz").unwrap();
    harness.key(key::KeyCode::Enter).unwrap();
    harness.key('a').unwrap();
    assert_eq!(editor_text(&mut harness), "baz bar baz");
}

#[test]
fn a_backspace_in_a_prompt_deletes_a_whole_grapheme() {
    // Regression: it deleted the accent alone.
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("text", config, 20, 2);
    harness.keys(['/', 'a', 'e', '\u{301}']).unwrap();
    harness.key(key::KeyCode::Backspace).unwrap();
    with_editor(&mut harness, |editor| {
        let prompt = editor.prompt.as_ref().expect("a prompt");
        assert_eq!(prompt_text(prompt), "/a");
    });
}

#[test]
fn a_replace_with_no_match_asks_nothing() {
    // Regression: the prompt asked for an answer about no match.
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("foo bar", config, 20, 2);
    harness.key('R').unwrap();
    harness.type_text("missing").unwrap();
    harness.key(key::KeyCode::Enter).unwrap();
    harness.type_text("baz").unwrap();
    harness.key(key::KeyCode::Enter).unwrap();
    assert!(with_editor(&mut harness, |editor| editor.prompt.is_none()));
}

fn prepare_replace(harness: &mut Harness, query: &str, replacement: &str) {
    with_editor(harness, |editor| {
        editor.prompt = Some(PromptState::ReplaceConfirm {
            query: query.to_string(),
            replacement: replacement.to_string(),
            matches: find_matches(&editor.buffer, query),
            index: 0,
        });
    });
}

#[test]
fn replace_all_consumes_original_occurrences_once() {
    for (text, query, replacement, expected) in [
        ("a", "a", "aa", "aa"),
        ("aaaa", "aa", "a", "aa"),
        ("aaa", "a", "", ""),
        ("aa", "a", "a", "aa"),
        ("éééé", "éé", "é", "éé"),
        ("aa", "a", "x\ny", "x\nyx\ny"),
        ("abc", "missing", "x", "abc"),
        ("abc", "", "x", "abc"),
    ] {
        let config = EditorConfig::new().with_mode(EditMode::Vi);
        let mut harness = build_harness(text, config, 20, 4);
        prepare_replace(&mut harness, query, replacement);
        harness.key('a').unwrap();
        assert_eq!(editor_text(&mut harness), expected, "{text:?} / {query:?}");
        assert!(with_editor(&mut harness, |editor| editor.prompt.is_none()));
    }
}

#[test]
fn replace_all_is_one_undo_step() {
    // Regression: each replacement was a step of its own.
    let text = "foo bar foo\nfoo";
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness(text, config, 20, 2);
    prepare_replace(&mut harness, "foo", "q");
    harness.key('a').unwrap();
    assert_eq!(editor_text(&mut harness), "q bar q\nq");
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(1, 1));
    harness.key('u').unwrap();
    assert_eq!(editor_text(&mut harness), text);
}

#[test]
fn an_undo_of_one_replacement_selects_nothing() {
    // Regression: the undo selected the match in normal mode, and the next
    // typed character replaced it.
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("a foo", config, 20, 2);
    harness.keys("Rfoo".chars()).unwrap();
    harness.key(key::KeyCode::Enter).unwrap();
    harness.keys("bar".chars()).unwrap();
    harness.key(key::KeyCode::Enter).unwrap();
    harness.key('y').unwrap();
    assert_eq!(editor_text(&mut harness), "a bar");
    harness.key('u').unwrap();
    assert_eq!(editor_text(&mut harness), "a foo");
    let start = Selection::caret(TextPosition::new(0, 2));
    assert_eq!(editor_selection(&mut harness), start);
}

#[test]
fn replace_confirmation_preserves_skips_and_forward_order() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("a a a", config, 20, 2);
    prepare_replace(&mut harness, "a", "aa");
    harness.keys(['n', 'y']).unwrap();
    assert_eq!(editor_text(&mut harness), "a aa a");
    assert!(with_editor(&mut harness, |editor| editor.prompt.is_some()));
    harness.key('y').unwrap();
    assert_eq!(editor_text(&mut harness), "a aa aa");
    assert!(with_editor(&mut harness, |editor| editor.prompt.is_none()));

    with_editor(&mut harness, |editor| editor.set_text("a a a"));
    prepare_replace(&mut harness, "a", "");
    harness.keys(['n', 'a']).unwrap();
    assert_eq!(editor_text(&mut harness), "a  ");
    assert!(with_editor(&mut harness, |editor| editor.prompt.is_none()));
}

/// Return the current search match, its position, and its row in the view.
fn asked(harness: &mut Harness) -> (Option<TextRange>, usize, Option<u32>) {
    harness.render().unwrap();
    let top = editor_view_scroll(harness).y;
    with_editor(harness, |editor| {
        let current = editor.search.current_match();
        let line = current.map(|range| u32::try_from(range.start.line).expect("a short text"));
        let row = line.and_then(|line| line.checked_sub(top));
        (current, editor.search_position(), row)
    })
}

#[test]
fn a_replace_confirmation_shows_the_match_that_it_asks_about() {
    // Regression: the question named no match, and the view stayed where it
    // was.
    let mut lines: Vec<String> = (0..40).map(|line| format!("line {line}")).collect();
    for line in [5, 20, 30, 39] {
        lines[line].push_str(" foo");
    }
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness(&lines.join("\n"), config, 20, 6);
    let match_at = |line, column| {
        TextRange::new(
            TextPosition::new(line, column),
            TextPosition::new(line, column + 3),
        )
    };
    harness.key('R').unwrap();
    harness.type_text("foo").unwrap();
    harness.key(key::KeyCode::Enter).unwrap();
    harness.type_text("foofoo").unwrap();
    harness.key(key::KeyCode::Enter).unwrap();
    let (current, position, row) = asked(&mut harness);
    assert_eq!((current, position), (Some(match_at(5, 7)), 1));
    assert!(row.is_some_and(|row| row < 5), "above the prompt: {row:?}");

    // A skipped match stays a match.
    harness.key('n').unwrap();
    let (current, position, row) = asked(&mut harness);
    assert_eq!((current, position), (Some(match_at(20, 8)), 2));
    assert!(row.is_some_and(|row| row < 5), "above the prompt: {row:?}");

    // The replacement holds two matches, and the question goes to the next
    // one after it.
    harness.key('y').unwrap();
    let (current, position, row) = asked(&mut harness);
    assert_eq!((current, position), (Some(match_at(30, 8)), 4));
    assert!(row.is_some_and(|row| row < 5), "above the prompt: {row:?}");

    // The last line shows on the bottom row, so the question moves.
    harness.key('n').unwrap();
    let (current, _, row) = asked(&mut harness);
    assert_eq!((current, row), (Some(match_at(39, 8)), Some(5)));
    let rows = harness.tbuf().lines();
    assert!(rows[0].starts_with("Replace? (y/n/a/q)"), "{rows:?}");
    assert!(rows[5].starts_with("line 39 foo"), "{rows:?}");

    // The cursor stays on the match, as in Vim.
    harness.key('q').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(39, 8));
    assert!(with_editor(&mut harness, |editor| editor.prompt.is_none()));
}

#[test]
fn a_replace_confirmation_shows_a_match_that_overlaps_the_new_text() {
    // The search of the whole text finds `aa` at the start again, but the
    // question is about the text after the replacement.
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("aaaa", config, 20, 3);
    prepare_replace(&mut harness, "aa", "a");
    harness.key('y').unwrap();
    assert_eq!(asked(&mut harness).0, Some(first_line(1, 3)));
}

#[test]
fn a_replace_confirmation_leaves_chords_to_the_host() {
    // Regression: Ctrl-A replaced every match.
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("foo foo", config, 20, 2);
    prepare_replace(&mut harness, "foo", "bar");
    harness.key(key::Ctrl + 'a').unwrap();
    harness.key(key::Alt + 'y').unwrap();
    assert_eq!(editor_text(&mut harness), "foo foo");
    assert!(with_editor(&mut harness, |editor| editor.prompt.is_some()));
}

#[test]
fn replace_confirmation_preserves_read_only_contents_and_selection() {
    for response in ['y', 'a'] {
        let config = EditorConfig::new()
            .with_mode(EditMode::Vi)
            .with_interaction(Interaction::View);
        let mut harness = build_harness("aaa", config, 10, 2);
        prepare_replace(&mut harness, "a", "aa");
        let selection = editor_selection(&mut harness);
        harness.key(response).unwrap();
        assert_eq!(editor_text(&mut harness), "aaa");
        assert_eq!(editor_selection(&mut harness), selection);
        assert!(with_editor(&mut harness, |editor| editor.prompt.is_none()));
    }
}

#[test]
fn replacement_keeps_single_line_normalization() {
    let config = EditorConfig::new()
        .with_mode(EditMode::Vi)
        .with_multiline(false);
    let mut harness = build_harness("aa", config, 20, 1);
    prepare_replace(&mut harness, "a", "x\ny");
    harness.key('a').unwrap();
    assert_eq!(editor_text(&mut harness), "x yx y");
}

/// Open a replace confirmation of `foo` with `bar` on `text` after the keys
/// of `setup`, run `change`, and answer `y`: the change closed the
/// confirmation, so the answer leaves the text that the change made.
fn assert_change_closes_the_confirmation(
    text: &str,
    setup: &[char],
    change: impl FnOnce(&mut Harness),
) {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness(text, config, 20, 3);
    harness.keys(setup.iter().copied()).unwrap();
    prepare_replace(&mut harness, "foo", "bar");
    change(&mut harness);
    let changed = editor_text(&mut harness);
    harness.key('y').unwrap();
    assert_eq!(editor_text(&mut harness), changed);
    assert!(with_editor(&mut harness, |editor| editor.prompt.is_none()));
}

#[test]
fn a_change_of_the_text_closes_a_replace_confirmation() {
    // Regression: the confirmation kept the matches of the old text, and
    // `y` replaced a clamped range of the new one.
    assert_change_closes_the_confirmation("foo foo", &[], |harness| {
        with_editor(harness, |editor| editor.set_text("xy"));
    });
    assert_change_closes_the_confirmation("foo foo", &[], |harness| {
        let config = EditorConfig::new().with_mode(EditMode::Vi);
        let prepared = Editor::prepare_view("xy", config, 20);
        with_editor(harness, |editor| editor.publish_view(prepared, true));
    });
    assert_change_closes_the_confirmation("foo foo", &[], |harness| {
        replace_in(harness, first_line(0, 3), "q");
    });
    assert_change_closes_the_confirmation("foo foo", &['x'], |harness| {
        edit_in_one_turn(harness, |editor, ctx| editor.undo(ctx));
    });
    assert_change_closes_the_confirmation("foo foo", &['x', 'u'], |harness| {
        edit_in_one_turn(harness, |editor, ctx| editor.redo(ctx));
    });
}

#[test]
fn read_only_history_commands_preserve_text_selection_and_history() {
    for command_path in [false, true] {
        for redo in [false, true] {
            let config = EditorConfig::new().with_mode(EditMode::Vi);
            let mut harness = build_harness("abc", config, 10, 2);
            with_editor(&mut harness, |editor| {
                editor.buffer.insert_text("X");
                if redo {
                    assert!(editor.buffer.undo());
                }
                editor.set_config(editor.config().clone().with_interaction(Interaction::View));
            });
            let text = editor_text(&mut harness);
            let selection = editor_selection(&mut harness);
            for read_only in [true, false] {
                with_editor(&mut harness, |editor| {
                    editor.set_config(editor.config().clone().with_interaction(if read_only {
                        Interaction::View
                    } else {
                        Interaction::Edit
                    }));
                });
                if command_path {
                    harness
                        .canopy
                        .eval_script(if redo {
                            "editor.redo()"
                        } else {
                            "editor.undo()"
                        })
                        .unwrap();
                } else if redo {
                    harness.key(key::Ctrl + 'r').unwrap();
                } else {
                    harness.key('u').unwrap();
                }
                if read_only {
                    assert_eq!(editor_text(&mut harness), text);
                    assert_eq!(editor_selection(&mut harness), selection);
                } else {
                    assert_eq!(editor_text(&mut harness), if redo { "Xabc" } else { "abc" });
                    assert_eq!(
                        editor_cursor(&mut harness),
                        TextPosition::new(0, usize::from(redo))
                    );
                }
            }
        }
    }
}

#[test]
fn visual_change_enters_insert_and_undoes_as_one_edit() {
    // The selection holds the characters at both ends, and a change of
    // whole lines keeps one line for the new text.
    for (text, keys, expected) in [
        ("abc", vec!['v', 'l'], "Xc"),
        ("one\ntwo", vec!['V'], "X\ntwo"),
    ] {
        let config = EditorConfig::new().with_mode(EditMode::Vi);
        let mut harness = build_harness(text, config, 20, 3);
        harness.keys(keys).unwrap();
        harness.key('c').unwrap();
        assert_eq!(
            with_editor(&mut harness, |editor| editor.vi.mode()),
            ViMode::Insert
        );
        harness.type_text("X").unwrap();
        harness.key(key::KeyCode::Esc).unwrap();
        assert_eq!(editor_text(&mut harness), expected);
        assert_eq!(
            with_editor(&mut harness, |editor| editor.vi.mode()),
            ViMode::Normal
        );
        harness.key('u').unwrap();
        assert_eq!(editor_text(&mut harness), text);
    }
}

#[test]
fn open_below_enters_the_new_line() {
    for (text, expected) in [
        ("one\ntwo", "one\nX\ntwo"),
        ("one", "one\nX"),
        ("one\n", "one\nX\n"),
    ] {
        let config = EditorConfig::new().with_mode(EditMode::Vi);
        let mut harness = build_harness(text, config, 20, 4);
        harness.key('o').unwrap();
        assert_eq!(editor_cursor(&mut harness), TextPosition::new(1, 0));
        harness.type_text("X").unwrap();
        harness.key(key::KeyCode::Esc).unwrap();
        assert_eq!(editor_text(&mut harness), expected);
        harness.key('u').unwrap();
        assert_eq!(editor_text(&mut harness), text);
    }
}

#[test]
fn a_key_that_enters_insert_mode_reveals_the_caret() {
    // Regression: `o` on the last row left the caret below the view until
    // the first typed key.
    for key in ['i', 'a', 'I', 'A', 'o', 'O'] {
        let config = EditorConfig::new()
            .with_mode(EditMode::Vi)
            .with_wrap(WrapMode::None);
        let text = ["abcdefghijkl"; 10].join("\n");
        let mut harness = build_harness(&text, config, 5, 2);
        edit_in_one_turn(&mut harness, |editor, ctx| {
            editor.set_cursor(ctx, TextPosition::new(5, 6));
        });
        scroll_editor_to(&mut harness, 0, 0);
        harness.key(key).unwrap();
        harness.render().unwrap();
        let (scroll, point) = (
            editor_view_scroll(&mut harness),
            with_editor(&mut harness, |editor| editor.point_at(editor.cursor())),
        );
        assert!(
            (scroll.x..scroll.x + 5).contains(&point.x)
                && (scroll.y..scroll.y + 2).contains(&point.y),
            "{key}: the caret at {point:?} shows in the view at {scroll:?}"
        );
    }
}

#[test]
fn repeat_empty_open_below_enters_another_new_line() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("one\ntwo", config, 20, 5);
    harness.key('o').unwrap();
    harness.key(key::KeyCode::Esc).unwrap();
    harness.key('.').unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(2, 0));
    harness.type_text("X").unwrap();
    harness.key(key::KeyCode::Esc).unwrap();
    assert_eq!(editor_text(&mut harness), "one\n\nX\ntwo");
    harness.key('u').unwrap();
    assert_eq!(editor_text(&mut harness), "one\n\ntwo");
}

#[test]
fn linewise_put_preserves_line_boundaries_and_history() {
    for (text, yank, line, before, expected) in [
        ("one", "one", 0, false, "one\none"),
        ("one", "one", 0, true, "one\none"),
        ("one", "two\n", 0, false, "one\ntwo"),
        ("one\nthree", "two", 0, false, "one\ntwo\nthree"),
        ("one\nthree", "two\n", 1, true, "one\ntwo\nthree"),
        ("one\n", "two", 1, false, "one\n\ntwo"),
        ("one\n", "two\n", 1, false, "one\n\ntwo"),
        ("one\n", "two", 1, true, "one\ntwo\n"),
    ] {
        let config = EditorConfig::new().with_mode(EditMode::Vi);
        let mut harness = build_harness(text, config, 20, 5);
        with_editor(&mut harness, |editor| {
            editor.yank = yank.to_string();
            editor.yank_linewise = true;
            editor.buffer.set_cursor(TextPosition::new(line, 0));
        });
        let before_selection = editor_selection(&mut harness);
        harness.key(if before { 'P' } else { 'p' }).unwrap();
        assert_eq!(editor_text(&mut harness), expected);
        let after_selection = editor_selection(&mut harness);
        harness.key('u').unwrap();
        assert_eq!(editor_text(&mut harness), text);
        assert_eq!(editor_selection(&mut harness), before_selection);
        harness.key(key::Ctrl + 'r').unwrap();
        assert_eq!(editor_text(&mut harness), expected);
        assert_eq!(editor_selection(&mut harness), after_selection);
    }
}

#[test]
fn final_line_yank_put_keeps_a_separate_line() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("one", config, 10, 3);
    harness.keys(['y', 'y', 'p']).unwrap();
    assert_eq!(editor_text(&mut harness), "one\none");
}

#[test]
fn mouse_double_click_selects_word() {
    let config = EditorConfig::new().with_mode(EditMode::Text);
    let mut harness = build_harness("hello", config, 10, 1);
    harness
        .mouse(mouse_event(mouse::Action::Down, 1, 0))
        .unwrap();
    harness
        .mouse(mouse_event(mouse::Action::Down, 1, 0))
        .unwrap();
    let selection = editor_selection(&mut harness);
    assert_eq!(
        selection.range(),
        TextRange::new(TextPosition::new(0, 0), TextPosition::new(0, 5))
    );
}

#[test]
fn a_double_click_selects_the_word_with_its_combining_marks() {
    // Regression: the word ended at the first mark.
    let config = EditorConfig::new().with_mode(EditMode::Text);
    let mut harness = build_harness("a re\u{301}sume\u{301}, b", config, 20, 1);
    for _ in 0..2 {
        harness
            .mouse(mouse_event(mouse::Action::Down, 3, 0))
            .unwrap();
    }
    let selection = editor_selection(&mut harness);
    assert_eq!(selection.range(), first_line(2, 10));
}

#[test]
fn mouse_clicks_slower_than_the_threshold_stay_single() {
    let clock = Arc::new(ManualClock::new());
    let config = EditorConfig::new().with_mode(EditMode::Text);
    let mut harness = build_harness_on("hello", config, 10, 1, Some(Arc::clone(&clock)));
    harness
        .mouse(mouse_event(mouse::Action::Down, 1, 0))
        .unwrap();
    clock.advance(DEFAULT_THRESHOLD * 2).unwrap();
    harness
        .mouse(mouse_event(mouse::Action::Down, 1, 0))
        .unwrap();
    let selection = editor_selection(&mut harness);
    assert_eq!(
        selection.range(),
        TextRange::new(TextPosition::new(0, 1), TextPosition::new(0, 1)),
        "the driver clock dates the clicks"
    );
}

#[test]
fn mouse_click_moves_cursor() {
    let config = EditorConfig::new().with_mode(EditMode::Text);
    let mut harness = build_harness("hello", config, 10, 1);
    harness
        .mouse(mouse_event(mouse::Action::Down, 2, 0))
        .unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 2));
}

#[test]
fn nested_padding_scroll_and_captured_pointer_agree_on_wide_grapheme() {
    let config = EditorConfig::new().with_wrap(WrapMode::None);
    let text = ["ab界cdefghijklmnopqrstuvwxyz"; 10].join("\n");
    let mut harness = build_harness(&text, config, 18, 8);
    harness
        .with_root_widget_context(|_root: &mut EditorHost, ctx| {
            ctx.set_layout_override(ctx.node_id(), LayoutOverride::fill().padding(Edges::all(1)))?;
            ctx.with_slot::<EditorSlot, _>(ctx.node_id(), |_editor, ctx| {
                ctx.set_layout_override(
                    ctx.node_id(),
                    LayoutOverride::fill().padding(Edges::all(1)),
                )
            })
        })
        .unwrap();
    harness.render().unwrap();
    scroll_editor_to(&mut harness, 1, 2);
    harness.render().unwrap();
    assert_eq!(editor_view_scroll(&mut harness), Point { x: 1, y: 2 });
    assert_eq!(harness.buf().get(Point { x: 2, y: 2 }).unwrap().ch, 'b');
    assert_eq!(harness.buf().get(Point { x: 3, y: 2 }).unwrap().ch, '界');
    assert!(
        harness
            .buf()
            .get(Point { x: 4, y: 2 })
            .unwrap()
            .continuation
    );
    assert_eq!(harness.buf().get(Point { x: 5, y: 2 }).unwrap().ch, 'c');

    // Screen x=3 is content x=2, the first cell of the wide grapheme.
    harness
        .mouse(mouse_event(mouse::Action::Down, 3, 2))
        .unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(2, 2));
    harness
        .with_root_widget_context(|_root: &mut EditorHost, ctx| {
            ctx.with_slot::<EditorSlot, _>(ctx.node_id(), |_editor, ctx| ctx.capture_mouse())
        })
        .unwrap();
    // Captured input still uses viewport-local coordinates at the trailing
    // cell.
    harness
        .mouse(mouse_event(mouse::Action::Drag, 4, 2))
        .unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(2, 2));
    // A captured drag two cells left of the content keeps its signed offset,
    // so it reaches past the scrolled-out column to the start of the line.
    harness
        .mouse(mouse_event(mouse::Action::Drag, 0, 2))
        .unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(2, 0));
    harness.mouse(mouse_event(mouse::Action::Up, 0, 2)).unwrap();
    harness
        .with_root_widget_context(|_root: &mut EditorHost, ctx| {
            ctx.with_slot::<EditorSlot, _>(ctx.node_id(), |_editor, ctx| ctx.release_mouse())
        })
        .unwrap();
}

#[test]
fn padded_editor_mouse_uses_content_coordinates_with_gutter_and_scroll() {
    for (numbers, scroll_x, scroll_y) in [
        (LineNumbers::None, 0, 0),
        (LineNumbers::Absolute, 0, 2),
        (LineNumbers::None, 3, 2),
    ] {
        let config = EditorConfig::new()
            .with_wrap(WrapMode::None)
            .with_line_numbers(numbers);
        let text = ["abcdefghijklmnopqrstuvwxyz"; 10].join("\n");
        let mut harness = build_harness(&text, config, 18, 6);
        harness
            .with_root_widget_context(|_root: &mut EditorHost, ctx| {
                ctx.with_slot::<EditorSlot, _>(ctx.node_id(), |_editor, ctx| {
                    ctx.set_layout_override(
                        ctx.node_id(),
                        LayoutOverride::fill().padding(Edges::all(1)),
                    )
                })
            })
            .unwrap();
        harness.render().unwrap();
        scroll_editor_to(&mut harness, scroll_x, scroll_y);
        harness.render().unwrap();
        let gutter = with_editor(&mut harness, |editor| editor.gutter_width());
        let first_x = 1 + gutter;
        harness
            .mouse(mouse_event(mouse::Action::Down, first_x, 1))
            .unwrap();
        assert_eq!(
            editor_cursor(&mut harness),
            TextPosition::new(scroll_y as usize, scroll_x as usize)
        );
        harness
            .mouse(mouse_event(mouse::Action::Up, first_x, 1))
            .unwrap();
        harness
            .mouse(mouse_event(mouse::Action::Down, first_x + 3, 1))
            .unwrap();
        assert_eq!(
            editor_cursor(&mut harness),
            TextPosition::new(scroll_y as usize, scroll_x as usize + 3)
        );
        harness
            .mouse(mouse_event(mouse::Action::Drag, first_x + 5, 1))
            .unwrap();
        assert_eq!(
            editor_selection(&mut harness).range(),
            TextRange::new(
                TextPosition::new(scroll_y as usize, scroll_x as usize + 3),
                TextPosition::new(scroll_y as usize, scroll_x as usize + 5),
            )
        );
    }
}

#[test]
fn mouse_drag_extends_selection() {
    let config = EditorConfig::new().with_mode(EditMode::Text);
    let mut harness = build_harness("hello", config, 10, 1);
    harness
        .mouse(mouse_event(mouse::Action::Down, 1, 0))
        .unwrap();
    harness
        .mouse(mouse_event(mouse::Action::Drag, 4, 0))
        .unwrap();
    let selection = editor_selection(&mut harness);
    assert_eq!(
        selection.range(),
        TextRange::new(TextPosition::new(0, 1), TextPosition::new(0, 4))
    );
}

#[test]
fn set_text_ends_a_drag() {
    // Regression: the drag kept its anchor in the old text, and the next
    // drag event selected a clamped range of the new one.
    let mut harness = build_harness("hello world", EditorConfig::new(), 20, 1);
    harness
        .mouse(mouse_event(mouse::Action::Down, 1, 0))
        .unwrap();
    with_editor(&mut harness, |editor| editor.set_text("abcdefgh"));
    assert!(!with_editor(&mut harness, |editor| editor.selection_drag_active()));
    harness
        .mouse(mouse_event(mouse::Action::Drag, 4, 0))
        .unwrap();
    assert_eq!(
        editor_selection(&mut harness),
        Selection::caret(TextPosition::new(0, 0))
    );
}

#[test]
fn entering_visual_mode_ends_a_drag() {
    // Regression: a drag after `v` wrote the selection past the visual
    // mode's own ends.
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("hello world", config, 20, 1);
    harness
        .mouse(mouse_event(mouse::Action::Down, 1, 0))
        .unwrap();
    harness.key('v').unwrap();
    let selected = with_editor(&mut harness, |editor| editor.selection());
    harness
        .mouse(mouse_event(mouse::Action::Drag, 4, 0))
        .unwrap();
    assert_eq!(
        with_editor(&mut harness, |editor| editor.selection()),
        selected
    );
    assert_eq!(
        selected.range(),
        TextRange::new(TextPosition::new(0, 1), TextPosition::new(0, 2))
    );
}

#[test]
fn a_drag_from_another_widget_leaves_the_view_where_it_is() {
    // Regression: the drag scrolled the editor back to its cursor.
    let mut harness = build_harness(&numbered(20), EditorConfig::new(), 10, 3);
    scroll_editor_to(&mut harness, 0, 10);
    for action in [mouse::Action::Drag, mouse::Action::Up] {
        harness.mouse(mouse_event(action, 1, 1)).unwrap();
        harness.render().unwrap();
        assert_eq!(editor_view_scroll(&mut harness).y, 10, "{action:?}");
    }
}

#[test]
fn mouse_triple_click_selects_line() {
    let config = EditorConfig::new().with_mode(EditMode::Text);
    let mut harness = build_harness("hello", config, 10, 1);
    harness
        .mouse(mouse_event(mouse::Action::Down, 1, 0))
        .unwrap();
    harness
        .mouse(mouse_event(mouse::Action::Down, 1, 0))
        .unwrap();
    harness
        .mouse(mouse_event(mouse::Action::Down, 1, 0))
        .unwrap();
    let selection = editor_selection(&mut harness);
    assert_eq!(
        selection.range(),
        TextRange::new(TextPosition::new(0, 0), TextPosition::new(0, 5))
    );
}

#[test]
fn mouse_wheel_scrolls_editor() {
    let config = EditorConfig::new().with_wrap(WrapMode::None);
    let text = (0..20)
        .map(|idx| format!("line{idx}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut harness = build_harness(&text, config, 10, 3);
    let start = editor_view_scroll(&mut harness);

    harness
        .mouse(mouse::MouseEvent {
            offset: None,
            action: mouse::Action::ScrollDown,
            button: mouse::Button::None,
            modifiers: key::Empty,
            location: PointI32 { x: 1, y: 1 },
        })
        .unwrap();
    let after = editor_view_scroll(&mut harness);
    assert!(after.y > start.y);

    harness
        .mouse(mouse::MouseEvent {
            offset: None,
            action: mouse::Action::ScrollUp,
            button: mouse::Button::None,
            modifiers: key::Empty,
            location: PointI32 { x: 1, y: 1 },
        })
        .unwrap();
    let end = editor_view_scroll(&mut harness);
    assert_eq!(end.y, start.y);
}

#[test]
fn cursor_location_tracks_vertical_scroll() {
    let config = EditorConfig::new().with_wrap(WrapMode::None);
    let text = (0..12)
        .map(|idx| format!("line{idx}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut harness = build_harness(&text, config, 10, 4);
    for _ in 0..5 {
        harness.key(key::KeyCode::Down).unwrap();
    }
    harness.render().unwrap();

    let cursor = editor_cursor(&mut harness);
    let scroll = editor_view_scroll(&mut harness);
    assert!(scroll.y > 0);
    let location = editor_cursor_location(&mut harness);
    assert_eq!(location.y, (cursor.line as u32).saturating_sub(scroll.y));
    assert_eq!(location.x, (cursor.column as u32).saturating_sub(scroll.x));
}

#[test]
fn cursor_location_updates_after_manual_scroll() {
    let config = EditorConfig::new().with_wrap(WrapMode::None);
    let text = (0..10)
        .map(|idx| format!("row{idx}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut harness = build_harness(&text, config, 10, 4);
    for _ in 0..3 {
        harness.key(key::KeyCode::Down).unwrap();
    }
    let scroll_before = editor_view_scroll(&mut harness);
    assert_eq!(scroll_before.y, 0);

    scroll_editor_to(&mut harness, 0, 2);
    harness.render().unwrap();

    let cursor = editor_cursor(&mut harness);
    let scroll = editor_view_scroll(&mut harness);
    assert_eq!(scroll.y, 2);
    let location = editor_cursor_location(&mut harness);
    assert_eq!(location.y, (cursor.line as u32).saturating_sub(scroll.y));
    assert_eq!(location.x, (cursor.column as u32).saturating_sub(scroll.x));
}

#[test]
fn cursor_location_tracks_horizontal_scroll() {
    let config = EditorConfig::new().with_wrap(WrapMode::None);
    let text = "abcdefghijklmnopqrstuvwxyz";
    let mut harness = build_harness(text, config, 6, 1);
    for _ in 0..12 {
        harness.key(key::KeyCode::Right).unwrap();
    }
    harness.render().unwrap();

    let cursor = editor_cursor(&mut harness);
    let scroll = editor_view_scroll(&mut harness);
    assert!(scroll.x > 0);
    let location = editor_cursor_location(&mut harness);
    assert_eq!(location.x, (cursor.column as u32).saturating_sub(scroll.x));
    assert_eq!(location.y, (cursor.line as u32).saturating_sub(scroll.y));
}

#[test]
fn binding_precedence_blocks_text_entry() {
    let config = EditorConfig::new().with_mode(EditMode::Text);
    let mut harness = build_harness("", config, 10, 1);
    harness
        .canopy
        .eval_script(
            r#"
canopy.bind({
    key = "x",
    path = "editor",
    phase = "before_widget",
    description = "Cursor left",
    action = command.editor.move_cursor("left"),
})
"#,
        )
        .unwrap();
    harness.key('x').unwrap();
    assert_eq!(editor_text(&mut harness), "");
}

#[test]
fn highlight_spans_apply_styles() {
    let config = EditorConfig::new()
        .with_mode(EditMode::Text)
        .with_wrap(WrapMode::None);
    let mut harness = build_harness("hi", config, 5, 1);
    let style = Style {
        fg: Paint::solid(Color::Red),
        bg: Paint::solid(Color::Black),
        attrs: AttrSet::default(),
    };
    with_editor(&mut harness, |editor| {
        editor.buffer.set_cursor(TextPosition::new(0, 2));
        editor.set_highlighter(Some(Box::new(TestHighlighter {
            style: style.clone(),
        })));
    });
    harness.render().unwrap();
    let partial = PartialStyle::new().fg(Color::Red);
    assert!(harness.tbuf().contains_text_style("hi", &partial));
}

#[test]
fn fixed_highlight_effects_apply_once_to_foreground_and_ground() {
    let config = EditorConfig::new().with_wrap(WrapMode::None);
    let mut harness = build_harness("hi x", config, 5, 1);
    with_editor(&mut harness, |editor| {
        editor.buffer.set_cursor(TextPosition::new(0, 4));
        editor.set_highlighter(Some(Box::new(TestHighlighter {
            style: Style {
                fg: Paint::solid(Color::Red),
                bg: Paint::solid(Color::Black),
                attrs: AttrSet::default(),
            },
        })));
    });
    harness.render().unwrap();
    let plain = harness.buf().get(Point { x: 1, y: 0 }).unwrap().style;
    let plain_ground = harness.buf().get(Point { x: 3, y: 0 }).unwrap().style.bg;
    assert_eq!(plain.bg, plain_ground, "the span inherits the text ground");

    harness
        .with_root_widget_context(|_: &mut EditorHost, ctx| {
            ctx.set_effect(ctx.node_id(), "test.dim", Some(effects::brightness(0.5)))
        })
        .unwrap();
    harness.render().unwrap();
    let dimmed = harness.buf().get(Point { x: 1, y: 0 }).unwrap().style;
    let dimmed_ground = harness.buf().get(Point { x: 3, y: 0 }).unwrap().style.bg;
    assert_eq!(dimmed.fg, plain.fg.scale_brightness(0.5));
    assert_eq!(dimmed.bg, plain_ground.scale_brightness(0.5));
    assert_eq!(dimmed.bg, dimmed_ground);
}

/// Paints the first word of each line through the `syntax/keyword` path.
struct KeywordHighlighter;

impl Highlighter for KeywordHighlighter {
    fn highlight_line(&self, _line: usize, text: &str) -> Vec<HighlightSpan> {
        let end = text.find(' ').unwrap_or(text.len());
        vec![HighlightSpan::path(0..end, "syntax/keyword")]
    }
}

#[test]
fn a_span_with_a_path_takes_the_theme_where_it_paints() {
    let host = EditorHost::new("local x", EditorConfig::new().with_wrap(WrapMode::None));
    let mut harness = Harness::builder(host)
        .register::<EditorHost>()
        .configure(|setup| {
            setup.widget_styles(|palette, rules| {
                rules.fg("syntax/keyword", palette.red).apply();
            });
            Ok(())
        })
        .size(10, 1)
        .build()
        .expect("Failed to build harness");
    with_editor(&mut harness, |editor| {
        editor.set_highlighter(Some(Box::new(KeywordHighlighter)));
    });
    let colors = |harness: &mut Harness| {
        harness.render().expect("Failed to render");
        let snapshot = harness.canopy.snapshot().expect("frame");
        let cells = snapshot.buffer.cells();
        // The cursor covers the first cell.
        (cells[1].style.fg, cells[6].style.fg, cells[1].style.bg)
    };
    let dark = themes::default_dark();
    let (keyword, name, ground) = colors(&mut harness);
    assert_eq!(keyword, dark.red, "the path resolves in the theme");
    assert_eq!(name, dark.fg, "text outside the span keeps the text style");
    assert_eq!(ground, dark.bg, "the span keeps the editor ground");

    harness.canopy.set_theme(themes::dracula());
    let (keyword, _, _) = colors(&mut harness);
    assert_eq!(
        keyword,
        themes::dracula().red,
        "the span follows a theme switch"
    );
}

/// Run a search command on the harness editor and return its match count,
/// current position, and top display row.
fn run_search(
    harness: &mut Harness,
    operation: impl FnOnce(&mut Editor, &mut dyn Context) -> Result<()>,
) -> (usize, usize, u32) {
    let (matches, position) = harness
        .with_root_widget_context(|_root: &mut EditorHost, ctx| {
            ctx.with_slot::<EditorSlot, _>(ctx.node_id(), |editor, ctx| {
                operation(editor, ctx)?;
                Ok((editor.search_matches(), editor.search_position()))
            })
        })
        .expect("editor missing");
    // The reveal runs once layout settles.
    harness.render().expect("Failed to render");
    (matches, position, editor_view_scroll(harness).y)
}

/// Run an editor operation, then lay out and render the result.
fn edit_in_one_turn(harness: &mut Harness, operation: impl FnOnce(&mut Editor, &mut dyn Context)) {
    harness
        .with_root_widget_context(|_root: &mut EditorHost, ctx| {
            ctx.with_slot::<EditorSlot, _>(ctx.node_id(), |editor, ctx| {
                operation(editor, ctx);
                Ok(())
            })
        })
        .expect("editor missing");
    harness.render().expect("Failed to render");
}

/// Return `count` numbered lines.
fn numbered(count: usize) -> String {
    (0..count)
        .map(|line| format!("line {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn an_undo_or_redo_command_reveals_the_cursor() {
    // Regression: the commands changed text off screen, and `u` did not.
    for mode in [EditMode::Text, EditMode::Vi] {
        let config = EditorConfig::new().with_mode(mode);
        let mut harness = build_harness(&numbered(20), config, 10, 3);
        replace_in(&mut harness, first_line(0, 4), "row");
        for step in [Editor::undo, Editor::redo] {
            scroll_editor_to(&mut harness, 0, 10);
            edit_in_one_turn(&mut harness, step);
            assert_eq!(editor_view_scroll(&mut harness).y, 0, "{mode:?}");
        }
    }
}

#[test]
fn a_resize_in_the_same_turn_reveals_the_cursor_in_the_final_view() {
    let text = (0..20)
        .map(|idx| format!("line{idx}"))
        .collect::<Vec<_>>()
        .join("\n");
    let config = EditorConfig::new().with_wrap(WrapMode::None);
    let mut harness = build_harness(&text, config, 10, 8);
    harness
        .canopy
        .set_screen_size(Size::new(10, 3))
        .expect("resize");
    edit_in_one_turn(&mut harness, |editor, ctx| {
        for _ in 0..6 {
            editor.move_cursor(ctx, FocusDirection::Down);
        }
    });
    // Row 6 lies below the eight-row view the moves saw, and below the
    // three-row view that layout settles.
    assert_eq!(editor_view_scroll(&mut harness).y, 4);
    assert_eq!(editor_cursor_location(&mut harness), Point { x: 0, y: 2 });
}

#[test]
fn a_cursor_reveal_uses_the_final_soft_wrapping() {
    let text = "a".repeat(35);
    let config = EditorConfig::new().with_wrap(WrapMode::Soft);
    let mut harness = build_harness(&text, config, 20, 2);
    // Ten columns of text and the caret column.
    harness
        .canopy
        .set_screen_size(Size::new(11, 2))
        .expect("resize");
    edit_in_one_turn(&mut harness, |editor, ctx| {
        editor.buffer.set_cursor(TextPosition::new(0, 35));
        editor.ensure_cursor_visible(ctx);
    });
    // At ten columns the line takes four rows, and the cursor ends the last.
    assert_eq!(editor_view_scroll(&mut harness), Point { x: 0, y: 2 });
    assert_eq!(editor_cursor_location(&mut harness), Point { x: 5, y: 1 });
}

#[test]
fn a_cursor_reveal_counts_a_gutter_added_later_in_the_turn() {
    let config = EditorConfig::new().with_wrap(WrapMode::None);
    let mut harness = build_harness("one\n123456789\nthree", config.clone(), 10, 3);
    edit_in_one_turn(&mut harness, |editor, ctx| {
        editor.buffer.set_cursor(TextPosition::new(1, 9));
        editor.ensure_cursor_visible(ctx);
        editor.set_config(config.with_line_numbers(LineNumbers::Absolute));
    });
    // The two-column gutter pushes the caret to column 11.
    assert_eq!(editor_view_scroll(&mut harness), Point { x: 2, y: 0 });
    assert_eq!(editor_cursor_location(&mut harness), Point { x: 9, y: 1 });
}

#[test]
fn the_unwrapped_canvas_holds_the_caret_after_the_longest_line() {
    let config = EditorConfig::new().with_wrap(WrapMode::None);
    let mut harness = build_harness("abcdefghijkl", config, 10, 1);
    edit_in_one_turn(&mut harness, |editor, ctx| {
        editor.buffer.set_cursor(TextPosition::new(0, 12));
        editor.ensure_cursor_visible(ctx);
    });
    assert_eq!(editor_view_scroll(&mut harness), Point { x: 3, y: 0 });
    assert_eq!(editor_cursor_location(&mut harness), Point { x: 9, y: 0 });
}

#[test]
fn a_new_final_line_scrolls_into_view() {
    let config = EditorConfig::new().with_wrap(WrapMode::None);
    let mut harness = build_harness("one\ntwo\nthree", config, 10, 3);
    with_editor(&mut harness, |editor| {
        editor.buffer.set_cursor(TextPosition::new(2, 5));
    });
    harness.key(key::KeyCode::Enter).unwrap();
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(3, 0));
    assert_eq!(editor_view_scroll(&mut harness), Point { x: 0, y: 1 });
    assert_eq!(editor_cursor_location(&mut harness), Point { x: 0, y: 2 });
}

#[test]
fn search_command_uses_smart_case_and_scrolls_to_matches() {
    let text = (1..=40)
        .map(|n| match n {
            25 => "target in lower case".to_string(),
            n if n % 10 == 0 => format!("Target {n}"),
            n => format!("line {n}"),
        })
        .collect::<Vec<_>>()
        .join("\n");
    let config = EditorConfig::new()
        .with_interaction(Interaction::Display)
        .with_wrap(WrapMode::None);
    let mut harness = build_harness(&text, config, 24, 5);

    let (matches, position, top) = run_search(&mut harness, |editor, ctx| {
        editor.search(ctx, "target".into());
        Ok(())
    });
    assert_eq!(matches, 5, "a lowercase query ignores case");
    assert_eq!(position, 1);
    assert!(
        top > 0,
        "the view scrolls to the first match, got row {top}"
    );

    let (_, position, _) = run_search(&mut harness, |editor, ctx| editor.search_next(ctx, 2));
    assert_eq!(position, 3);
    let (_, position, top) = run_search(&mut harness, |editor, ctx| editor.search_next(ctx, -3));
    assert_eq!(position, 5, "moving back wraps to the last match");
    assert!(top >= 35, "the view follows the match, got row {top}");

    let (matches, position, _) = run_search(&mut harness, |editor, ctx| {
        editor.search(ctx, "Target".into());
        Ok(())
    });
    assert_eq!(matches, 4, "an uppercase letter makes the query match case");
    assert_eq!(
        position, 4,
        "the first match on screen or below becomes current"
    );

    let (matches, position, _) = run_search(&mut harness, |editor, ctx| editor.clear_search(ctx));
    assert_eq!((matches, position), (0, 0));
}

#[test]
fn a_search_step_counts_down_the_text_after_a_backward_search() {
    // Regression: a positive step went back after a `?` search.
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("a a a a", config, 20, 2);
    harness.keys(['?', 'a']).unwrap();
    harness.key(key::KeyCode::Enter).unwrap();
    let (_, position, _) = run_search(&mut harness, |_, _| Ok(()));
    assert_eq!(position, 4, "the search wraps to the last match");
    let (_, position, _) = run_search(&mut harness, |editor, ctx| editor.search_next(ctx, -1));
    assert_eq!(position, 3);
    let (_, position, _) = run_search(&mut harness, |editor, ctx| editor.search_next(ctx, 1));
    assert_eq!(position, 4);
}

#[test]
fn revealed_search_match_sits_near_the_middle_of_the_view() {
    let text = (1..=40)
        .map(|n| {
            if n == 25 {
                "target here".to_string()
            } else {
                format!("line {n}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let config = EditorConfig::new()
        .with_interaction(Interaction::Display)
        .with_wrap(WrapMode::None);
    let mut harness = build_harness(&text, config, 24, 8);

    let (matches, position, top) = run_search(&mut harness, |editor, ctx| {
        editor.search(ctx, "target".into());
        Ok(())
    });
    assert_eq!((matches, position), (1, 1));
    assert_eq!(top, 20, "row 24 sits in the middle of eight rows");

    let (matches, position, top) = run_search(&mut harness, |editor, ctx| {
        editor.set_search(ctx, SearchQuery::regex("^line 2$"), Keep::Nothing)
    });
    assert_eq!((matches, position), (1, 1));
    assert_eq!(top, 0, "matches near the start clamp to the top");

    let (matches, position, top) = run_search(&mut harness, |editor, ctx| {
        editor.set_search(ctx, SearchQuery::literal("line 40"), Keep::Nothing)
    });
    assert_eq!((matches, position), (1, 1));
    assert_eq!(top, 32, "matches near the end clamp to the edge");
}

#[test]
fn a_reloaded_text_keeps_the_view_and_the_current_match() {
    let text = (0..40)
        .map(|line| format!("line {line} target"))
        .collect::<Vec<_>>()
        .join("\n");
    let config = EditorConfig::new()
        .with_interaction(Interaction::Display)
        .with_wrap(WrapMode::None);
    let mut harness = build_harness(&text, config, 24, 8);
    let query = || SearchQuery::regex("target");
    let (_, position, top) = run_search(&mut harness, |editor, ctx| {
        editor.set_search(ctx, query(), Keep::Nothing)?;
        editor.search_next(ctx, 20)
    });
    assert_eq!(position, 21);
    // The reloaded text has one more line above the match.
    let reloaded = format!("new\n{text}");
    let (matches, position, after) = run_search(&mut harness, |editor, ctx| {
        editor.set_text(reloaded.clone());
        ctx.scroll(ScrollOp::To(Point::new(0, top)));
        editor.set_search(ctx, query(), Keep::Place)
    });
    assert_eq!((matches, position, after), (40, 20, top));
    // With none current, none is, and a step goes to the first match.
    let (_, position, _) = run_search(&mut harness, |editor, ctx| {
        editor.clear_search(ctx)?;
        editor.set_search(ctx, query(), Keep::Place)
    });
    assert_eq!(position, 0);
    let (_, position, _) = run_search(&mut harness, |editor, ctx| editor.search_next(ctx, 1));
    assert_eq!(position, 1);
}

#[test]
fn a_typed_edit_drops_the_matches_and_their_place() {
    let config = EditorConfig::new().with_wrap(WrapMode::None);
    let mut harness = build_harness("target\ntarget\ntarget", config, 24, 8);
    let search = |keep| {
        move |editor: &mut Editor, ctx: &mut dyn Context| {
            editor.set_search(ctx, SearchQuery::literal("target"), keep)
        }
    };
    run_search(&mut harness, search(Keep::Nothing));
    let (_, position, _) = run_search(&mut harness, |editor, ctx| editor.search_next(ctx, 1));
    assert_eq!(position, 2);
    let (matches, position, _) = run_search(&mut harness, |editor, ctx| {
        editor.replace_range(
            TextRange::new(TextPosition::new(0, 0), TextPosition::new(0, 0)),
            "x",
        );
        search(Keep::Place)(editor, ctx)
    });
    assert_eq!(
        (matches, position),
        (3, 0),
        "the edit dropped the current match"
    );
}

#[test]
fn an_edit_drops_the_matches_from_the_status_at_once() {
    let config = EditorConfig::new().with_wrap(WrapMode::None);
    let mut harness = build_harness("target\ntarget", config, 24, 8);
    run_search(&mut harness, |editor, ctx| {
        editor.set_search(ctx, SearchQuery::literal("target"), Keep::Nothing)?;
        let start = TextPosition::new(0, 0);
        editor.replace_range(TextRange::new(start, start), "x");
        // No frame has drawn the edit yet.
        assert_eq!(editor.search_status(), SearchStatus::default());
        Ok(())
    });
}

#[test]
fn a_search_of_the_editor_itself_ends_the_error_of_a_host_search() {
    let config = EditorConfig::new().with_wrap(WrapMode::None);
    let mut harness = build_harness("one two", config, 24, 8);
    run_search(&mut harness, |editor, ctx| {
        editor.set_search(ctx, SearchQuery::regex("("), Keep::Nothing)?;
        assert_eq!(
            editor.search_status().error.as_deref(),
            Some("unclosed group")
        );
        editor.search(ctx, "two".into());
        assert_eq!(editor.search_status().error, None);
        Ok(())
    });
}

#[test]
fn marks_paint_across_lines_under_the_selection() {
    let config = EditorConfig::new().with_wrap(WrapMode::None);
    let mut harness = build_harness("one two\nthree\nfour", config, 10, 3);
    with_editor(&mut harness, |editor| {
        editor.set_marks(vec![TextRange::new(
            TextPosition::new(0, 4),
            TextPosition::new(1, 2),
        )]);
    });
    harness.render().unwrap();
    let mark = harness.canopy.style().resolve(MARK_STYLE);
    let text = harness.canopy.style().resolve("editor/text");
    assert_ne!(
        mark.bg, text.bg,
        "the theme gives marks a ground of their own"
    );
    let ground =
        |harness: &Harness, x: u32, y: u32| harness.buf().get(Point { x, y }).unwrap().style.bg;
    let marked = mark.bg.solid_color().unwrap();
    // The mark runs from its start to the end of its first line, and from
    // the start of its last line to its end.
    assert_ne!(ground(&harness, 3, 0), marked);
    for (x, y) in [(4, 0), (6, 0), (0, 1), (1, 1)] {
        assert_eq!(ground(&harness, x, y), marked, "cell {x},{y}");
    }
    assert_ne!(ground(&harness, 2, 1), marked);
    assert_ne!(ground(&harness, 0, 2), marked);

    // The selection paints over a mark.
    with_editor(&mut harness, |editor| {
        editor.set_marks(vec![TextRange::new(
            TextPosition::new(0, 0),
            TextPosition::new(0, 7),
        )]);
        editor.buffer.set_selection(Selection::new(
            TextPosition::new(0, 1),
            TextPosition::new(0, 3),
        ));
    });
    harness.render().unwrap();
    let selected = harness.canopy.style().resolve("editor/selection");
    assert_eq!(ground(&harness, 1, 0), selected.bg.solid_color().unwrap());
    assert_eq!(ground(&harness, 5, 0), marked);
}

#[test]
fn marks_end_at_a_key_or_a_change_of_the_text() {
    let mut harness = build_harness("one two", EditorConfig::new(), 10, 1);
    let range = TextRange::new(TextPosition::new(0, 0), TextPosition::new(0, 3));
    with_editor(&mut harness, |editor| editor.set_marks(vec![range]));
    assert_eq!(
        with_editor(&mut harness, |editor| editor.marks().to_vec()),
        [range]
    );

    // A key the editor takes ends the marks, even one that changes nothing.
    harness.key('l').unwrap();
    assert!(with_editor(&mut harness, |editor| editor
        .marks()
        .is_empty()));

    // So does a change of the text that the marks address.
    with_editor(&mut harness, |editor| editor.set_marks(vec![range]));
    harness
        .with_root_widget_context(|_root: &mut EditorHost, ctx| {
            ctx.with_slot::<EditorSlot, _>(ctx.node_id(), |editor, ctx| {
                editor.replace(ctx, range, "ONE");
                Ok(())
            })
        })
        .unwrap();
    assert!(with_editor(&mut harness, |editor| editor
        .marks()
        .is_empty()));

    // New marks take the place of the old.
    let other = TextRange::new(TextPosition::new(0, 4), TextPosition::new(0, 7));
    with_editor(&mut harness, |editor| {
        editor.set_marks(vec![range]);
        editor.set_marks(vec![other]);
    });
    assert_eq!(
        with_editor(&mut harness, |editor| editor.marks().to_vec()),
        [other]
    );
}

#[test]
fn marks_outlive_a_key_that_the_editor_declines() {
    // Regression: a chord of the host, such as the one that saves, ended them.
    let range = TextRange::new(TextPosition::new(0, 0), TextPosition::new(0, 3));
    let vi = EditorConfig::new().with_mode(EditMode::Vi);
    for (config, mode, taken) in [
        (EditorConfig::new(), "", "<Right>"),
        (vi.clone(), "", "l"),
        (vi.clone(), "i", "<Right>"),
        (vi.clone(), "v", "l"),
        (vi, "/", "o"),
    ] {
        let case = format!("{:?} after {mode:?}", config.mode);
        let mut editor = Editor::new("one two", config);
        keys::drive(&mut editor, mode);
        editor.set_marks(vec![range]);
        keys::drive(&mut editor, "<C-s>");
        assert_eq!(editor.marks(), [range], "{case}");
        keys::drive(&mut editor, taken);
        assert!(editor.marks().is_empty(), "{case}");
    }
}

#[test]
fn search_current_other_matches_and_syntax_keep_separate_styles() {
    let config = EditorConfig::new().with_wrap(WrapMode::None);
    let mut harness = build_harness("hi a a", config, 10, 1);
    with_editor(&mut harness, |editor| {
        editor.set_highlighter(Some(Box::new(TestHighlighter {
            style: Style {
                fg: Paint::solid(Color::Red),
                bg: Paint::solid(Color::Black),
                attrs: AttrSet::default(),
            },
        })));
        editor
            .search
            .set_query(&editor.buffer, "a", SearchDirection::Forward);
        editor.buffer.set_cursor(TextPosition::new(0, 6));
    });
    harness.render().unwrap();
    let current = harness.canopy.style().resolve(view_search::CURRENT);
    let other = harness.canopy.style().resolve(view_search::MATCH);
    let selected = harness.canopy.style().resolve("editor/selection");
    let buffer = harness.buf();
    assert_eq!(
        buffer.get(Point { x: 0, y: 0 }).unwrap().style.fg,
        Color::Red
    );
    assert_eq!(
        buffer.get(Point { x: 1, y: 0 }).unwrap().style.fg,
        Color::Red
    );
    assert_eq!(
        buffer.get(Point { x: 3, y: 0 }).unwrap().style.bg,
        current.bg.solid_color().unwrap()
    );
    assert_eq!(
        buffer.get(Point { x: 5, y: 0 }).unwrap().style.bg,
        other.bg.solid_color().unwrap()
    );
    assert_ne!(current.bg, other.bg);

    with_editor(&mut harness, |editor| {
        editor.buffer.set_selection(Selection::new(
            TextPosition::new(0, 0),
            TextPosition::new(0, 6),
        ));
    });
    harness.render().unwrap();
    for x in [0, 1, 3, 5] {
        let style = harness.buf().get(Point { x, y: 0 }).unwrap().style;
        assert_eq!(style.fg, selected.fg.solid_color().unwrap());
        assert_eq!(style.bg, selected.bg.solid_color().unwrap());
    }
}

#[test]
fn scroll_marks_report_one_row_per_match_line() {
    let config = EditorConfig::new().with_wrap(WrapMode::None);
    let mut editor = Editor::new("aa aa\nbb", config);
    editor
        .search
        .set_query(&editor.buffer, "aa", SearchDirection::Forward);
    let content = Size::new(80, 24);
    // Both matches share line zero, so they collapse into one mark.
    assert_eq!(
        editor.scroll_marks(ScrollAxis::Vertical, content),
        [ScrollMark {
            start: 0,
            end: 1,
            style: view_search::MARK,
            glyph: ScrollbarGlyphs::THIN.track_vertical,
        }]
    );
    assert!(
        editor
            .scroll_marks(ScrollAxis::Horizontal, content)
            .is_empty()
    );
}

#[test]
fn scroll_marks_follow_soft_wrapped_rows_on_both_layout_paths() {
    let config = EditorConfig::new().with_wrap(WrapMode::Soft);
    // At width ten the 25-character first line wraps across rows 0-2, and
    // the second line sits on row 3.
    let mut editor = Editor::new("aaaaaaaaaaaaaaaaaaaaaaaaa\nbb", config);
    editor
        .search
        .set_query(&editor.buffer, "a", SearchDirection::Forward);
    let content = Size::new(10, 24);
    let fallback = editor.scroll_marks(ScrollAxis::Vertical, content);
    assert_eq!(
        fallback
            .iter()
            .map(|mark| (mark.start, mark.end))
            .collect::<Vec<_>>(),
        [(0, 1), (1, 2), (2, 3)]
    );
    // Syncing the cache the way a render would must not move the marks.
    let wrap = editor.wrap(content.w);
    editor.layout.sync(&mut editor.buffer, wrap);
    assert_eq!(editor.scroll_marks(ScrollAxis::Vertical, content), fallback);
    editor
        .search
        .set_query(&editor.buffer, "b", SearchDirection::Forward);
    assert_eq!(
        editor
            .scroll_marks(ScrollAxis::Vertical, content)
            .iter()
            .map(|mark| (mark.start, mark.end))
            .collect::<Vec<_>>(),
        [(3, 4)]
    );
}

#[test]
fn scroll_marks_of_one_long_line_take_one_pass() {
    // A minified file holds all of its text on one line.
    let text = "{\"a\":1,".repeat(9_000);
    let config = EditorConfig::new().with_wrap(WrapMode::Soft);
    let mut editor = Editor::new(&text, config);
    editor
        .search
        .set_query(&editor.buffer, "a", SearchDirection::Forward);
    assert_eq!(editor.search.match_count(), 9_000);
    let started = Instant::now();
    let marks = editor.scroll_marks(ScrollAxis::Vertical, Size::new(80, 24));
    // A pass for each match takes many seconds, and one pass milliseconds.
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(marks.len() > 700, "a mark on each row: {}", marks.len());
}

#[test]
fn scroll_marks_skip_matches_past_the_buffer() {
    let config = EditorConfig::new().with_wrap(WrapMode::None);
    let mut editor = Editor::new("aa", config);
    editor.search.set_matches(
        &editor.buffer,
        vec![
            TextRange::new(TextPosition::new(0, 0), TextPosition::new(0, 2)),
            TextRange::new(TextPosition::new(9, 0), TextPosition::new(9, 2)),
        ],
        Some(TextPosition::new(0, 0)),
    );
    let marks = editor.scroll_marks(ScrollAxis::Vertical, Size::new(80, 24));
    assert_eq!(marks.len(), 1);
    assert_eq!((marks[0].start, marks[0].end), (0, 1));
}

#[test]
fn highlight_spans_inherit_editor_background() {
    let config = EditorConfig::new().with_wrap(WrapMode::None);
    let mut harness = build_harness("hi\nok", config, 4, 2);
    let highlight_style = Style {
        fg: Paint::solid(Color::Green),
        bg: Paint::solid(Color::Red),
        attrs: AttrSet::default(),
    };
    with_editor(&mut harness, |editor| {
        editor.set_highlighter(Some(Box::new(TestHighlighter {
            style: highlight_style,
        })));
    });
    harness.key(key::KeyCode::Down).unwrap();

    let base_bg = harness
        .canopy
        .style()
        .resolve("editor/text")
        .bg
        .solid_color()
        .expect("editor text background is solid");
    let buf = harness.buf();
    let first = buf.get(Point { x: 0, y: 0 }).expect("cell missing");
    let second = buf.get(Point { x: 1, y: 0 }).expect("cell missing");
    assert_eq!(first.style.bg, base_bg);
    assert_eq!(second.style.bg, base_bg);
}

#[test]
fn highlight_spans_cached_by_revision() {
    let config = EditorConfig::new()
        .with_mode(EditMode::Text)
        .with_wrap(WrapMode::None);
    let mut harness = build_harness("hi", config, 5, 1);
    let counter = Arc::new(AtomicUsize::new(0));
    let highlighter = CountingHighlighter {
        count: counter.clone(),
    };
    with_editor(&mut harness, |editor| {
        editor.set_highlighter(Some(Box::new(highlighter)));
    });
    harness.render().unwrap();
    let first = counter.load(Ordering::SeqCst);
    assert!(first > 0);
    harness.render().unwrap();
    let second = counter.load(Ordering::SeqCst);
    assert_eq!(first, second);
}

#[test]
fn highlight_preparation_batches_updates_until_render() {
    let config = EditorConfig::new().with_mode(EditMode::Text);
    let mut harness = build_harness("original", config, 20, 2);
    let prepared = Rc::new(RefCell::new(Vec::new()));
    with_editor(&mut harness, |editor| {
        editor.set_highlighter(Some(Box::new(RecordingHighlighter {
            prepared: prepared.clone(),
        })));
        editor.set_text("intermediate");
        editor.set_text("final");
    });
    assert!(prepared.borrow().is_empty());
    harness.render().unwrap();
    assert_eq!(*prepared.borrow(), ["final"]);
    harness.render().unwrap();
    assert_eq!(*prepared.borrow(), ["final"]);

    harness.key('!').unwrap();
    assert_eq!(*prepared.borrow(), ["final", "!final"]);
    // New text raises the revision, so the next render prepares again.
    with_editor(&mut harness, |editor| editor.set_text("replacement"));
    assert_eq!(prepared.borrow().len(), 2);
    harness.render().unwrap();
    assert_eq!(*prepared.borrow(), ["final", "!final", "replacement"]);
    harness.render().unwrap();
    assert_eq!(prepared.borrow().len(), 3);
}

#[test]
fn replacing_highlighter_prepares_unchanged_buffer() {
    let mut harness = build_harness("unchanged", EditorConfig::new(), 20, 2);
    let first = Rc::new(RefCell::new(Vec::new()));
    let second = Rc::new(RefCell::new(Vec::new()));
    for prepared in [&first, &second] {
        with_editor(&mut harness, |editor| {
            editor.set_highlighter(Some(Box::new(RecordingHighlighter {
                prepared: prepared.clone(),
            })));
        });
        assert!(prepared.borrow().is_empty());
        harness.render().unwrap();
        assert_eq!(*prepared.borrow(), ["unchanged"]);
    }
    with_editor(&mut harness, |editor| {
        editor.set_highlighter(None);
        editor.set_text("plain");
    });
    harness.render().unwrap();
    assert_eq!(*first.borrow(), ["unchanged"]);
    assert_eq!(*second.borrow(), ["unchanged"]);
}

/// Record preparation and verify that line callbacks see the current source.
struct RecordingHighlighter {
    prepared: Rc<RefCell<Vec<String>>>,
}

impl Highlighter for RecordingHighlighter {
    fn prepare(&self, text: &str) {
        self.prepared.borrow_mut().push(text.to_owned());
    }

    fn highlight_line(&self, line: usize, text: &str) -> Vec<HighlightSpan> {
        let prepared = self.prepared.borrow();
        let source = prepared
            .last()
            .expect("prepare must precede line callbacks");
        assert_eq!(source.lines().nth(line), Some(text));
        Vec::new()
    }
}

#[test]
fn root_binding_does_not_override_text_entry() {
    let config = EditorConfig::new().with_mode(EditMode::Text);
    let mut harness = build_harness("", config, 6, 1);
    harness
        .canopy
        .eval_script(
            r#"
canopy.bind({
    key = "q",
    path = "editor_host",
    phase = "after_widget",
    description = "Record binding",
    action = command.editor_host.record_binding(),
})
"#,
        )
        .unwrap();
    harness.key('q').unwrap();
    assert_eq!(editor_text(&mut harness), "q");
    assert_eq!(host_binding_hits(&mut harness), 0);
}

#[test]
fn read_only_editor_leaves_edit_keys_to_bindings() {
    // `a` enters insert and `d` starts a delete in a writable vi buffer.
    for mode in [EditMode::Text, EditMode::Vi] {
        let config = EditorConfig::new()
            .with_mode(mode)
            .with_interaction(Interaction::View);
        let mut harness = build_harness("text", config, 6, 1);
        harness
            .canopy
            .eval_script(
                r#"
canopy.keymap({
    path = "editor_host",
    phase = "after_widget",
    { key = { "a", "d" }, description = "Record binding", action = command.editor_host.record_binding() },
})
"#,
            )
            .unwrap();
        harness.key('a').unwrap();
        harness.key('d').unwrap();
        assert_eq!(editor_text(&mut harness), "text");
        assert_eq!(host_binding_hits(&mut harness), 2, "{mode:?}");
    }
}

#[test]
fn a_read_only_editor_declines_edits_in_insert_mode() {
    // Regression: a host that locked an editor in insert mode, to write to it,
    // lost its marks to the next key, which did nothing else.
    let edits: [key::Key; 4] = [
        'x'.into(),
        key::KeyCode::Enter.into(),
        key::KeyCode::Backspace.into(),
        key::KeyCode::Delete.into(),
    ];
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("text", config.clone(), 6, 1);
    harness.key('i').unwrap();
    edit_in_one_turn(&mut harness, |editor, ctx| {
        editor.set_config(config.clone().with_interaction(Interaction::View));
        editor.set_marks(vec![first_line(0, 4)]);
        for key in edits {
            assert!(!editor.accepts_key(key, ctx), "{key:?}");
        }
        assert!(editor.accepts_key(key::KeyCode::Left.into(), ctx));
        assert!(editor.accepts_key(key::KeyCode::Esc.into(), ctx));
        let paste = Event::Paste("x".into());
        assert_eq!(editor.on_event(&paste, ctx).unwrap(), EventOutcome::Ignore);
    });
    for key in edits {
        harness.key(key).unwrap();
    }
    with_editor(&mut harness, |editor| {
        assert_eq!(editor.marks(), [first_line(0, 4)]);
        editor.set_config(config);
    });
    harness.key('x').unwrap();
    assert_eq!(editor_text(&mut harness), "xtext", "insert mode stays");
}

#[derive(Clone)]
struct TestHighlighter {
    style: Style,
}

impl Highlighter for TestHighlighter {
    fn highlight_line(&self, line: usize, text: &str) -> Vec<HighlightSpan> {
        if line == 0 && text.len() >= 2 {
            vec![HighlightSpan::fixed(0..2, self.style.clone())]
        } else {
            Vec::new()
        }
    }
}

#[derive(Clone)]
struct CountingHighlighter {
    count: Arc<AtomicUsize>,
}

impl Highlighter for CountingHighlighter {
    fn highlight_line(&self, _line: usize, _text: &str) -> Vec<HighlightSpan> {
        self.count.fetch_add(1, Ordering::SeqCst);
        Vec::new()
    }
}

#[test]
fn natural_width_is_the_widest_unwrapped_line_its_gutter_and_caret_column() {
    let text = "ab\n\tcd\nwrapping ignored here";
    let display = EditorConfig::new()
        .with_tab_stop(4)
        .with_interaction(Interaction::Display);
    let plain = Editor::new(text, display.clone());
    assert_eq!(
        plain.natural_width(),
        21,
        "the widest line sets the width, however the editor wraps"
    );
    let tabbed = Editor::new("ab\n\tcd", display.clone());
    assert_eq!(tabbed.natural_width(), 6, "a tab expands to its stop");
    let numbered = Editor::new("ab\n\tcd", display.with_line_numbers(LineNumbers::Absolute));
    assert_eq!(numbered.natural_width(), 8, "the gutter adds its own width");
    let editable = Editor::new("ab\n\tcd", EditorConfig::new().with_tab_stop(4));
    assert_eq!(
        editable.natural_width(),
        7,
        "an editor that accepts focus keeps a column for the caret"
    );
}

#[test]
fn prepared_view_append_preserves_selection_focus_and_paused_scroll() {
    let config = EditorConfig::new()
        .with_interaction(Interaction::View)
        .with_wrap(WrapMode::None);
    let text = "zero\r\none\r\ntwo\r\nthree\r\nfour\r\n";
    let mut harness = build_harness(text, config.clone(), 12, 2);
    let selection = Selection::new(TextPosition::new(1, 1), TextPosition::new(2, 2));
    with_editor(&mut harness, |editor| editor.set_selection(selection));
    scroll_editor_to(&mut harness, 0, 2);
    let focus = harness.canopy.with_root_view(|view| view.focused_node());
    let prepared = Editor::prepare_view(format!("{text}five\r\n"), config, 12);
    with_editor(&mut harness, |editor| editor.publish_view(prepared, true));
    harness.render().unwrap();
    assert_eq!(editor_selection(&mut harness), selection);
    assert_eq!(editor_view_scroll(&mut harness), Point::new(0, 2));
    assert_eq!(
        harness.canopy.with_root_view(|view| view.focused_node()),
        focus
    );
    assert_eq!(
        with_editor(&mut harness, |editor| editor
            .buffer
            .range_text(selection.range())),
        "ne\r\ntw"
    );
}

#[test]
fn prepared_view_keeps_its_wrap_geometry_until_next_publication() {
    let config = EditorConfig::new().with_interaction(Interaction::View);
    let prepared = Editor::prepare_view("one two three four", config.clone(), 6);
    let mut editor = Editor::new("", config);
    editor.publish_view(prepared, false);
    let before = editor.layout.total_lines();
    editor.update_layout(Rect::new(0, 0, 50, 10));
    assert_eq!(editor.layout.total_lines(), before);
    assert_eq!(editor.wrap(50).width, 5);
}

#[test]
fn search_context_keeps_the_match_visible_in_a_single_row_view() {
    let text = format!("{}needle", "filler\n".repeat(30));
    let mut harness = build_harness(
        &text,
        EditorConfig::new().with_interaction(Interaction::View),
        12,
        1,
    );
    harness
        .with_root_widget_context(|_: &mut EditorHost, ctx| {
            ctx.with_slot::<EditorSlot, _>(ctx.node_id(), |editor, ctx| {
                editor.search(ctx, "needle".into());
                Ok(())
            })
        })
        .unwrap();
    harness.render().unwrap();
    assert_eq!(editor_view_scroll(&mut harness).y, 30);
}

/// Replace `range` with `text` through the mounted editor.
fn replace_in(harness: &mut Harness, range: TextRange, text: &str) {
    harness
        .with_root_widget_context(|_root: &mut EditorHost, ctx| {
            ctx.with_slot::<EditorSlot, _>(ctx.node_id(), |editor, ctx| {
                editor.replace(ctx, range, text);
                Ok(())
            })
        })
        .expect("editor missing");
}

/// Return the range from column `start` to column `end` of the first line.
fn first_line(start: usize, end: usize) -> TextRange {
    TextRange::new(TextPosition::new(0, start), TextPosition::new(0, end))
}

#[test]
fn replace_is_one_undo_step_in_vi_normal_mode() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("one two three", config, 40, 5);

    replace_in(&mut harness, first_line(4, 7), "many words");

    assert_eq!(editor_text(&mut harness), "one many words three");
    assert_eq!(editor_cursor(&mut harness), TextPosition::new(0, 14));
    assert_eq!(
        with_editor(&mut harness, |editor| editor.vi_mode()),
        Some(ViMode::Normal)
    );
    harness.key('u').expect("undo");
    assert_eq!(editor_text(&mut harness), "one two three");
}

#[test]
fn replace_stands_apart_from_an_open_insert() {
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("end", config, 40, 5);
    harness.key('i').expect("insert");
    harness.type_text("typed ").expect("type");

    replace_in(&mut harness, first_line(0, 0), "said ");
    assert_eq!(
        with_editor(&mut harness, |editor| editor.vi_mode()),
        Some(ViMode::Insert)
    );
    harness.type_text("more ").expect("type");
    harness.key(key::KeyCode::Esc).expect("normal");

    assert_eq!(editor_text(&mut harness), "said more typed end");
    // The typing after the replace, the replace, and the typing before it are
    // three steps.
    harness.key('u').expect("undo");
    assert_eq!(editor_text(&mut harness), "said typed end");
    harness.key('u').expect("undo");
    assert_eq!(editor_text(&mut harness), "typed end");
    harness.key('u').expect("undo");
    assert_eq!(editor_text(&mut harness), "end");
}

#[test]
fn replace_stands_apart_from_later_typing_in_text_mode() {
    let config = EditorConfig::new().with_mode(EditMode::Text);
    let mut harness = build_harness("end", config, 40, 5);

    replace_in(&mut harness, first_line(0, 0), "said ");
    harness.type_text("more ").expect("type");
    assert_eq!(editor_text(&mut harness), "said more end");

    with_editor(&mut harness, |editor| {
        editor.end_entry();
        editor.undo_edit()
    });
    assert_eq!(editor_text(&mut harness), "said end");
    with_editor(&mut harness, Editor::undo_edit);
    assert_eq!(editor_text(&mut harness), "end");
}

#[test]
fn replace_leaves_a_read_only_editor_alone() {
    let config = EditorConfig::new()
        .with_mode(EditMode::Text)
        .with_interaction(Interaction::View);
    let mut harness = build_harness("kept", config, 40, 5);

    replace_in(&mut harness, first_line(0, 4), "gone");

    assert_eq!(editor_text(&mut harness), "kept");
}

#[test]
fn replace_keeps_one_line_in_a_single_line_editor() {
    let config = EditorConfig::new().with_multiline(false);
    let mut harness = build_harness("x", config, 40, 5);

    replace_in(&mut harness, first_line(0, 1), "one\ntwo");

    assert!(!editor_text(&mut harness).contains('\n'));
}

#[test]
fn a_frame_names_an_editor_and_leaves_out_its_text() -> Result<()> {
    for interaction in [Interaction::Edit, Interaction::View] {
        let config = EditorConfig::new().with_interaction(interaction);
        let editor = Editor::new("private text", config).with_label("Body");
        let mut harness = Harness::builder(editor).size(20, 4).build()?;
        assert_eq!(
            published(&mut harness, "editor")?,
            WidgetSemantics {
                role: Some("editor".into()),
                label: Some("Body".into()),
                ..WidgetSemantics::default()
            }
        );
        assert!(harness.tbuf().contains_text("private text"));
    }
    Ok(())
}
