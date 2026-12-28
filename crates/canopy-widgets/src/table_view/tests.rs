use canopy::{
    desktop::Clip,
    geom::{PointI32, Size},
    input::{
        Event,
        key::{self, Key},
    },
    runtime::TurnInput,
    testing::harness::{Harness, HarnessBuilder},
};

use super::*;
use crate::{
    semantics_test_support::published,
    table::{TableAlignment, TableColumn, TableLayoutOptions, TableRow, prepare},
};
fn table(dataset: &str, revision: u64, rows: usize) -> Arc<PreparedTable> {
    Arc::new(
        prepare(
            Arc::new(
                TableData::new(
                    dataset,
                    revision,
                    vec![
                        TableColumn::new("a", "Alpha"),
                        TableColumn::new("b", "Beta"),
                        TableColumn::new("c", "Gamma"),
                    ],
                    (0..rows)
                        .map(|r| {
                            TableRow::new(
                                format!("r{r}"),
                                vec![
                                    format!("a{r}").into(),
                                    format!("b{r}").into(),
                                    format!("c{r}").into(),
                                ],
                            )
                        })
                        .collect(),
                )
                .unwrap(),
            ),
            TableLayoutOptions {
                widths: vec![5, 5, 5],
                ..Default::default()
            },
        )
        .unwrap(),
    )
}
fn harness(rows: usize, width: u32, height: u32) -> Result<Harness> {
    bound(TableView::new(table("d", 1, rows), Default::default()))
        .size(width, height)
        .build()
}
/// Bind the shared navigation keys and the table's own.
const KEYS: &str = "nav.default_bindings()\ntable_view.default_bindings()";
/// Build a harness of `view` that takes the view's default keys.
fn bound(view: TableView) -> HarnessBuilder<TableView> {
    Harness::builder(view)
        .register::<TableView>()
        .script("table-keys", KEYS)
}
fn with<R>(
    h: &mut Harness,
    f: impl FnOnce(&mut TableView, &mut dyn Context) -> Result<R>,
) -> Result<R> {
    h.with_root_widget_context(f)
}
/// Holds a table, and records the keys of each activated cell.
struct CellHost {
    /// The table to mount.
    table: Arc<PreparedTable>,
    /// Keys of each activated cell.
    opened: Vec<CellKey>,
    /// Keys that the second command took.
    replaced: Vec<CellKey>,
    /// Whether the host refuses activations.
    refuse: bool,
}
#[derive_commands]
impl CellHost {
    /// Record the keys of an activated cell.
    #[command(enabled = "admits")]
    fn open(&mut self, cell: CellKey) {
        self.opened.push(cell);
    }
    /// Refuse activations when the host is told to.
    fn admits(&self, _ctx: &dyn ViewContext) -> Result<CommandStatus> {
        Ok(if self.refuse {
            CommandStatus::Disabled("the host refuses".into())
        } else {
            CommandStatus::Enabled
        })
    }
    /// Take the keys of an activated cell in place of the first command.
    #[command]
    fn replaced(&mut self, cell: CellKey) {
        self.replaced.push(cell);
    }
}
impl Widget for CellHost {
    fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
        let table = TableView::new(self.table.clone(), Default::default())
            .with_on_activate(Self::callback_open(ctx));
        ctx.add_child(ctx.node_id(), table)?;
        Ok(())
    }
}
/// Build a host of a table of `rows` rows, which binds no keys.
fn cell_host(rows: usize) -> HarnessBuilder<CellHost> {
    Harness::builder(CellHost {
        table: table("d", 1, rows),
        opened: Vec::new(),
        replaced: Vec::new(),
        refuse: false,
    })
    .configure(|setup| setup.add_commands::<CellHost>())
    .register::<TableView>()
    .size(25, 7)
}
/// Return the keys of the cells that the host's first command took.
fn opened(h: &mut Harness) -> Vec<CellKey> {
    h.with_root_widget(|host: &mut CellHost| host.opened.clone())
}
/// Return the keys of a cell.
fn cell(row: &str, column: &str) -> CellKey {
    CellKey {
        row: row.into(),
        column: column.into(),
    }
}
/// Return each text copied so far, oldest first.
fn copied(h: &Harness) -> Vec<&str> {
    let log = h.canopy.desktop_log();
    log.copied.iter().filter_map(Clip::text).collect()
}
fn mouse(action: mouse::Action, x: i32, y: i32) -> mouse::MouseEvent {
    mouse::MouseEvent {
        offset: None,
        action,
        button: mouse::Button::Left,
        modifiers: key::Empty,
        location: PointI32 { x, y },
    }
}
#[test]
fn mounted_default_keys_scroll_one_body_and_keep_chrome_fixed() -> Result<()> {
    let mut h = harness(30, 12, 6)?;
    h.render()?;
    assert!(h.tbuf().contains_text("Alpha"));
    for _ in 0..12 {
        h.key('j')?;
    }
    h.key(KeyCode::End)?;
    h.render()?;
    with(&mut h, |v, c| {
        assert_eq!(v.cursor_index(), Some((12, 2)));
        let body = c.view_of(v.body.unwrap()).unwrap();
        assert!(body.scroll.x > 0);
        assert!(body.scroll.y > 0);
        assert_eq!(c.children_of(c.node_id()).len(), 1);
        Ok(())
    })?;
    assert!(
        h.tbuf().contains_text("Gamma"),
        "header tracks horizontal offset"
    );
    assert!(h.tbuf().contains_text("c12"));
    h.key(key::Ctrl + KeyCode::Home)?;
    h.key(KeyCode::Home)?;
    h.render()?;
    with(&mut h, |v, c| {
        assert_eq!(v.cursor_index(), Some((0, 0)));
        assert_eq!(c.view_of(v.body.unwrap()).unwrap().scroll, Point::ZERO);
        Ok(())
    })?;
    Ok(())
}
#[test]
fn navigation_intents_move_the_cursor_rather_than_the_view() -> Result<()> {
    let mut h = Harness::builder(TableView::new(table("d", 1, 64), Default::default()))
        .register::<TableView>()
        .script(
            "app-keys",
            r#"canopy.keymap({
                { key = "n", description = "Down", action = "canopy.nav.down" },
                { key = "p", description = "Up", action = "canopy.nav.up" },
                { key = "r", description = "Right", action = "canopy.nav.right" },
                { key = "l", description = "Left", action = "canopy.nav.left" },
                { key = "d", description = "Page down", action = "canopy.nav.page_down" },
                { key = "u", description = "Page up", action = "canopy.nav.page_up" },
                { key = "e", description = "Last", action = "canopy.nav.last" },
                { key = "b", description = "First", action = "canopy.nav.first" },
            })"#,
        )
        .size(25, 7)
        .build()?;
    h.render()?;
    for (key, cursor) in [
        ('n', (1, 0)),
        ('n', (2, 0)),
        ('p', (1, 0)),
        ('r', (1, 1)),
        ('l', (1, 0)),
        ('d', (6, 0)),
        ('u', (1, 0)),
        ('e', (63, 0)),
        ('b', (0, 0)),
    ] {
        h.key(key)?;
        with(&mut h, |v, _| {
            assert_eq!(v.cursor_index(), Some(cursor), "after {key}");
            Ok(())
        })?;
    }
    Ok(())
}
#[test]
fn shift_rectangles_both_directions_copy_full_displayed_snapshot() -> Result<()> {
    let mut h = harness(4, 25, 6)?;
    h.key(key::Shift + KeyCode::Right)?;
    h.key(key::Shift + KeyCode::Down)?;
    with(&mut h, |v, c| {
        assert_eq!(v.selection().rows().len(), 2);
        assert_eq!(v.selection().columns().len(), 2);
        v.copy_selection(c, false)
    })?;
    assert_eq!(copied(&h), ["a0\tb0\na1\tb1\n"]);
    h.key(KeyCode::End)?;
    h.key(key::Shift + KeyCode::Left)?;
    h.key(key::Shift + KeyCode::Up)?;
    with(&mut h, |v, c| v.copy_selection(c, false))?;
    assert_eq!(copied(&h)[1..], ["b0\tc0\nb1\tc1\n"]);
    Ok(())
}
#[test]
fn publishing_reconciles_keys_selection_top_row_and_rejects_stale_data() -> Result<()> {
    let mut h = harness(20, 13, 5)?;
    with(&mut h, |v, c| {
        v.goto(c, 10, 2)?;
        v.select_column(c)?;
        Ok(())
    })?;
    h.render()?;
    let replacement = Arc::new(
        prepare(
            Arc::new(
                TableData::new(
                    "d",
                    2,
                    vec![TableColumn::new("b", "B"), TableColumn::new("a", "A")],
                    (0..20)
                        .rev()
                        .map(|r| {
                            TableRow::new(
                                format!("r{r}"),
                                vec![format!("new{r}").into(), "other".into()],
                            )
                        })
                        .collect(),
                )
                .unwrap(),
            ),
            TableLayoutOptions {
                widths: vec![5, 5],
                ..Default::default()
            },
        )
        .unwrap(),
    );
    with(&mut h, |v, c| {
        let old_top = c.view_of(v.body.unwrap()).unwrap().scroll.y;
        let old_key = v.table.data().rows()[old_top as usize].key.clone();
        v.publish(c, replacement)?;
        assert_eq!(
            v.cursor(),
            Some(CellKey {
                row: "r9".into(),
                column: "b".into()
            })
        );
        let top = c.view_of(v.body.unwrap()).unwrap().scroll.y;
        assert_eq!(v.table.data().rows()[top as usize].key, old_key);
        v.copy_selection(c, false)?;
        assert!(v.publish(c, table("d", 1, 20)).is_err());
        assert_eq!(v.table.data().revision(), 2);
        v.publish(c, table("other", 0, 2))?;
        assert_eq!(v.cursor_index(), Some((0, 0)));
        assert!(v.selection.is_empty());
        Ok(())
    })?;
    let copied = copied(&h);
    assert!(copied[0].starts_with("new19\n"), "{copied:?}");
    Ok(())
}
#[test]
fn enter_posts_the_keys_of_the_cell_under_the_cursor() -> Result<()> {
    let mut h = cell_host(4).script("table-keys", KEYS).build()?;
    for key in ["j", "j", "Right", "Enter"] {
        h.key(Key::parse_spec(key)?)?;
    }
    assert_eq!(opened(&mut h), [cell("r2", "b")]);
    for key in [":", "4", ",", "1", "Enter"] {
        h.key(Key::parse_spec(key)?)?;
    }
    assert_eq!(opened(&mut h).len(), 1, "the open prompt takes its Enter");
    h.key(KeyCode::Enter)?;
    assert_eq!(opened(&mut h)[1..], [cell("r3", "a")]);
    Ok(())
}
#[test]
fn an_activation_names_the_cell_that_was_under_the_cursor() -> Result<()> {
    let mut h = cell_host(4).build()?;
    h.with_unique(|v: &mut TableView, c| {
        v.goto(c, 4, 3)?;
        v.activate(c)?;
        // The rows change before the posted activation runs.
        v.publish(c, table("d", 2, 1))
    })?;
    assert_eq!(opened(&mut h), [cell("r3", "c")]);
    Ok(())
}
#[test]
fn a_table_posts_for_its_command_and_not_for_its_host() -> Result<()> {
    let mut h = cell_host(4).build()?;
    h.with_unique(|v: &mut TableView, c| {
        v.set_cursor(c, &cell("r1", "b"))?;
        v.publish(c, table("d", 2, 4))
    })?;
    assert_eq!(opened(&mut h), [], "the host changed the table");
    h.with_unique(|v: &mut TableView, c| v.activate(c))?;
    assert_eq!(opened(&mut h), [cell("r1", "b")]);

    h.with_root_widget_context(|_: &mut CellHost, c| {
        let replaced = CellHost::callback_replaced(c);
        c.with_unique_descendant(|v: &mut TableView, _| {
            v.set_on_activate(replaced);
            Ok(())
        })
    })?;
    h.with_unique(|v: &mut TableView, c| v.activate(c))?;
    h.with_unique(|v: &mut TableView, c| {
        v.publish(c, table("d", 3, 0))?;
        v.activate(c)
    })?;
    h.with_root_widget(|host: &mut CellHost| {
        assert_eq!(host.opened.len(), 1, "a new callback replaces the old one");
        assert_eq!(
            host.replaced,
            [cell("r1", "b")],
            "a table without cells posts nothing"
        );
    });
    Ok(())
}
#[test]
fn the_status_of_an_activation_is_that_of_the_host() -> Result<()> {
    let mut h = cell_host(4).build()?;
    let disabled = |reason: &str| CommandStatus::Disabled(reason.into());
    let status = |h: &mut Harness| {
        h.with_unique(|v: &mut TableView, c| {
            let status = v.activate_status(c)?;
            assert_eq!(v.semantics(c)?.activation_status, Some(status.clone()));
            Ok(status)
        })
    };
    assert_eq!(status(&mut h)?, CommandStatus::Enabled);
    h.with_root_widget(|host: &mut CellHost| host.refuse = true);
    assert_eq!(status(&mut h)?, disabled("the host refuses"));
    h.with_unique(|v: &mut TableView, c| v.publish(c, table("d", 2, 0)))?;
    assert_eq!(status(&mut h)?, disabled("the table has no cells"));

    let plain = TableView::new(table("d", 1, 4), Default::default());
    h.canopy.with_root_view(|c| {
        assert_eq!(
            plain.activate_status(c)?,
            disabled("the table has no activation")
        );
        assert_eq!(plain.semantics(c)?.activation_status, None);
        Ok(())
    })
}
#[test]
fn a_frame_names_the_table_by_its_label() -> Result<()> {
    for label in [None, Some("Totals")] {
        let mut view = TableView::new(table("d", 1, 2), Default::default());
        if let Some(label) = label {
            view = view.with_label(label);
        }
        let mut h = bound(view).size(25, 7).build()?;
        let published = published(&mut h, "table")?;
        assert_eq!(published.label.as_deref(), label);
    }
    Ok(())
}
#[test]
fn enter_belongs_to_the_host_of_a_table_without_an_activation() -> Result<()> {
    const HOST: &str = r#"canopy.bind({ key = "Enter", description = "Last", action = command.table_view.goto(4, 1) })"#;
    let mut h = bound(TableView::new(table("d", 1, 4), Default::default()))
        .script("host-keys", HOST)
        .size(25, 7)
        .build()?;
    h.key(KeyCode::Enter)?;
    assert_eq!(state(&mut h)?.0, (3, 0), "the host's key runs");

    let mut h = cell_host(4)
        .script("table-keys", KEYS)
        .script("host-keys", HOST)
        .build()?;
    h.key(KeyCode::Enter)?;
    assert_eq!(opened(&mut h), [cell("r0", "a")]);
    // An activation that cannot run now keeps the key, and says nothing.
    h.with_root_widget(|host: &mut CellHost| host.refuse = true);
    h.key(KeyCode::Enter)?;
    h.with_root_widget(|host: &mut CellHost| host.refuse = false);
    h.with_unique(|v: &mut TableView, c| {
        assert_eq!(v.cursor_index(), Some((0, 0)), "no key reached the host");
        v.publish(c, table("d", 2, 0))
    })?;
    h.key(KeyCode::Enter)?;
    assert_eq!(opened(&mut h).len(), 1);
    assert_eq!(h.canopy.notices(), []);
    Ok(())
}
#[test]
fn a_copy_over_the_limit_fails_and_copies_nothing() -> Result<()> {
    let mut h = Harness::builder(TableView::new(
        table("d", 7, 2),
        TableViewOptions {
            copy_bytes: 3,
            ..Default::default()
        },
    ))
    .size(20, 5)
    .build()?;
    with(&mut h, |v, c| {
        assert!(v.copy_all(c).is_err());
        v.copy_cell(c)
    })?;
    assert_eq!(copied(&h), ["a0"]);
    let notices = h.canopy.notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].message, "copied 1 line");
    Ok(())
}
#[test]
fn pointer_drag_has_rectangular_membership_and_releases_capture() -> Result<()> {
    let mut h = harness(5, 25, 7)?;
    h.render()?;
    h.mouse(mouse(mouse::Action::Down, 3, 1))?;
    h.mouse(mouse(mouse::Action::Drag, 9, 3))?;
    with(&mut h, |v, c| {
        assert!(c.has_mouse_capture());
        assert_eq!(v.selection.rows().len(), 3);
        assert_eq!(v.selection.columns().len(), 2);
        Ok(())
    })?;
    h.mouse(mouse(mouse::Action::Up, 9, 3))?;
    with(&mut h, |v, c| {
        assert!(!c.has_mouse_capture());
        assert_eq!(v.gesture, Gesture::Idle);
        Ok(())
    })?;
    Ok(())
}
#[test]
fn wheel_moves_view_without_moving_cursor() -> Result<()> {
    let mut h = harness(40, 15, 6)?;
    h.render()?;
    let mut event = mouse(mouse::Action::ScrollDown, 5, 2);
    event.button = mouse::Button::None;
    h.mouse(event)?;
    h.render()?;
    with(&mut h, |v, c| {
        assert_eq!(v.cursor_index(), Some((0, 0)));
        assert_eq!(c.view_of(v.body.unwrap()).unwrap().scroll.y, 3);
        Ok(())
    })?;
    Ok(())
}
#[test]
fn narrow_and_empty_axes_keep_navigation_and_header_copy() -> Result<()> {
    let mut h = harness(2, 3, 2)?;
    h.key('j')?;
    h.key('l')?;
    h.render()?;
    with(&mut h, |v, _| {
        assert_eq!(v.cursor_index(), Some((1, 1)));
        Ok(())
    })?;
    for width in 0..=4 {
        for height in 0..=3 {
            h.canopy.set_screen_size(Size::new(width, height))?;
            h.render()?;
        }
    }
    let prepared = Arc::new(prepare(
        Arc::new(TableData::builder("empty", 1, ["Only"]).build()?),
        Default::default(),
    )?);
    with(&mut h, |v, c| {
        v.publish(c, prepared)?;
        v.move_cursor(c, i32::MAX, i32::MIN, true)?;
        assert!(v.cursor().is_none());
        v.copy_current(c)?;
        v.copy_rows(c, true)?;
        v.copy_all(c)
    })?;
    assert_eq!(copied(&h), ["Only\n"], "a copy of no cell copies nothing");
    Ok(())
}
#[test]
fn an_empty_table_leaves_the_navigation_keys_to_the_host() -> Result<()> {
    let build = |rows| {
        bound(TableView::new(table("d", 1, rows), Default::default()))
            .script(
                "host-keys",
                r#"canopy.bind({ key = "ctrl-End", description = "All", action = command.table_view.select_all() })"#,
            )
            .size(25, 7)
            .build()
    };
    for (rows, cursor, columns) in [(0, None, 3), (4, Some((3, 0)), 0)] {
        let mut h = build(rows)?;
        h.key(Key::parse_spec("ctrl-End")?)?;
        with(&mut h, |v, c| {
            assert_eq!(v.cursor_index(), cursor, "{rows} rows");
            assert_eq!(v.selection().columns().len(), columns, "{rows} rows");
            for nav in [NavIntent::Down, NavIntent::Right, NavIntent::Last] {
                assert_eq!(v.accepts_intent(Intent::Nav(nav), c), rows > 0, "{nav:?}");
            }
            Ok(())
        })?;
    }
    Ok(())
}
#[test]
fn a_revision_keeps_the_open_prompt_and_enter_clamps_to_it() -> Result<()> {
    let mut h = harness(12, 40, 6)?;
    let typed = |h: &mut Harness| {
        h.key(':')?;
        for c in "10,3".chars() {
            h.key(c)?;
        }
        Ok::<_, Error>(())
    };
    typed(&mut h)?;
    with(&mut h, |v, c| v.publish(c, table("d", 2, 4)))?;
    h.render()?;
    assert!(h.tbuf().contains_text("Go to row,column: 10,3"));
    h.key(KeyCode::Enter)?;
    with(&mut h, |v, _| {
        assert_eq!(v.cursor_index(), Some((3, 2)), "the last row");
        assert!(v.prompt.is_none(), "Enter closes the prompt");
        Ok(())
    })?;
    // Coordinates in a table without rows name no cell.
    typed(&mut h)?;
    with(&mut h, |v, c| v.publish(c, table("d", 3, 0)))?;
    h.key(KeyCode::Enter)?;
    with(&mut h, |v, _| {
        assert_eq!((v.cursor_index(), v.prompt.as_deref()), (None, None));
        Ok(())
    })?;
    // Another dataset is another table, so its prompt starts anew.
    typed(&mut h)?;
    with(&mut h, |v, c| {
        v.publish(c, table("other", 1, 12))?;
        assert!(v.prompt.is_none());
        Ok(())
    })
}
#[test]
fn coordinate_prompt_tab_and_all_four_boundaries_are_deterministic() -> Result<()> {
    let mut h = harness(3, 25, 6)?;
    h.key(':')?;
    for c in "3,2".chars() {
        h.key(c)?;
    }
    h.key(KeyCode::Enter)?;
    h.key(KeyCode::Tab)?;
    h.key(KeyCode::Tab)?;
    with(&mut h, |v, _| {
        assert_eq!(v.cursor_index(), Some((2, 2)));
        Ok(())
    })?;
    h.key(key::Ctrl + KeyCode::Home)?;
    h.key(KeyCode::Home)?;
    h.key(KeyCode::Left)?;
    h.key(KeyCode::Up)?;
    h.key(KeyCode::BackTab)?;
    with(&mut h, |v, _| {
        assert_eq!(v.cursor_index(), Some((0, 0)));
        Ok(())
    })?;
    Ok(())
}
#[test]
fn vi_letters_jump_to_edges_and_shifted_letters_extend() -> Result<()> {
    let mut h = harness(3, 25, 6)?;
    h.key('G')?;
    h.key('$')?;
    with(&mut h, |v, _| {
        assert_eq!(v.cursor_index(), Some((2, 2)));
        Ok(())
    })?;
    h.key('g')?;
    h.key('0')?;
    with(&mut h, |v, _| {
        assert_eq!(v.cursor_index(), Some((0, 0)));
        assert!(v.selection().is_empty());
        Ok(())
    })?;
    h.key('J')?;
    h.key('L')?;
    with(&mut h, |v, _| {
        assert_eq!(v.cursor_index(), Some((1, 1)));
        assert_eq!(v.selection().rows().len(), 2);
        assert_eq!(v.selection().columns().len(), 2);
        Ok(())
    })?;
    Ok(())
}

