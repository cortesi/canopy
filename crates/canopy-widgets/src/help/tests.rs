use std::mem;

use canopy::{
    CanopyBuilder, Context, NodeId, Widget, buf,
    commands::{CommandArgs, CommandAvailability, CommandCall, CommandId, CommandStatus},
    error::Result,
    geom::{Point, PointI32, Size},
    input::{
        AvailableBinding, BindingActionKind, BindingCommand, BindingId, BindingPhase,
        BindingSnapshot, BindingTier, key, mouse,
    },
    layout::{FrameMode, Layout, ScrollOp},
    path::Path,
    style::themes,
    testing::harness::Harness,
    text,
};

use super::{binding_list::BindingList, index::HelpTree};
use crate::Frame;

fn binding(
    id: u64,
    key: impl Into<key::Key>,
    description: &str,
    phase: BindingPhase,
) -> AvailableBinding<key::Key> {
    AvailableBinding {
        show_in_help: true,
        id: BindingId::from_u64(id),
        input: key.into(),
        description: description.to_string(),
        tier: BindingTier::Default,
        path_filter: String::new(),
        route_path: Path::from("/root/editor"),
        action: BindingActionKind::Script,
        intent: None,
        menu: None,
        phase,
        command: None,
        source: Some("test".to_string()),
    }
}

fn snapshot(focus: NodeId, bindings: Vec<AvailableBinding<key::Key>>) -> BindingSnapshot {
    BindingSnapshot {
        focus,
        focus_path: Path::from("/root/editor"),
        active_modes: vec!["insert".to_string()],
        menu: None,
        framework_group: None,
        bindings,
        mouse_bindings: Vec::new(),
    }
}

/// Build one effective mouse binding record.
fn mouse_binding(id: u64, spec: &str, description: &str) -> AvailableBinding<mouse::Mouse> {
    AvailableBinding {
        show_in_help: true,
        id: BindingId::from_u64(id),
        input: mouse::Mouse::parse_spec(spec).expect("valid mouse spec"),
        description: description.to_string(),
        tier: BindingTier::Default,
        path_filter: String::new(),
        route_path: Path::from("/root/editor"),
        action: BindingActionKind::Script,
        intent: None,
        menu: None,
        phase: BindingPhase::AfterWidget,
        command: None,
        source: Some("test".to_string()),
    }
}

/// Build a list holding both kinds of effective binding.
fn list_with_mice(
    bindings: Vec<AvailableBinding<key::Key>>,
    mice: Vec<AvailableBinding<mouse::Mouse>>,
) -> BindingList {
    let mut list = BindingList::new();
    let focus = CanopyBuilder::new()
        .build()
        .expect("an empty application builds")
        .root_id();
    let mut captured = snapshot(focus, bindings);
    captured.mouse_bindings = mice;
    list.set_tree(HelpTree::flat(captured));
    list
}

fn list_with(bindings: Vec<AvailableBinding<key::Key>>) -> BindingList {
    let mut list = BindingList::new();
    let focus = CanopyBuilder::new()
        .build()
        .expect("an empty application builds")
        .root_id();
    list.set_tree(HelpTree::flat(snapshot(focus, bindings)));
    list
}

fn harness_with(
    width: u32,
    height: u32,
    bindings: Vec<AvailableBinding<key::Key>>,
) -> Result<Harness> {
    let mut harness = Harness::builder(BindingList::new())
        .size(width, height)
        .build()?;
    let focus = harness.root;
    harness.with_root_widget::<BindingList, _>(|list| {
        list.set_tree(HelpTree::flat(snapshot(focus, bindings)));
    });
    harness.render()?;
    Ok(harness)
}

#[test]
fn wide_keys_align_descriptions_by_display_columns() {
    let list = list_with(vec![
        binding(1, 'a', "ASCII", BindingPhase::BeforeWidget),
        binding(2, '界', "Wide", BindingPhase::BeforeWidget),
        binding(3, key::Ctrl + 'a', "Modified", BindingPhase::BeforeWidget),
    ]);
    let lines = list.display_lines(60);
    let widths = lines
        .iter()
        .filter_map(|line| line.key.as_deref())
        .map(text::width)
        .collect::<Vec<_>>();
    assert_eq!(widths, [6, 6, 6]);
}

