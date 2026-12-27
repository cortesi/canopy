use std::{cell::Cell, rc::Rc, slice};

use canopy::{
    desktop::{Clip, Desktop},
    geom::PointI32,
    input::{BindingAction, BindingOptions, BindingTier, IntentName, ModalOptions, key},
    layout::ScrollAxis,
    render::Glyphs,
    runtime::{NoticeLevel, TurnInput},
    testing::harness::Harness,
    tree::{FocusDirection, FocusScope},
};
use canopy_widgets::image;

use super::{
    resources::RESOURCE_TOTAL,
    test_support::{
        Readers, answer, builder, drain_resources, press, reader, serve, service, settle,
        take_follows, take_jumps, take_resources,
    },
    *,
};
use crate::{
    executor::{ExecutorOptions, ManualExecutor, MarkdownExecutor, lane::HeldWork},
    presentation::GlyphPreset,
};

/// A reader over `text` that shows it as `view`, and whether it still arrives.
pub(super) fn fixture(text: &str, view: ViewType, receiving: bool) -> (Harness, ManualExecutor) {
    configured(text, view, receiving, |_| {})
}

/// A reader over `text` whose options `configure` adjusts.
pub(super) fn configured(
    text: &str,
    view: ViewType,
    receiving: bool,
    configure: impl FnOnce(&mut MarkdownOptions),
) -> (Harness, ManualExecutor) {
    let (executor, manual) = MarkdownExecutor::manual(ExecutorOptions {
        worker_count: 1,
        ..ExecutorOptions::default()
    });
    let mut options = MarkdownOptions {
        executor,
        initial_view: view,
        external_search: true,
        coalesce: Duration::ZERO,
        ..MarkdownOptions::default()
    };
    configure(&mut options);
    let reader = if receiving {
        let mut reader = Markdown::streaming(options).unwrap();
        reader.store.append(text).unwrap();
        reader.shared.borrow_mut().follow = Follow::Paused;
        reader
    } else {
        Markdown::new(text.to_owned(), options).unwrap()
    };
    let harness = builder(reader)
        .register::<Markdown>()
        .size(40, 8)
        .build()
        .unwrap();
    (harness, manual)
}

/// Prepare until the reader asks for work, and hold it.
pub(super) fn next_work(harness: &mut Harness, manual: &ManualExecutor) -> HeldWork {
    for _ in 0..8 {
        service(harness);
        if let Some(work) = manual.start_next() {
            return work;
        }
    }
    panic!("no work after explicit preparation turns");
}

#[test]
fn initial_publication_waits_for_worker_and_render_never_parses() {
    let (mut harness, manual) = fixture("# Heading\n\nBody.\n", ViewType::Rendered, false);
    let held = next_work(&mut harness, &manual);
    assert_eq!(held.request().unwrap().view, ViewType::Rendered);
    for _ in 0..3 {
        harness.render().unwrap();
    }
    harness.with_root_widget(|reader: &mut Markdown| {
        assert!(reader.shared.borrow().presentation.is_none());
        assert!(reader.doc.displayed.is_none());
        assert!(!reader.ready());
    });
    held.finish();
    settle(&mut harness, &manual);
    harness.with_root_widget(|reader: &mut Markdown| {
        assert!(reader.shared.borrow().presentation.is_some());
        assert!(reader.doc.displayed.is_some());
        assert!(reader.ready());
    });
}

fn long_document() -> String {
    (0..24)
        .map(|index| format!("# Heading {index}\n\nParagraph {index}.\n\n"))
        .collect()
}

#[test]
fn source_rendered_roundtrip_preserves_anchor_epoch_and_reader_focus() {
    let text = long_document();
    let byte = text.find("# Heading 10").unwrap();
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            ctx.set_focus(ctx.node_id())?;
            reader.restore_position(
                ctx,
                ReaderPosition {
                    epoch: reader.epoch(),
                    view: ViewType::Rendered,
                    source_byte: byte,
                    reading: None,
                    viewport_row: 0,
                    horizontal: 0,
                },
            )
        })
        .unwrap();
    service(&mut harness);
    let before = harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| reader.position(ctx))
        .unwrap();
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.set_view_type(ctx, ViewType::Source)
        })
        .unwrap();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!(reader.active, ViewType::Source);
            assert_eq!(reader.epoch(), before.epoch);
            let incoming = reader.position(ctx)?.source_byte;
            let line_start = text[..before.source_byte]
                .rfind('\n')
                .map_or(0, |at| at + 1);
            assert_eq!(
                incoming, line_start,
                "Source preserves the containing source line for hidden heading delimiters"
            );
            assert_eq!(ctx.focused_node(), reader.navigation_node());
            reader.toggle_view_type(ctx)
        })
        .unwrap();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!(reader.position(ctx)?, before);
            assert_eq!(ctx.focused_node(), reader.navigation_node());
            assert_eq!(reader.follow_state(), Follow::Paused);
            Ok(())
        })
        .unwrap();
}

#[test]
fn pending_switch_can_be_cancelled_without_publishing_its_held_result() {
    let (mut harness, manual) = fixture("First.\n\nSecond.\n", ViewType::Rendered, false);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| reader.toggle_view_type(ctx))
        .unwrap();
    let held = next_work(&mut harness, &manual);
    assert_eq!(held.request().unwrap().view, ViewType::Source);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.toggle_view_type(ctx)?;
            assert_eq!(reader.view_type(), ViewType::Rendered);
            assert_eq!(reader.requested_view_type(), ViewType::Rendered);
            Ok(())
        })
        .unwrap();
    held.finish();
    service(&mut harness);
    harness.with_root_widget(|reader: &mut Markdown| {
        assert_eq!(reader.active, ViewType::Rendered);
        assert!(reader.doc.source_snapshot.is_none());
    });
    settle(&mut harness, &manual);
}

#[test]
fn source_only_cancels_an_in_flight_rendered_switch() {
    let (mut harness, manual) = fixture("# Heading\n", ViewType::Source, false);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.set_view_type(ctx, ViewType::Rendered)
        })
        .unwrap();
    let held = next_work(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.set_source_only(ctx, true, Some("Partial source".into()))?;
            assert_eq!(reader.requested_view_type(), ViewType::Source);
            Ok(())
        })
        .unwrap();
    held.finish();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!(reader.view_type(), ViewType::Source);
            assert!(!reader.can_toggle_view_type(ctx)?);
            reader.set_source_only(ctx, false, None)?;
            reader.set_view_type(ctx, ViewType::Rendered)
        })
        .unwrap();
    settle(&mut harness, &manual);
    harness.with_root_widget(|reader: &mut Markdown| {
        assert_eq!(reader.view_type(), ViewType::Rendered);
    });
}

#[test]
fn the_source_view_disables_the_block_cursor_and_text_selection() {
    let (mut harness, manual) = fixture("# Heading\n\nText\n", ViewType::Source, false);
    settle(&mut harness, &manual);
    harness.key('i').unwrap();
    harness.key('v').unwrap();
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.set_mode(ctx, Mode::Interact)?;
            assert!(matches!(
                reader.interact_status(ctx)?,
                CommandStatus::Disabled(_)
            ));
            assert!(matches!(
                reader.rendered_action_status(ctx)?,
                CommandStatus::Disabled(_)
            ));
            assert!(reader.shared.borrow().selection().is_none());
            assert_eq!(reader.state(ctx)?.rendered_mode, Mode::Scroll);
            Ok(())
        })
        .unwrap();
}

#[test]
fn rejected_source_only_switch_preserves_policy_and_status() {
    let (mut harness, manual) = fixture("# Heading\n", ViewType::Rendered, false);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.set_source_only(ctx, false, Some("Complete document".into()))?;
            reader.inspect_source(ctx)?;
            assert!(
                reader
                    .set_source_only(ctx, true, Some("Partial source".into()))
                    .is_err()
            );
            assert!(!reader.options.source_only);
            assert_eq!(reader.options.status.as_deref(), Some("Complete document"));
            reader.dismiss_inspector(ctx)?;
            assert!(reader.can_toggle_view_type(ctx)?);
            Ok(())
        })
        .unwrap();
}

#[test]
fn switch_pins_outgoing_revision_while_append_does_not_move_its_minimum() {
    let (mut harness, manual) = fixture("First.\n\n", ViewType::Rendered, true);
    settle(&mut harness, &manual);
    let outgoing = harness.with_root_widget(|reader: &mut Markdown| reader.displayed_revision());
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| reader.toggle_view_type(ctx))
        .unwrap();
    let held = next_work(&mut harness, &manual);
    assert_eq!(held.request().unwrap().source.revision, outgoing);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.append(ctx, "Second.\n\n")?;
            assert_eq!(
                reader.doc.switching.as_ref().unwrap().minimum_revision,
                outgoing
            );
            assert_eq!(reader.active, ViewType::Rendered);
            assert_eq!(reader.displayed_revision(), outgoing);
            Ok(())
        })
        .unwrap();
    service(&mut harness);
    held.finish();
    service(&mut harness);
    harness.with_root_widget(|reader: &mut Markdown| {
        assert_eq!(reader.active, ViewType::Source);
        assert_eq!(reader.displayed_revision(), outgoing);
        assert!(reader.accepted_revision() > outgoing);
    });
    settle(&mut harness, &manual);
    harness.with_root_widget(|reader: &mut Markdown| {
        assert_eq!(reader.displayed_revision(), reader.accepted_revision())
    });
}

#[test]
fn replacement_rejects_a_held_result_from_the_old_epoch() {
    let (mut harness, manual) = fixture("# Old\n", ViewType::Rendered, false);
    let held = next_work(&mut harness, &manual);
    let old_epoch = held.request().unwrap().source.epoch;
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            let next = reader.replace(
                ctx,
                DocumentInput::Complete("# New\n".into()),
                Keep::Nothing,
            )?;
            assert_ne!(next, old_epoch);
            Ok(())
        })
        .unwrap();
    held.finish();
    service(&mut harness);
    harness.with_root_widget(|reader: &mut Markdown| {
        assert!(reader.doc.displayed.is_none());
        assert!(reader.shared.borrow().presentation.is_none());
    });
    settle(&mut harness, &manual);
    harness.with_root_widget(|reader: &mut Markdown| {
        assert_ne!(reader.doc.displayed.as_ref().unwrap().epoch, old_epoch);
        assert_eq!(
            reader.doc.displayed.as_ref().unwrap().text().as_ref(),
            "# New\n"
        );
    });
}

#[test]
fn rendered_search_publication_reveals_its_first_match_once() {
    let text = format!(
        "{}needle first\n\nneedle second\n{}",
        "Filler paragraph.\n\n".repeat(20),
        "More filler.\n\n".repeat(20)
    );
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!(reader.view_offset(ctx), 0);
            reader.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)
        })
        .unwrap();
    let held = next_work(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert!(!reader.ready());
            assert_eq!(reader.view_offset(ctx), 0, "nothing moves before results");
            Ok(())
        })
        .unwrap();
    held.finish();
    settle(&mut harness, &manual);
    let (offset, height) = harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!((reader.search_matches(), reader.search_position()), (2, 1));
            let view = ctx.view_of(reader.navigation_node().unwrap()).unwrap();
            Ok((reader.view_offset(ctx), view.content.h))
        })
        .unwrap();
    // The first match sits near the middle of the view, not at its edge.
    let row = harness.with_root_widget(|reader: &mut Markdown| {
        let state = reader.shared.borrow();
        let found = &state.overlays.search[0];
        state
            .presentation
            .as_ref()
            .unwrap()
            .row_for_unit(found.start.unit_id, found.start.offset)
    });
    assert!(offset > 0);
    assert!(
        row.abs_diff(offset + height / 2) <= 1,
        "{row} in {offset}+{height}"
    );
    // A later publication of the same query, as of the document's next
    // revision, leaves the reader in place.
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.scroll_view(ctx, ScrollOp::To(Point::ZERO))?;
            reader
                .replace(ctx, DocumentInput::Complete(text.clone()), Keep::Nothing)
                .map(|_| ())
        })
        .unwrap();
    settle(&mut harness, &manual);
    harness.with_root_widget(|reader: &mut Markdown| {
        assert_eq!((reader.search_matches(), reader.search_position()), (2, 0));
    });
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!(reader.view_offset(ctx), 0);
            reader.search_next(ctx, 1)
        })
        .unwrap();
    service(&mut harness);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!(reader.search_position(), 1);
            assert!(reader.view_offset(ctx) > 0);
            Ok(())
        })
        .unwrap();
}

#[test]
fn source_search_publication_does_not_navigate() {
    let text = format!(
        "{}needle first\n\nneedle second\n",
        "Filler paragraph.\n\n".repeat(20)
    );
    let (mut harness, manual) = fixture(&text, ViewType::Source, false);
    settle(&mut harness, &manual);
    let before = harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| Ok(reader.view_offset(ctx)))
        .unwrap();
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)
        })
        .unwrap();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!(reader.search_matches(), 2);
            assert_eq!(reader.search_position(), 0);
            assert_eq!(reader.view_offset(ctx), before);
            reader.search_next(ctx, 1)
        })
        .unwrap();
    service(&mut harness);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!(reader.search_position(), 1);
            assert!(reader.view_offset(ctx) > before);
            let node = reader.navigation_node().unwrap();
            ctx.with_widget(node, |source: &MarkdownSource| {
                let point = source
                    .point_for_anchor(SourceAnchor {
                        epoch: reader.epoch(),
                        byte: text.find("needle").unwrap(),
                    })
                    .unwrap();
                let view = ctx.view_of(node).unwrap();
                assert!(
                    view.view_rect().contains_point(point),
                    "Source match point {point:?} must be visible in {view:?}"
                );
                Ok(())
            })
        })
        .unwrap();
}

#[test]
fn reader_navigation_or_a_restored_position_cancels_the_search_reveal() {
    let text = format!("{}needle\n", "Filler paragraph.\n\n".repeat(40));
    for restore in [false, true] {
        let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
        settle(&mut harness, &manual);
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| {
                reader.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)?;
                if restore {
                    let position = reader.position(ctx)?;
                    reader.restore_position(ctx, position)
                } else {
                    reader.scroll_view(ctx, ScrollOp::By(0, 2))
                }
            })
            .unwrap();
        settle(&mut harness, &manual);
        let expected = if restore { 0 } else { 2 };
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| {
                assert_eq!(reader.search_matches(), 1);
                assert_eq!(reader.search_position(), 0);
                assert_eq!(reader.view_offset(ctx), expected);
                Ok(())
            })
            .unwrap();
    }
}

#[test]
fn a_scroll_on_the_scrollbar_cancels_the_search_reveal() {
    let text = format!("{}needle\n", "Filler paragraph.\n\n".repeat(40));
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
    settle(&mut harness, &manual);
    let track = harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)?;
            Ok(reader.tracks(ctx).0[0].1)
        })
        .unwrap();
    harness
        .mouse(mouse::MouseEvent {
            offset: None,
            action: mouse::Action::ScrollDown,
            button: mouse::Button::None,
            modifiers: key::Empty,
            location: PointI32 {
                x: track.tl.x as i32,
                y: track.tl.y as i32,
            },
        })
        .unwrap();
    let moved = harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| Ok(reader.view_offset(ctx)))
        .unwrap();
    assert_ne!(moved, 0);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!(reader.search_matches(), 1);
            assert_eq!(reader.search_position(), 0);
            assert_eq!(reader.view_offset(ctx), moved);
            Ok(())
        })
        .unwrap();
}

/// A change of a text to the one that it takes, by its name.
type Step = (
    &'static str,
    fn(&mut Markdown, &mut dyn Context, &str) -> Result<()>,
);

/// The ways that the view of a reader moves by a scroll.
#[derive(Clone, Copy, Debug)]
enum Way {
    /// The host scrolls the reader.
    Host,
    /// The wheel turns over the document.
    Wheel,
    /// The wheel turns over the scrollbar.
    Scrollbar,
    /// Another widget scrolls the view, which the reader sees as it paints.
    Outside,
}

/// Move the view of the reader up by a few rows, in the way that `way` says.
fn scroll_up(harness: &mut Harness, way: Way) {
    let (node, view, track) = reader(harness, |reader, ctx| {
        let node = reader.navigation_node().unwrap();
        Ok((node, ctx.view_of(node).unwrap(), reader.tracks(ctx).0[0].1))
    });
    let mut wheel = |x, y| {
        harness
            .mouse(mouse::MouseEvent {
                offset: None,
                action: mouse::Action::ScrollUp,
                button: mouse::Button::None,
                modifiers: key::Empty,
                location: PointI32 { x, y },
            })
            .unwrap();
    };
    match way {
        Way::Wheel => wheel(view.content.tl.x, view.content.tl.y),
        Way::Scrollbar => wheel(track.tl.x as i32, track.tl.y as i32),
        Way::Host => reader(harness, |reader, ctx| {
            reader.scroll_view(ctx, ScrollOp::By(0, -2))
        }),
        Way::Outside => reader(harness, |_, ctx| {
            ctx.scroll_node(node, ScrollOp::By(0, -2)).map(drop)
        }),
    }
}