/// Return the cursor, then the selection's row and column counts.
fn state(h: &mut Harness) -> Result<((usize, usize), (usize, usize))> {
    with(h, |v, _| {
        Ok((
            v.cursor_index().expect("the table has cells"),
            (v.selection().rows().len(), v.selection().columns().len()),
        ))
    })
}
#[test]
fn default_keys_move_to_edges_by_pages_and_extend_with_shift() -> Result<()> {
    // Seven rows leave five for the body, so a page is five rows.
    let mut h = harness(20, 25, 7)?;
    h.render()?;
    for (key, cursor, selected) in [
        ("PageDown", (5, 0), (0, 0)),
        ("Space", (10, 0), (0, 0)),
        ("PageUp", (5, 0), (0, 0)),
        ("End", (5, 2), (0, 0)),
        ("shift-Home", (5, 0), (1, 3)),
        ("Home", (5, 0), (0, 0)),
        ("shift-End", (5, 2), (1, 3)),
        ("ctrl-Home", (0, 2), (0, 0)),
        ("shift-PageDown", (5, 2), (6, 1)),
        ("shift-Space", (10, 2), (11, 1)),
        ("shift-PageUp", (5, 2), (6, 1)),
        ("ctrl-shift-End", (19, 2), (20, 1)),
        ("ctrl-End", (19, 2), (0, 0)),
        ("ctrl-shift-Home", (0, 2), (20, 1)),
        ("Tab", (1, 0), (0, 0)),
        ("shift-Tab", (0, 2), (0, 0)),
        ("H", (0, 1), (1, 2)),
        ("J", (1, 1), (2, 2)),
        ("K", (0, 1), (1, 2)),
        ("L", (0, 2), (1, 1)),
        ("V", (0, 2), (1, 3)),
        ("v", (0, 2), (20, 1)),
        ("ctrl-a", (0, 2), (20, 3)),
        ("Escape", (0, 2), (0, 0)),
    ] {
        h.key(Key::parse_spec(key)?)?;
        assert_eq!(state(&mut h)?, (cursor, selected), "after {key}");
    }
    Ok(())
}
#[test]
fn page_takes_whole_pages_and_stops_at_either_end() -> Result<()> {
    let mut h = harness(20, 25, 7)?;
    h.render()?;
    for (delta, row) in [(2, 10), (0, 10), (-1, 5), (i32::MAX, 19), (i32::MIN, 0)] {
        with(&mut h, |v, c| v.page(c, delta, false))?;
        assert_eq!(state(&mut h)?.0, (row, 0), "after {delta} pages");
    }
    for (delta, cell) in [
        (4, (1, 1)),
        (-2, (0, 2)),
        (i32::MAX, (19, 2)),
        (i32::MIN, (0, 0)),
    ] {
        with(&mut h, |v, c| v.next_cell(c, delta))?;
        assert_eq!(state(&mut h)?.0, cell, "after {delta} cells");
    }
    Ok(())
}
#[test]
fn an_open_prompt_takes_the_keys_that_are_bound_to_the_table() -> Result<()> {
    let mut h = harness(12, 40, 6)?;
    h.key('V')?;
    h.key(':')?;
    for key in ["j", "0", "Space", "Down", "Tab", "End", "shift-Down", "Y"] {
        h.key(Key::parse_spec(key)?)?;
    }
    assert_eq!(state(&mut h)?, ((0, 0), (1, 3)), "the table stays put");
    h.render()?;
    assert!(h.tbuf().contains_text("Go to row,column: 0"));
    // Escape closes the prompt before it clears the selection.
    h.key(KeyCode::Esc)?;
    assert_eq!(state(&mut h)?, ((0, 0), (1, 3)));
    h.key(KeyCode::Esc)?;
    assert_eq!(state(&mut h)?, ((0, 0), (0, 0)));
    h.key(':')?;
    for key in ["1", "0", ",", "2", "Enter"] {
        h.key(Key::parse_spec(key)?)?;
    }
    assert_eq!(state(&mut h)?.0, (9, 1));
    h.key('j')?;
    assert_eq!(
        state(&mut h)?.0,
        (10, 1),
        "the closed prompt frees the keys"
    );
    Ok(())
}
#[test]
fn an_open_prompt_takes_a_paste() -> Result<()> {
    // Regression: the prompt read keys alone.
    let paste = |h: &mut Harness, text: &str| {
        let paste = Event::Paste(text.into());
        h.canopy.turn(TurnInput::Events(vec![paste])).map(drop)
    };
    let mut h = harness(12, 40, 6)?;
    paste(&mut h, "G")?;
    assert_eq!(state(&mut h)?.0, (0, 0), "a closed prompt takes none");
    h.key(':')?;
    paste(&mut h, "row 10,\n2\n")?;
    h.render()?;
    assert!(h.tbuf().contains_text("Go to row,column:  10, 2"));
    h.key(KeyCode::Enter)?;
    assert_eq!(state(&mut h)?.0, (9, 1));
    Ok(())
}
#[test]
fn a_view_without_default_bindings_leaves_its_keys_to_the_host() -> Result<()> {
    let mut h = cell_host(4).build()?;
    for key in ["j", "Down", "Enter", "y", "v", ":", "Escape"] {
        h.key(Key::parse_spec(key)?)?;
    }
    h.with_unique(|v: &mut TableView, c| {
        assert!(c.is_focused(), "the keys reach the table");
        assert_eq!(v.cursor_index(), Some((0, 0)));
        assert!(v.selection().is_empty());
        assert!(v.prompt.is_none());
        Ok(())
    })?;
    assert_eq!(opened(&mut h), []);
    assert!(copied(&h).is_empty());
    Ok(())
}
#[test]
fn escape_reaches_the_host_once_nothing_is_selected() -> Result<()> {
    let mut h = bound(TableView::new(table("d", 1, 4), Default::default()))
        .script(
            "host-keys",
            r#"canopy.bind({ key = "Escape", description = "Last", action = command.table_view.goto(4, 1) })"#,
        )
        .size(25, 7)
        .build()?;
    h.key('V')?;
    h.key(KeyCode::Esc)?;
    assert_eq!(state(&mut h)?, ((0, 0), (0, 0)), "the table clears first");
    h.key(KeyCode::Esc)?;
    assert_eq!(state(&mut h)?.0, (3, 0), "then the host's key runs");
    Ok(())
}

