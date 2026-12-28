use canopy::{style::PartialStyle, testing::harness::Harness};

use super::*;
use crate::table::{TableColumn, TableRow};

/// A table of `rows` rows whose cells name their row and column.
fn data(columns: &[&str], rows: usize) -> Arc<TableData> {
    Arc::new(
        TableData::new(
            "t",
            1,
            columns
                .iter()
                .map(|label| TableColumn::new(*label, *label))
                .collect(),
            (0..rows)
                .map(|row| {
                    TableRow::new(
                        row.to_string(),
                        columns
                            .iter()
                            .map(|label| format!("{label}{row}").into())
                            .collect(),
                    )
                })
                .collect(),
        )
        .unwrap(),
    )
}

fn harness(data: Arc<TableData>, width: u32, height: u32) -> Harness {
    Harness::builder(TableReader::new(data))
        .register::<TableReader>()
        .size(width, height)
        .build()
        .unwrap()
}

fn with<R>(h: &mut Harness, f: impl FnOnce(&mut TableReader, &mut dyn Context) -> R) -> R {
    h.with_root_widget_context(|reader: &mut TableReader, ctx| Ok(f(reader, ctx)))
        .unwrap()
}

/// Search for `pattern` as a new query.
fn search(h: &mut Harness, pattern: &str) {
    with(h, |reader, ctx| {
        reader.set_search(ctx, SearchQuery::regex(pattern), Keep::Nothing)
    })
    .unwrap();
    h.render().unwrap();
}

fn scroll(h: &mut Harness) -> u32 {
    with(h, |_, ctx| ctx.view().scroll.y)
}

#[test]
fn the_header_stays_while_the_rows_scroll() {
    let mut h = harness(data(&["Key", "Value"], 40), 30, 8);
    h.render().unwrap();
    let lines = h.tbuf().lines();
    assert!(lines[0].contains("Key") && lines[0].contains("Value"));
    assert!(lines[2].contains("Key0"));
    with(&mut h, |reader, ctx| {
        reader.scroll(ctx, ScrollOp::Lines(ScrollDirection::Down, 5))
    });
    h.render().unwrap();
    let lines = h.tbuf().lines();
    assert!(lines[0].contains("Key"), "{lines:?}");
    assert!(lines[2].contains("Key5"), "{lines:?}");
    // A page moves by the rows beneath the header, less one.
    with(&mut h, |reader, ctx| reader.scroll(ctx, ScrollOp::pages(1)));
    h.render().unwrap();
    assert!(
        h.tbuf().lines()[2].contains("Key10"),
        "{:?}",
        h.tbuf().lines()
    );
    // The last row reaches the bottom of the view.
    with(&mut h, |reader, ctx| {
        reader.scroll(ctx, ScrollOp::To(Point::new(0, u32::MAX)))
    });
    h.render().unwrap();
    assert!(
        h.tbuf().lines()[7].contains("Key39"),
        "{:?}",
        h.tbuf().lines()
    );
}

#[test]
fn a_wide_table_names_its_columns_and_pages_through_them() {
    let columns = ["Alpha", "Bravo", "Charlie", "Delta", "Echo"];
    let mut h = harness(data(&columns, 3), 24, 8);
    h.render().unwrap();
    let lines = h.tbuf().lines();
    let shown = |lines: &[String]| {
        columns
            .iter()
            .filter(|label| lines[1].contains(*label))
            .count()
    };
    let first = shown(&lines);
    assert!(first < columns.len());
    assert!(
        lines[0].contains(&format!("{first} of 5 columns")),
        "{lines:?}"
    );
    assert!(lines[1].contains('›'));
    let cuts = |h: &mut Harness| with(h, |reader, ctx| reader.cuts_columns(ctx.view().content.w));
    assert!(cuts(&mut h), "the first columns cut the rest");
    with(&mut h, |reader, ctx| reader.shift_columns(ctx, 1));
    h.render().unwrap();
    let lines = h.tbuf().lines();
    assert!(lines[0].contains("columns 2–"), "{lines:?}");
    assert!(lines[1].trim_start().starts_with('‹'), "{lines:?}");
    assert!(!lines[1].contains("Alpha"));
    // Paging past the last column stops where the rest shows.
    for _ in 0..10 {
        with(&mut h, |reader, ctx| reader.shift_columns(ctx, 1));
    }
    h.render().unwrap();
    assert!(h.tbuf().lines()[1].contains("Echo"));
    assert!(!cuts(&mut h), "the last columns cut nothing");
    let last = with(&mut h, |reader, _| reader.first_column());
    assert!(last < columns.len());
    with(&mut h, |reader, ctx| reader.shift_columns(ctx, -10));
    assert_eq!(with(&mut h, |reader, _| reader.first_column()), 0);
}