#[test]
fn hidden_keys_and_mouse_inputs_are_omitted_before_grouping() {
    let mut hidden = binding(1, 'x', "Activate", BindingPhase::AfterWidget);
    hidden.show_in_help = false;
    let mut hidden_mouse = mouse_binding(3, "LeftDown", "Activate");
    hidden_mouse.show_in_help = false;
    let list = list_with_mice(
        vec![
            hidden,
            binding(2, 'y', "Activate", BindingPhase::AfterWidget),
        ],
        vec![hidden_mouse],
    );
    let lines = list.display_lines(60);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].key.as_deref().map(str::trim), Some("y"));
    assert_eq!(lines[0].text, "Activate");
    assert_eq!(
        super::binding_list::key_rows_of(&list.snapshot().unwrap().bindings).len(),
        1,
        "the help of a menu applies the same visibility option"
    );
}

#[test]
fn mouse_rows_follow_the_keys_and_share_an_action_with_them() {
    let list = list_with_mice(
        vec![
            binding(1, 'a', "Activate", BindingPhase::AfterWidget),
            binding(2, 'z', "Something else", BindingPhase::AfterWidget),
        ],
        vec![
            mouse_binding(3, "ScrollUp", "Scroll up"),
            mouse_binding(4, "LeftDown", "Activate"),
        ],
    );
    let lines = list.display_lines(60);
    let rows = lines
        .iter()
        .map(|line| {
            (
                line.key.as_deref().map(str::trim).unwrap_or_default(),
                line.text.trim(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            ("a, LeftDown", "Activate"),
            ("z", "Something else"),
            ("ScrollUp", "Scroll up"),
        ],
        "a mouse input joins the action it shares with a key, and the rest \
         follow every key"
    );
}

#[test]
fn a_disabled_mouse_binding_is_left_out() {
    let mut click = mouse_binding(1, "LeftDown", "Activate");
    click.command = Some(BindingCommand {
        call: CommandCall {
            id: CommandId("button::activate"),
            args: CommandArgs::default(),
            target: None,
        },
        availability: Some(CommandAvailability {
            spec: crate::Button::spec_activate(),
            resolution: None,
            status: Some(CommandStatus::Disabled("nothing selected".into())),
            missing_requirements: Vec::new(),
        }),
    });
    let list = list_with_mice(Vec::new(), vec![click]);
    let lines = list.display_lines(60);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].text, "No key bindings in this context");
}

#[test]
fn empty_list_has_one_explicit_row() {
    let list = BindingList::new();
    let lines = list.display_lines(40);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].text, "No key bindings in this context");
}

#[test]
fn rows_sort_by_key_category_without_routing_details() {
    let list = list_with(vec![
        binding(1, key::Ctrl + 'a', "Modified", BindingPhase::BeforeWidget),
        binding(
            2,
            key::Key::parse_spec("Down").expect("valid key"),
            "Arrow",
            BindingPhase::BeforeWidget,
        ),
        binding(3, '2', "Digit", BindingPhase::BeforeWidget),
        binding(4, 'B', "Upper", BindingPhase::BeforeWidget),
        binding(5, 'a', "Lower", BindingPhase::BeforeWidget),
        binding(6, 'z', "Fallback", BindingPhase::AfterWidget),
    ]);
    let lines = list.display_lines(60);
    let keys = lines
        .iter()
        .filter_map(|line| line.key.as_deref().map(str::trim))
        .collect::<Vec<_>>();
    assert_eq!(keys, ["a", "z", "B", "2", "↓", "ctrl+a"]);
    assert_eq!(lines.len(), 6);
}