struct Preview {
    table: Arc<PreparedTable>,
    stats: Rc<RefCell<TablePaintStats>>,
}
impl Widget for Preview {
    fn layout(&self) -> Layout {
        Layout::fill()
    }
    fn render(&mut self, r: &mut Render, c: &dyn ViewContext) -> Result<()> {
        *self.stats.borrow_mut() = self.table.paint(
            r,
            c.view().outer_rect_local(),
            TableWindow {
                offset: Point::ZERO,
                header: true,
                row_numbers: true,
            },
            None,
            &TableSelection::default(),
            &TableOverlay::default(),
        )?;
        Ok(())
    }
}
#[test]
fn shared_preview_and_mounted_grid_paint_the_same_cells_and_hit_boundaries() -> Result<()> {
    let prepared = table("d", 1, 3);
    let stats = Rc::new(RefCell::new(Default::default()));
    let mut preview = Harness::builder(Preview {
        table: prepared.clone(),
        stats: stats.clone(),
    })
    .size(19, 4)
    .build()?;
    let mut mounted = Harness::builder(TableView::new(prepared.clone(), Default::default()))
        .size(20, 5)
        .build()?;
    preview.render()?;
    mounted.render()?;
    for y in 0..4 {
        for x in 0..19 {
            let p = Point { x, y };
            assert_eq!(
                preview.buf().get(p).unwrap().ch,
                mounted.buf().get(p).unwrap().ch,
                "at {p:?}"
            );
        }
    }
    assert_eq!(stats.borrow().cells, 9);
    assert_eq!(
        prepared.hit_test(
            Rect::new(0, 0, 19, 4),
            TableWindow {
                offset: Point::ZERO,
                header: true,
                row_numbers: true
            },
            Point { x: 8, y: 2 }
        ),
        Some(TableHit::Cell { row: 1, column: 1 })
    );
    mounted.mouse(mouse(mouse::Action::Down, 8, 2))?;
    mounted.mouse(mouse(mouse::Action::Up, 8, 2))?;
    with(&mut mounted, |v, _| {
        assert_eq!(v.cursor_index(), Some((1, 1)));
        Ok(())
    })?;
    Ok(())
}
/// Fixed viewport geometry removes row-number digit width from the comparison.
struct ScalePreview {
    table: Arc<PreparedTable>,
    window: TableWindow,
    stats: Rc<RefCell<TablePaintStats>>,
}
impl Widget for ScalePreview {
    fn layout(&self) -> Layout {
        Layout::fill()
    }
    fn render(&mut self, r: &mut Render, c: &dyn ViewContext) -> Result<()> {
        *self.stats.borrow_mut() = self.table.paint(
            r,
            c.view().outer_rect_local(),
            self.window,
            None,
            &TableSelection::default(),
            &TableOverlay::default(),
        )?;
        Ok(())
    }
}
#[test]
fn visible_paint_work_is_independent_of_dataset_rows() -> Result<()> {
    for rows in [500, 5_000, 50_000] {
        let prepared = table("d", 1, rows);
        for top in [0, rows / 2, rows - 10] {
            let stats = Rc::new(RefCell::new(Default::default()));
            let mut h = Harness::builder(ScalePreview {
                table: prepared.clone(),
                window: TableWindow {
                    offset: Point {
                        x: 6,
                        y: top as u32,
                    },
                    header: true,
                    row_numbers: false,
                },
                stats: stats.clone(),
            })
            .size(8, 5)
            .build()?;
            h.render()?;
            let observed = *stats.borrow();
            assert_eq!(observed.columns_visited, 2, "{rows} rows, top {top}");
            assert_eq!(
                observed.rows_visited, 8,
                "exactly four visible rows in each of two columns"
            );
            assert_eq!(observed.cells, 8);
            assert_eq!(observed.labels, 2);
            h.render()?;
            assert_eq!(*stats.borrow(), observed);
        }
    }
    Ok(())
}
#[test]
fn mounted_navigation_reuses_preparation_and_visits_only_visible_rows() -> Result<()> {
    for rows in [500, 5_000, 50_000] {
        let prepared = table("d", 1, rows);
        let sample_bytes = prepared.sampled_bytes();
        let mut h = bound(TableView::new(
            prepared.clone(),
            TableViewOptions {
                row_numbers: false,
                ..Default::default()
            },
        ))
        .size(13, 7)
        .build()?;
        with(&mut h, |v, c| v.goto(c, rows / 2, 2))?;
        h.render()?;
        for _ in 0..16 {
            h.key('j')?;
            h.key('k')?;
            h.key('l')?;
            h.key('h')?;
        }
        h.render()?;
        with(&mut h, |v, c| {
            assert!(
                Arc::ptr_eq(v.table(), &prepared),
                "navigation keeps the prepared snapshot"
            );
            assert_eq!(v.table().sampled_bytes(), sample_bytes);
            assert_eq!(c.children_of(c.node_id()).len(), 1);
            let stats = v.paint_stats();
            assert!(
                stats.columns_visited <= 3,
                "at most two cells and a trailing separator"
            );
            assert_eq!(stats.rows_visited, stats.columns_visited * 5);
            assert!(
                stats.rows_visited - stats.cells <= 5,
                "only a trailing separator can lack cell content"
            );
            assert!(
                stats.cells <= 10,
                "{rows} rows still paint at most ten body cells"
            );
            Ok(())
        })?;
    }
    Ok(())
}
#[test]
fn styled_wide_graphemes_controls_and_clipped_hits_preserve_full_copy() -> Result<()> {
    use canopy::style::{AttrSet, Color, Paint, Style};

    use crate::table::{TableCell, TableSpan};
    let value = "界\tX\n\u{1b}";
    let cell = TableCell::styled(
        value,
        vec![TableSpan {
            range: 0..3,
            style: Style {
                fg: Paint::solid(Color::Red),
                bg: Paint::solid(Color::Blue),
                attrs: AttrSet::default(),
            },
        }],
    )?;
    let prepared = Arc::new(prepare(
        Arc::new(TableData::new(
            "d",
            1,
            vec![TableColumn::new("c", "wide")],
            vec![TableRow::new("r", vec![cell])],
        )?),
        TableLayoutOptions {
            widths: vec![4],
            ..Default::default()
        },
    )?);
    let mut h = Harness::builder(TableView::new(prepared, Default::default()))
        .size(7, 4)
        .build()?;
    h.render()?;
    assert_eq!(h.buf().get(Point { x: 2, y: 1 }).unwrap().ch, '界');
    assert_eq!(
        h.buf().get(Point { x: 2, y: 1 }).unwrap().style.fg,
        Color::Red
    );
    with(&mut h, |v, c| {
        v.copy_cell(c)?;
        c.scroll_node(v.body.unwrap(), ScrollOp::To(Point { x: 1, y: 0 }))?;
        Ok(())
    })?;
    h.render()?;
    assert_eq!(copied(&h), [value]);
    Ok(())
}
#[test]
fn geometry_publication_can_preserve_top_key_beyond_old_canvas_extent() -> Result<()> {
    let mut h = harness(3, 15, 5)?;
    h.render()?;
    let data = Arc::new(TableData::new(
        "d",
        2,
        vec![TableColumn::new("a", "A")],
        (0..30)
            .rev()
            .map(|r| TableRow::new(format!("r{r}"), vec!["value".into()]))
            .collect(),
    )?);
    let prepared = Arc::new(prepare(data, Default::default())?);
    with(&mut h, |v, c| v.publish(c, prepared))?;
    h.render()?;
    with(&mut h, |v, c| {
        let body = c.view_of(v.body.unwrap()).unwrap();
        assert_eq!(
            v.table.data().rows()[body.scroll.y as usize].key.as_ref(),
            "r2",
            "last row clamps while retaining the closest possible neighborhood"
        );
        Ok(())
    })?;
    Ok(())
}