#[test]
fn a_scroll_off_the_tail_pauses_follow_whatever_makes_it() {
    let text = "Filler paragraph.\n\n".repeat(40);
    for view in [ViewType::Rendered, ViewType::Source] {
        for way in [Way::Host, Way::Wheel, Way::Scrollbar, Way::Outside] {
            let (mut harness, manual) = fixture(&text, view, false);
            settle(&mut harness, &manual);
            reader(&mut harness, |reader, ctx| reader.follow(ctx));
            service(&mut harness);
            let tail = reader(&mut harness, |reader, ctx| {
                assert_eq!(reader.follow_state(), Follow::Following);
                Ok(reader.view_offset(ctx))
            });
            scroll_up(&mut harness, way);
            service(&mut harness);
            reader(&mut harness, |reader, ctx| {
                assert_eq!(reader.follow_state(), Follow::Paused, "{view:?} {way:?}");
                assert!(reader.view_offset(ctx) < tail, "{view:?} {way:?}");
                Ok(())
            });
        }
    }
}

#[test]
fn a_scroll_drops_the_reveal_that_waits_whatever_makes_it() {
    let text = "Filler paragraph.\n\n".repeat(40);
    for way in [Way::Host, Way::Wheel, Way::Scrollbar] {
        let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
        settle(&mut harness, &manual);
        let top = reader(&mut harness, |reader, ctx| reader.position(ctx));
        reader(&mut harness, |reader, ctx| {
            reader.scroll_view(ctx, ScrollOp::By(0, 20))
        });
        service(&mut harness);
        // The position waits for the next layout, and the user scrolls first.
        reader(&mut harness, |reader, ctx| {
            reader.restore_position(ctx, top)?;
            assert!(reader.shared.borrow().reveal.is_some());
            Ok(())
        });
        scroll_up(&mut harness, way);
        reader(&mut harness, |reader, _| {
            assert_eq!(reader.shared.borrow().reveal, None, "{way:?}");
            Ok(())
        });
        service(&mut harness);
        let offset = reader(&mut harness, |reader, ctx| Ok(reader.view_offset(ctx)));
        assert!(
            (1..20).contains(&offset),
            "{way:?} left the view at {offset}"
        );
    }
}

#[test]
fn a_new_text_drops_what_the_old_one_held_and_an_edit_keeps_what_shows() {
    let text = format!(
        "[[Gone]] and [end](#end)\n\n{}# End\n",
        "Filler.\n\n".repeat(20)
    );
    // (the change, whether what the host supplied and the status stay)
    for (edit, stays) in [(false, false), (true, true)] {
        let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
        let events = serve(&mut harness, &[EventKind::Resource]);
        settle(&mut harness, &manual);
        let requests = take_resources(&events);
        answer(&mut harness, [(requests[0].id, Reply::Missing)]);
        settle(&mut harness, &manual);
        reader(&mut harness, |reader, ctx| {
            reader.next_object(ctx, 1)?;
            reader.next_object(ctx, 1)?;
            reader.activate(ctx)?;
            reader.copy_source(ctx)
        });
        service(&mut harness);
        reader(&mut harness, |reader, ctx| {
            assert!(reader.link_missing("Gone"));
            assert_eq!(reader.action_status(), "Copying");
            assert!(reader.doc.return_position.is_some(), "a jump left a place");
            if edit {
                let epoch = reader.epoch();
                reader.apply_edit(ctx, epoch, 0, 0, "New. ".into())
            } else {
                reader
                    .replace(ctx, DocumentInput::Complete(text.clone()), Keep::Nothing)
                    .map(drop)
            }
        });
        reader(&mut harness, |reader, _| {
            assert_eq!(reader.link_missing("Gone"), stays);
            assert_eq!(!reader.action_status().is_empty(), stays);
            assert_eq!(reader.doc.displayed.is_some(), stays);
            assert_eq!(reader.shared.borrow().presentation.is_some(), stays);
            assert!(reader.doc.return_position.is_none());
            Ok(())
        });
    }
}

/// Return the widths that the reader at `node` has laid out, and has for its
/// document.
fn widths(harness: &mut Harness, node: NodeId) -> (u32, u32) {
    harness
        .canopy
        .with_root_context(|ctx| {
            ctx.with_widget(node, |reader: &Markdown| {
                let laid_out = reader
                    .shared
                    .borrow()
                    .presentation
                    .as_ref()
                    .map_or(0, |presentation| presentation.geometry.width);
                let body = ctx.view_of(reader.nodes.as_ref().unwrap().body).unwrap();
                Ok((laid_out, body.content.w))
            })
        })
        .unwrap()
}

#[test]
fn a_new_width_goes_to_the_worker_before_the_frame_paints() {
    let (mut harness, manual) = fixture(&long_document(), ViewType::Rendered, false);
    let node = harness.canopy.root_id();
    for size in [Size::new(40, 8), Size::new(60, 8)] {
        harness.canopy.set_screen_size(size).unwrap();
        harness.canopy.turn(TurnInput::Prepare).unwrap();
        assert!(
            manual.run_next(),
            "the frame of {size:?} asked for a layout"
        );
        assert!(!manual.run_next(), "it asked once");
        harness.canopy.turn(TurnInput::Wake).unwrap();
        assert_eq!(widths(&mut harness, node), (size.w - 1, size.w - 1));
        assert!(!manual.run_next(), "the layout fits");
    }
}

#[test]
fn new_glyphs_lay_the_document_out_again_at_the_same_width() {
    let (mut harness, manual) = fixture(&long_document(), ViewType::Rendered, false);
    settle(&mut harness, &manual);
    let glyphs = |harness: &mut Harness| {
        harness.with_root_widget(|reader: &mut Markdown| {
            let shared = reader.shared.borrow();
            shared.presentation.as_ref().unwrap().geometry.mosaic
        })
    };
    let before = glyphs(&mut harness);
    harness.canopy.set_glyphs(Glyphs::Blocks);
    harness.canopy.turn(TurnInput::Prepare).unwrap();
    harness.canopy.turn(TurnInput::Wake).unwrap();
    manual.run_until_idle();
    harness.canopy.turn(TurnInput::Wake).unwrap();
    assert_ne!(glyphs(&mut harness), before);
    assert!(!manual.run_next(), "the layout has the new glyphs");
}

#[test]
fn a_reader_that_hides_and_shows_keeps_its_layout() {
    let (executor, manual) = MarkdownExecutor::manual(ExecutorOptions::default());
    let options = MarkdownOptions {
        executor,
        ..MarkdownOptions::default()
    };
    let readers = vec![Markdown::new(long_document(), options).unwrap()];
    let mut harness = builder(Readers { readers })
        .register::<Readers>()
        .size(40, 8)
        .build()
        .unwrap();
    let node = harness.find_nodes("**/markdown").unwrap()[0];
    let show = |harness: &mut Harness, shown: bool| {
        harness
            .canopy
            .with_root_context(|ctx| ctx.set_hidden(node, !shown))
            .unwrap();
        harness.canopy.turn(TurnInput::Prepare).unwrap();
        harness.canopy.turn(TurnInput::Wake).unwrap();
    };
    show(&mut harness, true);
    manual.run_until_idle();
    show(&mut harness, true);
    assert_eq!(widths(&mut harness, node), (39, 39));
    show(&mut harness, false);
    assert_eq!(widths(&mut harness, node), (39, 0));
    assert!(!manual.run_next(), "a hidden reader asks for no layout");
    show(&mut harness, true);
    assert_eq!(widths(&mut harness, node), (39, 39));
    assert!(!manual.run_next(), "the layout still fits");
    // A width that changed while the reader was hidden counts once it shows.
    show(&mut harness, false);
    harness.canopy.set_screen_size(Size::new(60, 8)).unwrap();
    show(&mut harness, false);
    assert!(!manual.run_next(), "a hidden reader asks for no layout");
    show(&mut harness, true);
    manual.run_until_idle();
    show(&mut harness, true);
    assert_eq!(widths(&mut harness, node), (59, 59));
}

/// A narrower view scrolls sideways over the layout of the wider one, until the
/// worker lays the document out again.
#[test]
fn a_drag_of_the_horizontal_scrollbar_cancels_the_search_reveal() {
    let text = format!("{}needle\n", "Filler paragraph.\n\n".repeat(40));
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)
        })
        .unwrap();
    harness.canopy.set_screen_size(Size::new(20, 8)).unwrap();
    harness.render().unwrap();
    let track = harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| Ok(reader.tracks(ctx).1[0].1))
        .unwrap();
    for (action, column) in [
        (mouse::Action::Down, 0),
        (mouse::Action::Drag, 4),
        (mouse::Action::Up, 4),
    ] {
        harness
            .mouse(mouse::MouseEvent {
                offset: None,
                action,
                button: mouse::Button::Left,
                modifiers: key::Empty,
                location: PointI32 {
                    x: (track.tl.x + column) as i32,
                    y: track.tl.y as i32,
                },
            })
            .unwrap();
    }
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            let view = ctx.view_of(reader.navigation_node().unwrap()).unwrap();
            assert!(view.scroll.x > 0, "{view:?}");
            assert_eq!(view.scroll.y, 0);
            Ok(())
        })
        .unwrap();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!(reader.search_matches(), 1);
            assert_eq!(reader.search_position(), 0);
            assert_eq!(reader.view_offset(ctx), 0);
            Ok(())
        })
        .unwrap();
}

#[test]
fn a_kept_position_keeps_the_current_match_through_a_reload() {
    let text = format!(
        "{}needle first\n\nneedle second\n{}",
        "Filler paragraph.\n\n".repeat(20),
        "More filler.\n\n".repeat(20)
    );
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)
        })
        .unwrap();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| reader.search_next(ctx, 1))
        .unwrap();
    service(&mut harness);
    harness.with_root_widget(|reader: &mut Markdown| assert_eq!(reader.search_position(), 2));
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader
                .replace(ctx, DocumentInput::Complete(text.clone()), Keep::Place)
                .map(drop)
        })
        .unwrap();
    settle(&mut harness, &manual);
    harness.with_root_widget(|reader: &mut Markdown| {
        assert_eq!((reader.search_matches(), reader.search_position()), (2, 2));
    });
}

#[test]
fn a_kept_position_keeps_a_table_match_among_its_neighbours_through_an_edit() {
    let table = "| a | b |\n| - | - |\n| needle | needle |\n";
    let text = format!("Intro.\n\n{table}");
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)
        })
        .unwrap();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| reader.search_next(ctx, 1))
        .unwrap();
    service(&mut harness);
    let place = harness.with_root_widget(|reader: &mut Markdown| {
        assert_eq!(reader.search_position(), 2);
        reader.search_place()
    });
    assert_eq!(place.map(|place| place.rank), Some(1));
    // A paragraph lands above the table.
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            let input = DocumentInput::Complete(format!("Added.\n\n{text}"));
            reader.replace(ctx, input, Keep::Place).map(drop)
        })
        .unwrap();
    settle(&mut harness, &manual);
    harness.with_root_widget(|reader: &mut Markdown| {
        assert_eq!((reader.search_matches(), reader.search_position()), (2, 2));
    });
}

#[test]
fn rendered_search_marks_the_scrollbar_beside_each_match_row() {
    let text = format!(
        "needle top\n\n{}needle bottom\n",
        "Filler paragraph.\n\n".repeat(30)
    );
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)
        })
        .unwrap();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            let node = reader.nodes.as_ref().unwrap().rendered;
            let content = ctx.view_of(node).unwrap().content_size();
            let rows = reader
                .shared
                .borrow()
                .overlays
                .search
                .iter()
                .map(|found| {
                    reader
                        .shared
                        .borrow()
                        .presentation
                        .as_ref()
                        .unwrap()
                        .row_for_unit(found.start.unit_id, found.start.offset)
                })
                .collect::<Vec<_>>();
            ctx.with_widget(node, |surface: &RenderedSurface| {
                assert_eq!(
                    surface.scroll_marks(ScrollAxis::Vertical, content),
                    view_search::marks(rows.iter().copied())
                );
                assert!(
                    surface
                        .scroll_marks(ScrollAxis::Horizontal, content)
                        .is_empty()
                );
                Ok(())
            })?;
            assert_eq!(rows.len(), 2);
            assert!(rows[1] > rows[0]);
            Ok(())
        })
        .unwrap();
}

#[test]
fn search_without_matches_keeps_follow_and_saved_anchors() {
    let (mut harness, manual) = fixture("alpha", ViewType::Rendered, true);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.follow(ctx)?;
            reader.set_search(ctx, SearchQuery::literal("absent"), Keep::Nothing)
        })
        .unwrap();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!(reader.search_matches(), 0);
            let navigation = reader.shared.borrow().navigation;
            reader.search_next(ctx, 1)?;
            assert_eq!(reader.search_position(), 0);
            assert_eq!(reader.shared.borrow().navigation, navigation);
            assert_eq!(reader.follow_state(), Follow::Following);
            Ok(())
        })
        .unwrap();
}

#[test]
fn a_search_without_matches_moves_to_no_match_of_a_later_text() {
    let text = format!("{}The end.\n", "Filler paragraph.\n\n".repeat(40));
    let changes: [Step; 3] = [
        ("an edit", |reader, ctx, text| {
            // The cursor goes to the start of an edit, so this one starts at
            // the top.
            let (epoch, end) = (reader.epoch(), reader.accepted_source().len());
            reader.apply_edit(ctx, epoch, 0, end, text.to_owned())
        }),
        ("a text at its place", |reader, ctx, text| {
            let input = DocumentInput::Complete(text.to_owned());
            reader.replace(ctx, input, Keep::Place).map(drop)
        }),
        ("another text", |reader, ctx, text| {
            let input = DocumentInput::Complete(text.to_owned());
            reader.replace(ctx, input, Keep::Nothing).map(drop)
        }),
    ];
    let later = format!("{text}\nneedle\n");
    for receiving in [false, true] {
        for (name, change) in changes {
            let (mut harness, manual) = fixture(&text, ViewType::Rendered, receiving);
            settle(&mut harness, &manual);
            reader(&mut harness, |reader, ctx| {
                reader.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)
            });
            settle(&mut harness, &manual);
            if receiving {
                reader(&mut harness, |reader, ctx| {
                    reader.finish(ctx, FinishOutcome::Completed).map(drop)
                });
                settle(&mut harness, &manual);
            }
            reader(&mut harness, |reader, ctx| change(reader, ctx, &later));
            settle(&mut harness, &manual);
            reader(&mut harness, |reader, ctx| {
                assert_eq!(
                    (reader.search_matches(), reader.search_position()),
                    (1, 0),
                    "{name}, receiving: {receiving}"
                );
                assert_eq!(reader.view_offset(ctx), 0, "{name}, receiving: {receiving}");
                Ok(())
            });
        }
    }
}

#[test]
fn a_search_ends_with_an_unfinished_text_that_another_one_replaces() {
    let text = "Filler paragraph.\n\n".repeat(40);
    let later = format!("{text}needle\n");
    for keep in [Keep::Nothing, Keep::Place] {
        let (mut harness, manual) = fixture(&text, ViewType::Rendered, true);
        settle(&mut harness, &manual);
        reader(&mut harness, |reader, ctx| {
            reader.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)
        });
        settle(&mut harness, &manual);
        reader(&mut harness, |reader, ctx| {
            assert_eq!(reader.search_matches(), 0);
            reader.replace(ctx, DocumentInput::Complete(later.clone()), keep)
        });
        settle(&mut harness, &manual);
        reader(&mut harness, |reader, ctx| {
            assert_eq!(
                (reader.search_matches(), reader.search_position()),
                (1, 0),
                "{keep:?}"
            );
            assert_eq!(reader.view_offset(ctx), 0, "{keep:?}");
            Ok(())
        });
    }
}

#[test]
fn a_search_of_an_arriving_text_reveals_the_first_match_that_arrives() {
    let text = "Filler paragraph.\n\n".repeat(40);
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, true);
    settle(&mut harness, &manual);
    reader(&mut harness, |reader, ctx| {
        reader.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)
    });
    settle(&mut harness, &manual);
    reader(&mut harness, |reader, ctx| {
        assert_eq!((reader.search_matches(), reader.view_offset(ctx)), (0, 0));
        reader.append(ctx, "needle\n\nmore\n\n").map(drop)
    });
    settle(&mut harness, &manual);
    reader(&mut harness, |reader, ctx| {
        assert_eq!((reader.search_matches(), reader.search_position()), (1, 1));
        assert!(reader.view_offset(ctx) > 0);
        Ok(())
    });
}

#[test]
fn search_failure_replaces_matches_and_success_clears_the_error() {
    let (mut harness, manual) = fixture("needle and needle", ViewType::Rendered, false);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)
        })
        .unwrap();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!(
                reader.search_position(),
                1,
                "publication makes a match current"
            );
            reader.search_next(ctx, 1)?;
            assert_eq!(reader.search_position(), 2);
            let results = reader.matches.rendered().cloned().unwrap();
            reader.apply_search(ctx, Err("scan failed".into()))?;
            assert_eq!(reader.matches.error(), Some("scan failed"));
            assert_eq!(reader.search_matches(), 0);
            assert_eq!(reader.search_position(), 0);
            assert!(reader.shared.borrow().overlays.search.is_empty());
            reader.apply_search(ctx, Ok(SearchOutput::Rendered(results)))?;
            assert_eq!(reader.matches.error(), None);
            assert_eq!(reader.search_matches(), 2);
            Ok(())
        })
        .unwrap();
}

