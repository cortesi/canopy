//! Delimited text files, such as CSV, read as tables for the pretty view.
//!
//! A file's extension names its delimiter. The first record is the header,
//! and every later record is a row. Records may differ in length: short
//! records take empty cells, and columns past the header take empty labels.
//! A read that stopped short of the file's end keeps its complete records,
//! and drops the last, which the bound may have cut.

use std::{path::Path, sync::Arc};

use canopy_widgets::table::{TableColumn, TableData, TableRow};

/// The most cells a table holds, with the empty ones that pad its short
/// records. Records of one length have at most a cell for each byte of the
/// text, which the view's bound keeps far below this, so only a text that is
/// nearly all padding passes it.
const MAX_CELLS: usize = 1 << 20;

/// Return the field delimiter of a file whose extension names one.
pub(crate) fn delimiter(path: &Path) -> Option<u8> {
    let extension = path.extension()?.to_str()?;
    if extension.eq_ignore_ascii_case("csv") {
        Some(b',')
    } else if extension.eq_ignore_ascii_case("tsv") {
        Some(b'\t')
    } else {
        None
    }
}

/// A delimited file read as a table.
pub(crate) struct Table {
    /// The header and rows.
    pub(crate) data: Arc<TableData>,
    /// What the table leaves out of the file, if anything.
    pub(crate) notice: Option<String>,
}

