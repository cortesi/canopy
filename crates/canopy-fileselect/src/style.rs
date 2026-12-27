//! Default styles for the browser and the picker a host floats over it.

use canopy::style::{Attr, Mix, PartialStyle, StyleRules, themes::Palette};

/// How far a unit suffix fades from its number's colour toward the ground, so
/// `3.4k` reads as a number and a quieter unit in one hue.
const UNIT_FADE: f32 = 0.2;

/// How far metadata over the accent selection leans from the ground toward the
/// accent, so a cell stays softer than the near-black name beside it.
const SELECTED_METADATA_TINT: f32 = 0.3;

/// Style the browser's paths from the active palette.
#[allow(
    clippy::too_many_lines,
    reason = "a flat list of style rules reads more clearly as one function"
)]
pub(crate) fn styles(palette: &Palette, rules: StyleRules<'_>) {
    rules
        .style(
            "file_select/header",
            PartialStyle::new().fg(palette.fg).bg(palette.panel_bg.mix(
                palette.accent,
                0.15,
                Mix::Rgb,
            )),
        )
        .style(
            "file_select/header/name",
            PartialStyle::new().fg(palette.accent).attr(Attr::Bold),
        )
        // A crossed link in the header takes the colour of a link in the
        // listing.
        .fg("file_select/header/link", palette.cyan)
        .style(
            "file_select/header/badge",
            PartialStyle::new()
                .fg(palette.bg)
                .bg(palette.accent)
                .attr(Attr::Bold),
        )
        // A listing status is chrome across the whole row, even in the pane
        // that has focus. It uses the same quiet ground as the view
        // information, with enough foreground contrast to stay readable.
        .style_all(
            &[
                "file_select/notice",
                "file_select/parent_listing/notice",
                "file_select/parent_listing/focused/notice",
                "file_select/current_listing/notice",
                "file_select/current_listing/focused/notice",
                "file_select/find_results/notice",
                "file_select/find_results/focused/notice",
                "file_select/view_listing/notice",
                "file_select/view_listing/focused/notice",
            ],
            PartialStyle::new()
                .fg(palette.muted_fg)
                .bg(palette.panel_bg),
        )
        // Every listing marks its selection with the accent, whether or not
        // it has the keys. The listing that has them stands apart by its
        // ground alone.
        .style(
            "file_select/selection",
            PartialStyle::new().fg(palette.bg).bg(palette.accent),
        )
        // Fuzzy find marks the letters a query matched. The yellow is the
        // view's search-match hue, and bold and underline keep the
        // letters apart from a directory or symlink name's own colour. Over
        // the accent selection the letters keep the row's colour and take the
        // weight alone.
        .style(
            "file_select/match",
            PartialStyle::new()
                .fg(palette.yellow)
                .attr(Attr::Bold)
                .attr(Attr::Underline),
        )
        .style(
            "file_select/match/selected",
            PartialStyle::new()
                .fg(palette.bg)
                .attr(Attr::Bold)
                .attr(Attr::Underline),
        )
        .fg("file_select/directory", palette.blue)
        .fg("file_select/symlink", palette.cyan)
        .style(
            "file_select/virtual",
            PartialStyle::new().fg(palette.violet).attr(Attr::Bold),
        )
        .fg("file_select/placeholder", palette.faint_fg)
        // The footer line describes the view at its end. The kind of document
        // reads as a badge: Markdown in the violet of its headings, any other
        // kind raised off the bar. A change since the view loaded stands out
        // in yellow; the counts take the theme's value and unit colours.
        .style(
            "file_select/status_bar/kind",
            PartialStyle::new()
                .fg(palette.fg)
                .bg(palette.element_bg)
                .attr(Attr::Bold),
        )
        .style(
            "file_select/status_bar/kind/markdown",
            PartialStyle::new().fg(palette.bg).bg(palette.violet),
        )
        .fg("file_select/status_bar/modified", palette.yellow)
        .fg("file_select/status_bar/playing", palette.green)
        .fg("file_select/status_bar/paused", palette.yellow)
        // Every heading in the browser takes one colour, bold, so a label
        // reads apart from the names and values below it wherever it sits.
        .style(
            "file_select/heading",
            PartialStyle::new().fg(palette.orange).attr(Attr::Bold),
        )
        // Metadata colours each part of a value by what it means, the way
        // the names take the colour of their kind. Plain metadata sits a step
        // below the names, and a value the entry cannot report, or a
        // permission the mode leaves unset, recedes further.
        .fg("file_select/metadata", palette.muted_fg)
        .fg("file_select/metadata/absent", palette.faint_fg)
        .fg("file_select/metadata/read", palette.yellow)
        .fg("file_select/metadata/write", palette.red)
        .fg("file_select/metadata/execute", palette.green)
        .fg("file_select/metadata/special", palette.magenta)
        // A number keeps its column's colour, and its unit fades toward the
        // ground in the same hue.
        .fg("file_select/metadata/size", palette.green)
        .fg(
            "file_select/metadata/size/unit",
            palette.green.mix(palette.bg, UNIT_FADE, Mix::Rgb),
        )
        .fg("file_select/metadata/lines", palette.blue)
        .fg(
            "file_select/metadata/lines/unit",
            palette.blue.mix(palette.bg, UNIT_FADE, Mix::Rgb),
        )
        .fg("file_select/metadata/time", palette.violet)
        .fg(
            "file_select/metadata/time/unit",
            palette.violet.mix(palette.bg, UNIT_FADE, Mix::Rgb),
        )
        // Git marks read in the status colours: lines and additions green,
        // removals red, edits yellow, renames and a directory's changed-file
        // count cyan. An unresolved conflict needs action, so it takes a bold
        // colour no other mark uses.
        .fg("file_select/metadata/added", palette.green)
        .fg("file_select/metadata/removed", palette.red)
        .fg("file_select/metadata/modified", palette.yellow)
        .fg("file_select/metadata/renamed", palette.cyan)
        .style(
            "file_select/metadata/conflict",
            PartialStyle::new().fg(palette.magenta).attr(Attr::Bold),
        )
        .fg("file_select/metadata/count", palette.cyan)
        .fg("file_select/metadata/playing", palette.green)
        .fg("file_select/metadata/paused", palette.yellow)
        // Over the selection every piece takes one dark colour, since the
        // part colours cannot hold against the accent.
        .style(
            "file_select/metadata/selected",
            PartialStyle::new()
                .fg(palette
                    .bg
                    .mix(palette.accent, SELECTED_METADATA_TINT, Mix::Rgb))
                .bg(palette.accent),
        )
        // The pane the navigation keys move takes the theme's focus ground,
        // which its box in the frame shares: the current listing or the
        // find results, or the view once it takes the keys, whatever pane
        // shows there. A view's frame is a Canopy pane, which paints that
        // ground itself. Rows without a background of their own take the
        // pane's, through the layers of every pane with the keys. The editor
        // and the Markdown reader paint grounds of their own, and the image
        // view blends over its own, so their rules name them under the
        // pane's name. The reader shows source in an editor, in its source
        // view and in the inspector that takes its place.
        .style_all(
            &[
                "file_select/current_listing/focused",
                "file_select/find_results/focused",
                "file_select/view_listing/focused",
                "file_select/pane/focused",
                "view_text/focused/editor/text",
                "markdown_pane/focused/markdown",
                "markdown_pane/focused/editor/text",
                "markdown_pane/focused/markdown_inspector/editor/text",
                "image_pane/focused/background",
                "paged_pane/focused/background",
                "strip_pane/focused/background",
            ],
            PartialStyle::new().bg(palette.focus_bg()),
        )
        // The other boxes in the frame keep the dividers' quiet colour; the
        // theme draws the focused box.
        .fg("file_select/columns/divider", palette.selection_bg)
        // A pane with unsaved changes says so on its frame, in the accent.
        .style(
            "file_select/columns/edited",
            PartialStyle::new().fg(palette.accent).attr(Attr::Bold),
        )
        // The path of the tab that the tabs region shows titles its frame,
        // quieter than the text but plainer than the rule.
        .fg("file_select/columns/title", palette.muted_fg)
        // The rule after the changed entries takes the dividers' colour, so
        // it reads as structure rather than as a row.
        .fg("file_select/separator", palette.selection_bg)
        // The browser's search field matches the picker filter a host floats
        // over it: quiet while the listing takes the keys, lit while typing.
        .style_all(
            &[
                "file_select/input/background",
                "file_select/input/text",
                "file_select/input/prompt",
            ],
            PartialStyle::new()
                .fg(palette.faint_fg)
                .bg(palette.panel_bg),
        )
        .style_all(
            &[
                "file_select/input/focused/background",
                "file_select/input/focused/text",
            ],
            PartialStyle::new().fg(palette.fg).bg(palette.element_bg),
        )
        .style(
            "file_select/input/focused/prompt",
            PartialStyle::new()
                .fg(palette.accent)
                .bg(palette.element_bg)
                .attr(Attr::Bold),
        )
        // The view search bar looks like the find field, and its match
        // count takes the bar's colours, or red when the search finds
        // nothing.
        .style_all(
            &[
                "file_select/search_bar/background",
                "file_select/search_bar/status",
                "file_select/search_bar/input/background",
                "file_select/search_bar/input/text",
                "file_select/search_bar/input/prompt",
            ],
            PartialStyle::new()
                .fg(palette.faint_fg)
                .bg(palette.panel_bg),
        )
        .style_all(
            &[
                "file_select/search_bar/focused/background",
                "file_select/search_bar/focused/status",
                "file_select/search_bar/focused/input/focused/background",
                "file_select/search_bar/focused/input/focused/text",
            ],
            PartialStyle::new().fg(palette.fg).bg(palette.element_bg),
        )
        .style(
            "file_select/search_bar/focused/input/focused/prompt",
            PartialStyle::new()
                .fg(palette.accent)
                .bg(palette.element_bg)
                .attr(Attr::Bold),
        )
        .style(
            "file_select/search_bar/status/none",
            PartialStyle::new().fg(palette.red).bg(palette.panel_bg),
        )
        .style(
            "file_select/search_bar/focused/status/none",
            PartialStyle::new().fg(palette.red).bg(palette.element_bg),
        )
        .apply();
}

