use std::mem::size_of;

use canopy::{
    ViewContext, Widget,
    error::Result,
    geom::Size,
    icon::{IconProvider, IconRaster, IconRequest},
    layout::{CanvasContext, Layout},
    render::{GraphicsCapabilities, PLACEHOLDER_CHAR},
    style::PartialStyle,
    testing::harness::Harness,
};
use canopy_widgets::highlight;

use super::*;
use crate::{
    document::{ParseLimits, parse_document},
    source_store::SourceStore,
};

fn document(text: &str) -> Arc<DocumentSnapshot> {
    let source = SourceStore::complete(text).unwrap().snapshot();
    Arc::new(parse_document(&source, &ParseLimits::default(), None))
}
fn prepared(text: &str, width: u32) -> PresentationSnapshot {
    PresentationSnapshot::prepare(
        document(text),
        GeometryKey {
            width,
            spacing: 0,
            ..Default::default()
        },
        None,
        &Supplied::default(),
    )
}
fn row_text(p: &PresentationSnapshot, row: u32) -> String {
    p.row(row)
        .unwrap()
        .runs
        .iter()
        .map(|r| r.text.as_str())
        .collect()
}

#[test]
fn heading_inline_roles_link_hits_and_copy_have_independent_expected_values() {
    let p = prepared(
        "# Title\n\nalpha **bold** [site](https://example.com)\n",
        40,
    );
    // The title draws in two rows of big text, with no underline.
    assert_eq!(row_text(&p, 2), "alpha bold site");
    assert!(
        p.row(2)
            .unwrap()
            .runs
            .iter()
            .any(|r| r.role == "markdown/strong" && r.text == "bold")
    );
    let hit = p.hit(Point { x: 13, y: 2 }).unwrap();
    assert!(hit.object.is_some());
    assert_eq!(
        hit.reading,
        Some(ReadingPosition {
            unit_id: p.document.units[1].id,
            offset: 11
        })
    );
    let selection = ReadingRange {
        start: ReadingPosition {
            unit_id: p.document.units[0].id,
            offset: 0,
        },
        end: ReadingPosition {
            unit_id: p.document.units[1].id,
            offset: 15,
        },
    };
    assert_eq!(
        p.document.copy_range(&selection).as_deref(),
        Some("Title\n\nalpha bold site")
    );
}

#[test]
fn enclosing_inline_styles_preserve_link_hit_targets() {
    for text in [
        "**[site](https://example.test)**",
        "*[site](https://example.test)*",
        "~~[site](https://example.test)~~",
    ] {
        let p = prepared(text, 40);
        let object = p.document.objects[0].id;
        let row = p.row(0).unwrap();
        let run = row.runs.iter().find(|run| run.text == "site").unwrap();
        for x in run.x..run.x + run.width {
            assert_eq!(p.hit(Point { x, y: 0 }).unwrap().object, Some(object));
        }
    }
}

#[test]
fn word_wrap_hanging_lists_and_quote_rails_survive_continuations() {
    let p = prepared("> - alpha beta gamma delta\n", 18);
    let rows = (0..p.height()).map(|i| row_text(&p, i)).collect::<Vec<_>>();
    assert!(rows.len() >= 2);
    assert!(rows[0].contains('•'));
    assert!(rows.iter().all(|row| row.contains('│')));
    assert!(rows.iter().any(|row| row.contains("alpha")));
    assert!(rows.iter().any(|row| row.contains("delta")));
}

#[test]
fn regression_the_drawn_bullet_is_the_block_marker() {
    for text in [
        "> - a\n",
        "- > - a\n",
        "> > - a\n",
        "- a\n  - b\n    - c\n      - d\n",
    ] {
        let doc = document(text);
        for block in doc
            .blocks
            .iter()
            .filter(|block| block.list_marker.is_some())
        {
            let prefix = block_prefix(block, true, GlyphPreset::Unicode);
            let (drawn, _) = prefix.parts.last().expect("a list item has a marker");
            assert_eq!(
                drawn.trim_end(),
                block.list_marker.as_deref().unwrap(),
                "{text:?}"
            );
        }
    }
}

#[test]
fn soft_breaks_wrap_as_prose_while_hard_breaks_keep_logical_rows() {
    let p = prepared("soft\nline\n\nhard  \nbreak\n", 40);
    assert_eq!(row_text(&p, 0), "soft line");
    assert_eq!(row_text(&p, 1), "hard");
    assert_eq!(row_text(&p, 2), "break");
    assert_eq!(p.document.units[0].text, "soft\nline");
}

#[test]
fn narrow_unicode_tabs_and_controls_progress_and_never_overflow() {
    for width in [0, 1, 2, 3, 4, 8, 20] {
        let p = prepared("界👩‍💻e\u{301}\t\u{1b}[31m a\u{202e}b\n", width);
        assert!(p.height() < 100);
        for y in 0..p.height() {
            for run in &p.row(y).unwrap().runs {
                assert!(run.x.saturating_add(run.width) <= width, "{width}: {run:?}");
                assert!(!run.text.chars().any(|c| c.is_control() || c == '\u{202e}'));
            }
        }
    }
    let p = prepared("a界b\n", 3);
    let hit = p.hit(Point { x: 1, y: 1 }).unwrap().reading.unwrap();
    assert_eq!(
        hit.offset, 1,
        "second cell of CJK maps to the whole grapheme"
    );
}

#[test]
fn code_cards_show_every_line_clip_wide_ones_and_keep_atomic_payload() {
    let p = prepared("```unknown\nabcdefghijk\n2\n3\n4\n5\n6\n7\n```\n", 10);
    assert_eq!(p.height(), 8, "the label, then every payload line");
    assert!(row_text(&p, 1).ends_with('…'), "a wide line clips");
    assert_eq!(row_text(&p, 7).trim_end(), "7", "no line is left out");
    let id = p.document.units[0].id;
    let range = ReadingRange {
        start: ReadingPosition {
            unit_id: id,
            offset: 1,
        },
        end: ReadingPosition {
            unit_id: id,
            offset: 2,
        },
    };
    assert_eq!(
        p.document.copy_range(&range).as_deref(),
        Some("abcdefghijk\n2\n3\n4\n5\n6\n7\n")
    );
    let span = p.reading_span(&range).unwrap();
    assert!(overlaps(&span, p.unit_index(id).unwrap(), &WHOLE_UNIT));
}

#[test]
fn geometry_reuses_blocks_but_glyph_changes_reprepare() {
    let document = document("# Reuse\n\nparagraph\n");
    let a = PresentationSnapshot::prepare(
        document.clone(),
        GeometryKey::default(),
        None,
        &Supplied::default(),
    );
    let b =
        PresentationSnapshot::prepare(document.clone(), a.geometry, Some(&a), &Supplied::default());
    assert_eq!(b.stats.prepared_blocks, 0);
    assert_eq!(b.stats.reused_blocks, 2);
    assert!(Arc::ptr_eq(&a.blocks[0].rows, &b.blocks[0].rows));
    assert_eq!(
        a.derived_bytes(),
        b.derived_bytes(),
        "reused layouts retain the same conservative accounting"
    );
    let c = PresentationSnapshot::prepare(
        document,
        GeometryKey {
            glyphs: GlyphPreset::Ascii,
            ..a.geometry
        },
        Some(&a),
        &Supplied::default(),
    );
    assert_eq!(c.stats.reused_blocks, 0);
    let underline = row_text(&c, 1);
    assert!(!underline.is_empty() && underline.chars().all(|c| c == '='));
}

#[test]
fn headings_show_markers_and_underline_the_top_three_levels() {
    let p = prepared(
        "para\n\n## Sub `code`\n\n### Three\n\n#### Four *it*\n\n###### Six\n",
        40,
    );
    let roles = |row: u32| {
        p.row(row)
            .unwrap()
            .runs
            .iter()
            .map(|r| (r.text.clone(), r.role))
            .collect::<Vec<_>>()
    };
    // Each heading after the first block takes an extra row above.
    assert_eq!(row_text(&p, 0), "para");
    assert_eq!(row_text(&p, 1), "");
    assert_eq!(
        roles(2),
        [
            ("## ".into(), "markdown/h2/marker"),
            ("Sub ".into(), "markdown/h2"),
            ("code".into(), "markdown/h2/inline-code")
        ]
    );
    assert_eq!(row_text(&p, 3), "━".repeat(11));
    assert_eq!(row_text(&p, 4), "");
    assert_eq!(row_text(&p, 5), "### Three");
    assert_eq!(row_text(&p, 6), "─".repeat(9));
    assert_eq!(row_text(&p, 7), "");
    assert_eq!(
        roles(8),
        [
            ("#### ".into(), "markdown/h4/marker"),
            ("Four ".into(), "markdown/h4"),
            ("it".into(), "markdown/h4/emphasis")
        ]
    );
    // Below the third level, no underline follows.
    assert_eq!(row_text(&p, 9), "");
    assert_eq!(
        roles(10),
        [
            ("###### ".into(), "markdown/h6/marker"),
            ("Six".into(), "markdown/h6")
        ]
    );
}

#[test]
fn a_first_level_heading_draws_in_big_text_that_reads_as_the_heading() {
    let big = |text: &str, width: u32, mosaic: Tier, glyphs: GlyphPreset| {
        PresentationSnapshot::prepare(
            document(text),
            GeometryKey {
                width,
                spacing: 0,
                mosaic,
                glyphs,
                ..Default::default()
            },
            None,
            &Supplied::default(),
        )
    };
    // Octants draw the title in two rows; every one reads as the heading.
    let p = big("# Title\n", 40, Tier::Full, GlyphPreset::Unicode);
    for row in 0..2 {
        let runs = &p.row(row).unwrap().runs;
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].reading, Some(0..5));
        assert!(!runs[0].text.contains("Title"));
    }
    assert_eq!(p.row_for_unit(p.document.units[0].id, 3), 0);
    // Half blocks take more rows.
    let p = big("# Title\n", 40, Tier::Blocks, GlyphPreset::Unicode);
    assert!(
        row_text(&p, 2)
            .chars()
            .all(|c| matches!(c, '▀' | '▄' | '█' | ' '))
    );
    // A title too wide for the view wraps in big text: lines two rows high,
    // one blank row apart, each row in the view and read as the heading.
    let wide = format!("# {}\n", "Wide ".repeat(12));
    let p = big(&wide, 40, Tier::Full, GlyphPreset::Unicode);
    let heading = p.row(0).unwrap().runs[0].reading.clone();
    assert!(heading.is_some());
    assert_eq!(row_text(&p, 2), "");
    for row in [0, 1, 3, 4] {
        let runs = &p.row(row).unwrap().runs;
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].reading, heading);
        assert!(!runs[0].text.contains("Wide"));
        assert!(row_text(&p, row).chars().count() <= 40);
    }
    // ASCII keeps the text heading.
    let p = big("# Title\n", 40, Tier::Full, GlyphPreset::Ascii);
    assert_eq!(row_text(&p, 0), "# Title");
}