#[test]
fn each_copy_key_copies_at_once_and_says_so() -> Result<()> {
    let mut h = harness(2, 20, 5)?;
    for key in [key::Empty + 'y', key::Empty + 'Y', key::Ctrl + 'c'] {
        h.key(key)?;
    }
    assert_eq!(copied(&h), ["a0", "a0\tb0\tc0\n", "a0"]);
    h.key(key::Shift + KeyCode::Down)?;
    h.key('y')?;
    assert_eq!(copied(&h)[3..], ["a0\na1\n"]);
    let notices = h.canopy.notices();
    let messages: Vec<_> = notices.iter().map(|n| n.message.as_str()).collect();
    assert_eq!(messages, ["copied 1 line", "copied 2 lines"]);
    Ok(())
}
#[test]
fn scrollbar_escape_releases_capture_without_moving_cursor() -> Result<()> {
    let mut h = harness(50, 15, 6)?;
    h.render()?;
    h.mouse(mouse(mouse::Action::Down, 14, 3))?;
    with(&mut h, |v, c| {
        assert!(c.has_mouse_capture());
        assert_eq!(v.gesture, Gesture::Scrollbar(ScrollAxis::Vertical));
        assert!(v.vertical.is_dragging());
        assert_eq!(v.cursor_index(), Some((0, 0)));
        Ok(())
    })?;
    // The intent runs in the closure, so no render can idle the scrollbar
    // before the checks.
    with(&mut h, |v, c| {
        assert!(v.accepts_intent(CLEAR_INTENT, c));
        v.on_intent(CLEAR_INTENT, c)?;
        assert!(!c.has_mouse_capture());
        assert_eq!(v.gesture, Gesture::Idle);
        assert!(
            !v.vertical.is_dragging(),
            "Esc leaves the scrollbar idle before a render"
        );
        Ok(())
    })?;
    Ok(())
}
#[test]
fn gesture_transitions() {
    use Gesture::{Cells, Idle, Scrollbar};
    use ScrollAxis::{Horizontal, Vertical};
    for (gesture, axis, dragging, next) in [
        (Idle, Vertical, true, Scrollbar(Vertical)),
        (Idle, Vertical, false, Idle),
        (Cells, Vertical, false, Cells),
        (Cells, Horizontal, true, Scrollbar(Horizontal)),
        (Scrollbar(Vertical), Vertical, true, Scrollbar(Vertical)),
        (Scrollbar(Vertical), Vertical, false, Idle),
        (
            Scrollbar(Horizontal),
            Vertical,
            false,
            Scrollbar(Horizontal),
        ),
        (Scrollbar(Horizontal), Horizontal, false, Idle),
    ] {
        assert_eq!(
            gesture.after_scrollbar(axis, dragging),
            next,
            "{gesture:?} after the {axis:?} scrollbar, dragging {dragging}"
        );
    }
}
#[test]
fn a_press_on_a_full_track_starts_no_scrollbar_gesture() -> Result<()> {
    // One body row leaves a vertical track of one cell, which its thumb
    // fills.
    let mut h = harness(50, 15, 3)?;
    h.render()?;
    with(&mut h, |v, c| {
        let (vertical, _) = v.tracks(c);
        assert_eq!(
            vertical.iter().map(|t| t.1).collect::<Vec<_>>(),
            [Rect::new(14, 1, 1, 1)]
        );
        Ok(())
    })?;
    with(&mut h, |v, c| {
        v.on_event(&Event::Mouse(mouse(mouse::Action::Down, 14, 1)), c)?;
        assert!(!c.has_mouse_capture());
        assert!(!v.vertical.is_dragging());
        assert_eq!(v.gesture, Gesture::Idle);
        Ok(())
    })?;
    Ok(())
}
#[test]
fn a_track_press_during_a_cell_drag_keeps_the_cell_gesture() -> Result<()> {
    let mut h = harness(50, 15, 6)?;
    h.render()?;
    h.mouse(mouse(mouse::Action::Down, 3, 1))?;
    with(&mut h, |v, c| {
        v.on_event(&Event::Mouse(mouse(mouse::Action::Down, 14, 3)), c)?;
        assert!(c.has_mouse_capture());
        assert!(!v.vertical.is_dragging());
        assert_eq!(v.gesture, Gesture::Cells);
        Ok(())
    })?;
    Ok(())
}
#[test]
fn missing_keys_clamp_axes_and_clear_empty_selection_membership() -> Result<()> {
    let mut h = harness(8, 22, 6)?;
    with(&mut h, |v, c| {
        v.goto(c, 8, 3)?;
        v.select_column(c)?;
        let prepared = Arc::new(prepare(
            Arc::new(TableData::new(
                "d",
                2,
                vec![TableColumn::new("a", "A")],
                vec![TableRow::new("r0", vec!["remaining".into()])],
            )?),
            Default::default(),
        )?);
        v.publish(c, prepared)?;
        assert_eq!(v.cursor_index(), Some((0, 0)));
        assert!(v.selection.is_empty());
        Ok(())
    })?;
    Ok(())
}