#[test]
fn modified_keys_group_by_modifier_then_sort_by_name() {
    let spec = |spec: &str| key::Key::parse_spec(spec).expect("valid key");
    let list = list_with(vec![
        binding(
            1,
            spec("shift-space"),
            "Shift space",
            BindingPhase::BeforeWidget,
        ),
        binding(
            2,
            spec("ctrl-right"),
            "Ctrl right",
            BindingPhase::BeforeWidget,
        ),
        binding(
            3,
            spec("shift-pageup"),
            "Shift page",
            BindingPhase::BeforeWidget,
        ),
        binding(4, spec("ctrl-r"), "Ctrl r", BindingPhase::BeforeWidget),
        binding(5, spec("alt-x"), "Alt x", BindingPhase::BeforeWidget),
        binding(
            6,
            spec("ctrl-shift-right"),
            "Ctrl shift right",
            BindingPhase::BeforeWidget,
        ),
        binding(7, spec("ctrl-a"), "Ctrl a", BindingPhase::BeforeWidget),
        binding(8, spec("esc"), "Plain", BindingPhase::BeforeWidget),
    ]);
    let lines = list.display_lines(60);
    let keys = lines
        .iter()
        .filter_map(|line| line.key.as_deref().map(str::trim))
        .collect::<Vec<_>>();
    assert_eq!(
        keys,
        [
            "esc",
            "alt+x",
            "ctrl+a",
            "ctrl+r",
            "ctrl+→",
            "ctrl+shift+→",
            "shift+pgup",
            "shift+space",
        ]
    );
}

#[test]
fn a_shared_action_sorts_by_its_first_key() {
    let spec = |spec: &str| key::Key::parse_spec(spec).expect("valid key");
    let list = list_with(vec![
        binding(
            1,
            spec("shift-pageup"),
            "Page up",
            BindingPhase::BeforeWidget,
        ),
        binding(
            2,
            spec("shift-space"),
            "Page down",
            BindingPhase::BeforeWidget,
        ),
        binding(3, spec("space"), "Page down", BindingPhase::BeforeWidget),
        binding(4, spec("ctrl-f"), "Find", BindingPhase::BeforeWidget),
    ]);
    let lines = list.display_lines(60);
    let keys = lines
        .iter()
        .filter_map(|line| line.key.as_deref().map(str::trim))
        .collect::<Vec<_>>();
    assert_eq!(
        keys,
        ["space, shift+space", "ctrl+f", "shift+pgup"],
        "the plain key leads its line, which sorts with the plain keys"
    );
}

#[test]
fn narrow_and_long_rows_use_indented_wrapped_continuations() {
    let list = list_with(vec![binding(
        1,
        key::Ctrl + key::Shift + 'x',
        "A deliberately long description that must wrap safely",
        BindingPhase::BeforeWidget,
    )]);
    let lines = list.display_lines(12);
    assert_eq!(lines[0].text, "ctrl+shift+x");
    assert!(lines[1].text.starts_with("  "));
    assert!(lines.len() > 3);
    assert!(lines.iter().all(|line| line.key.is_none()));
}

#[test]
fn normal_and_empty_buffers_are_stable() -> Result<()> {
    let normal = harness_with(
        34,
        5,
        vec![
            binding(1, 'a', "Alpha", BindingPhase::BeforeWidget),
            binding(2, 'b', "Beta", BindingPhase::AfterWidget),
        ],
    )?;
    normal.tbuf().assert_matches(buf![
        " a  Alpha"
        " b  Beta"
        ""
        ""
        ""
    ]);

    let empty = harness_with(34, 2, Vec::new())?;
    empty
        .tbuf()
        .assert_matches(buf![" No key bindings in this context" ""]);
    Ok(())
}

#[test]
fn tiny_and_wide_key_buffers_do_not_overflow() -> Result<()> {
    let tiny = harness_with(
        3,
        1,
        vec![binding(1, 'a', "Alpha", BindingPhase::BeforeWidget)],
    )?;
    tiny.tbuf().assert_matches(buf![" a"]);

    let wide = harness_with(
        14,
        3,
        vec![binding(1, '界', "Wide key", BindingPhase::BeforeWidget)],
    )?;
    // The key and its action fit the twelve content columns exactly, so they
    // share a row rather than stacking.
    wide.tbuf().assert_matches(buf![" 界X  Wide key" "" ""]);
    Ok(())
}

#[test]
fn narrow_long_buffer_wraps_to_exact_rows() -> Result<()> {
    let narrow = harness_with(
        14,
        4,
        vec![binding(
            1,
            key::Ctrl + key::Shift + 'x',
            "Long text wraps here",
            BindingPhase::BeforeWidget,
        )],
    )?;
    narrow
        .tbuf()
        .assert_matches(buf![" ctrl+shift+x" "   Long text" "   wraps here" ""]);
    Ok(())
}