#[test]
fn a_wrapped_heading_hangs_under_its_text_and_is_underlined_to_its_widest_line() {
    let p = prepared("## alphabet beta gamma\n", 19);
    assert_eq!(row_text(&p, 0).trim_end(), "## alphabet beta");
    assert_eq!(row_text(&p, 1), "   gamma");
    // The trailing space of the wrapped line is not underlined.
    assert_eq!(row_text(&p, 2), "━".repeat(16));
}

#[test]
fn derived_layout_accounting_excludes_the_retained_large_source_payload() {
    let p = prepared(&format!("```\n{}\n```\n", "x".repeat(400_000)), 80);
    assert!(p.document.source.len() > 400_000);
    assert!(p.derived_bytes() > size_of::<PresentationSnapshot>());
    assert!(
        p.derived_bytes() < 64 * 1024,
        "a clipped card's derived layout excludes its retained semantic/source payload"
    );
}

#[cfg(feature = "syntax")]
#[test]
fn cumulative_syntax_payload_budget_obeys_zero_and_n_minus_one_n_n_plus_one() {
    let payload = "let a = 1;\n";
    let doc = document(&format!("```rust\n{payload}```\n\n```rust\n{payload}```\n"));
    let total = 2 * payload.len();
    for limit in [0, total - 1, total, total + 1] {
        let p = PresentationSnapshot::prepare(
            doc.clone(),
            GeometryKey {
                width: 120,
                syntax_limit: limit,
                spacing: 0,
                ..Default::default()
            },
            None,
            &Supplied::default(),
        );
        let reserved = if limit == 0 {
            0
        } else if limit < total {
            payload.len()
        } else {
            total
        };
        assert_eq!(p.stats.syntax_bytes, reserved);
        let limited = p.blocks[1].rows[0]
            .runs
            .iter()
            .any(|run| run.text.contains("plain: syntax limit"));
        assert_eq!(limited, limit < total);
        let styled = p.blocks[1]
            .rows
            .iter()
            .flat_map(|r| &r.runs)
            .any(|run| run.syntax.is_some());
        assert_eq!(styled, limit >= total);
        let cached =
            PresentationSnapshot::prepare(doc.clone(), p.geometry, Some(&p), &Supplied::default());
        assert_eq!(cached.stats.syntax_bytes, reserved);
        assert_eq!(cached.stats.reused_blocks, 2);
    }
}

#[test]
fn source_anchors_use_verified_source_bytes_and_hidden_syntax_falls_back() {
    let p = prepared(
        "# Heading\n\n**bold** and [label](https://example.com)\n\nplain words wrap here\n",
        16,
    );
    assert_eq!(p.source_at_row(0), Some(2));
    let formatted = &p.document.units[1];
    let row = p.row_for_unit(formatted.id, 5);
    assert_eq!(p.source_at_row(row), Some(formatted.source.start));
    assert_eq!(
        p.row_for_source(formatted.source.start + 2),
        p.row_for_unit(formatted.id, 0)
    );
    let plain = &p.document.units[2];
    let row = p.row_for_unit(plain.id, 12);
    let source = p.source_at_row(row).unwrap();
    assert!(p.document.source.text().is_char_boundary(source));
    assert_eq!(p.row_for_source(source), row);
}

#[test]
fn ascii_preset_uses_ascii_for_all_generated_decoration() {
    let doc = document("# Title\n\n- item\n\n```unknown\n1234567890123456789\n```\n");
    let p = PresentationSnapshot::prepare(
        doc,
        GeometryKey {
            width: 18,
            glyphs: GlyphPreset::Ascii,
            spacing: 0,
            ..Default::default()
        },
        None,
        &Supplied::default(),
    );
    for row in 0..p.height() {
        for run in &p.row(row).unwrap().runs {
            if run.reading.is_none() {
                assert!(run.text.is_ascii(), "{}", run.text);
            }
        }
    }
}

struct Preview {
    prepared: PresentationSnapshot,
    overlays: PaintOverlays,
    last: PaintStats,
}
impl Widget for Preview {
    fn layout(&self) -> Layout {
        Layout::fill()
    }
    fn canvas(&self, content: Size, _: &CanvasContext) -> Size {
        Size::new(content.w, self.prepared.height().max(content.h))
    }
    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let view = ctx.view();
        self.last = self.prepared.paint(
            render,
            Rect::new(view.scroll.x, view.scroll.y, view.content.w, view.content.h),
            &self.overlays,
        )?;
        Ok(())
    }
}
fn mounted(
    prepared: PresentationSnapshot,
    overlays: PaintOverlays,
    width: u32,
    height: u32,
) -> Harness {
    Harness::builder(Preview {
        prepared,
        overlays,
        last: PaintStats::default(),
    })
    .configure(|setup| {
        setup.widget_styles(style_rules);
        setup.widget_styles(highlight::style_rules);
        Ok(())
    })
    .size(width, height)
    .build()
    .unwrap()
}

#[test]
fn mounted_visible_paint_is_bounded_and_selection_styles_actual_glyphs() {
    let p = prepared(&("alpha beta\n\n".repeat(1000)), 24);
    let unit = p.document.units[0].id;
    let overlays = PaintOverlays {
        selection: Some(ReadingRange {
            start: ReadingPosition {
                unit_id: unit,
                offset: 0,
            },
            end: ReadingPosition {
                unit_id: unit,
                offset: 5,
            },
        }),
        ..Default::default()
    };
    let mut h = mounted(p, overlays, 24, 4);
    h.render().unwrap();
    assert!(h.tbuf().contains_text("  alpha beta"));
    h.with_root_widget_context(|root: &mut Preview, _| {
        assert_eq!(root.last.rows, 4);
        assert!(root.last.graphemes < 80);
        Ok(())
    })
    .unwrap();
    let selected = h.canopy.style().resolve("markdown/selection");
    assert!(
        h.tbuf()
            .contains_text_style("alpha", &PartialStyle::new().bg(selected.bg))
    );
}

#[test]
fn search_overlay_marks_only_matched_prose_graphemes() {
    let p = prepared("alpha beta\n", 24);
    let unit = p.document.units[0].id;
    let at = |offset| ReadingPosition {
        unit_id: unit,
        offset,
    };
    let overlays = PaintOverlays {
        search: vec![ReadingRange {
            start: at(10),
            end: at(6),
        }],
        ..Default::default()
    };
    let mut h = mounted(p, overlays, 24, 2);
    h.render().unwrap();
    let search = h.canopy.style().resolve(view_search::MATCH);
    let marked = PartialStyle::new().bg(search.bg);
    assert!(h.tbuf().contains_text_style("beta", &marked));
    assert!(!h.tbuf().contains_text_style("alpha", &marked));
}

#[test]
fn the_current_match_paints_apart_from_the_others() {
    let p = prepared("alpha beta alpha\n\n```\nalpha code\n```\n", 40);
    let prose = p.document.units[0].id;
    let code = p.document.units[1].id;
    let range = |unit_id, start, end| ReadingRange {
        start: ReadingPosition {
            unit_id,
            offset: start,
        },
        end: ReadingPosition {
            unit_id,
            offset: end,
        },
    };
    let overlays = PaintOverlays {
        search: vec![range(prose, 0, 5), range(prose, 11, 16), range(code, 0, 5)],
        search_current: Some(1),
        ..Default::default()
    };
    let mut h = mounted(p, overlays, 40, 8);
    h.render().unwrap();
    let bg = |role| h.canopy.style().resolve(role).bg.solid_color().unwrap();
    let (current, other) = (bg(view_search::CURRENT), bg(view_search::MATCH));
    assert_ne!(current, other);
    // The background of the cell `skip` columns into the first `text` shown.
    let at = |text: &str, skip: u32| {
        let Point { x, y } = h.locate(text).unwrap().tl;
        h.buf().get(Point::new(x + skip, y)).unwrap().style.bg
    };
    assert_eq!(at("alpha beta alpha", 0), other);
    assert_ne!(at("alpha beta alpha", 6), other);
    assert_eq!(at("alpha beta alpha", 11), current);
    // A match in a code line marks its own text, not the whole card.
    assert_eq!(at("alpha code", 0), other);
    assert_ne!(at("alpha code", 6), other);
}

#[test]
fn object_cursor_shares_one_ground_without_a_bar_of_its_own() {
    let p = prepared(
        "see [the guide](https://x) now\n\n```\nlet a\n\nlet b\n```\n",
        24,
    );
    let link = p.blocks[0]
        .rows
        .iter()
        .flat_map(|row| &row.runs)
        .find_map(|run| run.object)
        .unwrap();
    let card = p.blocks[1].object.unwrap();
    let card_start = p.blocks[1].start;
    let mut h = mounted(
        p,
        PaintOverlays {
            active_object: Some(link),
            ..Default::default()
        },
        24,
        8,
    );
    h.render().unwrap();
    let object = h.canopy.style().resolve("markdown/object");
    let ground = PartialStyle::new().bg(object.bg.clone());
    let margin = |h: &Harness, y| h.buf().get(Point { x: 0, y }).unwrap().clone();
    assert!(h.tbuf().contains_text_style("the guide", &ground));
    assert!(!h.tbuf().contains_text_style("see", &ground));
    assert_eq!(margin(&h, 0).ch, ' ', "only the block cursor has a bar");

    // A card takes the ground across every row, blank code lines included.
    h.with_root_widget_context(|preview: &mut Preview, _| {
        preview.overlays.active_object = Some(card);
        Ok(())
    })
    .unwrap();
    h.render().unwrap();
    assert!(h.tbuf().contains_text_style("let a", &ground));
    assert!(!h.tbuf().contains_text_style("the guide", &ground));
    let object = object.resolve_solid().unwrap();
    for y in card_start..card_start + 3 {
        let cell = h.buf().get(Point { x: 3, y }).unwrap().clone();
        assert_eq!(cell.style.bg, object.bg, "row {y}");
    }
}