#[test]
fn search_marks_cell_text_and_steps_between_matches() {
    let mut h = harness(data(&["Key", "Value"], 60), 30, 10);
    search(&mut h, "Value1");
    // Value1 and Value10 through Value19 all match.
    let (matches, position) = with(&mut h, |reader, _| {
        (reader.search_matches(), reader.search_position())
    });
    assert_eq!((matches, position), (11, 1));
    let ground = |h: &Harness, role| PartialStyle::new().bg(h.canopy.style().resolve(role).bg);
    let (current, other) = (
        ground(&h, view_search::CURRENT),
        ground(&h, view_search::MATCH),
    );
    assert!(h.tbuf().contains_text_style("Value1", &current));
    assert!(!h.tbuf().contains_text_style("Key1", &current));
    assert!(!h.tbuf().contains_text_style("Key1", &other));
    // A step reveals the match near the middle of the rows.
    for _ in 0..5 {
        with(&mut h, |reader, ctx| reader.search_next(ctx, 1)).unwrap();
    }
    h.render().unwrap();
    let y = h.locate("Value14").unwrap().tl.y;
    assert!((4..=6).contains(&y), "{y} in\n{}", h.screen());
    assert!(scroll(&mut h) > 0);
    // Each row that holds a match marks the scrollbar once.
    let marks = with(&mut h, |reader, ctx| {
        reader.scroll_marks(ScrollAxis::Vertical, ctx.view().content.size())
    });
    assert_eq!(marks.len(), 11);
    with(&mut h, |reader, ctx| reader.clear_search(ctx)).unwrap();
    h.render().unwrap();
    assert!(!h.tbuf().contains_text_style("Value14", &current));
}

#[test]
fn a_match_in_a_cut_column_brings_its_column_into_view() {
    let columns = ["Alpha", "Bravo", "Charlie", "Delta", "Echo"];
    let mut h = harness(data(&columns, 3), 24, 8);
    search(&mut h, "Echo2");
    assert_eq!(with(&mut h, |reader, _| reader.search_position()), 1);
    assert!(with(&mut h, |reader, _| reader.first_column()) > 0);
    let current = PartialStyle::new().bg(h.canopy.style().resolve(view_search::CURRENT).bg);
    assert!(h.tbuf().contains_text_style("Echo2", &current));
}

#[test]
fn a_new_table_drops_the_search_and_starts_at_its_first_column() {
    let columns = ["Alpha", "Bravo", "Charlie", "Delta", "Echo"];
    let mut h = harness(data(&columns, 3), 24, 8);
    search(&mut h, "Echo");
    with(&mut h, |reader, _| reader.set_data(data(&["Key"], 2)));
    h.render().unwrap();
    assert_eq!(
        with(&mut h, |reader, _| (
            reader.search_matches(),
            reader.first_column()
        )),
        (0, 0)
    );
    assert!(h.tbuf().contains_text("Key1"));
}

#[test]
fn a_search_before_layout_keeps_the_columns_that_fit() {
    // The matches arrive before the reader has a width, as when a host
    // shows a new table and runs its held query at once.
    let mut h = harness(data(&["Key", "Value", "Notes"], 30), 60, 8);
    search(&mut h, "Notes20");
    assert_eq!(with(&mut h, |reader, _| reader.first_column()), 0);
    assert!(h.tbuf().contains_text("Notes20"));
    assert!(h.tbuf().contains_text("Key20"));
}

#[test]
fn a_match_past_the_view_keeps_the_leading_columns_that_fit_beside_it() {
    let columns = ["Alpha", "Bravo", "Charlie", "Delta", "Echo"];
    let mut h = harness(data(&columns, 3), 24, 8);
    h.render().unwrap();
    search(&mut h, "Delta1");
    let first = with(&mut h, |reader, _| reader.first_column());
    assert!(first > 0 && first <= 3, "{first}");
    // The column before the first shown would leave no room for the match.
    let earlier = with(&mut h, |reader, ctx| {
        reader
            .prepare(inner(ctx.view().content.w), first - 1)
            .columns()
    });
    assert!(!earlier.contains(&3), "{earlier:?}");
}

