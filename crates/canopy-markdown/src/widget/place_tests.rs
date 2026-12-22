//! The place of the reader in a new text: the one it keeps from the text
//! before, and the one that a host restores.

use canopy::{input::ModalOptions, runtime::TurnInput, testing::harness::Harness};

use super::{
    test_support::{Readers, builder, reader, service, settle},
    tests::{configured, fixture, next_work},
    *,
};
use crate::executor::{ExecutorOptions, ManualExecutor, MarkdownExecutor};

/// Both views.
const VIEWS: [ViewType; 2] = [ViewType::Rendered, ViewType::Source];

/// Forty paragraphs. Paragraph `n` is on row `2 * n` of each view.
fn paragraphs() -> String {
    (0..40)
        .map(|index| format!("para {index:02}\n\n"))
        .collect()
}

/// Insert two paragraphs, on four rows, before `at`.
fn insert(text: &str, at: &str) -> String {
    text.replacen(at, &format!("added one\n\nadded two\n\n{at}"), 1)
}

/// Replace the text with `text`.
fn load(harness: &mut Harness, text: &str, keep: Keep) {
    let input = DocumentInput::Complete(text.to_owned());
    reader(harness, |reader, ctx| {
        reader.replace(ctx, input, keep).map(drop)
    });
}

/// Scroll the view to `row`.
fn scroll_to(harness: &mut Harness, row: u32) {
    reader(harness, |reader, ctx| {
        reader.scroll_view(ctx, ScrollOp::To(Point::new(0, row)))
    });
    service(harness);
}

/// The first row in view.
fn offset(harness: &mut Harness) -> u32 {
    reader(harness, |reader, ctx| Ok(reader.view_offset(ctx)))
}

/// The number of the paragraph on row `row` of the screen.
fn shown(harness: &Harness, row: usize) -> Option<usize> {
    let lines = harness.tbuf().lines();
    let (_, rest) = lines[row].split_once("para ")?;
    rest.get(..2)?.parse().ok()
}

/// The text of the marked unit, in the block cursor.
fn marked(harness: &mut Harness) -> Option<String> {
    reader(harness, |reader, _| {
        let text = reader.accepted_source();
        Ok(reader
            .selected_block()
            .map(|unit| text[unit.range].to_owned()))
    })
}

/// The position of `at` in the current text, on row `row` of the view.
fn position(reader: &Markdown, at: &str, row: u32) -> ReaderPosition {
    ReaderPosition {
        epoch: reader.epoch(),
        view: ViewType::Rendered,
        source_byte: reader.accepted_source().find(at).unwrap(),
        reading: None,
        viewport_row: row,
        horizontal: 0,
    }
}

#[test]
fn a_new_text_shows_at_the_place_of_the_old_one() {
    let text = paragraphs();
    for view in VIEWS {
        // The first row holds a paragraph, or the blank row above it.
        for (top, row) in [(20, 0), (19, 1)] {
            for (name, next) in [
                ("above", insert(&text, "para 03")),
                ("right above", insert(&text, "para 10")),
                ("inside", text.replacen("para 10", "para 10, more", 1)),
                ("below", insert(&text, "para 30")),
                ("around", insert(&insert(&text, "para 30"), "para 03")),
                ("nowhere", text.clone()),
            ] {
                let (mut harness, manual) = fixture(&text, view, false);
                settle(&mut harness, &manual);
                scroll_to(&mut harness, top);
                assert_eq!(shown(&harness, row), Some(10));
                load(&mut harness, &next, Keep::Place);
                settle(&mut harness, &manual);
                assert_eq!(shown(&harness, row), Some(10), "{view:?} {top} {name}");
                load(&mut harness, &next, Keep::Nothing);
                settle(&mut harness, &manual);
                assert_eq!(shown(&harness, 0), Some(0), "{view:?} {top} {name}");
            }
        }
    }
}