#[cfg(test)]
mod tests {
    use std::fs;

    use canopy::{
        geom::Point,
        style::{Color, themes},
        testing::harness::Harness,
    };
    use tempfile::tempdir;

    use super::*;
    use crate::{
        FileSelect,
        test_support::{browser, column_widths},
    };

    /// Return the focus ground of the default theme, which the harness
    /// paints.
    fn focus_bg() -> Color {
        themes::default_dark().focus_bg()
    }

    #[test]
    fn listing_notices_paint_full_width_chrome_in_both_focus_states() -> anyhow::Result<()> {
        // The parent column lists the root's siblings, which shape the row
        // under test, so the root's parent holds nothing else.
        let parent = tempdir()?;
        let root = parent.path().join("root");
        fs::create_dir(&root)?;
        fs::write(root.join("file.txt"), "content")?;
        let mut harness = crate::test_support::glyph_browser(&root, 90, 10)?;
        harness.render()?;
        let palette = themes::default_dark();
        for view_focused in [false, true] {
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                if view_focused {
                    browser.focus_view(context)?;
                }
                context.update(
                    browser.nodes()?.current,
                    |column: &mut crate::listing::ListingColumn| {
                        column.set_status(Some("Loading…".into()));
                    },
                )
            })?;
            harness.render()?;
            assert_eq!(
                crate::test_support::colors_of(&harness, "Loading…"),
                Some((palette.muted_fg, palette.panel_bg))
            );
            let lines = harness.tbuf().lines();
            let row = lines
                .iter()
                .position(|line| line.contains("Loading…"))
                .unwrap();
            // The third side closes the current listing's box.
            let divider = lines[row]
                .chars()
                .enumerate()
                .filter_map(|(x, ch)| (ch == '│').then_some(x))
                .nth(2)
                .unwrap();
            let right = Point::new(u32::try_from(divider - 1)?, u32::try_from(row)?);
            let cell = harness.buf().get(right).unwrap();
            assert_eq!(cell.ch, ' ');
            assert_eq!(
                cell.style.bg, palette.panel_bg,
                "the band reaches the divider"
            );
            assert_eq!(
                harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
                "file.txt"
            );
        }
        Ok(())
    }

    #[test]
    fn the_current_listing_has_its_own_background() -> anyhow::Result<()> {
        let root = tempdir()?;
        let browsed = root.path().join("browse");
        fs::create_dir_all(browsed.join("alpha"))?;
        fs::write(browsed.join("alpha").join("inner.txt"), "")?;
        fs::write(browsed.join("beta.txt"), "")?;
        let mut harness = crate::test_support::glyph_browser(&browsed, 60, 10)?;
        harness.render()?;

        let colors_of = crate::test_support::colors_of;
        let background = |text: &str| colors_of(&harness, text).expect("the entry renders").1;
        let column = background("beta.txt");
        assert_eq!(column, focus_bg(), "an entry takes the column's background");
        assert_ne!(background("inner.txt"), column, "the view keeps the ground");
        assert_ne!(
            background("alpha/"),
            column,
            "the selection keeps its own background"
        );

        // Rows past the entries share the column's background.
        let widths = column_widths(&harness);
        let background_at = |x: u32| {
            harness
                .buf()
                .get(Point { x, y: 6 })
                .expect("the row renders")
                .style
                .bg
        };
        assert_eq!(background_at(widths[0] + 1), column);
        assert_ne!(background_at(0), column, "the parent keeps the ground");
        Ok(())
    }

    #[test]
    fn every_listing_marks_its_selection_alike_and_the_ground_shows_the_keys() -> anyhow::Result<()>
    {
        let root = tempdir()?;
        let browsed = root.path().join("browse");
        fs::create_dir_all(browsed.join("alpha"))?;
        fs::write(browsed.join("beta.txt"), "")?;
        let mut harness = browser(&browsed, 60, 10)?;
        harness.render()?;
        let palette = themes::default_dark();
        let colors = |harness: &Harness, text: &str| {
            crate::test_support::colors_of(harness, text).expect("the entry renders")
        };
        let selection = (palette.bg, palette.accent);
        assert_eq!(
            colors(&harness, "browse/"),
            selection,
            "the parent's selection"
        );
        assert_eq!(
            colors(&harness, "alpha/"),
            selection,
            "the listing's selection"
        );
        assert_eq!(
            colors(&harness, "beta.txt").1,
            focus_bg(),
            "the listing has the keys"
        );

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.focus_view(context)
        })?;
        harness.render()?;
        assert_eq!(
            colors(&harness, "alpha/"),
            selection,
            "the listing keeps its selection without the keys"
        );
        assert_ne!(
            colors(&harness, "beta.txt").1,
            focus_bg(),
            "the listing gives up its ground with the keys"
        );
        Ok(())
    }

    #[test]
    fn a_focused_view_takes_the_listing_background() -> anyhow::Result<()> {
        let root = tempdir()?;
        let browsed = root.path().join("browse");
        fs::create_dir_all(browsed.join("alpha"))?;
        fs::write(browsed.join("alpha").join("inner.txt"), "")?;
        fs::write(browsed.join("beta.txt"), "first line\n")?;
        let mut harness = crate::test_support::glyph_browser(&browsed, 60, 10)?;
        harness.render()?;
        let background = |harness: &Harness, text: &str| {
            crate::test_support::colors_of(harness, text)
                .expect("the text renders")
                .1
        };
        let accent = background(&harness, "alpha/");

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.focus_view(context)
        })?;
        harness.render()?;
        assert_eq!(
            background(&harness, "inner.txt"),
            focus_bg(),
            "the directory view takes the background"
        );
        assert_ne!(
            background(&harness, "beta.txt"),
            focus_bg(),
            "the listing gives it up"
        );
        assert_eq!(
            background(&harness, "alpha/"),
            accent,
            "the listing keeps its selection"
        );

        // The text view takes it behind its text and in the rows below.
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "beta.txt".into())
        })?;
        harness.render()?;
        assert_eq!(background(&harness, "first line"), focus_bg());
        let widths = column_widths(&harness);
        let below = harness
            .buf()
            .get(Point {
                x: widths[0] + widths[1] + 3,
                y: 6,
            })
            .expect("the row renders")
            .style
            .bg;
        assert_eq!(below, focus_bg(), "the rows below the text take it");

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.exit_view(context)
        })?;
        harness.render()?;
        assert_eq!(
            background(&harness, "alpha/"),
            focus_bg(),
            "the listing takes it back"
        );
        assert_ne!(
            background(&harness, "first line"),
            focus_bg(),
            "the view gives it up"
        );
        Ok(())
    }

    #[test]
    fn a_focused_view_gives_an_attached_pane_the_listing_background() -> anyhow::Result<()> {
        use canopy::{NodeId, error::Result};
        use canopy_widgets::{DiffView, diff::DiffModel};

        use crate::{PaneFooter, PaneKeys, View};

        let root = tempdir()?;
        let browsed = root.path().join("browse");
        fs::create_dir(&browsed)?;
        fs::write(browsed.join("beta.txt"), "")?;
        let mut harness = crate::test_support::glyph_browser(&browsed, 60, 10)?;
        harness.render()?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| -> Result<()> {
            let view = DiffView::new(DiffModel::from_texts("old line\n", "new line\n"));
            let pane: NodeId = context.create_detached(view)?.into();
            selector.provide_view(
                context,
                View::Diff,
                pane,
                PaneFooter::default(),
                PaneKeys::View,
            )?;
            selector.set_view_applies(View::Diff, true);
            selector.sync_views(context)
        })?;
        harness.render()?;
        let background = |harness: &Harness, text: &str| {
            crate::test_support::colors_of(harness, text)
                .expect("the text renders")
                .1
        };
        // A cell in the pane's area below the diff's rows.
        let below = |harness: &Harness| {
            let widths = column_widths(harness);
            harness
                .buf()
                .get(Point {
                    x: widths[0] + widths[1] + 3,
                    y: 7,
                })
                .expect("the row renders")
                .style
                .bg
        };
        assert_ne!(background(&harness, "new line"), focus_bg());

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.focus_view(context)
        })?;
        harness.render()?;
        assert_eq!(
            background(&harness, "new line"),
            focus_bg(),
            "the pane's rows take the background"
        );
        assert_eq!(below(&harness), focus_bg(), "the rows below them take it");

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.exit_view(context)
        })?;
        harness.render()?;
        assert_ne!(
            background(&harness, "new line"),
            focus_bg(),
            "the pane gives it up"
        );
        assert_ne!(below(&harness), focus_bg());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn metadata_colours_the_parts_of_a_value_apart() -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;

        use crate::Column;

        let root = tempdir()?;
        let path = root.path().join("big.txt");
        fs::write(&path, vec![b'x'; 3_481])?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        fs::write(root.path().join("aaa.txt"), "")?;
        let mut harness = browser(root.path(), 90, 10)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_column(context, Column::Permissions, true)?;
            browser.set_column(context, Column::Size, true)
        })?;
        harness.render()?;

        // The first match after the name, in the row that names it.
        let fg_of = |harness: &Harness, text: &str| {
            let lines = harness.tbuf().lines();
            let (row, line) = lines
                .iter()
                .enumerate()
                .find(|(_, line)| line.contains("big.txt"))
                .expect("the row renders");
            let name = line.find("big.txt").expect("the name renders");
            let at = name + line[name..].find(text).expect("the cell renders");
            harness
                .buf()
                .get(Point {
                    x: u32::try_from(line[..at].chars().count()).expect("fits"),
                    y: u32::try_from(row).expect("fits"),
                })
                .expect("the cell renders")
                .style
                .fg
        };
        let palette = themes::default_dark();
        assert_eq!(fg_of(&harness, "r"), palette.yellow, "read is yellow");
        assert_eq!(fg_of(&harness, "w"), palette.red, "write is red");
        assert_eq!(
            fg_of(&harness, "-"),
            palette.faint_fg,
            "an unset bit recedes"
        );
        assert_eq!(fg_of(&harness, "3.4"), palette.green, "the number is green");
        assert_eq!(
            fg_of(&harness, "k"),
            palette.green.mix(palette.bg, UNIT_FADE, Mix::Rgb),
            "the unit fades in the same hue"
        );
        Ok(())
    }
}