#[test]
fn a_reload_keeps_the_current_match_and_the_view() {
    let mut h = harness(data(&["Key", "Value"], 60), 30, 10);
    search(&mut h, "Value1");
    for _ in 0..4 {
        with(&mut h, |reader, ctx| reader.search_next(ctx, 1)).unwrap();
    }
    h.render().unwrap();
    let (current, offset) = with(&mut h, |reader, ctx| {
        (reader.current_match().cloned(), ctx.view().scroll.y)
    });
    assert_eq!(current.as_ref().map(|found| found.row), Some(Some(13)));
    // The new revision holds one more row above the match.
    let next = data(&["Key", "Value"], 61);
    let query = || SearchQuery::regex("Value1");
    with(&mut h, |reader, ctx| {
        reader.set_data(next.clone());
        reader.set_search(ctx, query(), Keep::Place)
    })
    .unwrap();
    h.render().unwrap();
    let (position, scroll) = with(&mut h, |reader, ctx| {
        (reader.search_position(), ctx.view().scroll.y)
    });
    assert_eq!((position, scroll), (5, offset));
    // A cleared search leaves no place, so the next one makes none current.
    with(&mut h, |reader, ctx| {
        reader.clear_search(ctx)?;
        reader.set_data(next.clone());
        reader.set_search(ctx, query(), Keep::Place)
    })
    .unwrap();
    assert_eq!(with(&mut h, |reader, _| reader.search_position()), 0);
}

#[test]
fn interact_selects_a_cell_and_moves_it_with_the_intents() {
    let mut h = harness(data(&["Key", "Value"], 40), 30, 8);
    h.render().unwrap();
    with(&mut h, |reader, ctx| {
        reader.scroll(ctx, ScrollOp::Lines(ScrollDirection::Down, 5))
    });
    h.render().unwrap();
    // The selection starts at the first cell in view.
    with(&mut h, |reader, ctx| reader.interact(ctx));
    h.render().unwrap();
    assert_eq!(with(&mut h, |reader, _| reader.cursor()), Some((5, 0)));
    let cursor = PartialStyle::new().bg(h.canopy.style().resolve(CURSOR).bg);
    assert!(h.tbuf().contains_text_style("Key5", &cursor));
    assert!(!h.tbuf().contains_text_style("Key6", &cursor));
    let nav = |h: &mut Harness, nav: NavIntent| {
        with(h, |reader, ctx| reader.on_intent(nav.into(), ctx).unwrap());
        h.render().unwrap();
    };
    nav(&mut h, NavIntent::Right);
    nav(&mut h, NavIntent::Down);
    assert_eq!(with(&mut h, |reader, _| reader.cursor()), Some((6, 1)));
    assert_eq!(
        with(&mut h, |reader, _| reader.selected_text()),
        Some("Value6".to_owned())
    );
    assert!(h.tbuf().contains_text_style("Value6", &cursor));
    // The rows follow a selection that leaves the view, and no further.
    for _ in 0..10 {
        nav(&mut h, NavIntent::Down);
    }
    let lines = h.tbuf().lines();
    assert_eq!(lines.last().map(|line| line.contains("Key16")), Some(true));
    assert_eq!(scroll(&mut h), 11);
    nav(&mut h, NavIntent::Last);
    assert!(h.tbuf().lines()[7].contains("Key39"));
    nav(&mut h, NavIntent::First);
    assert_eq!(with(&mut h, |reader, _| reader.cursor()), Some((0, 1)));
    assert_eq!(scroll(&mut h), 0);
    // A page moves the selection and the rows together.
    nav(&mut h, NavIntent::PageDown);
    let (cursor_row, offset) = (
        with(&mut h, |reader, _| reader.cursor()).unwrap().0,
        scroll(&mut h),
    );
    assert_eq!((cursor_row, offset), (5, 5));
    let status = with(&mut h, |reader, ctx| reader.status(ctx));
    assert_eq!(status[0].spans.text(), "row 6 · Value");
    with(&mut h, |reader, ctx| reader.leave_interact(ctx));
    h.render().unwrap();
    assert!(!h.tbuf().contains_text_style("Value5", &cursor));
    nav(&mut h, NavIntent::Down);
    assert_eq!(scroll(&mut h), 6, "the rows move again");
}