/// Read `text`, delimited by `delimiter`, as a table. `partial` says that
/// the text stops short of the file's end. Return why it is not a table
/// when it holds no records, does not parse, or pads to more than
/// [`MAX_CELLS`].
pub(crate) fn parse(text: &str, delimiter: u8, partial: bool) -> Result<Table, String> {
    let mut records = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes())
        .records()
        .map(|record| {
            record
                .map(|record| record.iter().map(str::to_owned).collect::<Vec<_>>())
                .map_err(|error| format!("not a table · {error}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    // The bound may cut the last record anywhere, even inside a quoted
    // value, so only the records before it are whole.
    if partial {
        records.pop();
    }
    if records.is_empty() {
        return Err("not a table · no records".to_owned());
    }
    let header = records.remove(0);
    let width = records
        .iter()
        .map(Vec::len)
        .chain([header.len()])
        .max()
        .unwrap_or(0);
    // One long record among many short ones pads a small file to billions of
    // cells, which no memory holds.
    if width.saturating_mul(records.len()) > MAX_CELLS {
        return Err("not a table · records too uneven".to_owned());
    }
    let columns = (0..width)
        .map(|index| {
            let label = header.get(index).cloned().unwrap_or_default();
            TableColumn::new(index.to_string(), label)
        })
        .collect();
    let count = records.len();
    let rows = records
        .into_iter()
        .enumerate()
        .map(|(index, mut cells)| {
            cells.resize(width, String::new());
            TableRow::new(
                index.to_string(),
                cells.into_iter().map(Into::into).collect(),
            )
        })
        .collect();
    let data = TableData::new("file", 1, columns, rows).map_err(|error| error.to_string())?;
    Ok(Table {
        data: Arc::new(data),
        notice: partial.then(|| match count {
            0 => "partial · no whole rows".to_owned(),
            1 => "partial · first row".to_owned(),
            count => format!("partial · first {count} rows"),
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::FILE_VIEW_LIMIT;

    /// The header labels and the cells of each row.
    fn cells(table: &Table) -> (Vec<String>, Vec<Vec<String>>) {
        let data = &table.data;
        (
            data.columns()
                .iter()
                .map(|column| column.label.text().to_owned())
                .collect(),
            data.rows()
                .iter()
                .map(|row| {
                    row.cells
                        .iter()
                        .map(|cell| cell.text().to_owned())
                        .collect()
                })
                .collect(),
        )
    }

    #[test]
    fn the_extension_names_the_delimiter() {
        assert_eq!(delimiter(Path::new("a.csv")), Some(b','));
        assert_eq!(delimiter(Path::new("a.CSV")), Some(b','));
        assert_eq!(delimiter(Path::new("a.tsv")), Some(b'\t'));
        assert_eq!(delimiter(Path::new("a.txt")), None);
        assert_eq!(delimiter(Path::new("csv")), None);
    }

    #[test]
    fn the_first_record_is_the_header_and_quotes_hold_delimiters() {
        let table = parse("name,note\nada,\"one, two\"\nbob,\"a\nb\"\n", b',', false).unwrap();
        let (header, rows) = cells(&table);
        assert_eq!(header, ["name", "note"]);
        assert_eq!(rows, [["ada", "one, two"], ["bob", "a\nb"]]);
        assert!(table.notice.is_none());
        let table = parse("a\tb\n1\t2", b'\t', false).unwrap();
        assert_eq!(cells(&table).1, [["1", "2"]]);
    }

    #[test]
    fn ragged_records_pad_to_the_widest() {
        let table = parse("a,b\n1\n1,2,3\n", b',', false).unwrap();
        let (header, rows) = cells(&table);
        assert_eq!(header, ["a", "b", ""]);
        assert_eq!(rows, [["1", "", ""], ["1", "2", "3"]]);
    }

    #[test]
    fn records_too_uneven_to_pad_are_not_a_table() {
        let uneven = format!("{}\n{}", ",".repeat(4_000), "1\n".repeat(2_000));
        assert_eq!(
            parse(&uneven, b',', false).err().as_deref(),
            Some("not a table · records too uneven")
        );
        // The most cells that records of one length can have in a view.
        let row = format!("{}\n", ",".repeat(511));
        let even = row.repeat(usize::try_from(FILE_VIEW_LIMIT).unwrap() / row.len());
        assert_eq!(cells(&parse(&even, b',', false).unwrap()).1.len(), 511);
    }

    #[test]
    fn a_partial_read_drops_its_last_record() {
        let table = parse("a,b\n1,2\n3,\"cut", b',', true).unwrap();
        assert_eq!(cells(&table).1, [["1", "2"]]);
        assert_eq!(table.notice.as_deref(), Some("partial · first row"));
    }

    #[test]
    fn text_without_records_is_not_a_table() {
        assert!(parse("", b',', false).is_err());
        assert!(parse("a,b", b',', true).is_err());
        let header_only = parse("a,b\n", b',', false).unwrap();
        assert_eq!(cells(&header_only).1, [] as [Vec<String>; 0]);
    }

    /// The view of a delimited file in a browser.
    mod view {
        use std::{fmt::Write as _, fs};

        use canopy::{Context, testing::harness::Harness};
        use tempfile::{TempDir, tempdir};

        use crate::{FileSelect, test_support::browser, view_pane::ViewPane};

        /// A browser of a directory with `files`, `name` selected and its
        /// view showing, and the directory, which lasts as long as it.
        fn showing(files: &[(&str, &str)], name: &str) -> anyhow::Result<(TempDir, Harness)> {
            let root = tempdir()?;
            for (file, text) in files {
                fs::write(root.path().join(file), text)?;
            }
            let mut harness = browser(root.path(), 80, 16)?;
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.select_named(context, name.into())
            })?;
            harness.render()?;
            Ok((root, harness))
        }

        fn with<R>(
            harness: &mut Harness,
            f: impl FnOnce(&mut FileSelect, &mut dyn Context) -> crate::Result<R>,
        ) -> anyhow::Result<R> {
            Ok(harness.with_root_widget_context(f)?)
        }

        /// The view's name, its pane, and its search count and position.
        fn state(harness: &mut Harness) -> anyhow::Result<(String, ViewPane, usize, usize)> {
            with(harness, |browser, context| {
                Ok((
                    browser.view(),
                    browser.view_pane,
                    browser.search_matches(context)?,
                    browser.search_position(context)?,
                ))
            })
        }

        /// A CSV of `rows` people, with `needle` in every tenth row.
        fn people(rows: usize) -> String {
            let mut text = "name,role\n".to_owned();
            for row in 0..rows {
                let role = if row % 10 == 5 { "needle" } else { "hay" };
                writeln!(text, "person {row},{role}").unwrap();
            }
            text
        }

        #[test]
        fn a_csv_shows_pretty_as_a_table() -> anyhow::Result<()> {
            let (_root, mut harness) = showing(&[("people.csv", &people(3))], "people.csv")?;
            let (view, pane, ..) = state(&mut harness)?;
            assert_eq!((view.as_str(), pane), ("pretty", ViewPane::Table));
            let lines = harness.tbuf().lines();
            assert!(
                lines
                    .iter()
                    .any(|line| line.contains("name") && line.contains("role"))
            );
            assert!(lines.iter().any(|line| line.contains("person 2")));
            assert!(!lines.iter().any(|line| line.contains("person 2,hay")));
            with(&mut harness, |browser, context| {
                browser.pick_view(context, Some("raw".into()))
            })?;
            harness.render()?;
            assert_eq!(state(&mut harness)?.1, ViewPane::Text);
            assert!(harness.tbuf().contains_text("person 2,hay"));
            Ok(())
        }

        #[test]
        fn a_file_that_holds_no_table_shows_raw() -> anyhow::Result<()> {
            let (_root, mut harness) = showing(&[("empty.csv", "")], "empty.csv")?;
            let (view, pane, ..) = state(&mut harness)?;
            assert_eq!((view.as_str(), pane), ("raw", ViewPane::Text));
            let (_root, mut harness) = showing(&[("cells.tsv", "a\tb\n1\t2\n")], "cells.tsv")?;
            assert_eq!(state(&mut harness)?.1, ViewPane::Table);
            Ok(())
        }

        #[test]
        fn search_in_a_table_matches_cells_as_raw_matches_lines() -> anyhow::Result<()> {
            let (_root, mut harness) = showing(&[("people.csv", &people(60))], "people.csv")?;
            with(&mut harness, |browser, context| {
                browser.search_view(context, "needle".into())
            })?;
            harness.render()?;
            let (_, pane, matches, position) = state(&mut harness)?;
            assert_eq!((pane, matches, position), (ViewPane::Table, 6, 1));
            let offset = |harness: &mut Harness| {
                with(harness, |browser, context| Ok(browser.view_offset(context)))
            };
            let first = offset(&mut harness)?;
            for _ in 0..3 {
                with(&mut harness, |browser, context| {
                    browser.search_next(context, 1)
                })?;
            }
            harness.render()?;
            assert_eq!(state(&mut harness)?.3, 4);
            assert!(offset(&mut harness)? > first, "a step scrolls to the match");
            assert!(harness.tbuf().contains_text("person 35"));
            // The raw view finds the same matches in the file's lines.
            with(&mut harness, |browser, context| {
                browser.pick_view(context, Some("raw".into()))
            })?;
            harness.render()?;
            let (_, pane, matches, _) = state(&mut harness)?;
            assert_eq!((pane, matches), (ViewPane::Text, 6));
            // A header label matches too, and the search clears.
            with(&mut harness, |browser, context| {
                browser.pick_view(context, Some("pretty".into()))?;
                browser.search_view(context, "role".into())
            })?;
            assert_eq!(state(&mut harness)?.2, 1);
            with(&mut harness, |browser, context| {
                browser.clear_search(context)
            })?;
            assert_eq!(state(&mut harness)?.2, 0);
            Ok(())
        }

        #[test]
        fn left_and_right_leave_the_columns_to_pan_view() -> anyhow::Result<()> {
            use canopy::layout::ScrollDirection;
            use canopy_widgets::TableReader;

            let header = (0..12).map(|c| format!("column{c}")).collect::<Vec<_>>();
            let cells = (0..12).map(|c| format!("cell{c}")).collect::<Vec<_>>();
            let wide = format!("{}\n{}\n", header.join(","), cells.join(","));
            let (_root, mut harness) = showing(&[("wide.csv", &wide)], "wide.csv")?;
            // The table's first column, and whether the view has the keys.
            let place = |harness: &mut Harness| {
                harness.render()?;
                with(harness, |browser, context| {
                    let first = context
                        .with_widget(browser.nodes()?.table, |reader: &TableReader| {
                            Ok(reader.first_column())
                        })?;
                    Ok((first, browser.view_has_keys(context)))
                })
            };
            with(&mut harness, |browser, context| browser.focus_view(context))?;
            with(&mut harness, |browser, context| {
                browser.forward_from_view(context)
            })?;
            assert_eq!(
                place(&mut harness)?,
                (0, true),
                "right at the end of the row leaves the columns where they are"
            );
            with(&mut harness, |browser, context| {
                browser.pan_view(context, ScrollDirection::Right)
            })?;
            assert_eq!(place(&mut harness)?, (1, true));
            with(&mut harness, |browser, context| {
                browser.back_from_view(context)
            })?;
            assert_eq!(
                place(&mut harness)?,
                (1, false),
                "left leaves a table past its first column for the listing"
            );
            Ok(())
        }

        #[test]
        fn interact_selects_the_cells_that_the_view_keys_move() -> anyhow::Result<()> {
            use canopy::layout::ScrollDirection;

            let root = tempdir()?;
            fs::write(root.path().join("people.csv"), people(30))?;
            let mut harness = Harness::builder(FileSelect::new(root.path())?)
                .register::<FileSelect>()
                .size(80, 16)
                .build()?;
            with(&mut harness, |browser, context| {
                browser.select_named(context, "people.csv".into())?;
                browser.focus_view(context)
            })?;
            harness.render()?;
            let selected = |harness: &mut Harness| {
                with(harness, |browser, context| {
                    browser.table_selected_text(context)
                })
            };
            let step = |harness: &mut Harness, dir: ScrollDirection| -> anyhow::Result<()> {
                with(harness, |browser, context| {
                    browser.pan_view_by(context, dir)
                })?;
                Ok(harness.render()?)
            };
            with(&mut harness, |browser, context| browser.interact(context))?;
            assert_eq!(selected(&mut harness)?.as_deref(), Some("person 0"));
            step(&mut harness, ScrollDirection::Down)?;
            step(&mut harness, ScrollDirection::Right)?;
            assert_eq!(selected(&mut harness)?.as_deref(), Some("hay"));
            // Left steps back through the cells, and the view keeps the keys.
            with(&mut harness, |browser, context| {
                browser.back_from_view(context)
            })?;
            assert_eq!(selected(&mut harness)?.as_deref(), Some("person 1"));
            with(&mut harness, |browser, context| browser.copy_item(context))?;
            assert_eq!(
                crate::test_support::last_copy(&harness).as_deref(),
                Some("person 1")
            );
            with(&mut harness, |browser, context| {
                browser.view_bottom(context)
            })?;
            harness.render()?;
            assert_eq!(selected(&mut harness)?.as_deref(), Some("person 29"));
            assert!(harness.tbuf().contains_text("row 30 · name"));
            // Cancel ends the selection alone, and left then leaves the view.
            with(&mut harness, |browser, context| browser.cancel(context))?;
            let (interacting, keys) = with(&mut harness, |browser, context| {
                Ok((
                    browser.table_interacting(context)?,
                    browser.view_has_keys(context),
                ))
            })?;
            assert_eq!((interacting, keys), (false, true));
            with(&mut harness, |browser, context| {
                browser.back_from_view(context)
            })?;
            assert!(!with(&mut harness, |browser, context| Ok(
                browser.view_has_keys(context)
            ))?);
            Ok(())
        }
    }
}