#[test]
fn search_activation_uses_the_matching_link_and_declines_plain_prose() {
    let text = "[first](https://first.test) plainword [needle](https://second.test)";
    let (mut harness, manual) = fixture(text, ViewType::Rendered, false);
    settle(&mut harness, &manual);
    for (query, destination) in [("needle", Some("https://second.test")), ("plainword", None)] {
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| {
                reader.set_search(ctx, SearchQuery::literal(query), Keep::Nothing)
            })
            .unwrap();
        settle(&mut harness, &manual);
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| {
                reader.search_next(ctx, 1)?;
                let expected = destination.map(|destination| {
                    reader.doc.last_document.as_ref().unwrap().objects.iter().find(|object| {
                        matches!(&object.kind, ObjectKind::Link(link) if link.destination == destination)
                    }).unwrap().id
                });
                assert_eq!(reader.shared.borrow().object(), expected);
                reader.activate(ctx)?;
                assert_eq!(reader.inspector.as_ref().and_then(|open| open.object), expected);
                if expected.is_none() {
                    assert!(reader.inspector.is_none(), "plain prose must not open another link");
                }
                reader.dismiss_inspector(ctx)
            })
            .unwrap();
    }
}

#[test]
fn rendered_search_highlights_code_table_and_source_cards() {
    use canopy::style::PartialStyle;

    let text = "```\nneedle code\n```\n\n| Header |\n| --- |\n| needle table |\n\n<div>\nneedle source\n</div>\n";
    let (mut harness, manual) = fixture(text, ViewType::Rendered, false);
    harness.canopy.set_screen_size(Size::new(60, 30)).unwrap();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)
        })
        .unwrap();
    settle(&mut harness, &manual);
    harness.with_root_widget(|reader: &mut Markdown| {
        assert_eq!((reader.search_matches(), reader.search_position()), (3, 1));
    });
    let ground = |role| PartialStyle::new().bg(harness.canopy.style().resolve(role).bg);
    let (current, other) = (ground(view_search::CURRENT), ground(view_search::MATCH));
    let buffer = harness.tbuf();
    // Code lines, table cells, and source lines all mark the match alone.
    for (text, style) in [("needle", &current), ("needle", &other)] {
        assert!(
            buffer.contains_text_style(text, style),
            "missing search highlight for {text}"
        );
    }
    for text in [" code", " table", " source", "Header"] {
        assert!(!buffer.contains_text_style(text, &current), "{text}");
        assert!(!buffer.contains_text_style(text, &other), "{text}");
    }
    // The table's match marks its word within its cell.
    let bg = buffer.style_of("needle table").unwrap().bg;
    assert_eq!(Some(bg), other.bg.and_then(|paint| paint.solid_color()));
}

#[test]
fn provisional_source_search_keeps_line_offsets_and_highlights_only_matching_text() {
    use canopy::style::PartialStyle;

    let text = "# Settled\n\n<div>\nfirst line\nneedle provisional\n";
    let (mut harness, manual) = fixture(text, ViewType::Rendered, true);
    harness.canopy.set_screen_size(Size::new(60, 20)).unwrap();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)
        })
        .unwrap();
    settle(&mut harness, &manual);
    harness.with_root_widget(|reader: &mut Markdown| {
        let state = reader.shared.borrow();
        let document = &state.presentation.as_ref().unwrap().document;
        let block = document
            .blocks
            .iter()
            .find(|block| matches!(block.kind, BlockKind::Source { .. }))
            .unwrap();
        let unit = document.unit(block.unit_id).unwrap();
        assert!(block.provisional && !unit.atomic);
        let expected = unit.text.find("needle").unwrap();
        assert!(expected > 0);
        let found = &state.overlays.search[0];
        assert_eq!(found.start.unit_id, unit.id);
        assert_eq!(found.start.offset, expected);
        assert_eq!(found.end.offset, expected + "needle".len());
    });
    let style = harness.canopy.style().resolve(view_search::CURRENT);
    assert!(
        harness
            .tbuf()
            .contains_text_style("needle", &PartialStyle::new().bg(style.bg.clone()))
    );
    assert!(
        !harness
            .tbuf()
            .contains_text_style("first line", &PartialStyle::new().bg(style.bg))
    );
}

#[test]
fn changed_query_clears_source_highlights_before_work_and_cached_return() {
    for clear_while_inactive in [false, true] {
        let (mut harness, manual) = fixture("needle in source", ViewType::Source, false);
        settle(&mut harness, &manual);
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| {
                reader.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)
            })
            .unwrap();
        settle(&mut harness, &manual);
        if clear_while_inactive {
            harness
                .with_root_widget_context(|reader: &mut Markdown, ctx| {
                    reader.set_view_type(ctx, ViewType::Rendered)
                })
                .unwrap();
            settle(&mut harness, &manual);
        }
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| {
                let source = reader.nodes.as_ref().unwrap().source.unwrap();
                ctx.with_widget(source, |source: &MarkdownSource| {
                    assert_eq!(source.search_matches(), 1);
                    Ok(())
                })?;
                reader.set_search(ctx, SearchQuery::default(), Keep::Nothing)?;
                assert_eq!(reader.search_matches(), 0);
                ctx.with_widget(source, |source: &MarkdownSource| {
                    assert_eq!(source.search_matches(), 0);
                    Ok(())
                })
            })
            .unwrap();
        settle(&mut harness, &manual);
        if clear_while_inactive {
            harness
                .with_root_widget_context(|reader: &mut Markdown, ctx| {
                    reader.set_view_type(ctx, ViewType::Source)?;
                    assert!(reader.ready(), "return should reuse cached geometry");
                    ctx.with_widget(
                        reader.navigation_node().unwrap(),
                        |source: &MarkdownSource| {
                            assert_eq!(source.search_matches(), 0);
                            Ok(())
                        },
                    )
                })
                .unwrap();
        }
    }
}

/// Return the keys of the open copy menu whose commands can run, in order.
fn copy_menu(harness: &Harness) -> Vec<String> {
    let snapshot = harness.canopy.available_bindings(None).unwrap();
    let mut keys = snapshot
        .bindings
        .into_iter()
        .filter(|binding| binding.tier.mode() == Some("copy"))
        .filter(|binding| {
            binding
                .command
                .as_ref()
                .and_then(|command| command.availability.as_ref())
                .and_then(|availability| availability.status.as_ref())
                == Some(&CommandStatus::Enabled)
        })
        .map(|binding| binding.input.to_string())
        .collect::<Vec<_>>();
    keys.sort();
    keys
}

/// What the reader has put on the clipboard, in order.
fn copied(harness: &Harness) -> Vec<Clip> {
    harness.canopy.desktop_log().copied.clone()
}

#[test]
fn y_opens_a_copy_menu_of_what_the_reader_can_copy() {
    let text = "first\n\nsecond\n";
    let (mut harness, manual) = fixture(text, ViewType::Rendered, false);
    settle(&mut harness, &manual);

    // With nothing selected, the menu offers the whole source alone.
    harness.key('y').unwrap();
    assert_eq!(harness.canopy.mode(), Some("copy"));
    assert_eq!(copy_menu(&harness), ["s"]);
    harness.key('s').unwrap();
    settle(&mut harness, &manual);
    assert_eq!(copied(&harness), [text.into()]);

    // The block cursor marks the first block, which this copies.
    harness.key('i').unwrap();
    harness.key('y').unwrap();
    assert_eq!(copy_menu(&harness), ["s", "t"]);
    harness.key('t').unwrap();
    settle(&mut harness, &manual);
    let copied = copied(&harness);
    let block = copied[1].text().unwrap();
    assert!(
        block.starts_with("first") && !block.contains("second"),
        "{copied:?}"
    );
    assert_eq!(harness.canopy.mode(), None, "a key closes the menu");
}

#[test]
fn y_over_an_inspector_opens_its_copy_menu() {
    let text = "α\r\n\timmutable\n";
    let (mut harness, manual) = fixture(text, ViewType::Source, false);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| reader.inspect_source(ctx))
        .unwrap();
    manual.run_until_idle();
    harness.canopy.turn(TurnInput::Prepare).unwrap();

    // The menu adds all to the reader's keys, which the inspector's modal
    // admits. With no selection, this and all both take the whole content.
    harness.key('y').unwrap();
    assert_eq!(harness.canopy.mode(), Some("copy"));
    assert_eq!(copy_menu(&harness), ["a", "s", "t"]);
    harness.key('a').unwrap();
    service(&mut harness);
    settle(&mut harness, &manual);
    assert_eq!(copied(&harness), [text.into()]);
    harness.with_root_widget(|reader: &mut Markdown| assert!(reader.inspector.is_some()));
}

#[test]
fn source_copy_jobs_keep_frozen_bytes_and_fifo_order_across_append() {
    let initial = "α\r\n\tstart\n";
    let suffix = "\tend\r\n";
    let (mut harness, manual) = fixture(initial, ViewType::Source, true);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| reader.copy_source(ctx))
        .unwrap();
    let first = next_work(&mut harness, &manual);
    assert!(first.copy_id().is_some());
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.append(ctx, suffix)?;
            reader.copy_source(ctx)
        })
        .unwrap();
    service(&mut harness);
    first.finish();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| reader.copy_source(ctx))
        .unwrap();
    settle(&mut harness, &manual);
    assert_eq!(
        copied(&harness),
        [
            initial.into(),
            initial.into(),
            format!("{initial}{suffix}").into(),
        ]
    );
}

#[test]
fn inspector_copy_survives_escape_and_direct_dismissal() {
    for direct in [false, true] {
        let text = "α\r\n\timmutable\n";
        let (mut harness, manual) = fixture(text, ViewType::Source, false);
        settle(&mut harness, &manual);
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| reader.inspect_source(ctx))
            .unwrap();
        manual.run_until_idle();
        harness.canopy.turn(TurnInput::Prepare).unwrap();
        harness
            .with_unique(|inspector: &mut Inspector, ctx| inspector.copy_all(ctx))
            .unwrap();
        if direct {
            // No owner poll has consumed the accepted inspector event yet.
            harness
                .with_root_widget_context(|reader: &mut Markdown, ctx| {
                    reader.dismiss_inspector(ctx)
                })
                .unwrap();
        } else {
            service(&mut harness);
        }
        let held = manual.start_next().expect("owner copy work");
        assert!(held.copy_id().is_some());
        if !direct {
            harness.key(Key::parse_spec("Esc").unwrap()).unwrap();
            service(&mut harness);
        }
        harness.with_root_widget(|reader: &mut Markdown| {
            assert!(reader.inspector.is_none());
        });
        assert!(copied(&harness).is_empty());
        held.finish();
        settle(&mut harness, &manual);
        assert_eq!(copied(&harness), [text.into()]);
        assert!(!manual.run_next(), "one serialization completes the copy");
    }
}

#[test]
fn an_inspected_url_opens_while_its_copy_is_held() {
    let url = "https://example.com/path";
    let (mut harness, manual) = fixture(
        "[Link](https://example.com/path)\n",
        ViewType::Rendered,
        false,
    );
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| reader.activate(ctx))
        .unwrap();
    manual.run_until_idle();
    harness.canopy.turn(TurnInput::Prepare).unwrap();
    harness
        .with_unique(|inspector: &mut Inspector, ctx| {
            inspector.copy_all(ctx)?;
            inspector.open_url()?;
            inspector.dismiss(ctx)
        })
        .unwrap();
    service(&mut harness);
    let held = manual.start_next().expect("owner copy work");
    assert!(held.copy_id().is_some());
    assert!(harness.with_root_widget(|reader: &mut Markdown| reader.inspector.is_none()));
    assert!(copied(&harness).is_empty());
    assert_eq!(harness.canopy.desktop_log().opened, [url]);
    held.finish();
    settle(&mut harness, &manual);
    assert_eq!(copied(&harness), [url.into()]);
    assert_eq!(harness.canopy.desktop_log().opened, [url]);
}

#[test]
fn failed_inspector_copy_admission_does_not_discard_later_open_or_close() {
    for direct in [false, true] {
        let (mut harness, manual) = fixture(
            "[Link](https://example.com/path)\n",
            ViewType::Rendered,
            false,
        );
        settle(&mut harness, &manual);
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| reader.activate(ctx))
            .unwrap();
        manual.run_until_idle();
        harness.canopy.turn(TurnInput::Prepare).unwrap();
        // The owner refuses the copy, and still opens the link.
        harness.with_root_widget(|reader: &mut Markdown| reader.options.copy_limit = usize::MAX);
        harness
            .with_unique(|inspector: &mut Inspector, ctx| {
                inspector.copy_all(ctx)?;
                inspector.open_url()?;
                if !direct {
                    inspector.dismiss(ctx)?;
                }
                Ok(())
            })
            .unwrap();
        if direct {
            harness
                .with_root_widget_context(|reader: &mut Markdown, ctx| {
                    reader.dismiss_inspector(ctx)
                })
                .unwrap();
        } else {
            service(&mut harness);
        }
        harness.with_root_widget(|reader: &mut Markdown| {
            assert!(reader.inspector.is_none());
            assert!(reader.action_status().contains("Failed:"));
        });
        assert!(copied(&harness).is_empty());
        assert_eq!(
            harness.canopy.desktop_log().opened,
            ["https://example.com/path"]
        );
    }
}

#[test]
fn followed_links_open_at_once_and_inspected_links_on_open() {
    let wiki = LocalLink {
        path: "work/verber".into(),
        fragment: Some("Plans".into()),
        wiki: true,
    };
    for follow in [true, false] {
        let (mut harness, manual) = configured(
            "[[work/verber#Plans|Verber]] and [site](https://example.com)\n",
            ViewType::Rendered,
            false,
            |options| options.follow_links = follow,
        );
        let events = serve(&mut harness, &[EventKind::Follow]);
        settle(&mut harness, &manual);
        let mut links = Vec::new();
        for _ in 0..2 {
            harness
                .with_root_widget_context(|reader: &mut Markdown, ctx| {
                    reader.next_object(ctx, 1)?;
                    reader.activate(ctx)
                })
                .unwrap();
            service(&mut harness);
            if !follow {
                // Without following, the inspector shows the destination and
                // its Open follows it.
                harness
                    .with_unique(|inspector: &mut Inspector, _| inspector.open_url())
                    .unwrap();
                harness
                    .with_root_widget_context(|reader: &mut Markdown, ctx| {
                        reader.dismiss_inspector(ctx)
                    })
                    .unwrap();
                service(&mut harness);
            }
            links.extend(
                take_follows(&events)
                    .into_iter()
                    .map(|request| request.link),
            );
        }
        assert_eq!(links, slice::from_ref(&wiki), "follow {follow}");
        assert_eq!(
            harness.canopy.desktop_log().opened,
            ["https://example.com/"],
            "follow {follow}"
        );
    }
}

/// Copy the displayed source, and return the job that serializes it.
fn hold_copy(harness: &mut Harness, manual: &ManualExecutor) -> HeldWork {
    reader(harness, |reader, ctx| reader.copy_source(ctx));
    let held = manual.start_next().expect("the copy of the source");
    assert!(held.copy_id().is_some());
    held
}

#[test]
fn a_copy_reaches_the_clipboard_once_its_text_is_ready() {
    let text = "α\r\n\tend\n";
    let (mut harness, manual) = fixture(text, ViewType::Source, false);
    settle(&mut harness, &manual);
    // The first copy frees its slot, so a second one after it has a slot too.
    for copies in 1..=2 {
        let held = hold_copy(&mut harness, &manual);
        service(&mut harness);
        assert_eq!(copied(&harness).len(), copies - 1);
        assert_eq!(
            harness.with_root_widget(|reader: &mut Markdown| reader.action_status()),
            "Copying"
        );
        held.finish();
        service(&mut harness);
        assert_eq!(copied(&harness), vec![Clip::from(text); copies]);
        assert_eq!(
            harness.with_root_widget(|reader: &mut Markdown| reader.action_status()),
            "Done"
        );
        let notice = harness.canopy.notices().last().cloned().expect("a notice");
        assert_eq!(notice.message, "copied 2 lines");
        assert_eq!(notice.level, NoticeLevel::Info);
    }
}

#[test]
fn a_copy_that_completes_after_a_replacement_copies_nothing() {
    for fails in [false, true] {
        let (mut harness, manual) = fixture("old", ViewType::Source, false);
        settle(&mut harness, &manual);
        let held = hold_copy(&mut harness, &manual);
        reader(&mut harness, |reader, ctx| {
            reader
                .replace(ctx, DocumentInput::Complete("new".into()), Keep::Nothing)
                .map(|_| ())
        });
        if fails {
            held.fail("late");
        } else {
            held.finish();
        }
        settle(&mut harness, &manual);
        assert!(copied(&harness).is_empty(), "fails {fails}");
        assert!(harness.canopy.notices().is_empty(), "fails {fails}");
        assert_eq!(
            harness.with_root_widget(|reader: &mut Markdown| reader.action_status()),
            "",
            "the status belongs to the new document, fails {fails}"
        );
    }
}