#[test]
fn block_cursor_bars_its_rows_or_takes_a_ground_without_a_margin() {
    let text = "para\n\n## Head\n\n> quoted\n> lines\n";
    let rows = |width| {
        let p = PresentationSnapshot::prepare(
            document(text),
            GeometryKey {
                width,
                ..Default::default()
            },
            None,
            &Supplied::default(),
        );
        let rows: Vec<_> = p
            .document
            .units
            .iter()
            .map(|unit| p.content_rows(unit.id).unwrap())
            .collect();
        (p, rows)
    };
    let (p, content) = rows(24);
    // A paragraph's spacing row and a heading's blank row above it are not
    // content; a heading's underline is.
    assert_eq!(content, [0..1, 3..5, 6..7]);
    let mut h = mounted(
        p,
        PaintOverlays {
            block_rows: Some(content[1].clone()),
            ..Default::default()
        },
        24,
        10,
    );
    h.render().unwrap();
    let bar = h
        .canopy
        .style()
        .resolve("markdown/block/bar")
        .resolve_solid()
        .unwrap();
    for y in 0..9 {
        let cell = h.buf().get(Point { x: 0, y }).unwrap().clone();
        if content[1].contains(&y) {
            assert_eq!((cell.ch, cell.style.fg), ('▌', bar.fg), "row {y}");
        } else {
            assert_eq!(cell.ch, ' ', "row {y}");
        }
    }

    // With no margin, the marked rows take the cursor's ground instead.
    let (p, content) = rows(3);
    let mut h = mounted(
        p,
        PaintOverlays {
            block_rows: Some(content[0].clone()),
            ..Default::default()
        },
        3,
        6,
    );
    h.render().unwrap();
    let ground = h
        .canopy
        .style()
        .resolve("markdown/block")
        .resolve_solid()
        .unwrap()
        .bg;
    for y in 0..6 {
        let cell = h.buf().get(Point { x: 0, y }).unwrap().clone();
        assert_eq!(cell.style.bg == ground, content[0].contains(&y), "row {y}");
    }
}

#[test]
fn spacing_rows_hit_nothing_even_below_a_card() {
    let p = PresentationSnapshot::prepare(
        document("```\ncode\n```\n\n# Head\n"),
        GeometryKey {
            width: 24,
            ..Default::default()
        },
        None,
        &Supplied::default(),
    );
    let card = p.content_rows(p.document.units[0].id).unwrap();
    let head = p.content_rows(p.document.units[1].id).unwrap();
    assert!(
        p.hit(Point {
            x: 3,
            y: card.start
        })
        .is_some()
    );
    // The card's spacing row, and the heading's blank row above it.
    for y in card.end..head.start {
        assert!(p.hit(Point { x: 3, y }).is_none(), "row {y}");
    }
}

#[test]
fn mounted_table_uses_shared_grid_and_keeps_full_atomic_copy() {
    let p = prepared("| A | B |\n| - | - |\n| one | two |\n", 30);
    assert!(p.blocks[0].extra.table().is_some());
    let id = p.document.units[0].id;
    let range = ReadingRange {
        start: ReadingPosition {
            unit_id: id,
            offset: 0,
        },
        end: ReadingPosition {
            unit_id: id,
            offset: 1,
        },
    };
    assert_eq!(
        p.document.copy_range(&range).as_deref(),
        Some("A\tB\none\ttwo")
    );
    let mut h = mounted(p, PaintOverlays::default(), 30, 5);
    h.render().unwrap();
    assert!(h.tbuf().contains_text("one │ two"));
    h.with_root_widget_context(|root: &mut Preview, _| {
        assert_eq!(root.last.tables, 1);
        Ok(())
    })
    .unwrap();
}

#[test]
fn table_preview_wraps_long_values_within_the_reading_width() {
    let p = prepared(
        "| Key | Notes |\n| - | - |\n| a | one two three four five six seven |\n| b | short |\n",
        24,
    );
    let block = &p.blocks[0];
    let preview = block.extra.table().unwrap();
    assert!(preview.flow.is_some());
    // Header and its rule, three wrapped lines, a row rule, and the short
    // row.
    assert_eq!(preview.height, 7);
    let mut h = mounted(p, PaintOverlays::default(), 24, 8);
    h.render().unwrap();
    for line in [
        "Key │ Notes",
        "━━━━┿━━━━",
        "a   │ one two three",
        "    │ four five six",
        "────┼────",
        "b   │ short",
    ] {
        assert!(h.tbuf().contains_text(line), "missing {line:?}");
    }
}

#[test]
fn scrolled_document_rows_paint_in_viewport_coordinates() {
    use canopy::layout::ScrollOp;
    let p = prepared("first\n\nsecond\n\nthird\n\nfourth\n\nfifth\n", 24);
    let mut h = mounted(p, PaintOverlays::default(), 24, 2);
    h.render().unwrap();
    h.with_root_widget_context(|_: &mut Preview, ctx| {
        ctx.scroll(ScrollOp::To(Point { x: 0, y: 2 }));
        Ok(())
    })
    .unwrap();
    h.render().unwrap();
    assert!(h.tbuf().contains_text("third"));
    assert!(h.tbuf().contains_text("fourth"));
    assert!(!h.tbuf().contains_text("first"));
}

#[test]
fn scrolled_inline_table_does_not_repeat_its_header() {
    use canopy::layout::ScrollOp;
    let p = prepared(
        "| Header | Value |\n| - | - |\n| first | one |\n| second | two |\n| third | three |\n",
        30,
    );
    let mut h = mounted(p, PaintOverlays::default(), 30, 2);
    h.render().unwrap();
    // The label, the header, and its rule precede the first body row.
    h.with_root_widget_context(|_: &mut Preview, ctx| {
        ctx.scroll(ScrollOp::To(Point { x: 0, y: 4 }));
        Ok(())
    })
    .unwrap();
    h.render().unwrap();
    assert!(h.tbuf().contains_text("second"));
    assert!(h.tbuf().contains_text("third"));
    assert!(!h.tbuf().contains_text("Header"));
}

#[cfg(feature = "syntax")]
#[test]
fn palette_switch_recolors_prepared_code_without_reflow_or_losing_font_attributes() {
    use canopy::style::{Attr, AttrSet, themes};
    let p = prepared("```rust\nlet value = 1; // note\n```\n", 42);
    let rows = p.blocks[0].rows.clone();
    let mut harness = mounted(p, PaintOverlays::default(), 42, 5);
    for palette in [
        themes::default_dark(),
        themes::solarized_light(),
        themes::default_dark(),
    ] {
        harness
            .with_root_widget_context(|_: &mut Preview, ctx| {
                ctx.set_theme(palette);
                Ok(())
            })
            .unwrap();
        harness.render().unwrap();
        let keyword = harness.canopy.style().resolve("syntax/keyword/plain");
        let card = harness.canopy.style().resolve("markdown/card");
        assert!(
            harness
                .tbuf()
                .contains_text_style("let", &PartialStyle::new().fg(keyword.fg).bg(card.bg))
        );
        assert!(harness.tbuf().contains_text_style(
            "// note",
            &PartialStyle::new().attrs(AttrSet::new(Attr::Italic))
        ));
        harness
            .with_root_widget_context(|preview: &mut Preview, _| {
                assert!(Arc::ptr_eq(&rows, &preview.prepared.blocks[0].rows));
                let reused = PresentationSnapshot::prepare(
                    preview.prepared.document.clone(),
                    preview.prepared.geometry,
                    Some(&preview.prepared),
                    &Supplied::default(),
                );
                assert_eq!(reused.stats.reused_blocks, 1);
                assert_eq!(reused.stats.prepared_blocks, 0);
                assert!(Arc::ptr_eq(&rows, &reused.blocks[0].rows));
                Ok(())
            })
            .unwrap();
    }
}

#[test]
fn table_preview_keeps_every_row_and_marks_cut_columns() {
    let mut source = String::from("| Key | One | Two | Three |\n| - | - | - | - |\n");
    let prose = "a sentence of prose that needs room to stay readable";
    for i in 0..12 {
        source.push_str(&format!("| k{i} | {prose} | {prose} | {prose} |\n"));
    }
    let p = prepared(&source, 50);
    let block = &p.blocks[0];
    let flow = block.extra.table().unwrap().flow.as_ref().unwrap();
    assert!(flow.cut());
    assert!(row_text(&p, block.start).contains(" of 4 columns"));
    let mut h = mounted(p, PaintOverlays::default(), 50, 80);
    h.render().unwrap();
    assert!(h.tbuf().contains_text("k11"));
    assert!(h.tbuf().contains_text("›"));
}

#[test]
fn source_cards_and_table_previews_show_every_line() {
    let html: String = (1..=9).map(|i| format!("<p>line {i}</p>\n")).collect();
    let p = prepared(&format!("<div>\n{html}</div>\n"), 40);
    let rows: Vec<String> = (0..p.height()).map(|row| row_text(&p, row)).collect();
    assert!(
        rows.iter().any(|row| row.contains("line 9")),
        "a source card shows its last line: {rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row.contains("more source")),
        "{rows:?}"
    );

    let long = "word ".repeat(60);
    let p = prepared(&format!("| a | b |\n| --- | --- |\n| k | {long}|\n"), 30);
    let flow = p
        .blocks
        .iter()
        .find_map(|block| block.extra.table()?.flow.clone())
        .expect("a flowed table");
    // Three hundred cells of value at most 30 wide need far more than the
    // four lines a preview once allowed.
    assert!(
        flow.height() > 12,
        "the value wraps in full: {}",
        flow.height()
    );
}

#[test]
fn cards_and_tables_label_only_what_their_formatting_cannot_show() {
    let rows = |p: &PresentationSnapshot| -> Vec<String> {
        (0..p.height()).map(|row| row_text(p, row)).collect()
    };
    let p = prepared("```\nplain\n```\n", 40);
    assert_eq!(
        p.height(),
        1,
        "a plain block is its line alone: {:?}",
        rows(&p)
    );
    let p = prepared("```rust\nfn main() {}\n```\n", 40);
    let shown = rows(&p);
    assert_eq!(shown[0].trim_end(), "rust", "the label names the language");
    assert!(
        !shown
            .iter()
            .any(|row| row.contains("lines") || row.contains("complete"))
    );

    let p = prepared("| a | b |\n| --- | --- |\n| 1 | 2 |\n", 40);
    assert!(
        !rows(&p).iter().any(|row| row.contains("table")),
        "{:?}",
        rows(&p)
    );
    assert_eq!(
        p.blocks[0].extra.table().unwrap().start,
        0,
        "the grid starts at the block's top"
    );

    let p = prepared("<div>\nraw\n</div>\n", 40);
    assert!(
        !rows(&p).iter().any(|row| row.contains("Unrendered")),
        "{:?}",
        rows(&p)
    );
}