#[test]
fn the_block_cursor_and_the_current_match_stay_on_their_text() {
    let mut text = paragraphs();
    for needle in ["05", "12", "30"] {
        text = text.replace(&format!("para {needle}"), &format!("needle {needle}"));
    }
    // Each text goes before the one before it shows.
    for times in [1, 2] {
        let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
        settle(&mut harness, &manual);
        reader(&mut harness, |reader, ctx| {
            reader.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)
        });
        settle(&mut harness, &manual);
        reader(&mut harness, |reader, ctx| {
            Markdown::search_next(reader, ctx, 1)?;
            reader.select_block_at(ctx, text.find("para 14").unwrap())
        });
        service(&mut harness);
        let before = offset(&mut harness);
        assert_eq!(marked(&mut harness).as_deref(), Some("para 14"));

        let mut next = text.clone();
        for _ in 0..times {
            next = insert(&next, "para 03");
            load(&mut harness, &next, Keep::Place);
        }
        settle(&mut harness, &manual);
        assert_eq!(offset(&mut harness), before + 4 * times);
        assert_eq!(marked(&mut harness).as_deref(), Some("para 14"));
        reader(&mut harness, |reader, _| {
            assert_eq!((reader.search_matches(), reader.search_position()), (3, 2));
            Ok(())
        });

        load(&mut harness, &next, Keep::Nothing);
        settle(&mut harness, &manual);
        assert_eq!((offset(&mut harness), marked(&mut harness)), (0, None));
        reader(&mut harness, |reader, _| {
            assert_eq!((reader.search_matches(), reader.search_position()), (3, 0));
            Ok(())
        });
    }
}

#[test]
fn the_block_cursor_does_not_go_to_a_block_that_came_in_right_above_its_own() {
    let text = paragraphs();
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
    settle(&mut harness, &manual);
    reader(&mut harness, |reader, ctx| {
        reader.select_block_at(ctx, text.find("para 14").unwrap())
    });
    service(&mut harness);
    load(&mut harness, &insert(&text, "para 14"), Keep::Place);
    settle(&mut harness, &manual);
    assert_eq!(marked(&mut harness).as_deref(), Some("para 14"));
}

#[test]
fn a_reader_that_follows_its_tail_goes_on_following() {
    let text = paragraphs();
    let next = format!("{text}para 40\n\npara 41\n");
    for view in VIEWS {
        for restore in [false, true] {
            let (mut harness, manual) = fixture(&text, view, false);
            settle(&mut harness, &manual);
            reader(&mut harness, |reader, ctx| reader.follow(ctx));
            service(&mut harness);
            load(&mut harness, &next, Keep::Place);
            if restore {
                reader(&mut harness, |reader, ctx| {
                    let position = position(reader, "para 10", 0);
                    reader.restore_position(ctx, position)
                });
            }
            settle(&mut harness, &manual);
            assert!(harness.tbuf().contains_text("para 41"), "{view:?}");
            reader(&mut harness, |reader, _| {
                assert_eq!(reader.follow_state(), Follow::Following);
                Ok(())
            });
            load(&mut harness, &text, Keep::Nothing);
            settle(&mut harness, &manual);
            assert_eq!(shown(&harness, 0), Some(0), "{view:?}");
            reader(&mut harness, |reader, _| {
                assert_eq!(reader.follow_state(), Follow::Paused);
                Ok(())
            });
        }
    }
}

#[test]
fn a_text_over_the_limit_changes_nothing() {
    let text = paragraphs();
    let (mut harness, manual) = configured(&text, ViewType::Rendered, false, |options| {
        options.source_limit = text.len();
    });
    settle(&mut harness, &manual);
    reader(&mut harness, |reader, ctx| {
        reader.select_block_at(ctx, text.find("para 14").unwrap())
    });
    service(&mut harness);
    let before = offset(&mut harness);
    reader(&mut harness, |reader, ctx| {
        let epoch = reader.epoch();
        let over = DocumentInput::Complete(insert(&text, "para 03"));
        assert!(reader.replace(ctx, over, Keep::Place).is_err());
        assert!(reader.ready());
        assert_eq!(reader.epoch(), epoch);
        assert_eq!(&*reader.accepted_source(), text.as_str());
        Ok(())
    });
    service(&mut harness);
    assert_eq!(offset(&mut harness), before);
    assert_eq!(marked(&mut harness).as_deref(), Some("para 14"));
}