#[test]
fn scrolled_and_resized_buffers_have_exact_rows() -> Result<()> {
    let bindings = vec![
        binding(1, 'a', "Alpha", BindingPhase::BeforeWidget),
        binding(2, 'b', "Beta", BindingPhase::BeforeWidget),
        binding(3, 'c', "Gamma", BindingPhase::BeforeWidget),
        binding(4, 'd', "Delta", BindingPhase::BeforeWidget),
    ];
    let mut harness = harness_with(18, 3, bindings)?;
    harness.mouse(mouse::MouseEvent {
        offset: None,
        action: mouse::Action::ScrollDown,
        button: mouse::Button::None,
        modifiers: key::Empty,
        location: PointI32 { x: 0, y: 0 },
    })?;
    // Each action fits beside its key, so the canvas is one row per binding
    // and the wheel stops one row down rather than three.
    harness
        .tbuf()
        .assert_matches(buf![" b  Beta" " c  Gamma" " d  Delta"]);

    harness.canopy.set_screen_size(Size::new(18, 8))?;
    harness.render()?;
    harness.tbuf().assert_matches(buf![
        " a  Alpha"
        " b  Beta"
        " c  Gamma"
        " d  Delta"
        ""
        ""
        ""
        ""
    ]);
    Ok(())
}

#[test]
fn wheel_and_resize_keep_scroll_within_the_exact_canvas() -> Result<()> {
    let bindings = (0..12)
        .map(|index| {
            binding(
                index + 1,
                char::from(b'a' + index as u8),
                "A wrapped description",
                BindingPhase::BeforeWidget,
            )
        })
        .collect();
    let mut harness = harness_with(10, 4, bindings)?;

    harness.mouse(mouse::MouseEvent {
        offset: None,
        action: mouse::Action::ScrollDown,
        button: mouse::Button::None,
        modifiers: key::Empty,
        location: PointI32 { x: 0, y: 0 },
    })?;
    let after_wheel = harness
        .canopy
        .with_root_view(|context| context.view_of(harness.root).expect("list view"));
    assert_eq!(after_wheel.scroll.y, 3);

    harness.with_root_widget_context(|_list: &mut BindingList, context| {
        let _ = context.scroll(ScrollOp::To(Point { x: 0, y: u32::MAX }));
        Ok(())
    })?;
    harness.render()?;
    let at_bottom = harness
        .canopy
        .with_root_view(|context| context.view_of(harness.root).expect("list view"));
    assert_eq!(
        at_bottom.scroll.y,
        at_bottom.canvas.h.saturating_sub(at_bottom.content.h)
    );

    harness.canopy.set_screen_size(Size::new(10, 40))?;
    harness.render()?;
    let resized = harness
        .canopy
        .with_root_view(|context| context.view_of(harness.root).expect("list view"));
    assert_eq!(
        resized.scroll.y,
        resized.canvas.h.saturating_sub(resized.content.h)
    );
    Ok(())
}

#[test]
fn a_scrolling_list_wraps_actions_across_its_full_width() -> Result<()> {
    let harness = harness_with(
        34,
        2,
        vec![
            binding(
                1,
                'a',
                "12345678901234567890123456789",
                BindingPhase::BeforeWidget,
            ),
            binding(2, 'b', "Another action", BindingPhase::BeforeWidget),
            binding(3, 'c', "Last action", BindingPhase::BeforeWidget),
        ],
    )?;
    harness.tbuf().assert_matches(buf![
        " a  12345678901234567890123456789"
        " b  Another action"
    ]);
    Ok(())
}

#[test]
fn separators_read_apart_from_the_keys() -> Result<()> {
    let harness = harness_with(
        30,
        3,
        vec![
            binding(1, 'a', "Action", BindingPhase::BeforeWidget),
            binding(2, 'b', "Action", BindingPhase::BeforeWidget),
        ],
    )?;
    let cell = |x: u32| {
        harness
            .buf()
            .get(Point { x, y: 0 })
            .expect("the key row")
            .style
    };
    // Column 0 is the widget's own left margin.
    let key = cell(1);
    let separator = cell(2);
    assert!(key.attrs.bold);
    assert!(!separator.attrs.bold);
    assert_eq!(separator.fg, themes::default_dark().fg);
    assert_ne!(key.fg, separator.fg, "the comma is not a key");
    Ok(())
}

