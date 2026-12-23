//! Bounded automation windows over immutable, explicitly identified revisions.

use std::ops::Range;

use canopy::{ViewContext, error::Result};

use super::{
    Markdown,
    records::{
        BlockEditorState, ByteRange, InspectorState, LifecycleState, MarkdownCoverage,
        MarkdownLifecycle, MarkdownObject, MarkdownState, MarkedBlock, ObjectWindow,
        SearchCoverage, SearchMatch, SearchWindow, bounded,
    },
};
use crate::{ViewType, source_view::MarkdownSource};

/// Maximum records returned by any explicit collection query.
const PAGE_LIMIT: usize = 128;

/// Return bounded controller state and constant-time retained resource
/// counters.
pub(super) fn state(reader: &Markdown, ctx: &dyn ViewContext) -> Result<MarkdownState> {
    let accepted = reader.store.snapshot();
    let accepted_lifecycle = MarkdownLifecycle::from(&accepted.lifecycle);
    let lifecycle = if reader.finishing(&accepted) {
        MarkdownLifecycle {
            state: LifecycleState::Finishing,
            reason: None,
        }
    } else {
        accepted_lifecycle.clone()
    };
    let anchor = reader.position(ctx)?.into();
    let block = reader
        .shared
        .borrow_mut()
        .marked_unit()
        .map(|(unit, rows)| MarkedBlock {
            range: (&unit.range).into(),
            own: unit.own.as_ref().map(Into::into),
            kind: unit.kind,
            rows: (&rows).into(),
        });
    let shared = reader.shared.borrow();
    let rendered = shared.presentation.as_ref();
    let displayed = reader.doc.displayed.as_ref();
    let document = reader.doc.last_document.as_ref();
    let rendered_layout_bytes = rendered.map_or(0, |presentation| presentation.derived_bytes());
    let source_derived_bytes =
        if let Some(node) = reader.nodes.as_ref().and_then(|nodes| nodes.source) {
            ctx.with_widget(node, |source: &MarkdownSource| Ok(source.derived_bytes()))?
        } else {
            0
        };
    let selection = if reader.active == ViewType::Source {
        if let Some(node) = reader.navigation_node() {
            ctx.with_widget(node, |source: &MarkdownSource| {
                Ok(!source.selection_range().is_empty())
            })?
        } else {
            false
        }
    } else {
        shared.selection().is_some()
    };
    Ok(MarkdownState {
        epoch: accepted.epoch,
        active_view: reader.active,
        requested_view: reader.requested_view_type(),
        rendered_mode: shared.mode(),
        accepted_revision: accepted.revision,
        displayed_revision: displayed.map(|source| source.revision),
        rendered_revision: document.map(|document| document.source.revision),
        source_revision: reader
            .doc
            .source_snapshot
            .as_ref()
            .map(|source| source.revision),
        lifecycle,
        accepted_lifecycle,
        displayed_lifecycle: displayed.map(|source| (&source.lifecycle).into()),
        follow: shared.follow,
        anchor,
        selection,
        active_object: shared.object(),
        block,
        block_editor: reader.slot.slot().map(|slot| BlockEditorState {
            range: (&slot.range).into(),
            new_block: slot.new_block.is_some(),
            committed: reader.slot.is_committed(),
        }),
        edits: reader.hosts.edits(),
        locked: reader.blocks_locked(),
        inspector: reader.inspector.as_ref().map(|open| InspectorState {
            epoch: open.epoch,
            revision: open.revision,
            object_id: open.object,
        }),
        action_status: bounded(&reader.action_status()),
        failure: reader.doc.failure.as_deref().map(bounded),
        search_error: reader.matches.error().map(bounded),
        ready: reader.ready(),
        switching: reader.doc.switching.is_some(),
        accepted_bytes: accepted.len(),
        accepted_chunks: accepted.chunk_count(),
        flattened_bytes: accepted.flattened_bytes(),
        model_bytes: document.map_or(0, |document| document.derived_bytes()),
        rendered_layout_bytes,
        source_derived_bytes,
        cached_bytes: match reader.active {
            ViewType::Source => rendered_layout_bytes,
            ViewType::Rendered => source_derived_bytes,
        },
        inspector_bytes: reader
            .inspector
            .as_ref()
            .map_or(Ok(0), |open| open.handle.resource_bytes(ctx))?,
        inspector_count: usize::from(reader.inspector.is_some()),
        inspector_ready: reader.inspector_ready(ctx)?,
        displayed_source_range: displayed.map(|source| ByteRange {
            start: 0,
            end: source.len(),
        }),
        status: reader.options.status.as_deref().map(bounded),
        coverage: MarkdownCoverage {
            source_only: reader.options.source_only,
            semantic_degraded: document.is_some_and(|document| document.degraded.is_some()),
            presentation_truncated: rendered.is_some_and(|presentation| presentation.truncated),
            search: search_coverage(reader),
        },
    })
}