#[test]
fn a_mail_link_opens() {
    for (text, url) in [
        (
            "[Mail](mailto:a@b.test?subject=Two%20words)\n",
            "mailto:a@b.test?subject=Two%20words",
        ),
        ("Write to a@b.test today.\n", "mailto:a@b.test"),
        ("Write to <a@b.test> today.\n", "mailto:a@b.test"),
    ] {
        let (mut harness, manual) = configured(text, ViewType::Rendered, false, |options| {
            options.follow_links = true;
        });
        settle(&mut harness, &manual);
        reader(&mut harness, |reader, ctx| reader.activate(ctx));
        assert_eq!(harness.canopy.desktop_log().opened, [url]);
        assert!(harness.canopy.notices().is_empty(), "{url}");
    }
}

#[test]
fn the_answer_of_the_host_to_a_followed_link_is_its_status() {
    let missing = Some((NoticeLevel::Error, "nothing named other.md"));
    let refused = Some((NoticeLevel::Warning, "not here"));
    let failed = Some((NoticeLevel::Error, "gone"));
    for (reply, status, notice) in [
        (Reply::Found, "Done", None),
        (Reply::Text("text".into()), "Done", None),
        (Reply::Image(two_tone()), "Done", None),
        (Reply::Missing, "Failed: nothing named other.md", missing),
        (
            Reply::Refused("not here".into()),
            "Rejected: not here",
            refused,
        ),
        (Reply::Failed("gone".into()), "Failed: gone", failed),
    ] {
        for replaced in [false, true] {
            let (mut harness, manual) =
                configured("[next](other.md)\n", ViewType::Rendered, false, |options| {
                    options.follow_links = true;
                });
            let events = serve(&mut harness, &[EventKind::Follow]);
            settle(&mut harness, &manual);
            // The second answer is a duplicate, which does nothing.
            reader(&mut harness, |reader, ctx| {
                reader.activate(ctx)?;
                assert_eq!(reader.action_status(), "Following");
                let id = take_follows(&events)[0].id;
                if replaced {
                    reader.replace(ctx, DocumentInput::Complete("new".into()), Keep::Nothing)?;
                }
                for _ in 0..2 {
                    reader.reply(ctx, id, reply.clone())?;
                }
                Ok(())
            });
            let (status, notice) = if replaced {
                ("", None)
            } else {
                (status, notice)
            };
            assert_eq!(
                harness.with_root_widget(|reader: &mut Markdown| reader.action_status()),
                status
            );
            let notices = harness.canopy.notices();
            let posted = notices
                .iter()
                .map(|notice| (notice.level, notice.message.as_str(), notice.repeats))
                .collect::<Vec<_>>();
            let expected = notice.map(|(level, message)| (level, message, 1));
            assert_eq!(posted, expected.into_iter().collect::<Vec<_>>());
        }
    }
}

#[test]
fn the_status_shows_the_latest_action_that_goes_on() {
    let (mut harness, manual) =
        configured("[next](other.md)\n", ViewType::Rendered, false, |options| {
            options.follow_links = true;
        });
    let events = serve(&mut harness, &[EventKind::Follow]);
    settle(&mut harness, &manual);
    let status = |harness: &mut Harness| {
        harness.with_root_widget(|reader: &mut Markdown| reader.action_status())
    };
    let first = hold_copy(&mut harness, &manual);
    reader(&mut harness, |reader, ctx| reader.copy_source(ctx));
    first.finish();
    service(&mut harness);
    assert_eq!(copied(&harness).len(), 1);
    assert_eq!(status(&mut harness), "Copying", "the second copy goes on");
    let second = manual.start_next().expect("the second copy");
    reader(&mut harness, |reader, ctx| reader.activate(ctx));
    second.finish();
    service(&mut harness);
    assert_eq!(copied(&harness).len(), 2);
    assert_eq!(status(&mut harness), "Following", "the link goes on");
    let id = take_follows(&events)[0].id;
    answer(&mut harness, [(id, Reply::Found)]);
    assert_eq!(status(&mut harness), "Done");
}

#[test]
fn an_edit_that_cancels_a_followed_link_clears_its_status() {
    for taken in [false, true] {
        let (mut harness, manual) =
            configured("[next](other.md)\n", ViewType::Rendered, false, |options| {
                options.follow_links = true;
            });
        let events = serve(&mut harness, &[EventKind::Follow]);
        settle(&mut harness, &manual);
        reader(&mut harness, |reader, ctx| {
            reader.activate(ctx)?;
            assert_eq!(reader.action_status(), "Following");
            if taken {
                assert_eq!(take_follows(&events).len(), 1);
            }
            let epoch = reader.epoch();
            reader.apply_edit(ctx, epoch, 0, 0, "New. ".into())?;
            assert!(take_follows(&events).is_empty(), "taken {taken}");
            assert_eq!(reader.action_status(), "", "taken {taken}");
            Ok(())
        });
    }
}

/// A desktop without a clipboard or a browser.
struct NoDesktop;

impl Desktop for NoDesktop {
    fn copy(&mut self, _clip: Clip) -> Result<()> {
        Err(Error::app("no clipboard"))
    }

    fn open_url(&mut self, _url: &str) -> Result<()> {
        Err(Error::app("no browser"))
    }
}

#[test]
fn a_desktop_that_refuses_fails_the_action() {
    let (executor, manual) = MarkdownExecutor::manual(ExecutorOptions::default());
    let options = MarkdownOptions {
        executor,
        external_search: true,
        follow_links: true,
        coalesce: Duration::ZERO,
        ..MarkdownOptions::default()
    };
    let mut harness =
        builder(Markdown::new("[Link](https://example.com/)\n".into(), options).unwrap())
            .register::<Markdown>()
            .configure(|setup| {
                setup.set_desktop(NoDesktop);
                Ok(())
            })
            .size(40, 8)
            .build()
            .unwrap();
    settle(&mut harness, &manual);
    let check = |harness: &mut Harness, reason: &str| {
        let notice = harness.canopy.notices().last().cloned().expect("a notice");
        assert_eq!(notice.message, reason);
        assert_eq!(notice.level, NoticeLevel::Error);
        harness.with_root_widget(|reader: &mut Markdown| {
            assert_eq!(reader.action_status(), format!("Failed: {reason}"));
            assert!(
                reader.status_items().is_empty(),
                "a toast reports the failure"
            );
        });
    };
    hold_copy(&mut harness, &manual).finish();
    service(&mut harness);
    check(&mut harness, "no clipboard");
    reader(&mut harness, |reader, ctx| reader.activate(ctx));
    check(&mut harness, "no browser");
    assert!(
        !harness.with_root_widget(|reader: &mut Markdown| reader.inspector_open()),
        "the link was tried, so no inspector offers it again"
    );
}

#[test]
fn a_local_link_waits_for_the_copy_before_it() {
    for fails in [false, true] {
        let (executor, manual) = MarkdownExecutor::manual(ExecutorOptions::default());
        let reader = Markdown::new(
            "[next](other.md)\n".into(),
            MarkdownOptions {
                executor,
                external_search: true,
                follow_links: true,
                coalesce: Duration::ZERO,
                ..MarkdownOptions::default()
            },
        )
        .unwrap();
        let polls = Rc::new(Cell::new(0));
        let mut harness = builder(TestHost::new(reader, &[EventKind::Follow], polls.clone()))
            .register::<Markdown>()
            .size(40, 8)
            .build()
            .unwrap();
        next_child_work(&mut harness, &manual).finish();
        for _ in 0..2 {
            harness.canopy.turn(TurnInput::Wake).unwrap();
        }
        harness
            .with_unique(|reader: &mut Markdown, ctx| {
                reader.copy_source(ctx)?;
                reader.activate(ctx)
            })
            .unwrap();
        let held = manual.start_next().expect("the copy of the source");
        harness.canopy.turn(TurnInput::Wake).unwrap();
        // The host would replace the document, which cancels the copy.
        assert!(take_host(&mut harness).is_empty(), "fails {fails}");
        polls.set(0);
        if fails {
            held.fail("late");
        } else {
            held.finish();
        }
        for _ in 0..2 {
            harness.canopy.turn(TurnInput::Wake).unwrap();
        }
        assert!(
            polls.get() > 0,
            "the host learns of the link, fails {fails}"
        );
        assert_eq!(copied(&harness).len(), usize::from(!fails));
        assert!(
            matches!(&take_host(&mut harness)[..], [ReaderEvent::Follow(request)] if request.link.path == "other.md"),
            "fails {fails}"
        );
    }
}

#[test]
fn the_status_line_shows_where_the_selected_link_leads() {
    let (mut harness, manual) = configured(
        "[[Note#Plans]] and [[#Here]]\n\n# Here\n",
        ViewType::Rendered,
        false,
        |_| {},
    );
    harness.canopy.set_screen_size(Size::new(80, 8)).unwrap();
    settle(&mut harness, &manual);
    // An unlabelled wikilink reads as Obsidian shows it.
    assert!(harness.tbuf().contains_text("Note › Plans and Here"));
    for expected in ["→ [[Note#Plans]]", "→ #Here"] {
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| reader.next_object(ctx, 1))
            .unwrap();
        service(&mut harness);
        assert!(
            harness.tbuf().contains_text(expected),
            "{expected}\n{}",
            harness.screen()
        );
    }
}

#[test]
fn a_link_that_cannot_open_says_which_links_do_not() {
    let (mut harness, manual) = configured(
        "[a file](ftp://example.com/a)\n",
        ViewType::Rendered,
        false,
        |_| {},
    );
    harness.canopy.set_screen_size(Size::new(80, 12)).unwrap();
    settle(&mut harness, &manual);
    reader(&mut harness, |reader, ctx| reader.next_object(ctx, 1));
    service(&mut harness);
    let reason = "ftp: links do not open";
    assert!(
        harness.tbuf().contains_text(&format!("→ {reason}")),
        "{}",
        harness.screen()
    );
    reader(&mut harness, |reader, ctx| reader.activate(ctx));
    let notice = harness.canopy.notices().last().cloned().expect("a notice");
    assert_eq!(
        (notice.level, notice.message.as_str()),
        (NoticeLevel::Warning, reason)
    );
}

#[test]
fn local_links_without_host_support_open_the_inspector() {
    let (mut harness, manual) = configured("[[Note]]\n", ViewType::Rendered, false, |options| {
        options.follow_links = true;
    });
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| reader.activate(ctx))
        .unwrap();
    service(&mut harness);
    assert_eq!(
        harness.with_root_widget(|reader: &mut Markdown| reader.action_status()),
        ""
    );
    assert!(harness.with_unique(|_: &mut Inspector, _| Ok(())).is_ok());
}

#[test]
fn reveal_anchor_finds_a_heading_by_slug_or_text() {
    let text = format!("{}## Far Away\n\nEnd.\n", "Line.\n\n".repeat(40));
    for (anchor, found) in [
        ("far-away", true),
        ("far away", true),
        ("FAR AWAY", true),
        ("Missing", false),
    ] {
        let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
        let events = serve(&mut harness, &[EventKind::Jump]);
        settle(&mut harness, &manual);
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| {
                assert_eq!(reader.reveal_anchor(ctx, anchor)?, found, "{anchor}");
                Ok(())
            })
            .unwrap();
        service(&mut harness);
        assert_eq!(harness.tbuf().contains_text("Far Away"), found, "{anchor}");
        // The host keeps its own history, so its reveal is no jump.
        assert!(take_jumps(&events).is_empty(), "{anchor}");
        harness.with_root_widget(|reader: &mut Markdown| {
            assert!(reader.doc.return_position.is_none(), "{anchor}");
        });
    }
}

#[test]
fn block_links_reveal_their_block() {
    for (target, shown) in [("^far", "Far block."), ("^quoted", "Quoted line.")] {
        let text = format!(
            "[[#{target}]]\n\n{}Far block. ^far\n\n> Quoted line.\n\n^quoted\n",
            "Line.\n\n".repeat(40)
        );
        let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
        settle(&mut harness, &manual);
        assert!(!harness.tbuf().contains_text(shown));
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| reader.activate(ctx))
            .unwrap();
        service(&mut harness);
        assert!(
            harness.tbuf().contains_text(shown),
            "{target}\n{}",
            harness.screen()
        );
        assert!(!harness.tbuf().contains_text("^far"));
    }
}

#[test]
fn successful_jumps_queue_the_position_they_left() {
    let text = format!("[[#Far]] [[#Missing]]\n\n{}# Far\n", "Line.\n\n".repeat(40));
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
    let events = serve(&mut harness, &[EventKind::Jump]);
    settle(&mut harness, &manual);
    let start = harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| reader.position(ctx))
        .unwrap();
    for _ in 0..2 {
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| {
                reader.next_object(ctx, 1)?;
                reader.activate(ctx)
            })
            .unwrap();
        service(&mut harness);
    }
    // The heading jump queued where it left; the unknown anchor queued nothing.
    assert_eq!(take_jumps(&events), [start]);
    assert!(take_jumps(&events).is_empty(), "each jump goes once");
}

#[test]
fn a_link_to_no_part_of_the_document_says_so() {
    let (mut harness, manual) = fixture("[[#Missing]]\n", ViewType::Rendered, false);
    settle(&mut harness, &manual);
    reader(&mut harness, |reader, ctx| reader.activate(ctx));
    assert_eq!(
        harness.with_root_widget(|reader: &mut Markdown| reader.action_status()),
        "Failed: nothing named #Missing"
    );
    let notices = harness.canopy.notices();
    let [notice] = notices else {
        panic!("one notice: {notices:?}")
    };
    assert_eq!(
        (notice.level, notice.message.as_str()),
        (NoticeLevel::Error, "nothing named #Missing")
    );
}

#[test]
fn a_footnote_reference_jumps_to_its_note_in_another_case() {
    let text = format!(
        "See[^Note].\n\n{}[^note]: The note.\n",
        "Line.\n\n".repeat(40)
    );
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
    settle(&mut harness, &manual);
    assert!(!harness.tbuf().contains_text("The note."));
    reader(&mut harness, |reader, ctx| reader.activate(ctx));
    service(&mut harness);
    assert!(harness.tbuf().contains_text("The note."));
}

/// A 64 by 32 image, red on its left half and blue on its right.
pub(super) fn two_tone() -> Arc<image::RgbaImage> {
    Arc::new(image::RgbaImage::from_fn(64, 32, |x, _| {
        if x < 32 {
            image::Rgba([220, 20, 20, 255])
        } else {
            image::Rgba([20, 20, 220, 255])
        }
    }))
}

#[test]
fn image_blocks_ask_the_host_and_lay_out_what_it_supplies() {
    let text = "![Local](pics/a.png)\n\n![Remote](https://example.com/b.png)\n\nAfter.\n";
    for served in [false, true] {
        let (mut harness, manual) = fixture(text, ViewType::Rendered, false);
        let events = served.then(|| serve(&mut harness, &[EventKind::Resource]));
        settle(&mut harness, &manual);
        // Before the image arrives, its alt text and destination stand in.
        assert!(harness.tbuf().contains_text("Local"));
        assert!(harness.tbuf().contains_text("pics/a.png"));
        let pending = harness.with_root_widget(|reader: &mut Markdown| reader.resources_pending());
        assert_eq!(pending, served);
        let Some(events) = events else {
            continue;
        };
        let requests = take_resources(&events);
        // Only the local image is asked for, and only once.
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].target.path, "pics/a.png");
        service(&mut harness);
        assert!(take_resources(&events).is_empty());
        let before = harness.with_root_widget(|reader: &mut Markdown| {
            reader
                .shared
                .borrow()
                .presentation
                .as_ref()
                .map_or(0, |p| p.height())
        });
        // An unknown id changes nothing.
        answer(
            &mut harness,
            [
                (999, Reply::Missing),
                (requests[0].id, Reply::Image(two_tone())),
            ],
        );
        settle(&mut harness, &manual);
        let after = harness.with_root_widget(|reader: &mut Markdown| {
            reader
                .shared
                .borrow()
                .presentation
                .as_ref()
                .map_or(0, |p| p.height())
        });
        // 64 by 32 pixels fit 32 columns by 8 rows in the 40-cell view.
        assert!(after > before, "{before} -> {after}");
        assert!(!harness.tbuf().contains_text("pics/a.png"));
        let painted = harness.tbuf().lines().iter().any(|line| {
            line.chars()
                .any(|c| ('\u{2580}'..='\u{259f}').contains(&c) || c != ' ' && !c.is_ascii())
        });
        assert!(painted, "{}", harness.screen());
    }
}

#[test]
fn an_ascii_embed_marks_its_cut_in_ascii() {
    let (mut harness, manual) = configured("![[note]]\n", ViewType::Rendered, false, |o| {
        o.glyphs = GlyphPreset::Ascii;
    });
    let events = serve(&mut harness, &[EventKind::Resource]);
    harness.canopy.set_screen_size(Size::new(60, 40)).unwrap();
    settle(&mut harness, &manual);
    let requests = take_resources(&events);
    let note: String = (0..40).map(|line| format!("Line {line}.\n\n")).collect();
    answer(&mut harness, [(requests[0].id, Reply::Text(note))]);
    settle(&mut harness, &manual);
    let screen = harness.screen();
    assert!(screen.contains("| ..."), "{screen}");
    assert!(!screen.contains('…'), "{screen}");
}