#[test]
fn a_selection_in_a_cut_column_pages_the_columns_to_it() {
    let columns = ["Alpha", "Bravo", "Charlie", "Delta", "Echo"];
    let mut h = harness(data(&columns, 3), 24, 8);
    h.render().unwrap();
    with(&mut h, |reader, ctx| reader.interact(ctx));
    for _ in 0..4 {
        with(&mut h, |reader, ctx| reader.move_cursor(ctx, 0, 1));
        h.render().unwrap();
    }
    assert_eq!(with(&mut h, |reader, _| reader.cursor()), Some((0, 4)));
    assert!(with(&mut h, |reader, _| reader.first_column()) > 0);
    assert!(h.tbuf().contains_text("Echo0"));
    // A search step selects its match's cell.
    search(&mut h, "Alpha2");
    assert_eq!(with(&mut h, |reader, _| reader.cursor()), Some((2, 0)));
    assert_eq!(with(&mut h, |reader, _| reader.first_column()), 0);
}

/// A table whose first column wraps prose over several lines a row, beside
/// short columns.
fn wrapped(rows: usize) -> Arc<TableData> {
    let columns = ["Notes", "B", "C", "D", "E", "F", "G", "H"];
    Arc::new(
        TableData::new(
            "t",
            1,
            columns
                .iter()
                .map(|label| TableColumn::new(*label, *label))
                .collect(),
            (0..rows)
                .map(|row| {
                    let mut cells = vec![format!("row {row} has a long note that wraps").into()];
                    cells.extend(
                        columns[1..]
                            .iter()
                            .map(|label| format!("{label}{row}").into()),
                    );
                    TableRow::new(row.to_string(), cells)
                })
                .collect(),
        )
        .unwrap(),
    )
}

#[test]
fn a_sideways_step_keeps_the_top_row() {
    let mut h = harness(wrapped(60), 30, 12);
    h.render().unwrap();
    // Scroll a few rows down, to the top of a row.
    let line = with(&mut h, |reader, ctx| {
        let laid = reader.laid(ctx.view().content.w);
        laid.flow.row_line(Some(10)).unwrap() - laid.body_start()
    });
    with(&mut h, |reader, ctx| {
        reader.scroll(ctx, ScrollOp::To(Point::new(0, line)))
    });
    h.render().unwrap();
    assert!(h.tbuf().contains_text("B10"));
    with(&mut h, |reader, ctx| reader.shift_columns(ctx, 1));
    h.render().unwrap();
    let lines = h.tbuf().lines();
    let body = lines
        .iter()
        .skip(3)
        .find(|line| !line.trim().is_empty())
        .unwrap();
    assert!(body.contains("B10"), "{lines:?}");
}

#[test]
fn a_revealed_match_shows_beneath_the_pinned_rows() {
    let columns = ["Alpha", "Bravo", "Charlie", "Delta", "Echo"];
    // Five rows: the label, the header, its rule, and two body rows.
    let mut h = harness(data(&columns, 40), 24, 5);
    search(&mut h, "Alpha30");
    assert!(h.tbuf().contains_text("Alpha30"), "{:?}", h.tbuf().lines());
}

#[test]
fn a_table_without_columns_selects_no_cell() {
    let empty =
        Arc::new(TableData::new("t", 1, Vec::new(), vec![TableRow::new("0", Vec::new())]).unwrap());
    let mut h = harness(empty, 24, 5);
    h.render().unwrap();
    with(&mut h, |reader, ctx| {
        reader.interact(ctx);
        reader.set_cursor(Some((0, 0)));
    });
    assert_eq!(with(&mut h, |reader, _| reader.selected_text()), None);
}

#[test]
fn a_header_match_selects_a_cell_in_its_column() {
    let mut h = harness(data(&["Key", "Value"], 5), 30, 10);
    h.render().unwrap();
    with(&mut h, |reader, ctx| {
        reader.interact(ctx);
        reader.move_cursor(ctx, 2, 0);
    });
    search(&mut h, "Value$");
    assert_eq!(with(&mut h, |reader, _| reader.cursor()), Some((2, 1)));
}