#[test]
fn command_help_lists_only_commands_that_can_run() {
    use canopy::{
        commands::{
            ArgValue, CommandArgs, CommandAvailability, CommandCall, CommandId, CommandRequirement,
            CommandStatus, CommandTarget,
        },
        input::BindingCommand,
    };

    let mut binding = binding(1, 'd', "Delete selection", BindingPhase::BeforeWidget);
    binding.command = Some(BindingCommand {
        call: CommandCall {
            id: CommandId("todo::delete_item"),
            args: CommandArgs::Positional(vec![ArgValue::Int(7)]),
            target: Some(CommandTarget::Focus),
        },
        availability: Some(CommandAvailability {
            spec: crate::Button::spec_activate(),
            resolution: None,
            status: Some(CommandStatus::Disabled("no selection".into())),
            missing_requirements: vec![CommandRequirement::Mouse],
        }),
    });
    // A disabled command takes its key and does nothing, so help leaves it
    // out.
    let list = list_with(vec![binding.clone()]);
    assert_eq!(
        list.display_lines(100)[0].text,
        "No key bindings in this context"
    );
    // Input dispatch supplies event context that passive discovery lacks.
    binding
        .command
        .as_mut()
        .and_then(|command| command.availability.as_mut())
        .unwrap()
        .status = Some(CommandStatus::Enabled);
    let list = list_with(vec![binding]);
    assert_eq!(list.display_lines(100)[0].text, "Delete selection");
}

/// Return each display line as its trimmed key and its text.
fn rows(list: &BindingList, width: u32) -> Vec<(Option<String>, String)> {
    list.display_lines(width)
        .into_iter()
        .map(|line| (line.key.map(|key| key.trim().to_string()), line.text))
        .collect()
}

#[test]
fn bindings_with_one_action_share_a_row() {
    let down = key::Key::parse_spec("Down").expect("valid key");
    let list = list_with(vec![
        binding(1, 'j', "Next entry", BindingPhase::BeforeWidget),
        binding(2, down, "Next entry", BindingPhase::BeforeWidget),
        binding(3, 'j', "Next entry", BindingPhase::AfterWidget),
        binding(4, 'k', "Previous entry", BindingPhase::BeforeWidget),
    ]);
    assert_eq!(
        rows(&list, 60),
        [
            (Some("j, ↓".to_string()), "Next entry".to_string()),
            (Some("k".to_string()), "Previous entry".to_string()),
        ]
    );
}

#[test]
fn long_key_runs_continue_on_rows_below_the_action() {
    let spec = |text: &str| key::Key::parse_spec(text).expect("valid key");
    let list = list_with(vec![
        binding(1, spec("PageDown"), "Page down", BindingPhase::BeforeWidget),
        binding(2, ' ', "Page down", BindingPhase::BeforeWidget),
        binding(
            3,
            spec("shift-PageDown"),
            "Page down",
            BindingPhase::BeforeWidget,
        ),
    ]);
    assert_eq!(
        rows(&list, 60),
        [
            (Some("pgdown, space".to_string()), "Page down".to_string()),
            (Some("shift+pgdown".to_string()), String::new()),
        ]
    );
}

#[test]
fn arrow_keys_show_as_single_arrows() {
    let list = list_with(vec![
        binding(
            1,
            key::Key::parse_spec("Left").expect("valid key"),
            "Back",
            BindingPhase::BeforeWidget,
        ),
        binding(
            2,
            key::Ctrl + key::KeyCode::Right,
            "Forward",
            BindingPhase::BeforeWidget,
        ),
    ]);
    let keys = rows(&list, 60)
        .into_iter()
        .filter_map(|(key, _)| key)
        .collect::<Vec<_>>();
    assert_eq!(keys, ["←", "ctrl+→"]);
}

#[test]
fn arrows_keep_a_blank_cell_for_glyphs_wider_than_one() {
    let left = key::Key::parse_spec("Left").expect("valid key");
    let list = list_with(vec![
        binding(1, 'h', "Previous tab", BindingPhase::BeforeWidget),
        binding(2, left, "Previous tab", BindingPhase::BeforeWidget),
        binding(3, '[', "Previous tab", BindingPhase::BeforeWidget),
    ]);
    let lines = list.display_lines(60);
    assert_eq!(lines[0].key.as_deref(), Some("h, ← , ["));
}