#[test]
fn embeds_show_their_section_and_links_that_name_nothing_show_faint() {
    let (mut harness, manual) = fixture(
        "![[note#Plans]]\n\n[[Gone]] and [[Here]]\n",
        ViewType::Rendered,
        false,
    );
    let events = serve(&mut harness, &[EventKind::Resource]);
    harness.canopy.set_screen_size(Size::new(60, 16)).unwrap();
    settle(&mut harness, &manual);
    let requests = take_resources(&events);
    let kinds: Vec<(ResourceKind, &str)> = requests
        .iter()
        .map(|request| (request.kind, request.target.path.as_str()))
        .collect();
    assert_eq!(
        kinds,
        [
            (ResourceKind::Note, "note"),
            (ResourceKind::Link, "Gone"),
            (ResourceKind::Link, "Here")
        ]
    );
    answer(
        &mut harness,
        [
            (
                requests[0].id,
                Reply::Text("# Note\n\n## Plans\n\nShip it.\n\n## Later\n\nNot now.\n".into()),
            ),
            (requests[1].id, Reply::Missing),
            (requests[2].id, Reply::Found),
        ],
    );
    settle(&mut harness, &manual);
    assert!(!harness.with_root_widget(|reader: &mut Markdown| reader.resources_pending()));
    let screen = harness.screen();
    assert!(
        screen.contains("## Plans") && screen.contains("Ship it."),
        "{screen}"
    );
    assert!(!screen.contains("Not now."), "{screen}");
    let roles = harness.with_root_widget(|reader: &mut Markdown| {
        let p = reader.shared.borrow().presentation.clone().unwrap();
        (0..p.height())
            .flat_map(|row| p.row(row).unwrap().runs.clone())
            .filter(|run| run.text == "Gone" || run.text == "Here")
            .map(|run| (run.text, run.role))
            .collect::<Vec<_>>()
    });
    assert_eq!(
        roles,
        [
            ("Gone".to_owned(), "markdown/missing-link"),
            ("Here".to_owned(), "markdown/link")
        ]
    );
}

#[test]
fn links_past_the_request_bound_settle_without_asking() {
    // Remote links never count toward the bound; local ones past it keep
    // their text.
    let mut text = String::new();
    for i in 0..600 {
        text.push_str(&format!("<https://example.com/{i}>\n\n"));
    }
    for i in 0..=RESOURCE_TOTAL {
        text.push_str(&format!("[[n{i}]]\n\n"));
    }
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
    let events = serve(&mut harness, &[EventKind::Resource]);
    settle(&mut harness, &manual);
    assert_eq!(drain_resources(&mut harness, &events).len(), RESOURCE_TOTAL);
    assert!(!harness.with_root_widget(|reader: &mut Markdown| reader.resources_pending()));
}

#[test]
fn an_answer_for_a_replaced_document_changes_nothing() {
    let (mut harness, manual) = fixture("[[Gone]]\n", ViewType::Rendered, false);
    let events = serve(&mut harness, &[EventKind::Resource]);
    settle(&mut harness, &manual);
    let old = take_resources(&events);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader
                .replace(
                    ctx,
                    DocumentInput::Complete("[[Gone]]\n".into()),
                    Keep::Nothing,
                )
                .map(drop)
        })
        .unwrap();
    settle(&mut harness, &manual);
    answer(&mut harness, [(old[0].id, Reply::Missing)]);
    settle(&mut harness, &manual);
    assert!(harness.with_root_widget(|reader: &mut Markdown| reader.resources_pending()));
    let missing = harness.with_root_widget(|reader: &mut Markdown| !reader.link_missing("Gone"));
    assert!(missing, "a stale answer marks nothing missing");
}

#[test]
fn a_recheck_asks_again_and_keeps_what_shows_until_it_hears() {
    let (mut harness, manual) = fixture(
        "![[note]]\n\n[[Gone]] and [[Here]]\n",
        ViewType::Rendered,
        false,
    );
    let events = serve(&mut harness, &[EventKind::Resource]);
    harness.canopy.set_screen_size(Size::new(60, 16)).unwrap();
    settle(&mut harness, &manual);
    let first = take_resources(&events);
    answer(
        &mut harness,
        [
            (first[0].id, Reply::Text("First text.\n".into())),
            (first[1].id, Reply::Missing),
            (first[2].id, Reply::Found),
        ],
    );
    settle(&mut harness, &manual);
    assert!(harness.with_root_widget(|reader: &mut Markdown| reader.link_missing("Gone")));
    assert!(harness.tbuf().contains_text("First text."));
    // Links only: the embed is not asked for again.
    harness.with_root_widget(|reader: &mut Markdown| {
        reader
            .recheck_resources(|kind, _| kind == ResourceKind::Link)
            .unwrap();
    });
    let links = take_resources(&events);
    assert_eq!(
        links.iter().map(|request| request.kind).collect::<Vec<_>>(),
        [ResourceKind::Link, ResourceKind::Link]
    );
    assert!(
        harness.with_root_widget(|reader: &mut Markdown| reader.link_missing("Gone")),
        "a link stays faint until its new answer arrives"
    );
    answer(
        &mut harness,
        [(links[0].id, Reply::Found), (links[1].id, Reply::Found)],
    );
    assert!(!harness.with_root_widget(|reader: &mut Markdown| reader.link_missing("Gone")));
    // A changed note shows its new text.
    harness.with_root_widget(|reader: &mut Markdown| {
        reader
            .recheck_resources(|kind, _| kind == ResourceKind::Note)
            .unwrap();
    });
    let notes = take_resources(&events);
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].kind, ResourceKind::Note);
    answer(
        &mut harness,
        [(notes[0].id, Reply::Text("Second text.\n".into()))],
    );
    settle(&mut harness, &manual);
    assert!(harness.tbuf().contains_text("Second text."));
    assert!(!harness.with_root_widget(|reader: &mut Markdown| reader.resources_pending()));
}

#[test]
fn a_recheck_during_a_request_asks_again_after_its_answer() {
    let (mut harness, manual) = fixture("[[Later]]\n", ViewType::Rendered, false);
    let events = serve(&mut harness, &[EventKind::Resource]);
    settle(&mut harness, &manual);
    let first = take_resources(&events);
    assert_eq!(first.len(), 1);
    // The files change while the check is on its way.
    harness.with_root_widget(|reader: &mut Markdown| {
        reader
            .recheck_resources(|kind, _| kind == ResourceKind::Link)
            .unwrap();
    });
    assert_eq!(
        take_resources(&events),
        [],
        "the check in flight is not asked twice"
    );
    answer(&mut harness, [(first[0].id, Reply::Missing)]);
    assert!(harness.with_root_widget(|reader: &mut Markdown| reader.link_missing("Later")));
    let again = take_resources(&events);
    assert_eq!(again.len(), 1, "the stale answer is asked for again");
    answer(&mut harness, [(again[0].id, Reply::Found)]);
    assert!(!harness.with_root_widget(|reader: &mut Markdown| reader.link_missing("Later")));
    assert!(!harness.with_root_widget(|reader: &mut Markdown| reader.resources_pending()));
}

#[test]
fn a_recheck_counts_only_what_was_asked_toward_the_bound() {
    // An embed past the bound is never asked for, so a recheck frees none
    // of the bound for it.
    let mut text = String::new();
    for i in 0..RESOURCE_TOTAL {
        text.push_str(&format!("[[n{i}]]\n\n"));
    }
    text.push_str("![[late]]\n");
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
    let events = serve(&mut harness, &[EventKind::Resource]);
    settle(&mut harness, &manual);
    assert_eq!(
        drain_resources(&mut harness, &events).len(),
        RESOURCE_TOTAL,
        "the embed past the bound is skipped"
    );
    harness.with_root_widget(|reader: &mut Markdown| {
        reader
            .recheck_resources(|kind, _| kind == ResourceKind::Note)
            .unwrap();
    });
    assert_eq!(
        drain_resources(&mut harness, &events).len(),
        0,
        "a skipped embed frees nothing"
    );
    harness.with_root_widget(|reader: &mut Markdown| {
        reader
            .recheck_resources(|kind, _| kind == ResourceKind::Link)
            .unwrap();
    });
    assert_eq!(
        drain_resources(&mut harness, &events).len(),
        RESOURCE_TOTAL,
        "the links are asked again"
    );
}

#[test]
fn a_named_recheck_asks_again_only_for_its_destinations() {
    let (mut harness, manual) = fixture(
        "![a](img/a.png)\n\n![b](img/b.png)\n\n![c](other/c.png)\n\n[[img/b.png]]\n",
        ViewType::Rendered,
        false,
    );
    let events = serve(&mut harness, &[EventKind::Resource]);
    harness.canopy.set_screen_size(Size::new(60, 16)).unwrap();
    settle(&mut harness, &manual);
    let first = take_resources(&events);
    assert_eq!(first.len(), 4);
    answer(
        &mut harness,
        first.iter().map(|request| (request.id, Reply::Missing)),
    );
    // One directory changed: only its images are asked again. The link to
    // the same file stays as it is.
    harness.with_root_widget(|reader: &mut Markdown| {
        reader
            .recheck_resources(|kind, destination| {
                kind == ResourceKind::Image && destination.starts_with("img/")
            })
            .unwrap();
    });
    let again = take_resources(&events);
    let mut asked: Vec<_> = again
        .iter()
        .map(|request| (request.kind, request.destination.as_str()))
        .collect();
    asked.sort_unstable_by_key(|(_, destination)| *destination);
    assert_eq!(
        asked,
        [
            (ResourceKind::Image, "img/a.png"),
            (ResourceKind::Image, "img/b.png")
        ]
    );
    assert_eq!(take_resources(&events), [], "each is asked once");
}

#[test]
fn a_named_recheck_during_a_request_asks_again_after_its_answer() {
    let (mut harness, manual) = fixture("[[Later]] and [[Other]]\n", ViewType::Rendered, false);
    let events = serve(&mut harness, &[EventKind::Resource]);
    settle(&mut harness, &manual);
    let first = take_resources(&events);
    assert_eq!(first.len(), 2);
    harness.with_root_widget(|reader: &mut Markdown| {
        reader
            .recheck_resources(|_, destination| destination == "Later")
            .unwrap();
    });
    assert_eq!(
        take_resources(&events),
        [],
        "the check in flight is not asked twice"
    );
    answer(
        &mut harness,
        first.iter().map(|request| (request.id, Reply::Missing)),
    );
    let again = take_resources(&events);
    assert_eq!(
        again
            .iter()
            .map(|request| request.destination.as_str())
            .collect::<Vec<_>>(),
        ["Later"],
        "only the named answer is asked for again"
    );
}

#[test]
fn a_named_recheck_counts_again_toward_the_bound() {
    let mut text = String::new();
    for i in 0..RESOURCE_TOTAL {
        text.push_str(&format!("[[n{i}]]\n\n"));
    }
    text.push_str("[[late]]\n");
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
    let events = serve(&mut harness, &[EventKind::Resource]);
    settle(&mut harness, &manual);
    assert_eq!(drain_resources(&mut harness, &events).len(), RESOURCE_TOTAL);
    // The link past the bound was never asked for, so naming it frees
    // nothing. A named answered link frees its own place, and takes it again.
    harness.with_root_widget(|reader: &mut Markdown| {
        reader
            .recheck_resources(|_, destination| ["late", "n7"].contains(&destination))
            .unwrap();
    });
    assert_eq!(drain_resources(&mut harness, &events), ["n7"]);
}

#[test]
fn an_image_takes_its_size_hint_and_follows_on_enter() {
    let (mut harness, manual) = configured("![[pic.png|80]]\n", ViewType::Rendered, false, |o| {
        o.follow_links = true;
    });
    let events = serve(&mut harness, &[EventKind::Follow, EventKind::Resource]);
    settle(&mut harness, &manual);
    let id = take_resources(&events)[0].id;
    answer(&mut harness, [(id, Reply::Image(two_tone()))]);
    settle(&mut harness, &manual);
    // 80 pixels at 8 to a column: 10 columns, and 3 rows at the image's
    // aspect.
    let painted: Vec<usize> = harness
        .tbuf()
        .lines()
        .iter()
        .map(|line| line.chars().filter(|c| !c.is_ascii()).count())
        .filter(|count| *count > 0)
        .collect();
    assert_eq!(painted.len(), 3, "{painted:?}");
    assert!(painted.iter().all(|count| *count <= 10), "{painted:?}");
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| reader.activate(ctx))
        .unwrap();
    service(&mut harness);
    let link = &take_follows(&events)[0].link;
    assert!(link.path == "pic.png" && link.wiki, "{link:?}");
}

#[test]
fn markdown_adopts_terminal_cell_pixels_for_kitty_images() {
    use canopy::render::GraphicsCapabilities;

    let (mut harness, manual) = fixture("![square](sq.png)\n", ViewType::Rendered, false);
    harness.canopy.set_screen_size(Size::new(70, 20)).unwrap();
    harness.canopy.set_graphics(GraphicsCapabilities {
        kitty_placeholders: true,
        cell_pixels: Some((8, 16)),
    });
    let events = serve(&mut harness, &[EventKind::Resource]);
    settle(&mut harness, &manual);
    let id = take_resources(&events)[0].id;
    let square = Arc::new(image::RgbaImage::from_pixel(
        160,
        160,
        image::Rgba([40, 140, 220, 255]),
    ));
    answer(&mut harness, [(id, Reply::Image(square))]);
    settle(&mut harness, &manual);

    let graphics = harness.buf().graphics();
    assert_eq!(graphics.len(), 1);
    assert_eq!((graphics[0].cols, graphics[0].rows), (32, 16));

    // Changing terminal cell aspect ratio triggers geometry re-preparation.
    harness.canopy.set_graphics(GraphicsCapabilities {
        kitty_placeholders: true,
        cell_pixels: Some((10, 25)),
    });
    settle(&mut harness, &manual);

    let graphics = harness.buf().graphics();
    assert_eq!(graphics.len(), 1);
    assert_eq!((graphics[0].cols, graphics[0].rows), (40, 16));
}

#[test]
fn a_failed_image_shows_why() {
    let (mut harness, manual) = fixture("![Gone](gone.png)\n", ViewType::Rendered, false);
    let events = serve(&mut harness, &[EventKind::Resource]);
    settle(&mut harness, &manual);
    let id = take_resources(&events)[0].id;
    answer(&mut harness, [(id, Reply::Failed("cannot decode".into()))]);
    settle(&mut harness, &manual);
    assert!(harness.tbuf().contains_text("Gone"));
    assert!(harness.tbuf().contains_text("cannot decode"));
}

#[test]
fn copies_and_urls_need_no_host_and_no_other_scheme_opens() {
    for (url, opens) in [
        ("https://example.com/path", true),
        ("javascript:alert(1)", false),
    ] {
        let (mut harness, manual) = fixture(&format!("[Link]({url})\n"), ViewType::Rendered, false);
        settle(&mut harness, &manual);
        reader(&mut harness, |reader, ctx| {
            assert_eq!(reader.copy_status(ctx)?, CommandStatus::Enabled);
            reader.copy_source(ctx)?;
            reader.activate(ctx)
        });
        settle(&mut harness, &manual);
        assert_eq!(copied(&harness).len(), 1);
        assert!(
            harness.canopy.desktop_log().opened.is_empty(),
            "an inspected link waits for Open"
        );
        let inspector_node = harness
            .with_unique(|_: &mut Inspector, ctx| Ok(ctx.node_id()))
            .unwrap();
        let status = harness
            .canopy
            .with_context(inspector_node, |ctx| {
                ctx.command_status(
                    &Inspector::call_open_url().with_target(CommandTarget::Exact(inspector_node)),
                )
            })
            .unwrap();
        assert_eq!(status == CommandStatus::Enabled, opens, "{status:?}");
        harness
            .with_unique(|inspector: &mut Inspector, _| inspector.open_url())
            .unwrap();
        service(&mut harness);
        let expected: &[&str] = if opens { &[url] } else { &[] };
        assert_eq!(harness.canopy.desktop_log().opened, expected);
    }
}