#[test]
fn a_restored_position_and_a_mark_wait_for_their_text() {
    let text = paragraphs().replace("para 02", "needle");
    for view in VIEWS {
        let (mut harness, manual) = fixture("old\n", view, false);
        settle(&mut harness, &manual);
        load(&mut harness, &text, Keep::Nothing);
        reader(&mut harness, |reader, ctx| {
            reader.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)?;
            let position = position(reader, "para 20", 2);
            reader.restore_position(ctx, position)?;
            reader.select_block_at(ctx, text.find("para 21").unwrap())?;
            assert!(!reader.ready());
            assert_eq!(reader.position(ctx)?, position, "the reader goes there");
            let stale = ReaderPosition {
                epoch: position.epoch - 1,
                ..position
            };
            assert!(reader.restore_position(ctx, stale).is_err());
            Ok(())
        });
        settle(&mut harness, &manual);
        assert_eq!(shown(&harness, 2), Some(20), "{view:?}");
        // The first match is current, though the view does not show it.
        let current = usize::from(view == ViewType::Rendered);
        reader(&mut harness, |reader, ctx| {
            assert_eq!(
                (reader.search_matches(), reader.search_position()),
                (1, current)
            );
            reader.set_view_type(ctx, ViewType::Rendered)
        });
        settle(&mut harness, &manual);
        assert_eq!(shown(&harness, 2), Some(20), "{view:?}");
        assert_eq!(marked(&mut harness).as_deref(), Some("para 21"));
    }
}

#[test]
fn a_restored_position_places_the_block_cursor() {
    let text = paragraphs().replace("para 02", "needle");
    // With no mark, the cursor takes the first unit in view, and not that of
    // the first match. A mark out of view shows.
    for (mark, expected) in [(None, "para 20"), (Some("para 35"), "para 35")] {
        let (mut harness, manual) = configured("old\n", ViewType::Rendered, false, |options| {
            options.resting_mode = Mode::Interact;
        });
        settle(&mut harness, &manual);
        load(&mut harness, &text, Keep::Nothing);
        reader(&mut harness, |reader, ctx| {
            reader.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)?;
            let position = position(reader, "para 20", 0);
            reader.restore_position(ctx, position)?;
            match mark {
                Some(mark) => reader.select_block_at(ctx, text.find(mark).unwrap()),
                None => Ok(()),
            }
        });
        settle(&mut harness, &manual);
        service(&mut harness);
        assert_eq!(marked(&mut harness).as_deref(), Some(expected));
        assert!(harness.tbuf().contains_text(expected));
        if mark.is_none() {
            assert_eq!(shown(&harness, 0), Some(20));
        }
    }
}

/// What a host or the user does while a position waits, and the paragraph
/// that then shows on the first row. That of a followed tail is 38.
type Between = (
    &'static str,
    fn(&mut Markdown, &mut dyn Context) -> Result<()>,
    Option<usize>,
);

#[test]
fn a_waiting_position_goes_when_the_reader_moves() {
    let between: [Between; 7] = [
        ("nothing", |_, _| Ok(()), Some(20)),
        (
            "a scroll",
            |reader, ctx| reader.scroll_view(ctx, ScrollOp::By(0, 1)),
            Some(5),
        ),
        (
            "a jump",
            |reader, ctx| {
                assert!(reader.reveal_anchor(ctx, "^end")?);
                Ok(())
            },
            Some(5),
        ),
        (
            "another position",
            |reader, ctx| {
                let position = position(reader, "para 30", 0);
                reader.restore_position(ctx, position)
            },
            Some(30),
        ),
        ("a follow", |reader, ctx| reader.follow(ctx), Some(38)),
        (
            "a new text",
            |reader, ctx| {
                let input = DocumentInput::Complete(paragraphs());
                reader.replace(ctx, input, Keep::Nothing).map(drop)
            },
            Some(0),
        ),
        (
            "a new text at its place",
            |reader, ctx| {
                let input = DocumentInput::Complete(insert(&paragraphs(), "para 03"));
                reader.replace(ctx, input, Keep::Place).map(drop)
            },
            Some(20),
        ),
    ];
    let text = format!("{}The end. ^end\n", paragraphs());
    for (name, act, expected) in between {
        let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
        settle(&mut harness, &manual);
        scroll_to(&mut harness, 10);
        // The frame before the edit shows, so the user can still move.
        reader(&mut harness, |reader, ctx| {
            let at = text.find("para 06").unwrap();
            let epoch = reader.epoch();
            reader.apply_edit(ctx, epoch, at, at, "A ".into())?;
            let position = position(reader, "para 20", 0);
            reader.restore_position(ctx, position)?;
            act(reader, ctx)
        });
        settle(&mut harness, &manual);
        assert_eq!(shown(&harness, 0), expected, "{name}");
    }
}