#[test]
fn header_and_gutter_selection_focus_the_view_for_keyboard_actions() -> Result<()> {
    let mut h = Harness::builder(crate::Container::stack().with_focusable(true))
        .register::<TableView>()
        .script("table-keys", KEYS)
        .size(25, 7)
        .build()?;
    h.canopy.with_root_context(|c| {
        c.add_child(
            c.node_id(),
            TableView::new(table("d", 1, 5), Default::default()),
        )?;
        Ok(())
    })?;
    h.render()?;
    for (x, y, selected_rows, selected_columns) in [(3, 0, 5, 1), (0, 2, 1, 3)] {
        h.canopy
            .with_root_context(|c| c.set_focus(c.node_id()).map(|_| ()))?;
        h.mouse(mouse(mouse::Action::Down, x, y))?;
        h.with_unique(|v: &mut TableView, c| {
            assert_eq!(c.focused_node(), Some(c.node_id()));
            assert_eq!(v.selection().rows().len(), selected_rows);
            assert_eq!(v.selection().columns().len(), selected_columns);
            Ok(())
        })?;
        h.key('y')?;
    }
    assert_eq!(
        copied(&h),
        ["a0\na1\na2\na3\na4\n", "a1\tb1\tc1\n"],
        "the keys copy what the pointer selected"
    );
    Ok(())
}