#[test]
fn parse_failure_keeps_outgoing_view_and_explicit_source_recovers_accepted_bytes() {
    let initial = "First.\r\n\r\n";
    let suffix = "\tnew source\r\n";
    let (mut harness, manual) = fixture(initial, ViewType::Rendered, true);
    settle(&mut harness, &manual);
    let outgoing = harness.with_root_widget(|reader: &mut Markdown| reader.displayed_revision());
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| reader.append(ctx, suffix))
        .unwrap();
    next_work(&mut harness, &manual).fail("injected rendered failure");
    service(&mut harness);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!(reader.active, ViewType::Rendered);
            assert_eq!(reader.displayed_revision(), outgoing);
            assert!(reader.doc.failure.is_some());
            reader.set_view_type(ctx, ViewType::Source)
        })
        .unwrap();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!(reader.active, ViewType::Source);
            assert_eq!(reader.displayed_revision(), reader.accepted_revision());
            ctx.with_widget(
                reader.navigation_node().unwrap(),
                |source: &MarkdownSource| {
                    assert_eq!(&*source.source_text(), format!("{initial}{suffix}"));
                    Ok(())
                },
            )?;
            // Force a new Rendered preparation so this switch fails before
            // commit.
            reader.shared.borrow_mut().presentation = None;
            reader.set_view_type(ctx, ViewType::Rendered)
        })
        .unwrap();
    next_work(&mut harness, &manual).fail("injected switch failure");
    service(&mut harness);
    harness.with_root_widget(|reader: &mut Markdown| {
        assert_eq!(reader.active, ViewType::Source);
        assert!(reader.doc.switching.is_none());
        assert_eq!(reader.displayed_revision(), reader.accepted_revision());
        assert!(reader.doc.failure.is_some());
    });
}

#[test]
fn a_focused_reader_forwards_the_keys_that_its_source_accepts() {
    for (view, forwards) in [(ViewType::Source, true), (ViewType::Rendered, false)] {
        let (mut harness, manual) = fixture("one two\n", view, false);
        settle(&mut harness, &manual);
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| {
                // Focus the reader itself, and not its surface.
                ctx.set_focus(ctx.node_id())?;
                assert_eq!(reader.accepts_key('w'.into(), ctx), forwards, "{view:?}");
                assert!(!reader.accepts_key('n'.into(), ctx), "{view:?}");
                Ok(())
            })
            .unwrap();
        harness.key('w').unwrap();
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| {
                if forwards {
                    let source = reader.navigation_node().unwrap();
                    ctx.with_widget(source, |source: &MarkdownSource| {
                        assert_eq!(source.selection_bytes(), (4, 4));
                        Ok(())
                    })?;
                }
                ctx.set_focus(reader.navigation_node().unwrap())?;
                assert!(
                    !reader.accepts_key('w'.into(), ctx),
                    "the focused surface takes its own keys"
                );
                Ok(())
            })
            .unwrap();
    }
}

#[test]
fn source_selection_pauses_follow_and_survives_independently_of_rendered_selection() {
    let text = long_document();
    let (mut harness, manual) = fixture(&text, ViewType::Source, true);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.follow(ctx)?;
            ctx.update(
                reader.navigation_node().unwrap(),
                |source: &mut MarkdownSource| source.set_selection(5, 0).unwrap(),
            )
        })
        .unwrap();
    service(&mut harness);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!(reader.follow_state(), Follow::Paused);
            reader.set_view_type(ctx, ViewType::Rendered)
        })
        .unwrap();
    settle(&mut harness, &manual);
    let rendered_selection = harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.select_text(ctx)?;
            let selection = reader.shared.borrow().selection().cloned();
            assert!(selection.is_some());
            reader.set_view_type(ctx, ViewType::Source)?;
            Ok(selection)
        })
        .unwrap();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!(
                reader.shared.borrow().selection().cloned(),
                rendered_selection
            );
            ctx.with_widget(
                reader.navigation_node().unwrap(),
                |source: &MarkdownSource| {
                    assert_eq!(source.selection_bytes(), (5, 0));
                    assert_eq!(&source.source_text()[source.selection_range()], &text[..5]);
                    Ok(())
                },
            )
        })
        .unwrap();
}

#[test]
fn zero_cache_budget_restores_evicted_source_selection_and_view_anchor() {
    let text = long_document();
    let byte = text.find("Paragraph 10").unwrap();
    let (mut harness, manual) = fixture(&text, ViewType::Source, false);
    harness.with_root_widget(|reader: &mut Markdown| reader.options.cache_limit = 0);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            ctx.update(
                reader.navigation_node().unwrap(),
                |source: &mut MarkdownSource| source.set_selection(byte + 9, byte).unwrap(),
            )?;
            reader.restore_position(
                ctx,
                ReaderPosition {
                    epoch: reader.epoch(),
                    view: ViewType::Source,
                    source_byte: byte,
                    reading: None,
                    viewport_row: 0,
                    horizontal: 0,
                },
            )
        })
        .unwrap();
    service(&mut harness);
    let before = harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| reader.position(ctx))
        .unwrap();
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| reader.toggle_view_type(ctx))
        .unwrap();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert!(reader.nodes.as_ref().unwrap().source.is_none());
            assert_eq!(reader.doc.saved_source_selection, Some((byte + 9, byte)));
            reader.toggle_view_type(ctx)
        })
        .unwrap();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!(reader.position(ctx)?, before);
            ctx.with_widget(
                reader.navigation_node().unwrap(),
                |source: &MarkdownSource| {
                    assert_eq!(source.selection_bytes(), (byte + 9, byte));
                    assert_eq!(
                        &source.source_text()[source.selection_range()],
                        &text[byte..byte + 9]
                    );
                    Ok(())
                },
            )
        })
        .unwrap();
}

#[test]
fn inactive_source_cache_admission_obeys_below_at_and_above_its_estimate() {
    for delta in [-1isize, 0, 1] {
        let (mut harness, manual) = fixture("# Heading\n\nParagraph.\n", ViewType::Source, false);
        settle(&mut harness, &manual);
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| {
                let bytes = ctx.with_widget(
                    reader.navigation_node().unwrap(),
                    |source: &MarkdownSource| Ok(source.derived_bytes()),
                )?;
                reader.options.cache_limit = bytes.checked_add_signed(delta).unwrap();
                reader.toggle_view_type(ctx)
            })
            .unwrap();
        settle(&mut harness, &manual);
        harness.with_root_widget(|reader: &mut Markdown| {
            assert_eq!(
                reader.nodes.as_ref().unwrap().source.is_some(),
                delta >= 0,
                "inactive cache admission at estimate {delta:+}"
            );
            assert!(
                reader.shared.borrow().presentation.is_some(),
                "the active surface remains readable"
            );
        });
    }
}

#[test]
fn built_in_search_field_owns_ordinary_reader_command_characters() {
    let text = format!("{}[Link](https://example.com/)\n", long_document());
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
    harness.with_root_widget(|reader: &mut Markdown| reader.options.external_search = false);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| reader.start_search(ctx))
        .unwrap();
    service(&mut harness);
    let before = harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| Ok(reader.view_offset(ctx)))
        .unwrap();
    for key in "jvifno".chars() {
        harness.key(key).unwrap();
        service(&mut harness);
    }
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!(reader.query.text, "jvifno");
            assert_eq!(reader.active, ViewType::Rendered);
            assert_eq!(reader.shared.borrow().mode(), Mode::Scroll);
            assert!(reader.shared.borrow().selection().is_none());
            assert!(reader.inspector.is_none());
            assert_eq!(reader.follow_state(), Follow::Paused);
            assert_eq!(reader.view_offset(ctx), before);
            let search = reader.nodes.as_ref().unwrap().search;
            let field =
                ctx.with_widget(search, |bar: &SearchBar| Ok(NodeId::from(bar.field()?)))?;
            assert_eq!(ctx.focused_node(), Some(field));
            ctx.with_widget(search, |bar: &SearchBar| {
                assert_eq!(bar.query(ctx)?, "jvifno");
                Ok(())
            })
        })
        .unwrap();
    settle(&mut harness, &manual);
}

#[test]
fn source_visual_navigation_extends_selection_before_reader_scroll_bindings() {
    let text = long_document();
    let (mut harness, manual) = fixture(&text, ViewType::Source, false);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            ctx.set_focus(reader.navigation_node().unwrap())?;
            Ok(())
        })
        .unwrap();
    harness.key('v').unwrap();
    harness.key('j').unwrap();
    service(&mut harness);
    harness.with_root_widget_context(|reader: &mut Markdown, ctx| {
        ctx.with_widget(reader.navigation_node().unwrap(), |source: &MarkdownSource| {
            let text = source.source_text();
            let selected = &text[source.selection_range()];
            assert!(selected.contains('\n'), "Source v+j must extend the Editor selection across its logical line, got {selected:?}");
            assert!(selected.starts_with("# Heading 0"));
            Ok(())
        })
    }).unwrap();
}

#[test]
fn replacement_disables_source_copy_until_new_epoch_has_a_displayed_revision() {
    let (mut harness, manual) = fixture("old selected bytes", ViewType::Source, false);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            ctx.with_widget_mut(
                reader.navigation_node().unwrap(),
                |source: &mut MarkdownSource, _| source.set_selection(0, 3).map_err(invalid),
            )?;
            reader.replace(
                ctx,
                DocumentInput::Receiving("new source".into()),
                Keep::Nothing,
            )?;
            assert!(reader.doc.displayed.is_none());
            assert!(matches!(
                reader.copy_status(ctx)?,
                CommandStatus::Disabled(_)
            ));
            reader.copy(ctx)?;
            reader.copy_source(ctx)?;
            assert_eq!(reader.options.executor.stats().copy_jobs, 0);
            Ok(())
        })
        .unwrap();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!(reader.copy_status(ctx)?, CommandStatus::Enabled);
            reader.copy_source(ctx)
        })
        .unwrap();
    manual.run_until_idle();
    service(&mut harness);
    assert_eq!(copied(&harness), ["new source".into()]);
}

/// Moves the focus of [`TraversalHost`] forward.
const FOCUS_NEXT: IntentName = IntentName::new("test.focus_next");
/// Moves the focus of [`TraversalHost`] backward.
const FOCUS_PREVIOUS: IntentName = IntentName::new("test.focus_previous");

struct TraversalHost {
    reader: Option<Markdown>,
    after: Option<NodeId>,
    /// The next node after the reader that takes the focus.
    next: Option<NodeId>,
}

impl Widget for TraversalHost {
    fn layout(&self) -> Layout {
        Layout::fill().direction(Direction::Column)
    }
    fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
        ctx.add_child(
            ctx.node_id(),
            self.reader.take().expect("unmounted test reader"),
        )?;
        self.after = Some(
            ctx.add_child(ctx.node_id(), canopy_widgets::Button::new("After reader"))?
                .into(),
        );
        self.next = Some(
            ctx.add_child(
                ctx.node_id(),
                Container::new(Layout::row().flex_horizontal(1).fixed_height(1))
                    .with_focusable(true),
            )?
            .into(),
        );
        Ok(())
    }
    fn accepts_intent(&self, intent: Intent, _: &dyn ViewContext) -> bool {
        matches!(intent, Intent::Named(FOCUS_NEXT | FOCUS_PREVIOUS))
    }
    fn on_intent(&mut self, intent: Intent, ctx: &mut dyn Context) -> Result<()> {
        let direction = match intent {
            Intent::Named(FOCUS_NEXT) => FocusDirection::Next,
            Intent::Named(FOCUS_PREVIOUS) => FocusDirection::Prev,
            _ => return Ok(()),
        };
        ctx.focus_move(FocusScope::Root, direction)?;
        Ok(())
    }
}

impl Register for TraversalHost {
    fn register(setup: &mut Setup) -> Result<()> {
        Markdown::register(setup)?;
        canopy_widgets::Button::register(setup)?;
        for (key, name) in [("Tab", FOCUS_NEXT), ("shift-Tab", FOCUS_PREVIOUS)] {
            setup.register_intent(IntentSpec::new(name, "Host focus traversal")?)?;
            setup.bind(
                Key::parse_spec(key)?,
                BindingOptions {
                    show_in_help: false,
                    path: Some("**/".parse()?),
                    tier: BindingTier::Default,
                    description: "Host focus traversal".into(),
                    source: None,
                    phase: None,
                },
                BindingAction::Intent(name.into()),
            )?;
        }
        Ok(())
    }
}

fn service_child(harness: &mut Harness, manual: &ManualExecutor) {
    for _ in 0..16 {
        harness.render().unwrap();
        harness
            .with_unique(|reader: &mut Markdown, ctx| Widget::poll(reader, ctx).map(|_| ()))
            .unwrap();
        manual.run_until_idle();
        harness.render().unwrap();
        if harness
            .with_unique(|reader: &mut Markdown, _| Ok(reader.ready()))
            .unwrap()
        {
            return;
        }
    }
    panic!("child reader did not settle");
}

#[test]
fn a_new_text_in_source_keeps_the_focus_in_the_reader() {
    for (modal, sibling) in [(false, false), (false, true), (true, false), (true, true)] {
        let name = format!("under a modal: {modal}, with a sibling: {sibling}");
        let (executor, manual) = MarkdownExecutor::manual(ExecutorOptions::default());
        let options = MarkdownOptions {
            executor,
            initial_view: ViewType::Source,
            coalesce: Duration::ZERO,
            ..MarkdownOptions::default()
        };
        let mut harness = builder(Readers {
            readers: vec![Markdown::new("one\n".to_owned(), options).unwrap()],
        })
        .register::<Readers>()
        .size(40, 20)
        .build()
        .unwrap();
        service_child(&mut harness, &manual);
        let node = harness.find_nodes("**/markdown").unwrap()[0];
        let other = harness
            .canopy
            .with_root_context(|ctx| {
                let other: NodeId = ctx
                    .add_child(
                        ctx.node_id(),
                        Container::new(Layout::row().flex_horizontal(1).fixed_height(1))
                            .with_focusable(sibling || modal),
                    )?
                    .into();
                ctx.set_focus(node)?;
                Ok(other)
            })
            .unwrap();
        service_child(&mut harness, &manual);
        let view = |harness: &mut Harness| {
            harness
                .with_unique(|reader: &mut Markdown, _| Ok(reader.navigation_node()))
                .unwrap()
        };
        let focus = |harness: &Harness| harness.canopy.with_root_view(|view| view.focused_node());
        let source = view(&mut harness);
        assert_eq!(focus(&harness), source, "{name}");
        let token = modal.then(|| {
            harness
                .canopy
                .with_root_context(|ctx| {
                    ctx.open_modal(ModalOptions::new(ctx.node_id(), other, other))
                })
                .unwrap()
        });
        // The view of the text before is hidden until the new text shows.
        harness
            .with_unique(|reader: &mut Markdown, ctx| {
                reader.replace(
                    ctx,
                    DocumentInput::Complete("two\n".to_owned()),
                    Keep::Nothing,
                )
            })
            .unwrap();
        harness.render().unwrap();
        if let Some(token) = token {
            harness
                .canopy
                .with_root_context(|ctx| ctx.close_modal(token))
                .unwrap();
            harness.render().unwrap();
        }
        assert_eq!(focus(&harness), Some(node), "{name}");
        service_child(&mut harness, &manual);
        let source = view(&mut harness);
        assert_eq!(focus(&harness), source, "{name}");
    }
}

#[test]
fn source_enter_and_tab_do_not_activate_or_navigate_cached_rendered_objects() {
    let (executor, manual) = MarkdownExecutor::manual(ExecutorOptions::default());
    let reader = Markdown::new(
        "[old rendered target](https://example.test/)".into(),
        MarkdownOptions {
            executor,
            external_search: true,
            coalesce: Duration::ZERO,
            ..MarkdownOptions::default()
        },
    )
    .unwrap();
    let mut harness = builder(TraversalHost {
        reader: Some(reader),
        after: None,
        next: None,
    })
    .register::<TraversalHost>()
    .size(40, 8)
    .build()
    .unwrap();
    service_child(&mut harness, &manual);
    harness
        .with_unique(|reader: &mut Markdown, ctx| reader.set_view_type(ctx, ViewType::Source))
        .unwrap();
    service_child(&mut harness, &manual);
    // A decorative Button has no command and declines focus, so standard host
    // traversal goes to the node after it.
    let (after, next_host_focus) = harness
        .with_root_widget(|host: &mut TraversalHost| (host.after.unwrap(), host.next.unwrap()));
    for evict_layout in [false, true] {
        harness
            .with_unique(|reader: &mut Markdown, ctx| {
                if evict_layout {
                    reader.shared.borrow_mut().presentation = None;
                }
                assert!(matches!(
                    reader.rendered_action_status(ctx)?,
                    CommandStatus::Disabled(_)
                ));
                assert!(!reader.accepts_intent(ACTIVATE.into(), ctx));
                assert!(!reader.accepts_intent(NEXT_OBJECT.into(), ctx));
                ctx.set_focus(reader.navigation_node().unwrap())?;
                reader.activate(ctx)?;
                reader.next_object(ctx, 1)?;
                assert!(reader.inspector.is_none());
                assert!(reader.shared.borrow().object().is_none());
                Ok(())
            })
            .unwrap();
        harness.key(Key::parse_spec("Enter").unwrap()).unwrap();
        harness.key(Key::parse_spec("Tab").unwrap()).unwrap();
        harness
            .with_unique(|reader: &mut Markdown, ctx| {
                assert!(reader.inspector.is_none());
                assert!(reader.shared.borrow().object().is_none());
                assert_eq!(
                    ctx.focused_node(),
                    Some(next_host_focus),
                    "Source Tab must use standard host focus traversal"
                );
                assert_ne!(
                    ctx.focused_node(),
                    Some(after),
                    "decorative buttons decline focus"
                );
                Ok(())
            })
            .unwrap();
    }
}