/// Run turns of the application until the reader has nothing left to prepare.
fn run(harness: &mut Harness, manual: &ManualExecutor) {
    for _ in 0..8 {
        harness.render().unwrap();
        manual.run_until_idle();
        harness.canopy.turn(TurnInput::Wake).unwrap();
    }
    harness.render().unwrap();
}

/// A change of the reader, by its name.
type Change = (
    &'static str,
    fn(&mut Markdown, &mut dyn Context) -> Result<()>,
);

#[test]
fn a_place_waits_for_a_view_that_nobody_can_see() {
    let changes: [Change; 3] = [
        ("nothing", |_, _| Ok(())),
        ("another text", |reader, ctx| {
            let input = DocumentInput::Complete(insert(&paragraphs(), "para 03"));
            reader.replace(ctx, input, Keep::Place).map(drop)
        }),
        ("another layout", |reader, ctx| {
            reader.set_centered(ctx, true)
        }),
    ];
    for view in VIEWS {
        for (name, change) in changes {
            for hidden in [false, true] {
                let what = format!("{view:?}, {name}, hidden: {hidden}");
                let (executor, manual) = MarkdownExecutor::manual(ExecutorOptions::default());
                let options = MarkdownOptions {
                    executor,
                    initial_view: view,
                    coalesce: Duration::ZERO,
                    ..MarkdownOptions::default()
                };
                let mut harness = builder(Readers {
                    readers: vec![Markdown::new("old\n".into(), options).unwrap()],
                })
                .register::<Readers>()
                .size(40, 9)
                .build()
                .unwrap();
                run(&mut harness, &manual);
                let node = harness.find_nodes("**/markdown").unwrap()[0];
                // A modal lies beside the reader, or the reader is hidden.
                let token = harness
                    .canopy
                    .with_root_context(|ctx| {
                        if hidden {
                            ctx.set_hidden(node, true)?;
                            return Ok(None);
                        }
                        let root = ctx.node_id();
                        let modal = ctx.add_child(
                            root,
                            Container::new(Layout::row().flex_horizontal(1).fixed_height(1))
                                .with_focusable(true),
                        )?;
                        ctx.open_modal(ModalOptions::new(root, modal, modal))
                            .map(Some)
                    })
                    .unwrap();
                run(&mut harness, &manual);
                let edit = |harness: &mut Harness,
                            f: &dyn Fn(&mut Markdown, &mut dyn Context) -> Result<()>| {
                    harness.with_unique(f).unwrap();
                };
                edit(&mut harness, &|reader, ctx| {
                    let input = DocumentInput::Complete(paragraphs());
                    reader.replace(ctx, input, Keep::Nothing)?;
                    let position = position(reader, "para 10", 0);
                    reader.restore_position(ctx, position)?;
                    reader.select_block_at(ctx, paragraphs().find("para 11").unwrap())
                });
                run(&mut harness, &manual);
                edit(&mut harness, &change);
                run(&mut harness, &manual);
                harness
                    .canopy
                    .with_root_context(|ctx| match token {
                        Some(token) => ctx.close_modal(token),
                        None => ctx.set_hidden(node, false).map(drop),
                    })
                    .unwrap();
                run(&mut harness, &manual);
                assert_eq!(shown(&harness, 0), Some(10), "{what}");
                if view == ViewType::Rendered {
                    let text = harness
                        .with_unique(|reader: &mut Markdown, _| {
                            let text = reader.accepted_source();
                            Ok(reader
                                .selected_block()
                                .map(|unit| text[unit.range].to_owned()))
                        })
                        .unwrap();
                    assert_eq!(text.as_deref(), Some("para 11"), "{what}");
                }
            }
        }
    }
}