#[test]
fn an_alert_rail_and_label_take_its_tone() {
    let p = prepared(
        "> [!caution]\n> risky words that wrap onto another line\n",
        24,
    );
    // Neighbouring cells of one style share a run.
    let first = |row: u32| {
        let run = &p.row(row).unwrap().runs[0];
        (run.text.clone(), run.role)
    };
    assert_eq!(
        first(0),
        ("│ CAUTION".to_owned(), "markdown/alert/caution"),
        "the rail and the label take the tone"
    );
    let (rail, role) = first(1);
    assert!(rail.starts_with('│'), "{rail:?}");
    assert_eq!(
        role, "markdown/alert/caution",
        "a wrapped line keeps the coloured rail"
    );
    let plain = prepared("> just a quote\n", 24);
    assert_eq!(
        plain.row(0).unwrap().runs[0].role,
        "markdown/structure",
        "an ordinary quote keeps a quiet rail"
    );
}

#[test]
fn a_wrapped_line_repeats_only_the_rails_of_its_prefix() {
    let rows = |text: &str| {
        let p = prepared(text, 24);
        (0..p.height())
            .map(|row| row_text(&p, row).trim_end().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        rows("> [!note] A|B\n> some words that wrap\n"),
        ["│ A|B some words that", "│     wrap"]
    );
    assert_eq!(
        rows("a[^x|y]\n\n[^x|y]: some words that wrap\n"),
        ["a[x|y]", "[x|y] some words that", "      wrap"]
    );
}

#[test]
fn an_alert_label_shows_above_what_holds_no_text() {
    let rows = |text: &str| {
        let p = prepared(text, 30);
        (0..p.content_height())
            .map(|row| row_text(&p, row).trim_end().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        rows("> [!warning]\n> ```\n> rm\n> ```\n"),
        ["│ WARNING", "│ rm"]
    );
    assert_eq!(
        rows("> [!note] Mind this\n> ***\n"),
        ["│ Mind this", "│ ━━━━━━━━━━━━━━━━━━━━━━━━"]
    );
    let heading = rows("> [!note]\n> # A\n");
    assert_eq!(heading[0], "│ NOTE", "{heading:?}");
    assert!(heading.len() > 2, "{heading:?}");
    let label = prepared("> [!warning]\n> ```\n> rm\n> ```\n", 30);
    assert_eq!(label.row(0).unwrap().ground, "markdown/text");
    assert!(
        label
            .row(0)
            .unwrap()
            .runs
            .iter()
            .all(|run| run.role == "markdown/alert/warning")
    );
}

/// An icon set that draws every icon as one opaque square.
struct Squares;

impl IconProvider for Squares {
    fn resolve(&mut self, _: IconRequest<'_>) -> Option<IconRaster> {
        Some(IconRaster {
            id: GraphicId::new(1).unwrap(),
            revision: 1,
            width: 1,
            height: 1,
            rgba: Arc::new(vec![255; 4]),
        })
    }
}

/// Mount `text` in a terminal that draws icons, with `overlays` over it.
fn with_icons(p: PresentationSnapshot, overlays: PaintOverlays) -> Harness {
    let mut h = mounted(p, overlays, 30, 4);
    h.canopy.set_icon_provider(Some(Box::new(Squares)));
    h.canopy.set_graphics(GraphicsCapabilities {
        kitty_placeholders: true,
        cell_pixels: Some((8, 16)),
    });
    h.render().unwrap();
    h
}

#[test]
fn the_icon_of_an_alert_label_stands_between_its_rail_and_its_text() {
    let p = prepared("> [!warning]\n> ```\n> rm\n> ```\n", 30);
    let h = with_icons(p, PaintOverlays::default());
    let cell = |x, y| h.buf().get(Point { x, y }).unwrap().ch;
    assert_eq!([cell(2, 0), cell(2, 1)], ['│', '│'], "\n{}", h.screen());
    assert_eq!([cell(4, 0), cell(5, 0)], [PLACEHOLDER_CHAR; 2]);
    assert_eq!(cell(6, 0), 'W');
}

#[test]
fn a_selection_and_a_match_show_over_the_icon_of_a_task() {
    let p = || prepared("- [x] done\n", 30);
    let unit = p().document.units[0].id;
    let at = |offset| ReadingPosition {
        unit_id: unit,
        offset,
    };
    let range = ReadingRange {
        start: at(0),
        end: at(8),
    };
    let icon = with_icons(p(), PaintOverlays::default());
    let x = icon.locate("done").unwrap().tl.x;
    assert_eq!(
        icon.buf().get(Point { x: x - 2, y: 0 }).unwrap().ch,
        PLACEHOLDER_CHAR
    );
    let selection = PaintOverlays {
        selection: Some(range.clone()),
        ..Default::default()
    };
    let search = |search_current| PaintOverlays {
        search: vec![range.clone()],
        search_current,
        ..Default::default()
    };
    for (overlays, role) in [
        (selection, "markdown/selection"),
        (search(Some(0)), view_search::CURRENT),
        (search(None), view_search::MATCH),
    ] {
        let h = with_icons(p(), overlays);
        let marked = h.canopy.style().resolve(role).bg;
        for x in x - 4..x + 2 {
            let cell = h.buf().get(Point { x, y: 0 }).unwrap();
            assert_eq!(
                Some(cell.style.bg),
                marked.solid_color(),
                "{role} column {x}"
            );
        }
    }
}

#[test]
fn each_cell_of_a_big_heading_reads_as_the_whole_heading() {
    let mut parts = Vec::new();
    // The bytes that draw a row can be as many as those of the title.
    for words in 1..60 {
        for word in ["title ", "日本語 "] {
            let title = word.repeat(words);
            let title = title.trim_end();
            let p = prepared(&format!("# {title}\n"), 40);
            for y in 0..p.content_height() {
                for x in 0..40 {
                    if let Some(reading) = p.hit(Point { x, y }).and_then(|hit| hit.reading)
                        && ![0, title.len()].contains(&reading.offset)
                    {
                        parts.push((title.len(), Point { x, y }, reading.offset));
                    }
                }
            }
        }
    }
    assert!(
        parts.is_empty(),
        "{} hits, such as {:?}",
        parts.len(),
        parts[0]
    );
}

/// Return those of `lines` that `p` does not show, with its screen.
fn unseen<'a>(p: PresentationSnapshot, lines: &[&'a str]) -> Option<(Vec<&'a str>, String)> {
    let screen = mounted(p, PaintOverlays::default(), 30, 4).screen();
    let unseen: Vec<_> = lines
        .iter()
        .copied()
        .filter(|line| !screen.contains(line))
        .collect();
    (!unseen.is_empty()).then_some((unseen, screen))
}

#[test]
fn a_label_takes_the_cells_it_draws() {
    let long = "a".repeat(20);
    let card = format!("> [!note] {long}\tbbbb\n> ```\n> code\n> ```\n");
    let unseen: Vec<_> = [
        // The text starts after the whole label.
        ("> [!note] a\tb\n> text\n", &["│ a   b text"][..]),
        ("> [!note] a\u{2067}b\n> text\n", &["│ a�b text"]),
        ("[^a\u{2067}b]: text\n", &["[a�b] text"]),
        // A tab that leaves no room for the word after it wraps the word.
        (&card, &[&long, "│ bbbb", "│ code"]),
    ]
    .into_iter()
    .filter_map(|(text, lines)| unseen(prepared(text, 30), lines))
    .collect();
    assert!(unseen.is_empty(), "{unseen:#?}");
}

/// Prepare an embed of a note that the host supplied as `text`, in a view of
/// `width` columns.
fn with_note(text: &str, width: u32) -> PresentationSnapshot {
    PresentationSnapshot::prepare(
        document("![[note]]\n"),
        GeometryKey {
            width,
            spacing: 0,
            ..Default::default()
        },
        None,
        &Supplied {
            embeds: HashMap::from([(
                "note".to_owned(),
                EmbedInfo::Text(vec![text.to_owned()].into()),
            )]),
            ..Supplied::default()
        },
    )
}

#[test]
fn a_supplied_note_wraps_at_the_cells_that_its_tabs_take() {
    let note = format!("{}\tbbbb", "a".repeat(20));
    assert_eq!(unseen(with_note(&note, 30), &["│ bbbb"]), None);
}