#[test]
fn scroll_thumb_spans_the_visible_fraction() -> Result<()> {
    let bindings = (0..8)
        .map(|index| {
            binding(
                index + 1,
                char::from(b'a' + index as u8),
                &format!("Action {index}"),
                BindingPhase::BeforeWidget,
            )
        })
        .collect();
    // The frame leaves the list 40 columns and four rows.
    let mut harness = Harness::builder(FramedList(bindings))
        .size(42, 6)
        .frame_mode(FrameMode::Glyphs)
        .build()?;
    harness.render()?;
    let thumb_rows = |harness: &Harness| {
        (0..6)
            .filter(|&y| harness.buf().get(Point { x: 41, y }).unwrap().ch == '█')
            .collect::<Vec<_>>()
    };
    // Eight rows through a four-row view: the thumb covers half the track
    // beside the list rows.
    assert_eq!(thumb_rows(&harness), [1, 2]);

    harness.canopy.with_root_context(|context| {
        let root = context.node_id();
        let frame = context.children_of(root)[0];
        let list = context.children_of(frame)[0];
        context.with_widget_mut(list, |_list: &mut BindingList, context| {
            let _ = context.scroll(ScrollOp::To(Point { x: 0, y: u32::MAX }));
            Ok(())
        })
    })?;
    harness.render()?;
    assert_eq!(thumb_rows(&harness), [3, 4]);
    Ok(())
}

/// Root that frames a binding list, as the help overlay does.
struct FramedList(Vec<AvailableBinding<key::Key>>);

impl Widget for FramedList {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn on_mount(&mut self, context: &mut dyn Context) -> Result<()> {
        let root = context.node_id();
        let frame = context.add_child(root, Frame::new())?;
        let list = context.add_child(frame, BindingList::new())?;
        let bindings = mem::take(&mut self.0);
        context.update(list, |list: &mut BindingList| {
            list.set_tree(HelpTree::flat(snapshot(root, bindings)))
        })
    }
}

/// Build a key binding that opens `menu`.
fn menu_binding(
    id: u64,
    key: impl Into<key::Key>,
    description: &str,
    menu: &str,
) -> AvailableBinding<key::Key> {
    let mut binding = binding(id, key, description, BindingPhase::AfterWidget);
    binding.action = BindingActionKind::Menu;
    binding.menu = Some(menu.to_string());
    binding
}

/// Build a tree of `top` and the bindings of each named menu.
fn tree(
    top: Vec<AvailableBinding<key::Key>>,
    menus: Vec<(&str, Vec<AvailableBinding<key::Key>>)>,
) -> HelpTree {
    let focus = CanopyBuilder::new()
        .build()
        .expect("an empty application builds")
        .root_id();
    let mut tree = HelpTree::flat(snapshot(focus, top));
    tree.menus = menus
        .into_iter()
        .map(|(name, bindings)| (name.to_string(), bindings))
        .collect();
    tree
}

/// Return each entry as its chain and its haystack.
fn entry_rows(tree: &HelpTree) -> Vec<(String, String)> {
    super::index::entries(tree)
        .iter()
        .filter(|entry| entry.listed)
        .map(|entry| (entry.chain_label(), entry.haystack()))
        .collect()
}

/// Return the pairs as owned strings.
fn owned(rows: &[(&str, &str)]) -> Vec<(String, String)> {
    rows.iter()
        .map(|(chain, text)| ((*chain).to_string(), (*text).to_string()))
        .collect()
}

#[test]
fn the_index_walks_nested_menus_and_stops_at_a_cycle() {
    let tree = tree(
        vec![
            binding(1, 'q', "Quit", BindingPhase::AfterWidget),
            menu_binding(2, 'p', "Go to", "go"),
        ],
        vec![
            (
                "go",
                vec![
                    binding(3, 'h', "home", BindingPhase::AfterWidget),
                    menu_binding(4, 'o', "Order", "order"),
                    // The menu opens itself again, which a chain never follows.
                    menu_binding(5, 'x', "Again", "go"),
                ],
            ),
            (
                "order",
                vec![binding(6, 'n', "by name", BindingPhase::AfterWidget)],
            ),
        ],
    );
    assert_eq!(
        entry_rows(&tree),
        owned(&[
            ("p", "Go to"),
            ("p h", "Go to › home"),
            ("p o", "Go to › Order"),
            ("p o n", "Go to › Order › by name"),
            ("p x", "Go to › Again"),
            ("q", "Quit"),
        ])
    );
}