#[test]
fn a_layout_that_fails_keeps_the_waiting_position() {
    let text = paragraphs();
    for view in VIEWS {
        let (mut harness, manual) = fixture(&text, view, false);
        settle(&mut harness, &manual);
        scroll_to(&mut harness, 20);
        load(&mut harness, &insert(&text, "para 03"), Keep::Place);
        next_work(&mut harness, &manual).fail("injected");
        service(&mut harness);
        reader(&mut harness, |reader, ctx| {
            assert!(reader.doc.failure.is_some());
            reader.retry(ctx)
        });
        settle(&mut harness, &manual);
        assert_eq!(shown(&harness, 0), Some(10), "{view:?}");
    }
}

#[test]
fn a_reload_after_an_edit_keeps_the_place_of_the_frame_that_shows() {
    let text = paragraphs();
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
    settle(&mut harness, &manual);
    scroll_to(&mut harness, 20);
    reader(&mut harness, |reader, ctx| {
        let at = text.find("para 11").unwrap();
        reader.select_block_at(ctx, at)?;
        let epoch = reader.epoch();
        reader.apply_edit(ctx, epoch, at, at, "New ".into())?;
        // The host wrote the edit, and loads the text of its file.
        let input = DocumentInput::Complete(insert(&reader.accepted_source(), "para 03"));
        reader.replace(ctx, input, Keep::Place).map(drop)
    });
    settle(&mut harness, &manual);
    assert_eq!(shown(&harness, 0), Some(10));
    assert_eq!(marked(&mut harness).as_deref(), Some("New para 11"));
}

#[test]
fn a_place_goes_to_the_view_that_shows() {
    let text = paragraphs();
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
    settle(&mut harness, &manual);
    scroll_to(&mut harness, 20);
    load(&mut harness, &insert(&text, "para 03"), Keep::Place);
    // Each view shows the place, first the one that the host switches to.
    let both = |harness: &mut Harness, expected| {
        for view in [ViewType::Source, ViewType::Rendered] {
            settle(harness, &manual);
            assert_eq!(shown(harness, 0), Some(expected), "{view:?}");
            reader(harness, |reader, ctx| {
                assert_eq!(reader.view_type(), view);
                reader.toggle_view_type(ctx)
            });
        }
        reader(harness, |reader, ctx| {
            reader.set_view_type(ctx, ViewType::Rendered)
        });
        settle(harness, &manual);
    };
    reader(&mut harness, |reader, ctx| {
        reader.set_view_type(ctx, ViewType::Source)
    });
    both(&mut harness, 10);
    // A position that a host restores after it asked for the switch.
    load(&mut harness, &text, Keep::Nothing);
    reader(&mut harness, |reader, ctx| {
        reader.set_view_type(ctx, ViewType::Source)?;
        let position = position(reader, "para 20", 0);
        reader.restore_position(ctx, position)
    });
    both(&mut harness, 20);
}

#[test]
fn a_position_off_the_text_goes_to_the_nearest_byte() {
    for view in VIEWS {
        for byte in [1, 999] {
            let (mut harness, manual) = fixture("old\n", view, false);
            settle(&mut harness, &manual);
            // The second time, the text shows already.
            load(&mut harness, "é one\n", Keep::Nothing);
            for _ in 0..2 {
                reader(&mut harness, |reader, ctx| {
                    let mut position = position(reader, "one", 0);
                    position.source_byte = byte;
                    reader.restore_position(ctx, position)
                });
                settle(&mut harness, &manual);
                assert!(harness.tbuf().contains_text("é one"), "{view:?} {byte}");
            }
        }
    }
}

#[test]
fn an_empty_text_keeps_the_start() {
    for view in VIEWS {
        let (mut harness, manual) = fixture("", view, false);
        settle(&mut harness, &manual);
        load(&mut harness, &paragraphs(), Keep::Place);
        settle(&mut harness, &manual);
        assert_eq!(shown(&harness, 0), Some(0), "{view:?}");
    }
}