/// A clamped page over one immutable collection snapshot.
struct Window {
    /// First retained record in the requested clamped page.
    offset: usize,
    /// Exclusive record bound after applying the page cap.
    end: usize,
    /// Requested record count capped by the automation limit.
    limit: usize,
    /// Number of retained records in this revision.
    total: usize,
}
impl Window {
    /// Clamp an arbitrary page request to collection bounds without overflow.
    fn new(offset: usize, limit: usize, total: usize) -> Self {
        let offset = offset.min(total);
        let limit = limit.min(PAGE_LIMIT);
        Self {
            offset,
            end: offset.saturating_add(limit).min(total),
            limit,
            total,
        }
    }
    /// The offset of the page after this one, unless this page is empty or
    /// the last.
    fn next(&self) -> Option<usize> {
        (self.end > self.offset && self.end < self.total).then_some(self.end)
    }
    /// The indices of the records of the page.
    fn items(&self) -> Range<usize> {
        self.offset..self.end
    }
}

/// Return a bounded Rendered object page, retaining its semantic revision.
pub(super) fn objects(reader: &Markdown, offset: usize, limit: usize) -> ObjectWindow {
    let active = reader.shared.borrow().object();
    let document = reader.doc.last_document.as_ref();
    let objects = document.map_or(&[][..], |document| &document.objects);
    let window = Window::new(offset, limit, objects.len());
    ObjectWindow {
        epoch: document.map_or(reader.epoch(), |document| document.source.epoch),
        revision: document.map(|document| document.source.revision),
        view: ViewType::Rendered,
        offset: window.offset,
        limit: window.limit,
        total: window.total,
        next: window.next(),
        items: objects[window.items()]
            .iter()
            .map(|object| MarkdownObject::new(object, active == Some(object.id)))
            .collect(),
    }
}

/// Report projection-specific scan coverage without inventing unavailable
/// counts.
fn search_coverage(reader: &Markdown) -> Option<SearchCoverage> {
    match reader.active {
        ViewType::Source => reader.matches.source().map(|results| SearchCoverage {
            complete: results.complete,
            retained: results.ranges.len(),
            count: results.ranges.len(),
            storage_limited: None,
            scanned_bytes: None,
        }),
        ViewType::Rendered => reader.matches.rendered().map(|results| SearchCoverage {
            complete: results.coverage_complete,
            retained: results.matches.len(),
            count: results.count,
            storage_limited: Some(results.storage_limited),
            scanned_bytes: Some(results.scanned_bytes),
        }),
    }
}