#[test]
fn each_key_that_reaches_an_entry_is_its_own_chain() {
    let tree = tree(
        vec![
            menu_binding(1, 'p', "Go to", "go"),
            menu_binding(2, 'P', "Go to", "go"),
        ],
        vec![(
            "go",
            vec![
                binding(3, 'h', "home", BindingPhase::AfterWidget),
                binding(4, 'H', "home", BindingPhase::AfterWidget),
            ],
        )],
    );
    assert_eq!(
        entry_rows(&tree),
        owned(&[
            ("p", "Go to"),
            ("p h", "Go to › home"),
            ("p H", "Go to › home"),
            ("P", "Go to"),
            ("P h", "Go to › home"),
            ("P H", "Go to › home"),
        ])
    );
}

#[test]
fn the_index_leaves_out_what_the_list_leaves_out() {
    use canopy::commands::{CommandArgs, CommandCall, CommandId};

    let mut disabled = binding(2, 'd', "Delete", BindingPhase::AfterWidget);
    disabled.command = Some(BindingCommand {
        call: CommandCall {
            id: CommandId("todo::delete_item"),
            args: CommandArgs::default(),
            target: None,
        },
        availability: Some(CommandAvailability {
            spec: crate::Button::spec_activate(),
            resolution: None,
            status: Some(CommandStatus::Disabled("no selection".into())),
            missing_requirements: Vec::new(),
        }),
    });
    let mut hidden = binding(3, 's', "Secret", BindingPhase::AfterWidget);
    hidden.show_in_help = false;
    let tree = tree(
        vec![menu_binding(1, 'p', "Go to", "go")],
        vec![(
            "go",
            vec![
                disabled,
                hidden,
                binding(4, 'h', "home", BindingPhase::AfterWidget),
            ],
        )],
    );
    assert_eq!(
        entry_rows(&tree),
        owned(&[("p", "Go to"), ("p h", "Go to › home")])
    );
}

/// The tree of a small application with one menu.
fn go_tree() -> HelpTree {
    tree(
        vec![
            binding(1, 'q', "Quit", BindingPhase::AfterWidget),
            menu_binding(2, 'p', "Go to", "go"),
        ],
        vec![(
            "go",
            vec![
                binding(3, 'h', "home", BindingPhase::AfterWidget),
                binding(4, 'r', "root", BindingPhase::AfterWidget),
            ],
        )],
    )
}

#[test]
fn a_query_ranks_entries_and_shows_their_chains() {
    let mut list = BindingList::new();
    list.set_tree(go_tree());
    assert_eq!(
        list.set_query(Some("")),
        None,
        "a blank query filters nothing"
    );
    assert_eq!(list.display_lines(60).len(), 2, "the list without a query");

    assert_eq!(list.set_query(Some("HOME")), Some(1), "case never matters");
    let lines = list.display_lines(60);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].key.as_deref(), Some("p h"));
    assert_eq!(lines[0].text, "Go to › home");

    assert_eq!(list.set_query(Some("go")), Some(3));
    let lines = list.display_lines(60);
    assert_eq!(
        lines
            .iter()
            .map(|line| (line.key.as_deref().map(str::trim), line.text.as_str()))
            .collect::<Vec<_>>(),
        [
            (Some("p"), "Go to..."),
            (Some("p h"), "Go to › home"),
            (Some("p r"), "Go to › root"),
        ],
        "equal scores keep the shorter chain, then the order of the tree"
    );

    assert_eq!(list.set_query(Some("zzz")), Some(0));
    assert_eq!(list.display_lines(60)[0].text, "No matching key bindings");
    assert_eq!(list.set_query(None), None);
    assert_eq!(
        list.display_lines(60).len(),
        2,
        "closing the search restores the list"
    );
}