#[test]
fn any_count_of_pages_stops_at_an_end() {
    let mut h = harness(data(&["Key", "Value"], 40), 30, 8);
    h.render().unwrap();
    for (direction, row) in [
        (ScrollDirection::Down, "Key39"),
        (ScrollDirection::Up, "Key0 "),
    ] {
        with(&mut h, |reader, ctx| {
            reader.scroll(ctx, ScrollOp::Pages(direction, u32::MAX))
        });
        h.render().unwrap();
        assert!(h.tbuf().contains_text(row), "{:?}", h.tbuf().lines());
    }
}

/// A reader of 40 rows of one line, scrolled to row 20, whose current match is
/// on row 1.
fn scrolled_past_the_match() -> Harness {
    let mut h = harness(data(&CUT, 40), 24, 8);
    h.render().unwrap();
    search(&mut h, "^Alpha1$");
    with(&mut h, |reader, ctx| {
        reader.scroll(ctx, ScrollOp::To(Point::new(0, 20)))
    });
    h.render().unwrap();
    assert_eq!(scroll(&mut h), 20);
    h
}

/// More columns than a view 24 cells wide shows.
const CUT: [&str; 5] = ["Alpha", "Bravo", "Charlie", "Delta", "Echo"];

#[test]
fn a_new_table_without_the_row_that_a_sideways_step_kept_leaves_the_scroll_offset() {
    let mut rows = TableData::builder("t", 1, ["Key"]);
    for row in 0..10 {
        rows = rows.row(row.to_string(), ["one\ntwo\nthree\nfour"]);
    }
    // The second table is too short to scroll.
    for (table, expected) in [
        (Arc::new(rows.build().unwrap()), 20),
        (data(&["Key"], 2), 0),
    ] {
        let mut h = scrolled_past_the_match();
        // The new table arrives before the frame that shows the step, and it
        // has no such row.
        with(&mut h, |reader, ctx| {
            reader.shift_columns(ctx, 1);
            reader.set_data(table);
        });
        h.render().unwrap();
        assert_eq!(scroll(&mut h), expected);
    }
}

#[test]
fn a_reload_that_keeps_the_place_never_scrolls_to_the_match() {
    for selects in [false, true] {
        let mut h = scrolled_past_the_match();
        if selects {
            with(&mut h, |reader, ctx| reader.interact(ctx));
            h.render().unwrap();
        }
        // The reload arrives before the frame that shows the move.
        with(&mut h, |reader, ctx| {
            if selects {
                reader.move_cursor(ctx, 1, 0);
            } else {
                reader.shift_columns(ctx, 1);
            }
            let selected = reader.cursor();
            reader.set_data(data(&CUT, 40));
            reader
                .set_search(ctx, SearchQuery::regex("^Alpha1$"), Keep::Place)
                .unwrap();
            reader.set_cursor(selected);
        });
        h.render().unwrap();
        assert_eq!(scroll(&mut h), 20, "selects: {selects}");
        assert_eq!(with(&mut h, |reader, _| reader.search_position()), 1);
    }
}

/// A table of three rows, the middle one of `lines` lines, `line 00` and on.
fn tall(lines: usize) -> Arc<TableData> {
    let middle: Vec<String> = (0..lines).map(|line| format!("line {line:02}")).collect();
    Arc::new(
        TableData::builder("t", 1, ["Notes"])
            .row("a", ["first".to_owned()])
            .row("b", [middle.join("\n")])
            .row("c", ["last".to_owned()])
            .build()
            .unwrap(),
    )
}

#[test]
fn pages_of_the_selection_read_through_a_row_taller_than_the_view() {
    let mut h = harness(tall(30), 20, 8);
    h.render().unwrap();
    with(&mut h, |reader, ctx| reader.interact(ctx));
    h.render().unwrap();
    let mut screens = h.screen();
    for _ in 0..12 {
        with(&mut h, |reader, ctx| {
            reader.navigate(ctx, NavIntent::PageDown)
        });
        h.render().unwrap();
        screens.push_str(&h.screen());
    }
    assert_eq!(with(&mut h, |reader, _| reader.cursor()), Some((2, 0)));
    for line in 0..30 {
        assert!(screens.contains(&format!("line {line:02}")), "line {line}");
    }
}