/// Return a bounded match page tagged with source revision and query
/// generation.
pub(super) fn search(reader: &Markdown, offset: usize, limit: usize) -> SearchWindow {
    let window = Window::new(offset, limit, reader.matches.count(reader.active));
    let found = match reader.active {
        ViewType::Source => reader.matches.source().map(|results| {
            let items = &results.ranges[window.items()];
            (
                results.epoch,
                results.revision,
                reader.query_generation,
                items.iter().map(SearchMatch::in_source).collect(),
            )
        }),
        ViewType::Rendered => reader.matches.rendered().map(|results| {
            let items = &results.matches[window.items()];
            (
                results.epoch,
                results.revision,
                results.generation,
                items.iter().map(SearchMatch::in_rendered).collect(),
            )
        }),
    };
    let (epoch, revision, result_generation, items) = found.map_or_else(
        || {
            let displayed = reader.doc.displayed.as_ref();
            let revision = displayed.map(|source| source.revision);
            (reader.epoch(), revision, None, Vec::new())
        },
        |(epoch, revision, generation, items)| (epoch, Some(revision), Some(generation), items),
    );
    SearchWindow {
        epoch,
        revision,
        view: reader.active,
        offset: window.offset,
        limit: window.limit,
        total: window.total,
        next: window.next(),
        items,
        query: bounded(&reader.query.text),
        query_bytes: reader.query.text.len(),
        mode: reader.query.mode,
        case: reader.query.case,
        generation: reader.query_generation,
        result_generation,
        coverage: search_coverage(reader),
        current: reader.matches.current(),
        error: reader.matches.error().map(bounded),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use canopy::commands::{ArgValue, ToArgValue};

    use super::{
        super::{
            ActionStatus,
            records::{SearchAddress, SearchAddressKind, TEXT_LIMIT},
            test_support::builder,
        },
        *,
    };
    use crate::{
        DocumentInput, MarkdownOptions,
        document::{ParseLimits, parse_document},
        executor::{ExecutorOptions, MarkdownExecutor},
        presentation::{GeometryKey, PresentationSnapshot, Supplied},
        search,
        source_view::SourceMatches,
    };

    fn reader(source: String) -> Markdown {
        let (executor, _) = MarkdownExecutor::manual(ExecutorOptions::default());
        Markdown::new(
            source,
            MarkdownOptions {
                executor,
                external_search: true,
                ..MarkdownOptions::default()
            },
        )
        .unwrap()
    }

    fn publish(reader: &mut Markdown) {
        let source = reader.store.snapshot();
        let document = Arc::new(parse_document(&source, &ParseLimits::default(), None));
        reader.doc.last_document = Some(document.clone());
        reader.shared.borrow_mut().presentation = Some(Arc::new(PresentationSnapshot::prepare(
            document,
            GeometryKey::default(),
            None,
            &Supplied::default(),
        )));
        reader.doc.displayed = Some(source);
    }

    fn assert_bounded_strings(value: impl ToArgValue) {
        fn check(value: &ArgValue) {
            match value {
                ArgValue::String(text) => {
                    assert!(text.len() <= TEXT_LIMIT, "{} bytes", text.len());
                }
                ArgValue::Map(fields) => fields.values().for_each(check),
                ArgValue::Array(values) => values.iter().for_each(check),
                _ => {}
            }
        }
        check(&value.to_arg_value());
    }

    #[test]
    fn object_pages_cap_count_and_each_utf8_label_and_destination() {
        let label = "終".repeat(200);
        let source = (0..257)
            .map(|index| format!("[{label}](https://example.test/{index}/{label})\n\n"))
            .collect();
        let mut reader = reader(source);
        publish(&mut reader);
        let page = objects(&reader, 0, usize::MAX);
        assert_eq!(page.items.len(), PAGE_LIMIT);
        assert_eq!(page.total, 257);
        assert_eq!(page.next, Some(128));
        assert_eq!(page.revision, Some(reader.displayed_revision()));
        assert_bounded_strings(page);
        let tail = objects(&reader, 256, 128);
        assert_eq!(tail.items.len(), 1);
        assert_eq!(tail.next, None);
        let past_end = objects(&reader, usize::MAX, 128);
        assert!(past_end.items.is_empty());
        assert_eq!(past_end.offset, 257);
    }

    #[test]
    fn empty_and_zero_length_windows_are_explicit_and_never_repeat_next_offset() {
        let reader = reader("# Heading".into());
        let page = objects(&reader, 999, 0);
        assert!(page.items.is_empty());
        assert_eq!(page.revision, None);
        assert_eq!(page.next, None);
        assert_eq!(Window::new(0, 0, 9).next(), None);
    }

    #[test]
    fn source_search_pages_keep_raw_byte_ranges_and_coverage() {
        let mut reader = reader("é\r\n\tneedle".into());
        reader.active = ViewType::Source;
        reader.query.text = "終".repeat(200);
        reader.query_generation = 7;
        reader.matches.publish_source(SourceMatches {
            epoch: reader.epoch(),
            revision: 19,
            ranges: vec![5..11, 12..18],
            complete: false,
        });
        let page = super::search(&reader, 1, 1);
        assert_eq!(page.view, ViewType::Source);
        assert_eq!(page.revision, Some(19));
        assert_eq!(page.generation, 7);
        assert_eq!(page.result_generation, Some(7));
        assert_eq!(page.items[0].address, SearchAddress::SOURCE_BYTES);
        assert_eq!(page.items[0].range, ByteRange { start: 12, end: 18 });
        assert_eq!(page.items[0].char_range, None);
        assert!(!page.coverage.as_ref().unwrap().complete);
        assert_bounded_strings(page);
    }

    #[test]
    fn a_search_address_has_the_fields_of_its_kind() {
        let unit_id = 3;
        let place = SearchAddress {
            unit_id: Some(unit_id),
            ..SearchAddress::SOURCE_BYTES
        };
        let line = SearchAddress {
            kind: SearchAddressKind::Line,
            line: Some(2),
            ..place
        };
        for (address, expected) in [
            (
                search::SearchAddress::Unit { unit_id },
                SearchAddress {
                    kind: SearchAddressKind::Unit,
                    ..place.clone()
                },
            ),
            (
                search::SearchAddress::CodeLine { unit_id, line: 2 },
                line.clone(),
            ),
            (
                search::SearchAddress::SourceCardLine { unit_id, line: 2 },
                line,
            ),
            // A cell of the header has a column and no row.
            (
                search::SearchAddress::TableCell {
                    unit_id,
                    row_key: None,
                    column_key: 9,
                },
                SearchAddress {
                    kind: SearchAddressKind::TableCell,
                    column_key: Some(9),
                    ..place
                },
            ),
        ] {
            assert_eq!(SearchAddress::new(&address), expected);
        }
    }

    #[test]
    fn eviction_keeps_revision_addressed_collections_and_semantic_accounting() {
        let mut reader = reader("# Heading\n\n[label](https://example.test/)".into());
        publish(&mut reader);
        let revision = reader.displayed_revision();
        let model_bytes = reader.doc.last_document.as_ref().unwrap().derived_bytes();
        assert!(model_bytes > 0);
        reader.shared.borrow_mut().presentation = None;
        assert_eq!(objects(&reader, 0, 128).items.len(), 1);
        let mut harness = builder(reader)
            .register::<Markdown>()
            .size(40, 8)
            .build()
            .unwrap();
        let value = harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| state(reader, ctx))
            .unwrap();
        assert_eq!(value.rendered_revision, Some(revision));
        assert_eq!(value.model_bytes, model_bytes);
        assert_eq!(value.rendered_layout_bytes, 0);
        assert_eq!(value.cached_bytes, 0);
        assert_eq!(value.inspector_count, 0);
        assert!(!value.inspector_ready);
    }

    #[test]
    fn querying_resources_does_not_flatten_pending_accepted_chunks() {
        let mut reader = reader(String::new());
        reader
            .store
            .replace(DocumentInput::Receiving("first".into()))
            .unwrap();
        reader.store.append(" second").unwrap();
        assert_eq!(reader.store.snapshot().chunk_count(), 2);
        assert_eq!(reader.store.snapshot().flattened_bytes(), 0);
        let mut harness = builder(reader)
            .register::<Markdown>()
            .size(40, 8)
            .build()
            .unwrap();
        let value = harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| state(reader, ctx))
            .unwrap();
        assert_eq!(value.accepted_chunks, 2);
        assert_eq!(value.flattened_bytes, 0);
        assert_eq!(
            harness.with_root_widget(|reader: &mut Markdown| reader
                .store
                .snapshot()
                .flattened_bytes()),
            0
        );
        harness.with_root_widget(|reader: &mut Markdown| {
            reader.store.snapshot().text();
            assert_eq!(
                reader.store.snapshot().flattened_bytes(),
                "first second".len()
            );
        });
        let value = harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| state(reader, ctx))
            .unwrap();
        assert_eq!(value.flattened_bytes, "first second".len());
    }

    #[test]
    fn state_before_publication_is_bounded_and_has_no_displayed_revision() {
        let mut reader = reader("PRIVATE WHOLE SOURCE".repeat(100));
        reader.doc.action_status = ActionStatus::Failed("終".repeat(200));
        reader.doc.failure = Some("error".repeat(200));
        let mut harness = builder(reader)
            .register::<Markdown>()
            .size(40, 8)
            .build()
            .unwrap();
        let value = harness
            .with_root_widget_context(|reader: &mut Markdown, ctx| state(reader, ctx))
            .unwrap();
        assert_eq!(value.displayed_revision, None);
        assert_eq!(value.inspector, None);
        assert_eq!(value.active_view, ViewType::Rendered);
        assert!(!format!("{value:?}").contains("PRIVATE WHOLE SOURCE"));
        assert_bounded_strings(value);
    }
}