#[test]
fn a_zero_width_character_in_a_label_draws_as_one_mark() {
    let mut wrong = Vec::new();
    for c in ['\u{200b}', '\u{ad}', '\u{200e}', '\u{2060}', '\u{feff}'] {
        for (text, line) in [
            (format!("> [!note] a{c}b\n> text\n"), "│ a◌b text"),
            (format!("[^a{c}b]: text\n"), "[a◌b] text"),
            (format!("> [!note] a{c}b\n> ```\n> code\n> ```\n"), "│ a◌b "),
        ] {
            wrong.extend(unseen(prepared(&text, 30), &[line]).map(|unseen| (text, unseen)));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_tab_takes_its_column_in_its_own_wrapped_line() {
    let text = "alpha\tbeta gamma\tdelta eps x\ty";
    let lines = ["│ alpha   beta gamma  delta", "│ eps x   y"];
    let card = format!("> [!note] {text}\n> ```\n> code\n> ```\n");
    assert_eq!(unseen(prepared(&card, 30), &lines), None);
    assert_eq!(unseen(with_note(text, 30), &lines), None);
    let text = "alpha beta gamma delta eps x\ty";
    let lines = ["│ alpha beta gamma delta", "│ eps x   y"];
    let card = format!("> [!note] {text}\n> ```\n> code\n> ```\n");
    assert_eq!(unseen(prepared(&card, 30), &lines), None);
    assert_eq!(unseen(with_note(text, 30), &lines), None);
}

/// Wrap `value` and draw its lines in `room` cells as labels and notes did
/// before [`wrap_legible`]: wrap by the raw text, and then expand the tabs of
/// each line and mark its controls, up to the first that does not fit.
fn wrapped_raw(value: &str, width: u32, room: u32) -> Vec<String> {
    text::wrap(value, width)
        .iter()
        .map(|line| {
            let mut drawn = String::new();
            let mut col = 0;
            for g in text::graphemes(line) {
                let safe = safe(g, GlyphPreset::Unicode, col);
                let w = text::width(&safe);
                if col + w > room {
                    break;
                }
                drawn.push_str(&safe);
                col += w;
            }
            drawn
        })
        .collect()
}

/// Return the cells of `lines` that are not blank.
fn ink(lines: &[String]) -> u32 {
    lines
        .iter()
        .map(|line| text::width(&line.replace(' ', "")))
        .sum()
}

/// Return whether `lines` draw all of `source`, a line of text, in order, with
/// the text after each tab at the tab's stop in its own line. The blanks and
/// tabs at a wrap can go. Blanks after the last tab can also start the next
/// line or, where they are many, make an empty line, as they do in
/// [`text::wrap`].
fn keeps_stops(source: &str, lines: &[String]) -> bool {
    let rest = |at: usize, column: u32| -> String {
        lines.get(at).map_or(String::new(), |line| {
            text::slice_by_columns(line, column as usize, usize::MAX)
                .0
                .into_owned()
        })
    };
    let (mut at, mut column, mut blanks) = (0, 0, 0);
    for g in text::graphemes(source) {
        let ended = rest(at, column).trim_matches(' ').is_empty();
        if ended && matches!(g, " " | "\t") {
            blanks = if g == " " { blanks + 1 } else { 0 };
            continue;
        }
        if ended {
            at += 1;
            while blanks > 0 && lines.get(at).is_some_and(String::is_empty) {
                at += 1;
            }
            let next = rest(at, 0);
            let start = text::width(&next) - text::width(next.trim_start_matches(' '));
            if start > blanks {
                return false;
            }
            column = start;
        }
        blanks = 0;
        let safe = safe(g, GlyphPreset::Unicode, column);
        if !rest(at, column).starts_with(&safe) {
            return false;
        }
        column += text::width(&safe);
    }
    at + 1 == lines.len() && rest(at, column).trim_matches(' ').is_empty()
}

/// Return whether `lines` are the raw wrap of `line`, a line of text, or where
/// that loses text, a wrap that loses none.
fn line_draws_right(line: &str, lines: &[String], width: u32, room: u32) -> bool {
    let raw = wrapped_raw(line, width, room);
    if ink(&raw) == ink(&wrapped_raw(line, width, u32::MAX)) {
        return lines == raw;
    }
    // `text::wrap` itself draws a line too wide before it leaves one almost
    // empty: by one cell from a width of 39, by two from 64, by three from 81,
    // and by more beyond. No wrap need save the text of such a line.
    let overfills = width >= 39;
    let limit = if overfills { room } else { width };
    (overfills && lines == raw)
        || (lines.iter().all(|line| text::width(line) <= limit) && keeps_stops(line, lines))
}

/// Make a text of up to 14 parts: words, long words, words that about fill
/// `width` cells, wide and zero-width characters, blanks, tabs, form feeds, and
/// line breaks.
fn tabbed_text(random: &mut impl FnMut(usize) -> usize, width: usize) -> String {
    (0..1 + random(14))
        .map(|_| match random(26) {
            0..=7 => "abcdefghi"[..1 + random(9)].to_owned(),
            8 => "w".repeat(10 + random(50)),
            9 | 10 => "日本語".repeat(1 + random(4)),
            11 => ["\u{200b}", "\u{ad}", "\u{feff}", "\u{2067}", "e\u{301}"][random(5)].to_owned(),
            12 => ["-", "/", "\u{c}", "\n", "\n\u{c}\n"][random(5)].to_owned(),
            13..=18 => " ".to_owned(),
            19 => "  ".to_owned(),
            20 => "\t\t".to_owned(),
            21 | 22 => "v".repeat(1 + width.saturating_sub(12) + random(12)),
            _ => "\t".to_owned(),
        })
        .collect()
}

#[test]
fn a_text_that_fits_as_it_wraps_raw_draws_as_it_wraps_raw() {
    let mut state = 1_u64;
    let mut random = |n: usize| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) as usize % n
    };
    let mut wrong = Vec::new();
    // The width and the room, and of the texts, how many the raw wrap draws
    // whole, how many it clips, and how many now lose more than they did.
    let mut counts = Vec::new();
    for (width, room) in [
        (2, 2),
        (5, 5),
        (9, 9),
        (25, 25),
        (25, 28),
        (40, 40),
        (86, 86),
        (86, 88),
        (120, 120),
    ] {
        let (mut fitted, mut clipped, mut worse) = (0, 0, 0);
        for _ in 0..2500 {
            let value = tabbed_text(&mut random, width as usize);
            let raw = wrapped_raw(&value, width, room);
            let lines = wrap_legible(&value, width, room, GlyphPreset::Unicode);
            worse += u32::from(ink(&lines) < ink(&raw));
            let right = if ink(&raw) == ink(&wrapped_raw(&value, width, u32::MAX)) {
                fitted += 1;
                lines == raw
            } else {
                clipped += 1;
                let each: Vec<_> = value
                    .lines()
                    .map(|line| (line, wrap_legible(line, width, room, GlyphPreset::Unicode)))
                    .collect();
                each.iter()
                    .all(|(line, lines)| line_draws_right(line, lines, width, room))
                    && each
                        .into_iter()
                        .flat_map(|(_, lines)| lines)
                        .eq(lines.iter().cloned())
            };
            if !right {
                wrong.push((value, width, raw, lines));
            }
        }
        counts.push((width, room, fitted, clipped, worse));
    }
    wrong.sort_by_key(|(value, ..)| value.len());
    assert!(
        wrong.is_empty(),
        "{} wrong of {counts:?}, such as {:#?}",
        wrong.len(),
        &wrong[..wrong.len().min(3)]
    );
    let sound = |&(_, _, fitted, clipped, worse): &(u32, u32, u32, u32, u32)| {
        fitted > 500 && clipped > 100 && worse == 0
    };
    assert!(counts.iter().all(sound), "{counts:?}");
}

#[test]
fn a_tab_stays_with_the_word_that_a_wrap_moves() {
    let text = "configure everything ok\tyes";
    let lines = ["│ configure everything ", "│ ok  yes"];
    assert_eq!(unseen(with_note(text, 30), &lines), None);
    let card = format!("> [!note] {text}\n> ```\n> code\n> ```\n");
    assert_eq!(unseen(prepared(&card, 30), &lines), None);
}

#[test]
fn a_label_can_pass_the_prose_width_where_the_body_has_room() {
    let word = "c".repeat(82);
    let card = format!("> [!note] a\tb\t{word}\n> ```\n> code\n> ```\n");
    let p = prepared(&card, 120);
    let rows: Vec<_> = (0..p.content_height())
        .map(|row| row_text(&p, row))
        .collect();
    assert_eq!(rows, [&format!("│ a   b   {word}"), "│ code"]);
}

/// Return the text of the rows of `p`, without the blanks at their ends.
fn trimmed_rows(p: &PresentationSnapshot) -> Vec<String> {
    (0..p.content_height())
        .map(|row| row_text(p, row).trim_end().to_owned())
        .collect()
}

#[test]
fn a_note_loses_no_more_beside_a_tab_than_its_raw_wrap_does() {
    // `text::wrap` draws each long word in a line too wide with the word before
    // it, unless the raw text after its tab is in the line as well.
    let (c82, c66) = ("c".repeat(82), "c".repeat(66));
    let rows = [
        with_note(&format!("label {c82}\tbbb"), 91),
        with_note(&format!("aaa {c66}\tb"), 73),
    ]
    .map(|p| trimmed_rows(&p)[1..].join("\n"));
    assert_eq!(
        rows,
        [format!("│ label\n│ {c82}  bb"), format!("│ aaa\n│ {c66}")]
    );
}

#[test]
fn the_end_caret_follows_the_text_before_a_tab_that_the_edge_cuts() {
    let p = with_note(&format!("{}\t", "a".repeat(24)), 30);
    assert_eq!(p.end_caret(), Some(Point { x: 28, y: 1 }));
}

#[test]
fn a_line_of_a_form_feed_in_a_note_is_blank() {
    let p = with_note("one\n\u{c}\ntwo", 30);
    assert_eq!(trimmed_rows(&p), ["│ note", "│ one", "│", "│ two"]);
}

#[test]
fn a_long_run_of_tabs_wraps_in_one_pass() {
    // A pass for each tab would take minutes.
    let text = format!("a{}b", "\t".repeat(400_010));
    assert_eq!(
        wrap_legible(&text, 25, 25, GlyphPreset::Unicode),
        ["a", "b"]
    );
}

#[test]
fn the_label_of_a_marked_card_keeps_its_place_and_takes_the_mark() {
    let p = || prepared("> [!warning]\n> ```\n> rm\n> ```\n", 30);
    let document = p().document;
    let unit = &document.units[0];
    let at = |offset| ReadingPosition {
        unit_id: unit.id,
        offset,
    };
    let range = ReadingRange {
        start: at(0),
        end: at(unit.text.len()),
    };
    let search = |search_current| PaintOverlays {
        search: vec![range.clone()],
        search_current,
        ..Default::default()
    };
    let selection = PaintOverlays {
        selection: Some(range.clone()),
        ..Default::default()
    };
    for (overlays, role) in [
        (PaintOverlays::default(), "markdown/text"),
        (selection, "markdown/selection"),
        (search(Some(0)), view_search::CURRENT),
        (search(None), view_search::MATCH),
    ] {
        let mut plain = mounted(p(), overlays.clone(), 30, 4);
        plain.render().unwrap();
        for (h, icon) in [(with_icons(p(), overlays), 2), (plain, 0)] {
            let label = h.locate("WARNING").unwrap().tl;
            assert_eq!(label, Point { x: 4 + icon, y: 0 }, "{role}\n{}", h.screen());
            let cell = |x| h.buf().get(Point { x, y: 0 }).unwrap();
            for x in 4..4 + icon {
                assert_eq!(cell(x).ch, PLACEHOLDER_CHAR, "{role}");
            }
            let ground = |role: &str| h.canopy.style().resolve(role).bg.solid_color();
            assert_eq!(Some(cell(label.x).style.bg), ground(role), "{role}");
            assert_eq!(Some(cell(2).style.bg), ground("markdown/text"), "{role}");
        }
    }
}

#[test]
fn a_long_alert_label_leaves_the_line_to_the_text() {
    let p = prepared(
        "> [!note] A title of more words than half a line\n> the text\n",
        30,
    );
    let rows: Vec<_> = (0..p.content_height())
        .map(|row| row_text(&p, row).trim_end().to_owned())
        .collect();
    assert_eq!(
        rows,
        [
            "│ A title of more words",
            "│ than half a line",
            "│ the text"
        ]
    );
    let short = prepared("> [!note] A title\n> the text\n", 30);
    assert_eq!(row_text(&short, 0).trim_end(), "│ A title the text");
}

#[test]
fn a_table_or_an_image_lies_below_its_alert_label() {
    let table = prepared("> [!note]\n> | a |\n> | - |\n> | b |\n", 30);
    let unit = table.document.units[0].id;
    assert_eq!(row_text(&table, 0).trim_end(), "│ NOTE");
    assert_eq!(table.row_for_unit(unit, 0), 1, "the header row");
    let supplied = Supplied {
        embeds: HashMap::from([(
            "a.png".to_owned(),
            EmbedInfo::Size {
                width: 24,
                height: 8,
            },
        )]),
        ..Supplied::default()
    };
    let image = PresentationSnapshot::prepare(
        document("> [!note]\n> ![x](a.png)\n"),
        GeometryKey {
            width: 30,
            ..Default::default()
        },
        None,
        &supplied,
    );
    assert_eq!(row_text(&image, 0).trim_end(), "│ NOTE");
    let Extra::Image(placement) = &image.blocks[0].extra else {
        panic!("the block shows its image");
    };
    assert_eq!((placement.start, placement.size.h), (1, 4));
    assert_eq!(image.content_height(), 5);
}

#[test]
fn a_reading_offset_finds_the_first_row_that_shows_past_it() {
    for text in [
        "# A big heading that wraps\n",
        "## A small heading that wraps over lines\n",
        "some words that wrap over a number of rows\nand on\\\nafter a break\n",
        "```rust\nlet a = 1;\n\n\tlet b = 2;\n```\n",
        "```\n```\n",
        "***\n",
        "> [!note]\n> a b c\n",
        "<div>\n<p>\n\n",
    ] {
        let p = prepared(text, 20);
        let block = &p.blocks[0];
        let unit = &p.document.units[0];
        let ends = |row: &PreparedRow| {
            let reading = row.runs.iter().filter_map(|run| run.reading.clone());
            reading.map(|range| range.end).max()
        };
        for offset in 0..=unit.text.len() + 1 {
            let row = block
                .rows
                .iter()
                .position(|row| ends(row).is_some_and(|end| end > offset))
                .or_else(|| block.rows.iter().rposition(|row| ends(row).is_some()))
                .unwrap_or(0);
            assert_eq!(
                p.row_for_unit(unit.id, offset),
                block.start + row as u32,
                "{text:?} at {offset}"
            );
        }
    }
}

#[test]
fn a_card_prepares_no_rows_past_the_layout_limit() {
    let code = "\n".repeat(2 * MAX_PREPARED_ROWS);
    assert_eq!(card_lines(&code).count(), MAX_PREPARED_ROWS + 1);
    let p = prepared(&format!("```\n{code}```\n"), 40);
    assert!(p.truncated);
    assert_eq!(p.height() as usize, MAX_PREPARED_ROWS);
    assert_eq!(row_text(&p, p.height() - 1), "Layout limit; inspect source");
}

#[test]
fn a_layout_that_continues_from_a_cut_one_is_cut_where_a_new_one_is() {
    let code = "a\n".repeat(MAX_PREPARED_ROWS);
    let document = document(&format!("![x](a.png)\n\n```\n{code}```\n"));
    let prepare = |rows: Option<u32>, previous: Option<&PresentationSnapshot>| {
        let supplied = Supplied {
            embeds: rows
                .map(|rows| {
                    // A row shows two pixels of an image that fits its box.
                    let size = EmbedInfo::Size {
                        width: 8,
                        height: 2 * rows,
                    };
                    ("a.png".to_owned(), size)
                })
                .into_iter()
                .collect(),
            ..Supplied::default()
        };
        PresentationSnapshot::prepare(
            document.clone(),
            GeometryKey::default(),
            previous,
            &supplied,
        )
    };
    // The image gives rows back to the code after it, takes some of them, and
    // then keeps them.
    let mut last = prepare(Some(9), None);
    assert!(last.truncated);
    for (rows, reused) in [(Some(3), 0), (Some(9), 1), (Some(9), 2), (None, 0)] {
        let next = prepare(rows, Some(&last));
        let new = prepare(rows, None);
        if let Some(rows) = rows {
            let Extra::Image(image) = &new.blocks[0].extra else {
                panic!("{rows}: the first block shows its image");
            };
            assert_eq!(image.size.h, rows);
        }
        assert!(next.truncated, "{rows:?}");
        assert_eq!(next.height(), new.height(), "{rows:?}");
        assert_eq!(next.stats.reused_blocks, reused, "{rows:?}");
        let (code, expected) = (&next.blocks[1], &new.blocks[1]);
        assert_eq!(code.reading_ends, expected.reading_ends, "{rows:?}");
        assert_eq!(code.content, expected.content, "{rows:?}");
        for row in [0, 4, 12, new.height() - 2, new.height() - 1] {
            assert_eq!(row_text(&next, row), row_text(&new, row), "{rows:?} {row}");
        }
        last = next;
    }
}

#[test]
fn a_position_past_the_layout_limit_goes_to_the_last_row_of_text() {
    let code = "a\n".repeat(MAX_PREPARED_ROWS + 1);
    let p = prepared(&format!("```\n{code}```\n"), 40);
    let unit = p.document.units[0].id;
    let last = MAX_PREPARED_ROWS - 2;
    assert_eq!(row_text(&p, last as u32), "a");
    for line in [last, last + 1, last + 2] {
        assert_eq!(p.row_for_unit(unit, 2 * line), last as u32, "line {line}");
    }
}

#[test]
fn the_source_of_a_task_starts_at_its_box() {
    for text in ["- [ ] one two\n", "- a\n- [x] one two\n", "- [/] one two\n"] {
        let p = prepared(text, 30);
        let unit = p.document.units.last().expect("a task");
        let at = p.source_at_reading(ReadingPosition {
            unit_id: unit.id,
            offset: unit.text.find("two").expect("the word"),
        });
        assert_eq!(at, text.find("two"), "{text:?}");
    }
}

#[test]
fn the_source_of_a_card_starts_after_its_fence_line() {
    let text = "```rust\nrust\n```\n";
    let p = prepared(text, 30);
    let unit = p.document.units[0].id;
    let at = |offset| {
        p.source_at_reading(ReadingPosition {
            unit_id: unit,
            offset,
        })
    };
    assert_eq!(at(0), text.rfind("rust"));
    assert_eq!(at(2), text.rfind("st"));
}

#[test]
fn a_quote_bar_runs_unbroken_through_spacing_and_cards() {
    let p = PresentationSnapshot::prepare(
        document("> one\n>\n> ```\n> code\n> ```\n\n> two\n"),
        GeometryKey {
            width: 30,
            spacing: 1,
            ..Default::default()
        },
        None,
        &Supplied::default(),
    );
    let texts: Vec<_> = (0..p.height()).map(|row| row_text(&p, row)).collect();
    assert_eq!(
        texts,
        ["│ one", "│ ", "│ code", "", "│ two", ""],
        "spacing within a quote keeps the rail; spacing between quotes does not"
    );
    let card = p.row(2).unwrap();
    assert_eq!(card.ground, "markdown/card");
    assert_eq!(card.runs[0].x, 2, "the rail sits at the margin");
    assert_eq!(card.runs[1].x, 4, "the card sits inside the rail");
    assert_eq!(card.ground_x, 4, "the card ground starts after the rail");
}

#[test]
fn a_centered_document_starts_every_block_at_its_centered_margin() {
    let text = "Some prose.\n\n| a | b |\n| - | - |\n| 1 | 2 |\n\n```\ncode\n```\n";
    let layout = |centered: bool| {
        PresentationSnapshot::prepare(
            document(text),
            GeometryKey {
                // An inset of two, a body of a hundred, and the gutter.
                width: 103,
                spacing: 0,
                prose_width: 40,
                centered,
                ..Default::default()
            },
            None,
            &Supplied::default(),
        )
    };
    let start = |p: &PresentationSnapshot, block: usize| p.blocks[block].rows[0].runs[0].x;
    let plain = layout(false);
    assert_eq!(start(&plain, 0), 2, "prose starts at the inset");
    assert_eq!(plain.blocks[1].inset, 2, "a table starts at the inset");
    assert_eq!(start(&plain, 2), 2, "code starts at the inset");

    // The margin moves in by half of what the prose leaves of the body.
    let centered = layout(true);
    assert_eq!(start(&centered, 0), 32, "prose starts at the margin");
    assert_eq!(centered.blocks[1].inset, 32, "a table starts at the margin");
    assert_eq!(start(&centered, 2), 32, "code starts at the margin");
    assert_eq!(
        centered.blocks[2].rows[0].ground_x, 30,
        "a card's ground starts at the margin's edge"
    );
}

/// Paints one document window at a destination, as a host that lays out
/// many documents in one canvas does.
struct Placed {
    prepared: PresentationSnapshot,
    visible: Rect,
    destination: Point,
}
impl Widget for Placed {
    fn layout(&self) -> Layout {
        Layout::fill()
    }
    fn render(&mut self, render: &mut Render, _: &dyn ViewContext) -> Result<()> {
        self.prepared.paint_at(
            render,
            self.visible,
            self.destination,
            &PaintOverlays::default(),
        )?;
        Ok(())
    }
}
fn placed(text: &str, width: u32, visible: Rect, destination: Point, size: Size) -> Harness {
    Harness::builder(Placed {
        prepared: prepared(text, width),
        visible,
        destination,
    })
    .configure(|setup| {
        crate::register_styles(setup);
        Ok(())
    })
    .size(size.w, size.h)
    .build()
    .unwrap()
}

#[test]
fn a_window_paints_at_its_destination_as_it_paints_at_zero() {
    // A paragraph, a code card, a table that flows, and a table that clips.
    let text = "intro words here\n\n```rust\nlet value = 1;\n```\n\n| A | B |\n| - | - |\n| x | y |\n\n\
                | Alpha column | Beta column | Gamma column | Delta column |\n| - | - | - | - |\n\
                | one | two | three | four |\n";
    let width = 30;
    let height = prepared(text, width).height();
    let visible = Rect::new(1, 1, width - 1, height - 1);
    let destination = Point { x: 4, y: 3 };
    let size = Size::new(width + 4, height + 3);
    let mut zero = placed(text, width, visible, Point { x: 0, y: 0 }, size);
    let mut moved = placed(text, width, visible, destination, size);
    zero.render().unwrap();
    moved.render().unwrap();
    for y in 0..visible.h {
        for x in 0..visible.w {
            let at_zero = zero.buf().get(Point { x, y }).unwrap();
            let at_destination = moved
                .buf()
                .get(Point {
                    x: x + destination.x,
                    y: y + destination.y,
                })
                .unwrap();
            assert_eq!(at_zero, at_destination, "cell {x},{y}");
        }
    }
    assert!(moved.tbuf().contains_text("value"));
    assert!(moved.tbuf().contains_text("Alpha"));
    // Nothing paints before the destination.
    let before = moved.buf().get(Point { x: 1, y: 1 }).unwrap();
    assert_eq!(
        before,
        zero.buf()
            .get(Point {
                x: width + 2,
                y: height + 1
            })
            .unwrap()
    );
}

#[test]
fn the_end_caret_follows_the_last_grapheme_of_the_text() {
    let caret = |text: &str, width: u32| prepared(text, width).end_caret();
    assert_eq!(caret("", 40), None, "an empty document has no end");
    // The body starts after the two-column inset.
    assert_eq!(caret("alpha", 40), Some(Point { x: 7, y: 0 }));
    assert_eq!(caret("alpha\n", 40), Some(Point { x: 7, y: 0 }));
    // A wide grapheme takes two cells.
    assert_eq!(caret("界", 40), Some(Point { x: 4, y: 0 }));
    // A wrapped line ends on its last row.
    let wrapped = prepared("alpha beta gamma delta", 13);
    let end = wrapped.end_caret().unwrap();
    assert_eq!(
        end,
        Point {
            x: 7,
            y: wrapped.height() - 1
        }
    );
    // A last row that fills the body leaves no cell for the caret.
    assert_eq!(caret("alpha beta gamma delta", 14), None);
    // A completed table ends no text.
    assert_eq!(caret("| A | B |\n| - | - |\n| x | y |\n", 40), None);
    // A body too narrow for the inset still ends inside the body or not at all.
    if let Some(end) = caret("abc", 3) {
        assert!(end.x < 2);
    }
}

#[test]
fn the_end_caret_of_a_stream_follows_an_open_fence_and_a_receiving_table() {
    let streamed = |text: &str| {
        let mut store = SourceStore::receiving();
        store.append(text).unwrap();
        let document = Arc::new(parse_document(
            &store.snapshot(),
            &ParseLimits::default(),
            None,
        ));
        PresentationSnapshot::prepare(
            document,
            GeometryKey {
                width: 40,
                spacing: 0,
                ..Default::default()
            },
            None,
            &Supplied::default(),
        )
    };
    let fence = streamed("```rust\nlet a = 1;\n");
    let end = fence
        .end_caret()
        .expect("an open fence ends after its last line");
    assert!(row_text(&fence, end.y).contains("let a = 1;"));
    let table = streamed("| A | B |\n| - | - |\n| x | y |\n");
    let end = table
        .end_caret()
        .expect("a receiving trailing table is literal source");
    assert!(row_text(&table, end.y).contains('y'));
}

#[test]
fn markdown_images_paint_kitty_placeholders_with_scroll_clipping() {
    use canopy::{
        CanopyBuilder, ViewContext, Widget,
        error::Result as CanopyResult,
        layout::Layout,
        render::{GraphicsCapabilities, PLACEHOLDER_CHAR, Render, index_to_diacritic},
        testing::harness::Harness,
    };
    use canopy_widgets::image::{Rgba, RgbaImage};

    struct DocView {
        presentation: PresentationSnapshot,
        overlays: PaintOverlays,
        scroll_y: u32,
    }

    impl Widget for DocView {
        fn layout(&self) -> Layout {
            Layout::fill()
        }

        fn render(&mut self, render: &mut Render<'_>, ctx: &dyn ViewContext) -> CanopyResult<()> {
            let size = ctx.view().content_size();
            let _ = self.presentation.paint(
                render,
                Rect::new(0, self.scroll_y, size.w, size.h),
                &self.overlays,
            )?;
            Ok(())
        }
    }

    let supplied = Supplied {
        embeds: HashMap::from([(
            "pic.png".to_owned(),
            EmbedInfo::Size {
                width: 40,
                height: 20,
            },
        )]),
        ..Supplied::default()
    };
    let presentation = PresentationSnapshot::prepare(
        document("![alt](pic.png)\n"),
        GeometryKey {
            width: 30,
            ..Default::default()
        },
        None,
        &supplied,
    );
    let Extra::Image(placement) = &presentation.blocks[0].extra else {
        panic!("expected image block");
    };
    assert!(placement.size.h >= 4, "image should span multiple rows");
    let image_x = placement.x;
    let image_start_y = placement.start;

    let mut overlays = PaintOverlays::default();
    overlays.images.insert(
        "pic.png".to_owned(),
        Arc::new(RgbaImage::from_pixel(40, 20, Rgba([10, 180, 240, 255]))),
    );

    let mut canopy = CanopyBuilder::new().build().expect("canopy");
    canopy
        .replace_root(DocView {
            presentation,
            overlays,
            scroll_y: image_start_y + 2,
        })
        .expect("replace root");
    canopy.set_graphics(GraphicsCapabilities {
        kitty_placeholders: true,
        cell_pixels: Some((8, 16)),
    });
    let mut harness = Harness::from_canopy(canopy, Size::new(30, 6)).expect("harness");
    harness.render().expect("render");

    let graphics = harness.buf().graphics();
    assert_eq!(graphics.len(), 1);
    let g = &graphics[0];
    assert_eq!((g.width, g.height), (40, 20));
    // Row 0 of the scrolled viewport must show tile row 2 of the image
    // (`scroll_y = image_start_y + 2`), carrying diacritic index 2 for the row!
    let top_cell = harness
        .buf()
        .get(Point { x: image_x, y: 0 })
        .expect("top-left cell of scrolled image");
    assert_eq!(top_cell.ch, PLACEHOLDER_CHAR);
    let expected_suffix: String = [
        index_to_diacritic(2).expect("row 2 diacritic"),
        index_to_diacritic(0).expect("col 0 diacritic"),
    ]
    .into_iter()
    .collect();
    assert_eq!(top_cell.suffix, expected_suffix);
    assert_eq!(top_cell.style.fg, g.id.rgb());
}

#[test]
fn same_image_at_different_sizes_gets_distinct_kitty_placements() {
    use canopy::{
        CanopyBuilder,
        render::{GraphicsCapabilities, PLACEHOLDER_CHAR},
    };
    use canopy_widgets::image::{Rgba, RgbaImage};

    let supplied = Supplied {
        embeds: HashMap::from([(
            "pic.png".to_owned(),
            EmbedInfo::Size {
                width: 400,
                height: 200,
            },
        )]),
        ..Supplied::default()
    };
    let presentation = PresentationSnapshot::prepare(
        document("![[pic.png|120]]\n\n![[pic.png|400]]\n\n![[pic.png|120]]\n"),
        GeometryKey {
            width: 60,
            spacing: 0,
            cell_pixels: Some((8, 16)),
            ..Default::default()
        },
        None,
        &supplied,
    );
    assert_eq!(presentation.blocks.len(), 3);
    let block_rect = |idx: usize| {
        let block = &presentation.blocks[idx];
        let Extra::Image(image) = &block.extra else {
            panic!("expected image block {idx}");
        };
        (block.start + image.start, image.x, image.size)
    };
    let (y0, x0, size0) = block_rect(0);
    let (y1, x1, size1) = block_rect(1);
    let (y2, x2, size2) = block_rect(2);
    assert_eq!(size0, Size::new(15, 4));
    assert_eq!(size1, Size::new(50, 13));
    assert_eq!(size2, size0);

    let mut overlays = PaintOverlays::default();
    overlays.images.insert(
        "pic.png".to_owned(),
        Arc::new(RgbaImage::from_pixel(400, 200, Rgba([32, 160, 255, 255]))),
    );

    let mut canopy = CanopyBuilder::new()
        .configure(|setup| {
            setup.widget_styles(style_rules);
            Ok(())
        })
        .build()
        .expect("canopy");
    canopy
        .replace_root(Preview {
            prepared: presentation,
            overlays,
            last: PaintStats::default(),
        })
        .expect("replace root");
    canopy.set_graphics(GraphicsCapabilities {
        kitty_placeholders: true,
        cell_pixels: Some((8, 16)),
    });
    let mut harness = Harness::from_canopy(canopy, Size::new(60, 24)).expect("harness");
    harness.render().expect("render");

    let graphics = harness.buf().graphics();
    assert_eq!(
        graphics.len(),
        2,
        "two distinct sizes must register two distinct Kitty placements"
    );
    let small = graphics
        .iter()
        .find(|g| (g.cols, g.rows) == (size0.w, size0.h))
        .expect("small placement");
    let large = graphics
        .iter()
        .find(|g| (g.cols, g.rows) == (size1.w, size1.h))
        .expect("large placement");
    assert_ne!(small.id, large.id);
    assert!(
        Arc::ptr_eq(&small.rgba, &large.rgba),
        "distinct sizes for the same image share one upload buffer"
    );
    assert_eq!(small.revision, 1);
    assert_eq!(large.revision, 1);

    let cell_at = |x, y| harness.buf().get(Point { x, y }).expect("cell").clone();
    assert_eq!(cell_at(x0, y0).ch, PLACEHOLDER_CHAR);
    assert_eq!(cell_at(x0, y0).style.fg, small.id.rgb());
    assert_eq!(cell_at(x1, y1).ch, PLACEHOLDER_CHAR);
    assert_eq!(cell_at(x1, y1).style.fg, large.id.rgb());
    assert_eq!(cell_at(x2, y2).ch, PLACEHOLDER_CHAR);
    assert_eq!(
        cell_at(x2, y2).style.fg,
        small.id.rgb(),
        "identical sizes share one Kitty placement ID"
    );

    // Replacing the image's pixels keeps stable IDs while bumping revision.
    let small_id = small.id;
    let large_id = large.id;
    harness
        .with_root_widget_context(|preview: &mut Preview, _| {
            preview.overlays.images.insert(
                "pic.png".to_owned(),
                Arc::new(RgbaImage::from_pixel(400, 200, Rgba([255, 64, 32, 255]))),
            );
            Ok(())
        })
        .expect("update pixels");
    harness.render().expect("re-render");
    let updated = harness.buf().graphics();
    assert_eq!(updated.len(), 2);
    for (expected_id, size) in [(small_id, size0), (large_id, size1)] {
        let g = updated
            .iter()
            .find(|g| (g.cols, g.rows) == (size.w, size.h))
            .expect("updated placement");
        assert_eq!(g.id, expected_id);
        assert_eq!(g.revision, 2);
        assert_eq!(&g.rgba[..4], &[255, 64, 32, 255]);
    }
}

#[test]
fn image_box_uses_terminal_cell_pixel_aspect_ratio() {
    let doc = document("![square](sq.png)\n");
    let supplied = Supplied {
        embeds: HashMap::from([(
            "sq.png".to_owned(),
            EmbedInfo::Size {
                width: 160,
                height: 160,
            },
        )]),
        ..Supplied::default()
    };
    let prepare_with = |cell_pixels, prev: Option<&PresentationSnapshot>| {
        PresentationSnapshot::prepare(
            doc.clone(),
            GeometryKey {
                width: 70,
                cell_pixels,
                ..Default::default()
            },
            prev,
            &supplied,
        )
    };
    let size_of = |p: &PresentationSnapshot| match &p.blocks[0].extra {
        Extra::Image(image) => image.size,
        other => panic!("expected image placement, got {other:?}"),
    };

    let default_p = prepare_with(None, None);
    assert_eq!(size_of(&default_p), Size::new(32, 16));

    // A 10x25 cell has 2.5 aspect, so a square image spans 40x16 cells
    // (400x400 physical pixels).
    let tall_p = prepare_with(Some((10, 25)), Some(&default_p));
    assert_eq!(size_of(&tall_p), Size::new(40, 16));
    assert_eq!(
        tall_p.stats.reused_blocks, 0,
        "changing cell_pixels must re-prepare blocks"
    );

    // Retina 18x38 cells (2.111 aspect) yield 34x16 cells (612x608 px).
    let retina_p = prepare_with(Some((18, 38)), Some(&tall_p));
    assert_eq!(size_of(&retina_p), Size::new(34, 16));
}

#[test]
fn an_image_asked_for_at_no_size_takes_the_cells_that_show_it() {
    let supplied = Supplied {
        embeds: HashMap::from([(
            "a.png".to_owned(),
            EmbedInfo::Size {
                width: 160,
                height: 160,
            },
        )]),
        ..Supplied::default()
    };
    for (size, cells) in [
        ("0", Size::new(1, 1)),
        ("0x0", Size::new(1, 1)),
        ("40x0", Size::new(2, 1)),
    ] {
        let p = PresentationSnapshot::prepare(
            document(&format!("![[a.png|{size}]]\n")),
            GeometryKey::default(),
            None,
            &supplied,
        );
        let Extra::Image(image) = &p.blocks[0].extra else {
            panic!("{size}: the block shows its image");
        };
        assert_eq!(image.size, cells, "{size}");
    }
}

#[test]
fn cap_kitty_upload_downsamples_oversized_images_without_alpha_fringe() {
    use canopy_widgets::image::{Rgba, RgbaImage};

    let small = RgbaImage::from_pixel(80, 40, Rgba([10, 20, 30, 255]));
    let (w, h, raw) = cap_kitty_upload(&small, MAX_KITTY_EDGE);
    assert_eq!((w, h), (80, 40));
    assert_eq!(raw.len(), 80 * 40 * 4);

    let wide = RgbaImage::from_pixel(2400, 1200, Rgba([200, 100, 50, 255]));
    let (w, h, raw) = cap_kitty_upload(&wide, MAX_KITTY_EDGE);
    assert!(w <= MAX_KITTY_EDGE && h <= MAX_KITTY_EDGE);
    assert_eq!((w, h), (2048, 1024));
    assert_eq!(&raw[..4], &[200, 100, 50, 255]);

    // Semi-transparent image keeps un-premultiplied channels intact after
    // premultiplied downsampling.
    let mut translucent = RgbaImage::from_pixel(2400, 1200, Rgba([0, 0, 0, 0]));
    for y in 0..1200 {
        for x in 0..1200 {
            translucent.put_pixel(x, y, Rgba([0, 220, 40, 255]));
        }
    }
    let (w, h, raw) = cap_kitty_upload(&translucent, MAX_KITTY_EDGE);
    assert_eq!((w, h), (2048, 1024));
    // Solid left interior stays exact green; transparent right interior stays
    // transparent.
    assert_eq!(&raw[..4], &[0, 220, 40, 255]);
    let right_idx = (w as usize - 1) * 4;
    assert_eq!(raw[right_idx + 3], 0);
    // Boundary pixel between green and transparent keeps pure green hue (no
    // dark halo from naive RGB averaging).
    let edge_x = (w / 2).saturating_sub(1) as usize;
    let edge = &raw[edge_x * 4..edge_x * 4 + 4];
    if edge[3] > 0 {
        assert!(edge[1] >= 200, "unexpected darkened edge pixel: {edge:?}");
    }

    let mut pixels = ImagePixels::default();
    pixels.insert("huge.png".to_owned(), Arc::new(wide));
    let first = pixels
        .graphic_placement("huge.png", Size::new(20, 10))
        .expect("placement");
    let second = pixels
        .graphic_placement("huge.png", Size::new(30, 15))
        .expect("second placement");
    assert_eq!((first.width, first.height), (2048, 1024));
    assert!(Arc::ptr_eq(&first.rgba, &second.rgba));
}

#[test]
fn kitty_image_block_reflects_active_object_and_selection_ground() {
    use canopy::{
        CanopyBuilder,
        render::{GraphicsCapabilities, PLACEHOLDER_CHAR},
    };
    use canopy_widgets::image::{Rgba, RgbaImage};

    let supplied = Supplied {
        embeds: HashMap::from([(
            "pic.png".to_owned(),
            EmbedInfo::Size {
                width: 24,
                height: 16,
            },
        )]),
        ..Supplied::default()
    };
    let presentation = PresentationSnapshot::prepare(
        document("![alt](pic.png)\n"),
        GeometryKey {
            width: 40,
            spacing: 0,
            ..Default::default()
        },
        None,
        &supplied,
    );
    let image_obj = presentation.blocks[0].object.expect("image object");
    let image_unit = presentation.document.units[0].id;
    let Extra::Image(image) = &presentation.blocks[0].extra else {
        panic!("expected image block");
    };
    let img_x = image.x;
    let img_y = presentation.blocks[0].start + image.start;
    let right_x = img_x + image.size.w + 1;

    let mut overlays = PaintOverlays::default();
    overlays.images.insert(
        "pic.png".to_owned(),
        Arc::new(RgbaImage::from_pixel(24, 16, Rgba([40, 200, 120, 255]))),
    );

    let mut canopy = CanopyBuilder::new()
        .configure(|setup| {
            setup.widget_styles(style_rules);
            Ok(())
        })
        .build()
        .expect("canopy");
    canopy
        .replace_root(Preview {
            prepared: presentation,
            overlays,
            last: PaintStats::default(),
        })
        .expect("replace root");
    canopy.set_graphics(GraphicsCapabilities {
        kitty_placeholders: true,
        cell_pixels: Some((8, 16)),
    });
    let mut harness = Harness::from_canopy(canopy, Size::new(40, 10)).expect("harness");
    harness.render().expect("default render");

    let text_bg = harness
        .canopy
        .style()
        .resolve("markdown/text")
        .bg
        .solid_color()
        .unwrap();
    let object_bg = harness
        .canopy
        .style()
        .resolve("markdown/object")
        .bg
        .solid_color()
        .unwrap();
    let selection_bg = harness
        .canopy
        .style()
        .resolve("markdown/selection")
        .bg
        .solid_color()
        .unwrap();

    let graphic_id = harness.buf().graphics()[0].id;
    let placeholder = harness.buf().get(Point { x: img_x, y: img_y }).unwrap();
    assert_eq!(placeholder.ch, PLACEHOLDER_CHAR);
    assert_eq!(placeholder.style.fg, graphic_id.rgb());
    assert_eq!(placeholder.style.bg, text_bg);

    // Focusing the image block via active_object paints object ground behind
    // the Kitty placeholder AND across the rest of the row band.
    harness
        .with_root_widget_context(|preview: &mut Preview, _| {
            preview.overlays.active_object = Some(image_obj);
            Ok(())
        })
        .unwrap();
    harness.render().expect("object render");
    let placeholder = harness.buf().get(Point { x: img_x, y: img_y }).unwrap();
    assert_eq!(placeholder.ch, PLACEHOLDER_CHAR);
    assert_eq!(placeholder.style.fg, graphic_id.rgb());
    assert_eq!(placeholder.style.bg, object_bg);
    assert_eq!(
        harness
            .buf()
            .get(Point {
                x: right_x,
                y: img_y
            })
            .unwrap()
            .style
            .bg,
        object_bg
    );

    // Selecting the image unit switches both to selection ground while keeping
    // the Kitty foreground ID intact.
    harness
        .with_root_widget_context(|preview: &mut Preview, _| {
            preview.overlays.selection = Some(ReadingRange {
                start: ReadingPosition {
                    unit_id: image_unit,
                    offset: 0,
                },
                end: ReadingPosition {
                    unit_id: image_unit,
                    offset: 3,
                },
            });
            Ok(())
        })
        .unwrap();
    harness.render().expect("selection render");
    let placeholder = harness.buf().get(Point { x: img_x, y: img_y }).unwrap();
    assert_eq!(placeholder.ch, PLACEHOLDER_CHAR);
    assert_eq!(placeholder.style.fg, graphic_id.rgb());
    assert_eq!(placeholder.style.bg, selection_bg);
    assert_eq!(
        harness
            .buf()
            .get(Point {
                x: right_x,
                y: img_y
            })
            .unwrap()
            .style
            .bg,
        selection_bg
    );
}
