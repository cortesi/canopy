use std::collections::BTreeMap;

use canopy::{
    ViewContext, Widget,
    commands::{ArgValue, FromArgValue, ToArgValue},
    layout::Layout,
    style::{Attr, AttrSet, Color, Paint, themes},
    testing::harness::Harness,
};

use super::*;

fn fixture() -> Arc<TableData> {
    Arc::new(
        TableData::builder("dataset", 1, ["First", "First"])
            .row("a", ["", "a\tb"])
            .row("b", ["line\nnext", "say \"yes\""])
            .build()
            .unwrap(),
    )
}
#[test]
fn validates_axes_shape_and_utf8_styles() {
    assert!(
        TableData::builder("d", 0, ["x"])
            .row("r", ["a"])
            .row("r", ["b"])
            .build()
            .is_err()
    );
    assert!(
        TableData::new(
            "d",
            0,
            vec![TableColumn::new("x", "a"), TableColumn::new("x", "b")],
            vec![]
        )
        .is_err()
    );
    assert!(
        TableData::builder("d", 0, ["x"])
            .row("r", ["a", "b"])
            .build()
            .is_err()
    );
    let span = |range| TableSpan {
        range,
        style: Style {
            fg: Paint::solid(Color::White),
            bg: Paint::solid(Color::Black),
            attrs: AttrSet::default(),
        },
    };
    assert!(TableCell::styled("界", vec![span(1..3)]).is_err());
    assert!(TableCell::styled("abcd", vec![span(1..3), span(2..4)]).is_err());
    assert!(TableCell::styled("界", vec![span(0..3)]).is_ok());
    assert_eq!(fixture().columns().len(), 2, "labels need not be unique");
}
#[test]
fn a_cell_key_crosses_to_a_command_and_back() {
    let key = CellKey {
        row: "row 界".into(),
        column: "".into(),
    };
    let value = key.clone().to_arg_value();
    assert_eq!(
        value,
        ArgValue::Map(BTreeMap::from([
            ("row".to_owned(), "row 界".to_arg_value()),
            ("column".to_owned(), "".to_arg_value()),
        ]))
    );
    assert_eq!(CellKey::from_arg_value(&value).unwrap(), key);
}
/// The cursor row shares its ground with a selection, so its underline and its
/// weight both mark it.
#[test]
fn the_cursor_is_underlined_and_bold() {
    let palette = themes::solarized_light();
    let mut map = palette.style_map();
    style_rules(&palette, map.rules());
    assert_eq!(
        map.resolve("table/cursor").attrs,
        AttrSet::new(Attr::Underline).with(Attr::Bold)
    );
}
#[test]
fn width_sampling_is_bounded_deterministic_and_prefix_only() {
    let data = Arc::new(
        TableData::builder("d", 1, ["a", "b"])
            .row("r", ["界界界", "long-value"])
            .row("s", ["very very long", "even longer"])
            .build()
            .unwrap(),
    );
    let options = TableLayoutOptions {
        min_width: 1,
        max_width: 20,
        sample_rows: 1,
        sample_bytes: 9,
        ..Default::default()
    };
    let a = prepare(data.clone(), options.clone()).unwrap();
    let b = prepare(data, options).unwrap();
    assert_eq!(a.widths(), b.widths());
    assert_eq!(a.geometry_key(), b.geometry_key());
    assert!(a.sampled_bytes() <= 9);
    assert_eq!(a.widths(), [4, 1]);
    assert!(
        prepare(
            fixture(),
            TableLayoutOptions {
                widths: vec![1],
                ..Default::default()
            }
        )
        .is_err()
    );
    assert!(
        prepare(
            fixture(),
            TableLayoutOptions {
                widths: vec![0, 1],
                ..Default::default()
            }
        )
        .is_err()
    );
}
#[test]
fn geometry_and_hits_have_independent_hand_checked_boundaries() {
    let table = prepare(
        fixture(),
        TableLayoutOptions {
            widths: vec![3, 4],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(table.size(), Size::new(8, 2));
    assert_eq!(table.column_at(2), Some(0));
    assert_eq!(table.column_at(3), None);
    assert_eq!(table.column_at(4), Some(1));
    assert_eq!(table.column_at(8), None);
    let area = Rect::new(10, 20, 8, 3);
    let w = TableWindow::default();
    assert_eq!(
        table.hit_test(area, w, Point { x: 10, y: 20 }),
        Some(TableHit::Header(0))
    );
    assert_eq!(table.hit_test(area, w, Point { x: 13, y: 21 }), None);
    assert_eq!(
        table.hit_test(area, w, Point { x: 14, y: 22 }),
        Some(TableHit::Cell { row: 1, column: 1 })
    );
    let w = TableWindow {
        offset: Point { x: 4, y: 1 },
        header: false,
        row_numbers: true,
    };
    assert_eq!(
        table.hit_test(area, w, Point { x: 10, y: 20 }),
        Some(TableHit::Row(1))
    );
    assert_eq!(
        table.hit_test(area, w, Point { x: 12, y: 20 }),
        Some(TableHit::Cell { row: 1, column: 1 })
    );
    assert_eq!(table.hit_test(area, w, Point { x: 12, y: 21 }), None);
}
#[test]
fn exact_tsv_quotes_fields_orders_by_display_and_retains_empty_values() {
    let data = fixture();
    let selection = TableSelection::new(
        Arc::from([data.rows()[1].key.clone(), data.rows()[0].key.clone()]),
        data.column_keys(),
    );
    let table = prepare(data, Default::default()).unwrap();
    let expected = "First\tFirst\n\t\"a\tb\"\n\"line\nnext\"\t\"say \"\"yes\"\"\"\n";
    assert_eq!(
        table.tsv(&selection, true, expected.len()).unwrap(),
        expected
    );
    assert!(table.tsv(&selection, true, expected.len() - 1).is_err());
    assert_eq!(
        table.tsv(&selection, false, 1000).unwrap(),
        "\t\"a\tb\"\n\"line\nnext\"\t\"say \"\"yes\"\"\"\n"
    );
}
#[test]
fn header_only_and_zero_column_tables_copy_without_synthetic_body_rows() {
    let table = prepare(
        Arc::new(TableData::builder("d", 1, ["", "label"]).build().unwrap()),
        Default::default(),
    )
    .unwrap();
    let selection = TableSelection::new(table.data().row_keys(), table.data().column_keys());
    assert_eq!(table.tsv(&selection, true, 20).unwrap(), "\tlabel\n");
    assert_eq!(table.tsv(&selection, false, 20).unwrap(), "");
    let empty = prepare(
        Arc::new(TableData::new("d", 1, vec![], vec![TableRow::new("r", vec![])]).unwrap()),
        Default::default(),
    )
    .unwrap();
    assert_eq!(empty.tsv(&TableSelection::default(), true, 0).unwrap(), "");
}
#[test]
fn membership_intersects_surviving_keys() {
    let data = fixture();
    let mut selection = TableSelection::new(data.row_keys(), data.column_keys());
    let replacement = TableData::new(
        "dataset",
        2,
        vec![TableColumn::new("1", "new")],
        vec![TableRow::new("b", vec!["changed".into()])],
    )
    .unwrap();
    selection.reconcile(&replacement);
    assert_eq!(selection.rows(), [Arc::<str>::from("b")]);
    assert_eq!(selection.columns(), [Arc::<str>::from("1")]);
    selection.reconcile(&TableData::builder("dataset", 3, ["none"]).build().unwrap());
    assert!(selection.is_empty());
}

#[test]
fn membership_deduplicates_each_axis_in_first_seen_order() {
    let selection = TableSelection::new(
        Arc::from(["b".into(), "a".into(), "b".into()]),
        Arc::from(["y".into(), "y".into(), "x".into()]),
    );
    assert_eq!(selection.rows(), [Arc::<str>::from("b"), "a".into()]);
    assert_eq!(selection.columns(), [Arc::<str>::from("y"), "x".into()]);
    assert!(selection.contains("b", "x"));
    assert!(!selection.contains("missing", "x"));
}

/// A wrapping layout of a short key column and a notes column cut back to ten
/// cells.
fn wrapping() -> PreparedTable {
    prepare(
        Arc::new(
            TableData::builder("w", 1, ["Key", "Notes"])
                .row("a", ["k1", "one two three four five six"])
                .row("b", ["k2", "short"])
                .build()
                .unwrap(),
        ),
        TableLayoutOptions {
            wrap: true,
            max_width: 10,
            ..Default::default()
        },
    )
    .unwrap()
}
#[test]
fn a_wrapping_layout_gives_each_row_the_lines_its_values_need() {
    let table = wrapping();
    assert!(table.wraps());
    assert_eq!(table.widths(), [3, 10], "notes stop at the width limit");
    // "one two" / "three four" / "five six" at ten cells.
    assert_eq!(table.row_lines(0), Some((0, 3)));
    assert_eq!(
        table.row_lines(1),
        Some((4, 1)),
        "a rule follows the wrapped row"
    );
    assert_eq!(table.size(), Size::new(14, 5));
    assert_eq!(table.header_lines(), 1);
    assert_eq!(table.row_at(2), Some(0));
    assert_eq!(table.row_at(3), None, "the rule belongs to no row");
    assert_eq!(table.row_at(4), Some(1));
    assert_eq!(table.row_at(5), None);
    assert_eq!(table.cell_rect(0, 1), Some(Rect::new(4, 0, 10, 3)));
    assert_eq!(table.rows_within(0, 4), 1);
    assert_eq!(table.rows_within(0, 5), 2);
    let window = TableWindow::default();
    let area = Rect::new(0, 0, 14, 6);
    assert_eq!(
        table.hit_test(area, window, Point::new(5, 3)),
        Some(TableHit::Cell { row: 0, column: 1 }),
        "every line of a wrapped row hits it"
    );
    assert_eq!(table.hit_test(area, window, Point::new(5, 4)), None);
}
#[test]
fn fitting_widens_cut_back_columns_into_spare_room() {
    let table = wrapping();
    let roomy = table.fit(40).unwrap();
    assert_eq!(
        roomy.widths(),
        [3, 27],
        "room for every value keeps them whole"
    );
    assert_eq!(roomy.size().h, 2, "rows that do not wrap need no rules");
    let some = table.fit(20).unwrap();
    assert_eq!(
        some.widths(),
        [3, 16],
        "the cut-back column takes the spare room"
    );
    assert_eq!(some.row_lines(0), Some((0, 2)));
    let narrow = table.fit(8).unwrap();
    assert_eq!(
        narrow.widths(),
        [3, 10],
        "a narrow view keeps the limit and scrolls"
    );
    let plain = prepare(
        Arc::new(
            TableData::builder("p", 1, ["a"])
                .row("r", ["a long value"])
                .build()
                .unwrap(),
        ),
        TableLayoutOptions::default(),
    )
    .unwrap();
    assert!(!plain.wraps());
    assert_eq!(plain.fit(80).unwrap().widths(), plain.widths());
    assert_eq!(plain.row_lines(0), Some((0, 1)));
}
#[test]
fn fitting_narrows_wide_columns_into_a_narrow_view() {
    let table = prepare(
        Arc::new(
            TableData::builder("n", 1, ["Key", "Notes"])
                .row(
                    "a",
                    ["k1", "one two three four five six seven eight nine ten"],
                )
                .build()
                .unwrap(),
        ),
        TableLayoutOptions {
            wrap: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(table.widths(), [3, 40]);
    let narrow = table.fit(24).unwrap();
    assert_eq!(narrow.widths(), [3, 20], "the wide column narrows to fit");
    assert_eq!(narrow.size().w, 24);
    assert_eq!(narrow.row_lines(0), Some((0, 3)));
    let tiny = table.fit(10).unwrap();
    assert_eq!(
        tiny.widths(),
        [3, 12],
        "below the floor the column keeps it, and the grid scrolls"
    );
}
/// A wrapping layout of a key column and a notes column whose label is
/// wider than `max_width`, with explicit options.
fn labelled(label: &str, max_width: u32) -> PreparedTable {
    prepare(
        Arc::new(
            TableData::builder("l", 1, ["Key", label])
                .row(
                    "a",
                    [
                        "k1",
                        "one two three four five six seven eight nine ten eleven twelve",
                    ],
                )
                .build()
                .unwrap(),
        ),
        TableLayoutOptions {
            wrap: true,
            max_width,
            ..Default::default()
        },
    )
    .unwrap()
}
#[test]
fn preparing_never_cuts_a_column_below_its_label() {
    let table = labelled("Long column label", 10);
    assert_eq!(
        table.widths(),
        [3, 17],
        "the label outweighs the width limit"
    );
    assert_eq!(table.header_lines(), 1);
}
#[test]
fn fitting_never_narrows_a_column_below_its_label() {
    let table = labelled("Long column label", 10);
    // The prepared widths fit, and the spare room goes to the notes.
    let roomy = table.fit(30).unwrap();
    assert_eq!(roomy.widths(), [3, 26]);
    // The prepared widths do not fit, and the notes narrow to the floor.
    let wide = labelled("Long column label", 40);
    assert_eq!(wide.widths(), [3, 40]);
    assert_eq!(wide.fit(24).unwrap().widths(), [3, 20]);
    for (table, room) in [(&table, 19), (&wide, 19), (&wide, 8)] {
        let narrow = table.fit(room).unwrap();
        assert_eq!(
            narrow.widths(),
            [3, 17],
            "a view narrower than the label scrolls at {room}"
        );
        assert_eq!(narrow.header_lines(), 1);
    }
}
#[test]
fn a_label_with_line_breaks_keeps_its_lines_at_every_width() {
    let table = labelled("Long\nheader", 40);
    assert_eq!(table.header_lines(), 2);
    for room in [4, 10, 24, 80] {
        assert_eq!(table.fit(room).unwrap().header_lines(), 2, "at {room}");
    }
}

#[test]
fn overlay_marks_find_their_cell_and_bytes() {
    let mark = |row, column, bytes, role| CellMark {
        range: CellRange { row, column, bytes },
        role,
    };
    // Marks arrive out of order and sort by cell, then by first byte.
    let overlay = TableOverlay::new(
        Some("ground"),
        vec![
            mark(Some(1), 0, 4..6, "late"),
            mark(None, 1, 0..3, "header"),
            mark(Some(1), 0, 0..2, "early"),
            mark(Some(0), 1, 2..3, "other"),
        ],
    );
    assert_eq!(overlay.role("table/cell"), "ground");
    assert_eq!(TableOverlay::default().role("table/cell"), "table/cell");
    assert_eq!(overlay.mark_at(None, 1, 2), Some("header"));
    assert_eq!(overlay.mark_at(None, 0, 0), None);
    assert_eq!(overlay.mark_at(Some(1), 0, 1), Some("early"));
    assert_eq!(overlay.mark_at(Some(1), 0, 2), None);
    assert_eq!(overlay.mark_at(Some(1), 0, 5), Some("late"));
    assert_eq!(overlay.mark_at(Some(1), 0, 6), None);
    assert_eq!(overlay.mark_at(Some(0), 1, 2), Some("other"));
    // A margin takes the role of a mark among the columns it stands for.
    assert_eq!(overlay.mark_among(Some(1), 0..1), Some("early"));
    assert_eq!(overlay.mark_among(Some(1), 1..5), None);
    assert_eq!(overlay.mark_among(Some(0), 0..5), Some("other"));
    let current = TableOverlay::new(
        None,
        vec![
            mark(Some(0), 1, 0..1, "other"),
            mark(Some(0), 2, 0..1, view_search::CURRENT),
        ],
    );
    assert_eq!(
        current.mark_among(Some(0), 1..3),
        Some(view_search::CURRENT),
        "the current match wins the margin"
    );
}

#[test]
fn a_flow_names_the_first_line_of_each_row() {
    let data = Arc::new(
        TableData::builder("d", 1, ["Key", "Value"])
            .row("a", ["k", "a value long enough to wrap onto lines"])
            .row("b", ["l", "short"])
            .build()
            .unwrap(),
    );
    let flow = FlowTable::prepare(
        data,
        FlowOptions {
            width: 20,
            cell_lines: 4,
            glyphs: TableGlyphs::UNICODE,
            first_column: 0,
        },
    )
    .unwrap();
    // The header, its rule, the wrapped first row, and a rule before the
    // second row.
    assert_eq!(flow.row_line(None), Some(0));
    assert_eq!(flow.row_line(Some(0)), Some(2));
    let second = flow.row_line(Some(1)).unwrap();
    assert!(second > 3, "{second}");
    assert_eq!(flow.row_line(Some(2)), None);
}

/// Paints one flow over its whole view.
struct FlowPainter(FlowTable);

impl Widget for FlowPainter {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let area = ctx.view().view_rect_local();
        self.0
            .paint(render, area, Point::ZERO, &TableOverlay::default())
    }
}

#[test]
fn a_wide_character_in_a_column_of_one_cell_paints_nothing() -> Result<()> {
    for alignment in [
        TableAlignment::Left,
        TableAlignment::Center,
        TableAlignment::Right,
    ] {
        let mut column = TableColumn::new("a", "A");
        column.alignment = alignment;
        let rows = vec![TableRow::new("r", vec!["\u{754c}".into()])];
        let flow = FlowTable::prepare(
            Arc::new(TableData::new("d", 1, vec![column], rows)?),
            FlowOptions {
                width: 1,
                cell_lines: 4,
                glyphs: TableGlyphs::UNICODE,
                first_column: 0,
            },
        )?;
        assert_eq!(flow.widths(), [1]);
        let mut harness = Harness::builder(FlowPainter(flow)).size(1, 3).build()?;
        harness.render()?;
        assert_eq!(harness.tbuf().lines()[0], "A", "{alignment:?}");
        assert_eq!(harness.tbuf().lines()[2].trim(), "", "{alignment:?}");
    }
    Ok(())
}

/// Paints one grid over its whole view, with one cell in a ground of its own.
struct GridPainter(Arc<PreparedTable>, TableOverlay);

impl Widget for GridPainter {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        self.0.paint(
            render,
            ctx.view().view_rect_local(),
            TableWindow::default(),
            None,
            &TableSelection::default(),
            &self.1,
        )?;
        Ok(())
    }
}

#[test]
fn a_cell_with_a_ground_of_its_own_takes_it_in_the_grid() -> Result<()> {
    let data = TableData::builder("g", 1, ["Key", "Notes"])
        .row("a", ["k1", "one"])
        .row("b", ["k2", "two"])
        .build()?;
    let table = Arc::new(prepare(Arc::new(data), TableLayoutOptions::default())?);
    for ground in [None, Some("whole")] {
        for (row, y) in [(None, 0), (Some(1), 2)] {
            let overlay = TableOverlay::new(ground, Vec::new()).with_cell(row, 1, "own");
            let mut harness = Harness::builder(GridPainter(Arc::clone(&table), overlay))
                .configure(|setup| {
                    setup.widget_styles(|_, rules| {
                        rules
                            .bg("own", Color::Red)
                            .bg("whole", Color::Green)
                            .apply();
                    });
                    Ok(())
                })
                .size(12, 3)
                .build()?;
            harness.render()?;
            let cell = table.cell_rect(0, 1).expect("the second column");
            for x in 0..12 {
                for line in 0..3 {
                    let own = line == y && (cell.tl.x..cell.tl.x + cell.w).contains(&x);
                    let found = harness.buf().get(Point { x, y: line }).expect("a cell");
                    assert_eq!(
                        found.style.bg == Color::Red,
                        own,
                        "cell {x},{line} for {row:?} over {ground:?}"
                    );
                }
            }
        }
    }
    Ok(())
}