struct ClippedPreview {
    table: Arc<PreparedTable>,
    area: Rect,
    offset: Point,
}
impl Widget for ClippedPreview {
    fn layout(&self) -> Layout {
        Layout::fill()
    }
    fn render(&mut self, render: &mut Render, _ctx: &dyn ViewContext) -> Result<()> {
        self.table.paint(
            render,
            self.area,
            TableWindow {
                offset: self.offset,
                header: true,
                row_numbers: false,
            },
            None,
            &TableSelection::default(),
            &TableOverlay::default(),
        )?;
        Ok(())
    }
}

#[test]
fn separator_paints_when_next_column_is_outside_the_clip() -> Result<()> {
    for (offset, width) in [(0, 6), (5, 1)] {
        let mut h = Harness::builder(ClippedPreview {
            table: table("d", 1, 2),
            area: Rect::new(2, 0, width, 3),
            offset: Point::new(offset, 0),
        })
        .size(10, 3)
        .build()?;
        h.render()?;
        for y in 0..3 {
            assert_eq!(h.buf().get(Point::new(2 + width - 1, y)).unwrap().ch, '│');
        }
    }
    Ok(())
}

#[test]
fn large_canvas_offsets_translate_before_adding_the_render_origin() -> Result<()> {
    let mut column = TableColumn::new("c", "H");
    column.alignment = TableAlignment::Right;
    let prepared = Arc::new(prepare(
        Arc::new(TableData::new(
            "d",
            1,
            vec![column],
            vec![TableRow::new("r", vec!["V".into()])],
        )?),
        TableLayoutOptions {
            widths: vec![u32::MAX],
            ..Default::default()
        },
    )?);
    let mut h = Harness::builder(ClippedPreview {
        table: prepared,
        area: Rect::new(10, 0, 4, 2),
        offset: Point::new(u32::MAX - 4, 0),
    })
    .size(14, 2)
    .build()?;
    h.render()?;
    assert_eq!(h.buf().get(Point::new(13, 0)).unwrap().ch, 'H');
    assert_eq!(h.buf().get(Point::new(13, 1)).unwrap().ch, 'V');
    Ok(())
}