#[test]
fn pages_up_read_back_through_a_row_taller_than_the_view() {
    let mut h = harness(tall(30), 20, 8);
    h.render().unwrap();
    with(&mut h, |reader, ctx| {
        reader.interact(ctx);
        reader.navigate(ctx, NavIntent::Last);
    });
    h.render().unwrap();
    let mut screens = h.screen();
    for _ in 0..12 {
        with(&mut h, |reader, ctx| {
            reader.navigate(ctx, NavIntent::PageUp)
        });
        h.render().unwrap();
        screens.push_str(&h.screen());
    }
    assert_eq!(with(&mut h, |reader, _| reader.cursor()), Some((0, 0)));
    for line in 0..30 {
        assert!(screens.contains(&format!("line {line:02}")), "line {line}");
    }
}

#[test]
fn interact_selects_the_row_that_fills_the_view() {
    let mut h = harness(tall(30), 20, 8);
    h.render().unwrap();
    with(&mut h, |reader, ctx| {
        reader.scroll(ctx, ScrollOp::Lines(ScrollDirection::Down, 10))
    });
    h.render().unwrap();
    let before = h.tbuf().lines();
    with(&mut h, |reader, ctx| reader.interact(ctx));
    h.render().unwrap();
    assert_eq!(with(&mut h, |reader, _| reader.cursor()), Some((1, 0)));
    assert_eq!(h.tbuf().lines(), before, "the view stays");
}

#[test]
fn a_match_on_a_late_line_of_a_row_shows() {
    let mut h = harness(tall(30), 20, 9);
    h.render().unwrap();
    search(&mut h, "line 20");
    let y = h
        .locate("line 20")
        .unwrap_or_else(|| panic!("{}", h.screen()))
        .tl
        .y;
    assert!((4..=6).contains(&y), "{y} in\n{}", h.screen());
    // A new search starts at the first line in view, not at the row that
    // holds it.
    let top = scroll(&mut h) as usize;
    search(&mut h, "line");
    // The first line of the row is two lines into the body.
    assert_eq!(
        with(&mut h, |reader, _| reader.search_position()),
        top - 2 + 1
    );
}

#[test]
fn a_match_that_shows_with_the_start_of_its_row_keeps_the_row_in_place() {
    let mut builder = TableData::builder("t", 1, ["Notes"]);
    for row in 0..30 {
        builder = builder.row(row.to_string(), [format!("head{row}\ntail{row}")]);
    }
    let mut h = harness(Arc::new(builder.build().unwrap()), 20, 12);
    h.render().unwrap();
    search(&mut h, "head15");
    let head = scroll(&mut h);
    assert!(head > 0);
    search(&mut h, "tail15");
    assert_eq!(scroll(&mut h), head);
    assert!(h.tbuf().contains_text("tail15"), "{}", h.screen());
}

/// A table of rows of `heights` lines in its second column, each line named
/// for its row and its place in the row.
fn lined(heights: &[usize]) -> Arc<TableData> {
    let mut rows = TableData::builder("t", 1, ["A", "B"]);
    for (row, height) in heights.iter().enumerate() {
        let lines: Vec<String> = (0..*height)
            .map(|line| format!("r{row}l{line:02}"))
            .collect();
        rows = rows.row(row.to_string(), [format!("a{row}"), lines.join("\n")]);
    }
    Arc::new(rows.build().unwrap())
}

#[test]
fn interact_after_a_search_selects_the_cell_of_a_match_on_a_late_line() {
    for (table, height, pattern, cell) in [
        (lined(&[6, 1]), 7, "r0l05", (0, 1)),
        (tall(30), 9, "line 28", (1, 0)),
        // The row fills the view, so only its column tells the cells apart.
        (lined(&[1, 30, 1]), 9, "r1l15", (1, 1)),
    ] {
        let mut h = harness(table, 24, height);
        h.render().unwrap();
        search(&mut h, pattern);
        assert!(h.tbuf().contains_text(pattern), "{}", h.screen());
        with(&mut h, |reader, ctx| reader.interact(ctx));
        h.render().unwrap();
        assert_eq!(with(&mut h, |reader, _| reader.cursor()), Some(cell));
        assert!(h.tbuf().contains_text(pattern), "{}", h.screen());
    }
}