#[test]
fn ordinary_reader_bindings_resume_after_inspector_close_and_switch_views() {
    let text = format!("[Link](https://example.com/)\n\n{}", long_document());
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            ctx.set_focus(reader.navigation_node().unwrap())?;
            reader.activate(ctx)
        })
        .unwrap();
    service(&mut harness);
    harness.key(Key::parse_spec("Escape").unwrap()).unwrap();
    service(&mut harness);
    harness.with_root_widget(|reader: &mut Markdown| assert!(reader.inspector.is_none()));
    harness.key(Key::parse_spec("End").unwrap()).unwrap();
    service(&mut harness);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert!(reader.view_offset(ctx) > 0);
            Ok(())
        })
        .unwrap();
    harness.key(Key::parse_spec("Home").unwrap()).unwrap();
    service(&mut harness);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!(reader.view_offset(ctx), 0);
            Ok(())
        })
        .unwrap();
    for expected in [ViewType::Source, ViewType::Rendered] {
        harness.key(Key::parse_spec("ctrl-r").unwrap()).unwrap();
        settle(&mut harness, &manual);
        harness.with_root_widget(|reader: &mut Markdown| assert_eq!(reader.active, expected));
    }
}

#[test]
fn fixed_status_uses_last_reader_row_and_body_fills_remaining_height() {
    let (mut harness, manual) = fixture(&long_document(), ViewType::Rendered, false);
    settle(&mut harness, &manual);
    for view in [ViewType::Rendered, ViewType::Source] {
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| reader.set_view_type(ctx, view))
            .unwrap();
        for size in [Size::new(110, 36), Size::new(40, 12), Size::new(8, 3)] {
            harness.canopy.set_screen_size(size).unwrap();
            settle(&mut harness, &manual);
            harness
                .with_root_widget_context(|reader: &mut Markdown, ctx| {
                    let owner = ctx.view();
                    let nodes = reader.nodes.as_ref().unwrap();
                    let status = ctx.view_of(nodes._chrome).unwrap();
                    let body = ctx.view_of(nodes.body).unwrap();
                    let surface = ctx.view_of(reader.navigation_node().unwrap()).unwrap();
                    assert_eq!(status.outer.h, 1);
                    assert_eq!(
                        status.outer.tl.y,
                        owner.content.tl.y + owner.content.h as i32 - 1
                    );
                    assert_eq!(body.outer.tl.y, owner.content.tl.y);
                    assert_eq!(body.outer.h, owner.content.h - 1);
                    assert_eq!(surface.outer.h, body.content.h);
                    assert_eq!(body.outer.tl.y + body.outer.h as i32, status.outer.tl.y);
                    Ok(())
                })
                .unwrap();
        }
    }
}

/// A host over one reader, which polls only when something wakes it.
struct TestHost {
    /// The reader to mount.
    reader: Option<Markdown>,
    /// The kinds of event that the host takes.
    kinds: &'static [EventKind],
    /// The events of the mounted reader.
    events: Option<ReaderEvents>,
    /// How often the host polled.
    polls: Rc<Cell<usize>>,
}

impl TestHost {
    /// A host that takes events of `kinds` from `reader`, and counts its polls
    /// in `polls`.
    fn new(reader: Markdown, kinds: &'static [EventKind], polls: Rc<Cell<usize>>) -> Self {
        Self {
            reader: Some(reader),
            kinds,
            events: None,
            polls,
        }
    }
}

/// Take the events that wait for the host at the root.
fn take_host(harness: &mut Harness) -> Vec<ReaderEvent> {
    harness.with_root_widget(|host: &mut TestHost| {
        host.events
            .as_ref()
            .map(ReaderEvents::take)
            .unwrap_or_default()
    })
}

impl Widget for TestHost {
    fn layout(&self) -> Layout {
        Layout::fill()
    }
    fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
        let mut reader = self.reader.take().expect("unmounted publication reader");
        self.events = Some(reader.serve(self.kinds, ctx.wake_handle(PollLifetime::Node)?));
        ctx.add_child(ctx.node_id(), reader)?;
        Ok(())
    }
    fn poll(&mut self, _: &mut dyn Context) -> Result<Option<Duration>> {
        self.polls.set(self.polls.get() + 1);
        Ok(None)
    }
}

fn next_child_work(harness: &mut Harness, manual: &ManualExecutor) -> HeldWork {
    for _ in 0..8 {
        harness.render().unwrap();
        harness
            .with_unique(|reader: &mut Markdown, ctx| Widget::poll(reader, ctx).map(|_| ()))
            .unwrap();
        if let Some(work) = manual.start_next() {
            return work;
        }
    }
    panic!("no child work after explicit preparation turns");
}

#[test]
fn a_followed_link_wakes_the_host_to_take_its_request() {
    let (executor, manual) = MarkdownExecutor::manual(ExecutorOptions::default());
    let reader = Markdown::new(
        "[next](other.md)\n".into(),
        MarkdownOptions {
            executor,
            external_search: true,
            follow_links: true,
            coalesce: Duration::ZERO,
            ..MarkdownOptions::default()
        },
    )
    .unwrap();
    let polls = Rc::new(Cell::new(0));
    let mut harness = builder(TestHost::new(reader, &[EventKind::Follow], polls.clone()))
        .register::<Markdown>()
        .size(40, 8)
        .build()
        .unwrap();
    next_child_work(&mut harness, &manual).finish();
    for _ in 0..2 {
        harness.canopy.turn(TurnInput::Wake).unwrap();
    }
    polls.set(0);
    harness
        .with_unique(|reader: &mut Markdown, ctx| reader.activate(ctx))
        .unwrap();
    harness.canopy.turn(TurnInput::Wake).unwrap();
    assert_eq!(
        polls.get(),
        1,
        "a host that polls only when woken takes the request at once"
    );
    let events = take_host(&mut harness);
    assert!(
        matches!(&events[..], [ReaderEvent::Follow(request)] if request.link.path == "other.md"),
        "{events:?}"
    );
}

#[test]
fn accepted_publication_wakes_host_but_stale_results_and_queries_do_not() {
    let (executor, manual) = MarkdownExecutor::manual(ExecutorOptions::default());
    let reader = Markdown::new(
        "# Old".into(),
        MarkdownOptions {
            executor,
            external_search: true,
            coalesce: Duration::ZERO,
            ..MarkdownOptions::default()
        },
    )
    .unwrap();
    let polls = Rc::new(Cell::new(0));
    let mut harness = builder(TestHost::new(reader, &[EventKind::Edit], polls.clone()))
        .register::<Markdown>()
        .size(40, 8)
        .build()
        .unwrap();
    let old = next_child_work(&mut harness, &manual);
    harness.canopy.turn(TurnInput::Wake).unwrap();
    polls.set(0);
    harness
        .with_unique(|reader: &mut Markdown, ctx| {
            reader
                .replace(
                    ctx,
                    DocumentInput::Complete("# New needle".into()),
                    Keep::Nothing,
                )
                .map(|_| ())
        })
        .unwrap();
    old.finish();
    for _ in 0..2 {
        harness.canopy.turn(TurnInput::Wake).unwrap();
    }
    assert_eq!(polls.get(), 0, "rejected old epoch must not wake the host");

    next_child_work(&mut harness, &manual).finish();
    for _ in 0..2 {
        harness.canopy.turn(TurnInput::Wake).unwrap();
    }
    assert_eq!(
        polls.get(),
        1,
        "accepted display must wake the host without a timer"
    );
    harness
        .with_unique(|reader: &mut Markdown, ctx| {
            assert!(reader.ready());
            assert_eq!(reader.displayed_revision(), reader.accepted_revision());
            reader.state(ctx)?;
            reader.search_matches();
            reader.object_window(0, 8);
            Ok(())
        })
        .unwrap();
    for _ in 0..3 {
        harness.canopy.turn(TurnInput::Wake).unwrap();
    }
    assert_eq!(polls.get(), 1, "pure queries must not create a wake loop");

    harness
        .with_unique(|reader: &mut Markdown, ctx| {
            reader.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)
        })
        .unwrap();
    next_child_work(&mut harness, &manual).finish();
    for _ in 0..2 {
        harness.canopy.turn(TurnInput::Wake).unwrap();
    }
    assert_eq!(
        polls.get(),
        2,
        "accepted search publication must wake the external search host"
    );
    assert_eq!(
        harness
            .with_unique(|reader: &mut Markdown, _| Ok(reader.search_matches()))
            .unwrap(),
        1
    );

    harness
        .with_unique(|reader: &mut Markdown, ctx| {
            reader.set_search(ctx, SearchQuery::literal("next"), Keep::Nothing)
        })
        .unwrap();
    next_child_work(&mut harness, &manual).fail("injected preparation failure");
    for _ in 0..2 {
        harness.canopy.turn(TurnInput::Wake).unwrap();
    }
    assert_eq!(polls.get(), 3, "accepted failure status must wake the host");
}

#[test]
fn vi_letters_jump_to_document_edges_in_both_views() {
    let (mut harness, manual) = fixture(&long_document(), ViewType::Rendered, false);
    settle(&mut harness, &manual);
    for view in [ViewType::Rendered, ViewType::Source] {
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| {
                reader.set_view_type(ctx, view)?;
                Ok(())
            })
            .unwrap();
        settle(&mut harness, &manual);
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| {
                ctx.set_focus(reader.navigation_node().unwrap())?;
                Ok(())
            })
            .unwrap();
        harness.key(Key::parse_spec("G").unwrap()).unwrap();
        service(&mut harness);
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| {
                assert!(reader.view_offset(ctx) > 0, "{view:?}");
                Ok(())
            })
            .unwrap();
        // Source's vi editor reaches the start with `gg`; a second `g` is
        // harmless in Rendered.
        harness.key(Key::parse_spec("g").unwrap()).unwrap();
        harness.key(Key::parse_spec("g").unwrap()).unwrap();
        service(&mut harness);
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| {
                assert_eq!(reader.view_offset(ctx), 0, "{view:?}");
                Ok(())
            })
            .unwrap();
    }
}

#[test]
fn space_pages_down_like_page_down_in_both_views() {
    let (mut harness, manual) = fixture(&long_document(), ViewType::Rendered, false);
    settle(&mut harness, &manual);
    for view in [ViewType::Rendered, ViewType::Source] {
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| {
                reader.set_view_type(ctx, view)?;
                ctx.set_focus(reader.navigation_node().unwrap())?;
                Ok(())
            })
            .unwrap();
        settle(&mut harness, &manual);
        // Each key moves the view by the same page from where it stands.
        let mut steps = Vec::new();
        for key in ["PageDown", "Space"] {
            let offset = |h: &mut Harness| {
                h.with_root_widget_context(|reader: &mut Markdown, ctx| Ok(reader.view_offset(ctx)))
                    .unwrap()
            };
            let before = offset(&mut harness);
            harness.key(Key::parse_spec(key).unwrap()).unwrap();
            service(&mut harness);
            steps.push(offset(&mut harness) - before);
        }
        assert!(steps[0] > 0, "{view:?} {steps:?}");
        assert_eq!(steps[0], steps[1], "{view:?}");
    }
}

#[test]
fn an_intent_of_the_reader_ends_a_waiting_prefix_of_its_source() {
    // Regression: the prefix outlived the page, and took the next key.
    let (mut harness, manual) = fixture(&long_document(), ViewType::Source, false);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|_: &mut Markdown, ctx| ctx.set_focus(ctx.node_id()).map(drop))
        .unwrap();
    for key in ["f", "PageDown", "G"] {
        harness.key(Key::parse_spec(key).unwrap()).unwrap();
        service(&mut harness);
    }
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert!(reader.view_offset(ctx) > 0, "the reader pages");
            ctx.with_widget(
                reader.navigation_node().unwrap(),
                |source: &MarkdownSource| {
                    let cursor = source.selection_bytes().1;
                    assert!(
                        source.source_text()[..cursor].contains('\n'),
                        "G moves the cursor to the end"
                    );
                    Ok(())
                },
            )
        })
        .unwrap();
}

#[test]
fn an_inspector_takes_the_whole_reader() {
    let (mut harness, manual) = fixture("# Title\n\nbody\n", ViewType::Rendered, false);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| reader.inspect_source(ctx))
        .unwrap();
    manual.run_until_idle();
    harness.canopy.turn(TurnInput::Prepare).unwrap();
    harness.render().unwrap();
    let (reader, inspector) = harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            let owner = ctx.node_id();
            let inspector: NodeId = reader.inspector.as_ref().unwrap().handle.node.into();
            assert_eq!(
                ctx.parent_of(inspector),
                Some(reader.nodes.as_ref().unwrap().layers),
                "the inspector mounts over the reader"
            );
            Ok((
                ctx.view_of(owner).unwrap().outer,
                ctx.view_of(inspector).unwrap().outer,
            ))
        })
        .unwrap();
    assert_eq!(
        inspector, reader,
        "the inspector covers the reader, its status row included"
    );
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!(
                reader.tracks(ctx),
                (vec![], vec![]),
                "the document's scrollbars hide under the inspector"
            );
            Ok(())
        })
        .unwrap();
}

#[test]
fn a_partly_rendered_document_says_so_in_its_status() {
    let text = "| a | b |\n| - | - |\n| 1 | 2 |\n\nAfter.\n";
    let (mut harness, manual) = configured(text, ViewType::Rendered, false, |options| {
        options.parse_limits.max_table_cells = 2;
    });
    settle(&mut harness, &manual);
    let status = |harness: &mut Harness| {
        harness.with_root_widget(|reader: &mut Markdown| reader.chrome.borrow().text.clone())
    };
    let items = |harness: &mut Harness| {
        harness.with_root_widget(|reader: &mut Markdown| {
            reader
                .status_items()
                .into_iter()
                .map(|item| item.id.into_owned())
                .collect::<Vec<_>>()
        })
    };
    let shown = status(&mut harness);
    assert!(
        shown.contains("Complete · Partial: table cell limit"),
        "{shown}"
    );
    assert_eq!(
        items(&mut harness),
        ["markdown.partial"],
        "the status items say so too"
    );
    let (mut harness, manual) = fixture(text, ViewType::Rendered, false);
    settle(&mut harness, &manual);
    let shown = status(&mut harness);
    assert!(!shown.contains("Partial"), "{shown}");
    assert!(
        items(&mut harness).is_empty(),
        "a whole, current document says nothing"
    );
}

#[test]
fn a_reader_without_its_status_row_gives_the_document_the_row() {
    let text = "# Title\n\nbody\n";
    let body_height = |status_row: bool| {
        let (mut harness, manual) = configured(text, ViewType::Rendered, false, |options| {
            options.status_row = status_row;
        });
        settle(&mut harness, &manual);
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| {
                Ok(ctx
                    .view_of(reader.nodes.as_ref().unwrap().body)
                    .unwrap()
                    .outer
                    .h)
            })
            .unwrap()
    };
    assert_eq!(body_height(false), body_height(true) + 1);
}

#[test]
fn an_item_is_what_interact_or_a_selection_chose() {
    let (executor, manual) = MarkdownExecutor::manual(ExecutorOptions::default());
    let reader = Markdown::new(
        "[next](other.md)\n".into(),
        MarkdownOptions {
            executor,
            coalesce: Duration::ZERO,
            ..MarkdownOptions::default()
        },
    )
    .unwrap();
    let mut harness = builder(TestHost::new(reader, &[EventKind::Edit], Rc::default()))
        .register::<Markdown>()
        .size(40, 8)
        .build()
        .unwrap();
    next_child_work(&mut harness, &manual).finish();
    for _ in 0..2 {
        harness.canopy.turn(TurnInput::Wake).unwrap();
    }
    let has_item = |harness: &mut Harness| {
        harness
            .with_unique(|reader: &mut Markdown, ctx| reader.has_item(ctx))
            .unwrap()
    };
    assert!(!has_item(&mut harness), "scrolling selects nothing");
    harness
        .with_unique(|reader: &mut Markdown, ctx| reader.interact(ctx))
        .unwrap();
    assert!(has_item(&mut harness), "the block cursor marks a unit");
    // Tab selects the link, which copies as the item.
    harness
        .with_unique(|reader: &mut Markdown, ctx| {
            reader.next_object(ctx, 1)?;
            reader.copy_item(ctx)
        })
        .unwrap();
    let actions = |harness: &mut Harness| {
        harness
            .with_unique(|reader: &mut Markdown, _| {
                Ok(reader
                    .status_items()
                    .into_iter()
                    .filter(|item| item.id == "markdown.action")
                    .count())
            })
            .unwrap()
    };
    let held = next_child_work(&mut harness, &manual);
    assert_eq!(actions(&mut harness), 1, "a copy shows its progress");
    held.finish();
    harness.canopy.turn(TurnInput::Wake).unwrap();
    assert_eq!(copied(&harness), ["other.md".into()]);
    assert_eq!(actions(&mut harness), 0, "a notice reports the copy");

    // Esc drops the link, and the marked unit is the item. A second Esc
    // leaves the block cursor, which drops it too. A third ends nothing, and
    // says so.
    let escape = |harness: &mut Harness| {
        harness
            .with_unique(|reader: &mut Markdown, ctx| reader.escape(ctx))
            .unwrap()
    };
    assert!(escape(&mut harness), "the link ends");
    assert!(has_item(&mut harness), "the marked unit stays the item");
    assert!(escape(&mut harness), "the block cursor ends");
    assert!(!has_item(&mut harness), "leaving Interact drops the unit");
    assert!(!escape(&mut harness), "nothing is left to end");
}