#[test]
fn shift_click_keeps_its_anchor_and_the_gutter_stops_at_the_body() -> Result<()> {
    let mut h = harness(20, 25, 7)?;
    h.render()?;
    // The gutter is three cells wide and the body starts on row one.
    h.mouse(mouse(mouse::Action::Down, 4, 1))?;
    h.mouse(mouse(mouse::Action::Up, 4, 1))?;
    h.mouse(mouse::MouseEvent {
        modifiers: key::Shift,
        ..mouse(mouse::Action::Down, 10, 3)
    })?;
    h.mouse(mouse(mouse::Action::Up, 10, 3))?;
    h.key(key::Shift + KeyCode::Down)?;
    with(&mut h, |v, _| {
        assert_eq!(v.cursor_index(), Some((3, 1)));
        assert_eq!(v.selection().rows().len(), 4, "rows extend from the click");
        assert_eq!(v.selection().columns().len(), 2);
        Ok(())
    })?;
    // The bottom row holds the horizontal scrollbar, not a row number.
    h.mouse(mouse(mouse::Action::Down, 0, 6))?;
    with(&mut h, |v, _| {
        assert_eq!(v.cursor_index(), Some((3, 1)));
        assert_eq!(v.selection().rows().len(), 4);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn space_pages_down_like_page_down() -> Result<()> {
    let mut cursors = Vec::new();
    for page in [KeyCode::PageDown, KeyCode::Char(' ')] {
        let mut h = harness(30, 12, 6)?;
        h.render()?;
        h.key(page)?;
        cursors.push(with(&mut h, |v, _| Ok(v.cursor_index()))?);
    }
    assert!(cursors[0].is_some_and(|(row, _)| row > 0), "{cursors:?}");
    assert_eq!(cursors[0], cursors[1]);
    Ok(())
}

#[test]
fn a_wrapping_view_shows_every_value_in_full() -> Result<()> {
    let notes = "one two three four five six seven eight nine ten eleven twelve";
    let data = Arc::new(
        TableData::builder("w", 1, ["Key", "Notes"])
            .row("a", ["k1", notes])
            .row("b", ["k2", "short"])
            .row("c", ["k3", "also short"])
            .build()
            .unwrap(),
    );
    let prepared = Arc::new(prepare(
        data,
        TableLayoutOptions {
            wrap: true,
            ..Default::default()
        },
    )?);
    let mut h = bound(TableView::new(prepared, Default::default()))
        .size(30, 12)
        .build()?;
    h.render()?;
    let screen = h.screen();
    for word in notes.split(' ') {
        assert!(screen.contains(word), "{word} is cut from:\n{screen}");
    }
    assert!(
        screen.contains('─'),
        "rules separate wrapped rows:\n{screen}"
    );
    // A page moves by the rows that fit, so the cursor lands on a row.
    h.key(key::KeyCode::PageDown)?;
    let cursor = with(&mut h, |view, _| Ok(view.cursor_index()))?;
    assert!(cursor.is_some_and(|(row, _)| row > 0), "{cursor:?}");
    Ok(())
}

#[test]
fn pages_in_a_wrapping_view_move_by_the_rows_that_fit_either_way() -> Result<()> {
    let notes = "one two three four five six seven eight nine ten";
    let mut builder = TableData::builder("w", 1, ["Key", "Notes"]);
    for i in 0..8 {
        builder = builder.row(format!("r{i}"), [format!("k{i}"), notes.to_owned()]);
    }
    let prepared = Arc::new(prepare(
        Arc::new(builder.build().unwrap()),
        TableLayoutOptions {
            wrap: true,
            ..Default::default()
        },
    )?);
    let mut h = bound(TableView::new(prepared, Default::default()))
        .size(30, 12)
        .build()?;
    h.render()?;
    let row = |h: &mut Harness| -> Result<usize> {
        Ok(with(h, |view, _| Ok(view.cursor_index()))?.map_or(0, |(row, _)| row))
    };
    h.key(KeyCode::PageDown)?;
    let down = row(&mut h)?;
    assert!(down > 1, "a page moves past more than one row: {down}");
    h.key(KeyCode::Char('G'))?;
    h.render()?;
    h.key(KeyCode::PageUp)?;
    assert_eq!(
        row(&mut h)?,
        7 - down,
        "a page up from the end moves as far"
    );
    Ok(())
}

#[test]
fn a_fitted_header_never_overlaps_the_body() -> Result<()> {
    let notes = "one two three four five six seven eight nine ten eleven twelve";
    let data = Arc::new(
        TableData::builder("w", 1, ["Key", "Long column label"])
            .row("a", ["k1", notes])
            .build()
            .unwrap(),
    );
    let prepared = Arc::new(prepare(
        data,
        TableLayoutOptions {
            wrap: true,
            ..Default::default()
        },
    )?);
    // The first frame lays out the shell before the body refits the table.
    // A header that grew in the refit would cover the body's first line, and
    // the gutter would number a line below it.
    let check = |h: &Harness, width: u32| {
        let lines = h.tbuf().lines();
        let screen = lines.join("\n");
        assert!(
            lines[0].contains("Long column"),
            "the header shows at {width}:\n{screen}"
        );
        assert!(
            lines[1].trim_start().starts_with("1 k1"),
            "the gutter and body start below a one-line header at {width}:\n{screen}"
        );
    };
    let mut h = bound(TableView::new(prepared, Default::default()))
        .size(22, 8)
        .build()?;
    check(&h, 22);
    for width in [40, 20, 26, 21] {
        h.canopy.set_screen_size(Size::new(width, 8))?;
        h.canopy.turn(TurnInput::Prepare)?;
        check(&h, width);
    }
    Ok(())
}

#[test]
fn an_overlay_marks_cell_bytes_until_the_next_publication() -> Result<()> {
    use canopy::style::PartialStyle;

    use crate::{
        table::{CellMark, CellRange},
        view_search,
    };

    let mut h = harness(4, 30, 6)?;
    with(&mut h, |v, _| {
        v.set_overlay(TableOverlay::new(
            None,
            vec![
                CellMark {
                    range: CellRange {
                        row: None,
                        column: 1,
                        bytes: 0..2,
                    },
                    role: view_search::CURRENT,
                },
                CellMark {
                    range: CellRange {
                        row: Some(2),
                        column: 1,
                        bytes: 1..2,
                    },
                    role: view_search::MATCH,
                },
            ],
        ));
        Ok(())
    })?;
    h.render()?;
    let ground = |h: &Harness, role| PartialStyle::new().bg(h.canopy.style().resolve(role).bg);
    let (current, other) = (
        ground(&h, view_search::CURRENT),
        ground(&h, view_search::MATCH),
    );
    assert!(h.tbuf().contains_text_style("Be", &current));
    assert!(!h.tbuf().contains_text_style("ta", &current));
    assert!(h.tbuf().contains_text_style("2", &other));
    assert!(!h.tbuf().contains_text_style("b", &other));
    with(&mut h, |v, c| v.publish(c, table("d", 2, 4)))?;
    h.render()?;
    assert!(!h.tbuf().contains_text_style("Be", &current));
    Ok(())
}
#[test]
fn a_row_column_or_whole_selection_ends_the_rectangle_before_it() -> Result<()> {
    for select in ["V", "v", "ctrl-a"] {
        let mut h = harness(20, 25, 7)?;
        h.render()?;
        for key in ["shift-Right", "shift-Down", select, "shift-Down"] {
            h.key(Key::parse_spec(key)?)?;
        }
        assert_eq!(
            state(&mut h)?,
            ((2, 1), (2, 1)),
            "after {select}, the rectangle starts at the cursor"
        );
    }
    Ok(())
}
#[test]
fn a_cell_drag_above_and_left_of_the_body_scrolls_to_the_cells_there() -> Result<()> {
    let mut h = harness(40, 14, 7)?;
    h.render()?;
    with(&mut h, |v, c| v.goto(c, 21, 3))?;
    h.render()?;
    let scroll = |h: &mut Harness| with(h, |v, c| Ok(c.view_of(v.body.unwrap()).unwrap().scroll));
    // Five body rows end at the cursor, and the last column ends the view.
    assert_eq!(scroll(&mut h)?, Point::new(7, 16));
    h.mouse(mouse(mouse::Action::Down, 8, 3))?;
    for row in [15, 14, 13] {
        // The corner of the header and the row numbers.
        h.mouse(mouse(mouse::Action::Drag, 0, 0))?;
        h.render()?;
        assert_eq!(scroll(&mut h)?, Point::new(0, row));
        assert_eq!(
            state(&mut h)?,
            ((row as usize, 0), (19 - row as usize, 3)),
            "the selection reaches from the pressed cell"
        );
    }
    Ok(())
}

#[test]
fn a_revision_that_starts_to_wrap_keeps_the_top_row() -> Result<()> {
    let notes = "one two three four five six seven eight nine ten";
    let publication = |revision, wrap| -> Result<Arc<PreparedTable>> {
        let mut builder = TableData::builder("w", revision, ["Key", "Notes"]);
        for i in 0..20 {
            builder = builder.row(format!("r{i}"), [format!("k{i}"), notes.to_owned()]);
        }
        let options = TableLayoutOptions {
            wrap,
            ..Default::default()
        };
        Ok(Arc::new(prepare(Arc::new(builder.build()?), options)?))
    };
    let mut h = bound(TableView::new(publication(1, false)?, Default::default()))
        .size(30, 12)
        .build()?;
    h.render()?;
    with(&mut h, |v, c| {
        let body = v.body.expect("a mounted body");
        c.scroll_node(body, ScrollOp::To(Point::new(0, 6)))?;
        Ok(())
    })?;
    h.render()?;
    let first = |h: &Harness| h.tbuf().lines()[1].clone();
    assert!(first(&h).contains("k6"), "{}", h.screen());
    let wrapped = publication(2, true)?;
    with(&mut h, |v, c| v.publish(c, wrapped))?;
    h.render()?;
    assert!(first(&h).contains("k6"), "{}", h.screen());
    Ok(())
}