#[test]
fn a_list_builds_its_lines_again_only_after_a_change() {
    let mut list = BindingList::new();
    list.set_tree(go_tree());
    let built = |list: &BindingList, width| {
        list.with_lines(width, |lines| {
            let texts: Vec<_> = lines.iter().map(|line| line.text.clone()).collect();
            (lines.as_ptr(), texts)
        })
    };
    let first = built(&list, 60);
    assert_eq!(first.1, ["Go to...", "Quit"]);
    assert_eq!(built(&list, 60), first, "the same lines, and no copy");
    assert_ne!(built(&list, 5).1, first.1, "another width");
    assert_eq!(built(&list, 60).1, first.1);

    list.set_query(Some("home"));
    assert_eq!(built(&list, 60).1, ["Go to › home"]);
    list.set_query(None);
    assert_eq!(built(&list, 60).1, first.1);
    list.set_tree(tree(
        vec![binding(1, 'x', "Cut", BindingPhase::AfterWidget)],
        Vec::new(),
    ));
    assert_eq!(built(&list, 60).1, ["Cut"]);
}

#[test]
fn narrow_results_stack_the_chain_above_its_text() {
    let mut list = BindingList::new();
    list.set_tree(go_tree());
    list.set_query(Some("home"));
    let lines = list.display_lines(10);
    assert_eq!(
        lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>(),
        ["p h", "Go to ›", "home"]
    );
}

/// Build a harness of a binding list that shows `tree`, ranked against
/// `query`.
fn search_harness(width: u32, height: u32, tree: HelpTree, query: &str) -> Result<Harness> {
    let mut harness = Harness::builder(BindingList::new())
        .size(width, height)
        .build()?;
    harness.with_root_widget::<BindingList, _>(|list| {
        list.set_tree(tree);
        list.set_query(Some(query));
    });
    harness.render()?;
    Ok(harness)
}

#[test]
fn results_paint_the_trail_quietly_and_mark_the_matched_letters() -> Result<()> {
    let harness = search_harness(30, 2, go_tree(), "gh")?;
    harness.tbuf().assert_matches(buf![
        " p h  Go to › home            "
        "                              "
    ]);
    let cell = |x: u32| {
        harness
            .buf()
            .get(Point { x, y: 0 })
            .expect("the result row")
            .style
    };
    // Column 0 is the margin, the chain takes 1 to 3, and the text starts at
    // column 6.
    let matched_g = cell(6);
    let trail = cell(7);
    let matched_h = cell(14);
    let description = cell(15);
    assert!(matched_g.attrs.underline && matched_h.attrs.underline);
    assert!(!trail.attrs.underline && !description.attrs.underline);
    assert_ne!(trail.fg, description.fg, "the trail reads apart");
    assert_eq!(matched_g.bg, trail.bg, "a match keeps the row's ground");
    Ok(())
}

#[test]
fn a_comma_in_the_chain_of_a_result_reads_as_a_key() -> Result<()> {
    let comma = tree(
        vec![menu_binding(1, ',', "Settings", "settings")],
        vec![(
            "settings",
            vec![binding(2, 'x', "theme", BindingPhase::AfterWidget)],
        )],
    );
    let harness = search_harness(30, 1, comma, "theme")?;
    harness
        .tbuf()
        .assert_matches(buf![" , x  Settings › theme         "]);
    let cell = |x: u32| {
        harness
            .buf()
            .get(Point { x, y: 0 })
            .expect("the result row")
            .style
    };
    assert_eq!(cell(1), cell(3), "both keys of the chain look the same");
    Ok(())
}

#[test]
fn wrapped_results_mark_the_letters_of_each_line() -> Result<()> {
    let harness = search_harness(12, 4, go_tree(), "home")?;
    harness.tbuf().assert_matches(buf![
        " p h        "
        "   Go to ›  "
        "   home     "
        "            "
    ]);
    let underline = |x: u32, y: u32| {
        harness
            .buf()
            .get(Point { x, y })
            .expect("a result row")
            .style
            .attrs
            .underline
    };
    assert!(!underline(3, 1), "the trail did not match");
    assert!(
        (3..7).all(|x| underline(x, 2)),
        "the wrapped line's word matched"
    );
    assert!(!underline(7, 2));
    Ok(())
}