#[test]
fn an_html_card_opens_its_own_source_rather_than_the_document() {
    let block = "<div>\n  <p>inside</p>\n</div>\n";
    let text = format!("# Title\n\n{block}\nAfter the block.\n");
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| reader.activate(ctx))
        .unwrap();
    manual.run_until_idle();
    harness.canopy.turn(TurnInput::Prepare).unwrap();
    harness
        .with_unique(|inspector: &mut Inspector, ctx| inspector.copy_all(ctx))
        .unwrap();
    service(&mut harness);
    settle(&mut harness, &manual);
    assert_eq!(copied(&harness), [block.into()]);
}

#[test]
fn an_inspected_card_opens_at_the_match_in_it() {
    let block = "<div>\n  <p>inside</p>\n</div>\n";
    let text = format!("# Title\n\n{block}\nAfter the block.\n");
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
    settle(&mut harness, &manual);
    reader(&mut harness, |reader, ctx| {
        reader.set_search(ctx, SearchQuery::literal("inside"), Keep::Nothing)
    });
    settle(&mut harness, &manual);
    reader(&mut harness, |reader, ctx| {
        // The object cursor is on the card, not the match alone.
        reader.next_object(ctx, 1)?;
        reader.activate(ctx)
    });
    manual.run_until_idle();
    harness.canopy.turn(TurnInput::Prepare).unwrap();
    let at = harness
        .with_unique(|source: &mut MarkdownSource, _| Ok(source.selection_bytes().1))
        .unwrap();
    assert_eq!(at, block.find("inside").unwrap());
}

#[test]
fn table_matches_mark_their_words_and_rows_beside_the_object_ground() {
    use canopy::style::PartialStyle;

    let text = "---\ntitle: Basics\ndescription: YAML front matter\n---\n\n\
        | Key | Value |\n| --- | --- |\n| a | plain |\n| b | plain |\n| c | front row |\n";
    let (mut harness, manual) = fixture(text, ViewType::Rendered, false);
    harness.canopy.set_screen_size(Size::new(60, 30)).unwrap();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.set_search(ctx, SearchQuery::literal("front"), Keep::Nothing)
        })
        .unwrap();
    settle(&mut harness, &manual);
    let rows = harness.with_root_widget(|reader: &mut Markdown| {
        assert_eq!((reader.search_matches(), reader.search_position()), (2, 1));
        let state = reader.shared.borrow();
        let p = state.presentation.as_ref().unwrap();
        state
            .overlays
            .search
            .iter()
            .map(|found| {
                let unit = p.document.unit(found.start.unit_id).unwrap();
                assert_eq!(&unit.text[found.start.offset..found.end.offset], "front");
                p.row_for_unit(found.start.unit_id, found.start.offset)
            })
            .collect::<Vec<_>>()
    });
    let style = |role| PartialStyle::new().bg(harness.canopy.style().resolve(role).bg);
    let (current, other) = (style(view_search::CURRENT), style(view_search::MATCH));
    let buffer = harness.tbuf();
    // The current match shows over the ground of the table it makes the
    // object, and neither table marks the rest of its text.
    assert!(buffer.contains_text_style("front", &current));
    assert!(buffer.contains_text_style("front", &other));
    for text in [" matter", "YAML", " row", "plain", "Basics"] {
        assert!(!buffer.contains_text_style(text, &current), "{text}");
        assert!(!buffer.contains_text_style(text, &other), "{text}");
    }
    let object = style("markdown/object");
    assert!(
        buffer.contains_text_style("Basics", &object),
        "the object's ground"
    );
    assert!(
        !buffer.contains_text_style("plain", &object),
        "only the object's"
    );
    // Each match maps to the row of its own cell, not its table's top.
    for (row, needle) in rows.iter().zip(["YAML front", "front row"]) {
        let y = harness.locate(needle).unwrap().tl.y;
        let top = harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| Ok(reader.view_offset(ctx)))
            .unwrap();
        assert_eq!(*row, top + y, "{needle}");
    }
}

#[test]
fn a_table_inspector_keeps_the_matches_across_publications() {
    use canopy::style::PartialStyle;

    let text = "intro\n\n| Key | Value |\n| --- | --- |\n| a | needle here |\n| b | plain |\n";
    let (mut harness, manual) = fixture(text, ViewType::Rendered, false);
    harness.canopy.set_screen_size(Size::new(60, 20)).unwrap();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)
        })
        .unwrap();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| reader.activate(ctx))
        .unwrap();
    service(&mut harness);
    let current = PartialStyle::new().bg(harness.canopy.style().resolve(view_search::CURRENT).bg);
    assert!(harness.with_root_widget(|reader: &mut Markdown| reader.inspector.is_some()));
    assert!(harness.tbuf().contains_text_style("needle", &current));
    // A new width republishes the table, and its matches show again.
    harness.canopy.set_screen_size(Size::new(50, 20)).unwrap();
    settle(&mut harness, &manual);
    assert!(harness.with_root_widget(|reader: &mut Markdown| reader.inspector.is_some()));
    assert!(harness.tbuf().contains_text_style("needle", &current));
}

#[test]
fn the_reader_binds_the_keys_of_the_table_that_it_inspects() {
    let text = "| A | B | C |\n| --- | --- | --- |\n| a | b | c |\n| d | e | f |\n| g | h | i |\n";
    let (mut harness, manual) = fixture(text, ViewType::Rendered, false);
    harness.canopy.set_screen_size(Size::new(60, 20)).unwrap();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| reader.activate(ctx))
        .unwrap();
    service(&mut harness);
    for (key, cell) in [
        ("j", (1, 0)),
        ("l", (1, 1)),
        ("G", (2, 1)),
        // The table's own keys take the ends of a row.
        ("End", (2, 2)),
        ("Home", (2, 0)),
        ("Up", (1, 0)),
        ("Right", (1, 1)),
        ("g", (0, 1)),
        ("Space", (2, 1)),
        ("ctrl-Home", (0, 1)),
    ] {
        press(&mut harness, key);
        let cursor = harness
            .with_unique(|table: &mut TableView, _| Ok(table.cursor_index()))
            .unwrap();
        assert_eq!(cursor, Some(cell), "after {key}");
    }
}

#[test]
fn a_match_in_a_cut_column_marks_the_margin_of_its_row() {
    // Single-word labels keep their widths, so the columns cannot all fit.
    let header = (1..=8).map(|c| format!("Column_{c}")).collect::<Vec<_>>();
    let mut text = format!("| {} |\n|{}\n", header.join(" | "), "---|".repeat(8));
    for row in 0..3 {
        let cells = (1..=8)
            .map(|c| {
                if row == 1 && c == 8 {
                    "needle".to_owned()
                } else {
                    format!("r{row}c{c}")
                }
            })
            .collect::<Vec<_>>();
        text += &format!("| {} |\n", cells.join(" | "));
    }
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
    harness.canopy.set_screen_size(Size::new(40, 20)).unwrap();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)
        })
        .unwrap();
    settle(&mut harness, &manual);
    assert!(!harness.tbuf().contains_text("needle"), "the column is cut");
    let lines = harness.tbuf().lines();
    // The background of the cut mark in the row that holds `text`.
    let mark = |text| {
        let y = harness.locate(text).unwrap().tl.y;
        let x = lines[y as usize].chars().position(|c| c == '›').unwrap() as u32;
        harness.buf().get(Point::new(x, y)).unwrap().style.bg
    };
    let current = harness.canopy.style().resolve(view_search::CURRENT).bg;
    assert_eq!(
        Some(mark("r1c1")),
        current.solid_color(),
        "the margin marks the match"
    );
    // The rows without a match keep the margin's own style.
    assert_ne!(Some(mark("r0c1")), current.solid_color());
}

#[test]
fn a_kept_position_over_failed_or_empty_matches_makes_none_current() {
    let text = "needle one\n\nneedle two\n";
    for (next, failed) in [(text, true), ("nothing here\n", false)] {
        let (mut harness, manual) = fixture(text, ViewType::Rendered, false);
        settle(&mut harness, &manual);
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| {
                reader.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)?;
                Ok(())
            })
            .unwrap();
        settle(&mut harness, &manual);
        harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| {
                assert!(reader.search_place().is_some());
                reader.replace(ctx, DocumentInput::Complete(next.into()), Keep::Place)?;
                if failed {
                    reader.apply_search(ctx, Err("scan failed".into()))?;
                }
                Ok(())
            })
            .unwrap();
        if !failed {
            settle(&mut harness, &manual);
        }
        harness.with_root_widget(|reader: &mut Markdown| {
            assert_eq!(reader.search_position(), 0, "{next:?}");
            assert_eq!(reader.matches.error().is_some(), failed, "{next:?}");
            assert_eq!(reader.shared.borrow().overlays.search_current, None);
        });
    }
}

#[test]
fn an_action_status_reads_as_its_state() {
    for (status, shown) in [
        (ActionStatus::None, ""),
        (ActionStatus::Done, "Done"),
        (ActionStatus::Failed("no room".into()), "Failed: no room"),
        (ActionStatus::Rejected("no".into()), "Rejected: no"),
    ] {
        assert_eq!(status.to_string(), shown);
    }
}

/// The search model test.
mod search_model {
    use proptest::{collection::vec, prelude::*};

    use super::*;
    use crate::testing;

    /// One step of the search model test.
    #[derive(Clone, Debug)]
    enum SearchStep {
        /// A new query.
        Query(&'static str),
        /// A step through the matches.
        Next(i32),
        /// A switch to the other view.
        Switch,
        /// An edit that adds a paragraph at the start of the text.
        Edit(&'static str),
        /// Work that finishes.
        Settle,
    }

    proptest! {
        #![proptest_config(testing::config(16))]

        /// The overlay's current match is always the reader's current Rendered
        /// match, and its highlights are the Rendered matches.
        #[test]
        fn the_search_overlay_agrees_with_the_matches(
            steps in vec(
                prop_oneof![
                    prop_oneof![
                        Just("needle"),
                        Just("ne+dle"),
                        Just("("),
                        Just(""),
                    ]
                    .prop_map(SearchStep::Query),
                    (-2..3i32).prop_map(SearchStep::Next),
                    Just(SearchStep::Switch),
                    prop_oneof![
                        Just("needle again\n\n"),
                        Just("plain\n\n"),
                    ]
                    .prop_map(SearchStep::Edit),
                    Just(SearchStep::Settle),
                ],
                1..16,
            ),
        ) {
            let text = "needle one\n\n| a | b |\n| - | - |\n| needle | needle |\n\nlast needle\n";
            let (mut harness, manual) = fixture(text, ViewType::Rendered, false);
            settle(&mut harness, &manual);
            for step in &steps {
                harness
                    .with_root_widget_context(|reader: &mut Markdown, ctx| {
                        match step {
                            SearchStep::Query(query) => {
                                let query = match query.contains('+') {
                                    true => SearchQuery::regex(*query),
                                    false => SearchQuery::literal(*query),
                                };
                                reader.set_search(ctx, query, Keep::Nothing)
                            }
                            SearchStep::Next(delta) => reader.search_next(ctx, *delta),
                            SearchStep::Switch => {
                                let view = match reader.requested_view_type() {
                                    ViewType::Rendered => ViewType::Source,
                                    ViewType::Source => ViewType::Rendered,
                                };
                                reader.set_view_type(ctx, view)
                            }
                            SearchStep::Edit(paragraph) => {
                                let epoch = reader.epoch();
                                // An edit of a text whose layout waits, or of a
                                // view that cannot edit, changes nothing.
                                reader
                                .apply_edit(ctx, epoch, 0, 0, (*paragraph).into())
                                .ok();
                                Ok(())
                            }
                            SearchStep::Settle => Ok(()),
                        }
                    })
                    .unwrap();
                if matches!(step, SearchStep::Settle) {
                    settle(&mut harness, &manual);
                } else {
                    service(&mut harness);
                }
                harness.with_root_widget(|reader: &mut Markdown| {
                    let state = reader.shared.borrow();
                    prop_assert_eq!(
                        state.overlays.search_current,
                        reader.matches.rendered_current(),
                        "after {:?}",
                        step
                    );
                    if let Some(results) = reader.matches.rendered() {
                        prop_assert_eq!(state.overlays.search.len(), results.matches.len());
                        prop_assert!(
                            reader.matches.current().is_none_or(|i| i < results.matches.len())
                        );
                    }
                    if let Some(matches) = reader.matches.source() {
                        prop_assert!(
                            reader.matches.current().is_none_or(|i| i < matches.ranges.len())
                        );
                    }
                    Ok(())
                })?;
            }
        }
    }
}

#[test]
fn regression_escape_releases_the_capture_of_an_orphaned_scrollbar_drag() {
    let text: String = (0..40).map(|i| format!("Paragraph {i}.\n\n")).collect();
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, true);
    harness.canopy.set_screen_size(Size::new(60, 20)).unwrap();
    settle(&mut harness, &manual);
    let track = harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| Ok(reader.tracks(ctx).0[0].1))
        .unwrap();
    harness
        .mouse(mouse::MouseEvent {
            offset: None,
            action: mouse::Action::Down,
            button: mouse::Button::Left,
            modifiers: key::Empty,
            location: PointI32 {
                x: track.tl.x as i32,
                y: track.tl.y as i32,
            },
        })
        .unwrap();
    service(&mut harness);
    assert!(harness.with_root_widget(|reader: &mut Markdown| reader.vertical.is_dragging()));
    // A resize changes the track, so the next render orphans the drag, which
    // keeps the capture until an event releases it.
    harness.canopy.set_screen_size(Size::new(60, 12)).unwrap();
    service(&mut harness);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert!(!reader.vertical.is_dragging());
            assert!(
                ctx.has_mouse_capture(),
                "the orphaned drag holds the capture"
            );
            assert!(reader.escape(ctx)?, "Esc ends the drag");
            assert!(!ctx.has_mouse_capture());
            Ok(())
        })
        .unwrap();
}

#[test]
fn regression_a_scrollbar_drag_that_a_modal_ends_holds_back_nothing() {
    let text: String = (0..40).map(|i| format!("Paragraph {i}.\n\n")).collect();
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, true);
    settle(&mut harness, &manual);
    let track = harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| Ok(reader.tracks(ctx).0[0].1))
        .unwrap();
    // A press on the thumb, at the top of the track, holds it.
    harness
        .mouse(mouse::MouseEvent {
            offset: None,
            action: mouse::Action::Down,
            button: mouse::Button::Left,
            modifiers: key::Empty,
            location: PointI32 {
                x: track.tl.x as i32,
                y: track.tl.y as i32,
            },
        })
        .unwrap();
    service(&mut harness);
    assert!(harness.with_root_widget(|reader: &mut Markdown| reader.vertical.is_dragging()));
    // A modal opens over the drag, and takes the capture. The text grows,
    // and its layout completes while the modal is open.
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            reader.inspect_source(ctx)?;
            assert!(!ctx.has_mouse_capture());
            reader.append(ctx, "Paragraph more.\n\n").map(|_| ())
        })
        .unwrap();
    for _ in 0..4 {
        service(&mut harness);
        manual.run_until_idle();
    }
    // The modal closes, with no pointer input since.
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| reader.dismiss_inspector(ctx))
        .unwrap();
    settle(&mut harness, &manual);
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            assert_eq!(reader.displayed_revision(), reader.accepted_revision());
            assert!(reader.can_switch(ctx)?, "the view can switch");
            Ok(())
        })
        .unwrap();
}

/// A frame looks only at the matches that it shows. A look at every match for
/// each grapheme takes this test past its time limit.
#[test]
fn a_frame_does_not_grow_with_the_matches_of_a_block() {
    let text = format!(
        "```\n{}```\n\n{}\n",
        "zz\n".repeat(5_000),
        "zz ".repeat(5_000)
    );
    let (mut harness, manual) = fixture(&text, ViewType::Rendered, false);
    harness.canopy.set_screen_size(Size::new(100, 40)).unwrap();
    reader(&mut harness, |reader, ctx| {
        reader.set_search(ctx, SearchQuery::literal("zz"), Keep::Nothing)
    });
    settle(&mut harness, &manual);
    let found = harness.with_root_widget(|reader: &mut Markdown| reader.search_matches());
    assert_eq!(found, 10_000);
    for frame in 0..60 {
        let intent = match frame {
            0..30 => NavIntent::Down,
            30 => NavIntent::Last,
            _ => NavIntent::Up,
        };
        reader(&mut harness, |reader, ctx| {
            let node = reader.nodes.as_ref().unwrap().rendered;
            ctx.with_widget_mut(node, |surface: &mut RenderedSurface, ctx| {
                surface.navigate(ctx, intent)
            })
        });
        harness.render().unwrap();
    }
}