#[test]
fn interact_selects_the_cell_of_a_match_whose_row_starts_in_view() {
    let mut h = harness(lined(&[6, 1]), 24, 7);
    h.render().unwrap();
    search(&mut h, "r0l05");
    assert!(scroll(&mut h) > 0);
    with(&mut h, |reader, ctx| {
        reader.scroll(ctx, ScrollOp::To(Point::ZERO))
    });
    h.render().unwrap();
    // The cell shows from its first line, though the match lies below the view.
    assert!(h.tbuf().contains_text("r0l00"), "{}", h.screen());
    assert!(!h.tbuf().contains_text("r0l05"), "{}", h.screen());
    with(&mut h, |reader, ctx| reader.interact(ctx));
    h.render().unwrap();
    assert_eq!(with(&mut h, |reader, _| reader.cursor()), Some((0, 1)));
    assert_eq!(scroll(&mut h), 0);
}

#[test]
fn interact_passes_the_rule_that_fills_a_view_of_one_line() {
    let mut h = harness(lined(&[1, 2]), 24, 3);
    h.render().unwrap();
    with(&mut h, |reader, ctx| {
        reader.scroll(ctx, ScrollOp::To(Point::new(0, 1)))
    });
    h.render().unwrap();
    assert!(h.tbuf().lines()[2].contains('─'), "{}", h.screen());
    with(&mut h, |reader, ctx| reader.interact(ctx));
    h.render().unwrap();
    assert_eq!(with(&mut h, |reader, _| reader.cursor()), Some((1, 0)));
    assert_eq!(scroll(&mut h), 2);
    assert!(h.tbuf().contains_text("r1l00"), "{}", h.screen());
}

#[test]
fn interact_selects_a_cell_that_shows_in_a_view_of_one_line() {
    // Rows of one line each have no rules between them.
    let shapes = (0..27).map(|shape| [shape / 9 + 1, shape / 3 % 3 + 1, shape % 3 + 1]);
    for heights in shapes {
        let lines = heights.iter().sum::<usize>();
        let rules = if lines > 3 { 2 } else { 0 };
        for offset in 0..(lines + rules) as u32 {
            let mut h = harness(lined(&heights), 24, 3);
            h.render().unwrap();
            with(&mut h, |reader, ctx| {
                reader.scroll(ctx, ScrollOp::To(Point::new(0, offset)))
            });
            h.render().unwrap();
            assert_eq!(scroll(&mut h), offset, "{heights:?}");
            with(&mut h, |reader, ctx| reader.interact(ctx));
            h.render().unwrap();
            let (row, _) = with(&mut h, |reader, _| reader.cursor()).expect("a selection");
            assert!(
                h.tbuf().contains_text(&format!("r{row}l")),
                "{heights:?} from {offset}, row {row}:\n{}",
                h.screen()
            );
        }
    }
}

#[test]
fn interact_after_any_search_step_selects_the_cell_of_the_match_that_shows() {
    for heights in [&[6, 1][..], &[1, 20, 1], &[3, 1, 3], &[1, 1, 9, 2, 1]] {
        let steps = heights.iter().sum::<usize>() as i32;
        for height in 3..12 {
            let mut h = harness(lined(heights), 24, height);
            h.render().unwrap();
            search(&mut h, r"r\dl\d\d");
            for step in 0..2 * steps {
                let found = with(&mut h, |reader, _| {
                    reader.current_match().cloned().expect("a current match")
                });
                let (row, line) = (found.row.expect("a body row"), found.bytes.start / 6);
                let case = format!("{heights:?} at {height}, row {row} line {line}");
                let text = format!("r{row}l{line:02}");
                assert!(h.tbuf().contains_text(&text), "{case}:\n{}", h.screen());
                with(&mut h, |reader, ctx| reader.interact(ctx));
                h.render().unwrap();
                let cell = with(&mut h, |reader, _| reader.cursor());
                assert_eq!(cell, Some((row, 1)), "{case}");
                assert!(h.tbuf().contains_text(&text), "{case}:\n{}", h.screen());
                with(&mut h, |reader, ctx| {
                    reader.leave_interact(ctx);
                    reader.search_next(ctx, if step < steps { 1 } else { -1 })
                })
                .unwrap();
                h.render().unwrap();
            }
        }
    }
}
