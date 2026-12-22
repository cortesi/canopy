//! What the reader holds for one document, which a new document drops.

use std::sync::Arc;

use canopy::geom::Point;

use super::{ActionStatus, ReaderPosition, Switch, resources::Resources};
use crate::{
    document::DocumentSnapshot,
    source_store::{Lifecycle, SourceSnapshot},
};

/// The reader's state of one document. The half that the rendered surface
/// shares is [`SurfaceState`](crate::surface::SurfaceState). The query and its
/// matches, the host's lock, and what waits for the host are the reader's own.
#[derive(Default)]
pub(super) struct DocumentState {
    /// Optional fixed-minimum target awaiting preparation.
    pub(super) switching: Option<Switch>,
    /// Exact source snapshot represented by the active publication.
    pub(super) displayed: Option<SourceSnapshot>,
    /// Last published Source snapshot, also retained while Source is inactive.
    pub(super) source_snapshot: Option<SourceSnapshot>,
    /// Last published semantics, retained independently of cached geometry;
    /// any cached Rendered presentation is built from this document.
    pub(super) last_document: Option<Arc<DocumentSnapshot>>,
    /// Byte endpoints preserved when inactive Source geometry is evicted.
    pub(super) saved_source_selection: Option<(usize, usize)>,
    /// Per-view logical anchors tagged with the navigation generation.
    pub(super) saved: [Option<(ReaderPosition, u64)>; 2],
    /// The position that the view goes to, tagged with the navigation
    /// generation that asked for it. It waits until the text shows, and then
    /// until a layout moves the view, which a hidden reader, or one that a
    /// modal covers, has to wait for.
    pub(super) arrival: Option<(ReaderPosition, u64)>,
    /// One return anchor for a fragment or footnote jump.
    pub(super) return_position: Option<ReaderPosition>,
    /// How the last copy or followed link ended.
    pub(super) action_status: ActionStatus,
    /// What the document needs from the host, and what the host supplied.
    pub(super) resources: Resources,
    /// Accepted byte count last seen at the visible tail.
    pub(super) acknowledged: usize,
    /// Current worker or publication failure, which a notice reports.
    pub(super) failure: Option<String>,
    /// Last painted active viewport offset for follow observation.
    pub(super) last_scroll: Option<Point>,
}

impl DocumentState {
    /// The state of a document that starts as `source`, and has not shown. The
    /// reader has seen a complete document whole, and nothing of one that
    /// still arrives, whose text so far counts as new.
    pub(super) fn new(source: &SourceSnapshot) -> Self {
        Self {
            acknowledged: match source.lifecycle {
                Lifecycle::Receiving => 0,
                Lifecycle::Complete(_) => source.len(),
            },
            ..Self::default()
        }
    }

    /// The state after an edit made the text `source`. The edit keeps the frame
    /// that shows until the layout of `source` does, so what describes that
    /// frame stays, and so do the resources and the status of the last action.
    /// What addresses bytes of the text before the edit goes.
    pub(super) fn edited(self, source: &SourceSnapshot) -> Self {
        Self {
            displayed: self.displayed,
            source_snapshot: self.source_snapshot,
            last_document: self.last_document,
            action_status: self.action_status,
            resources: self.resources,
            last_scroll: self.last_scroll,
            ..Self::new(source)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DocumentInput, ViewType, host::Reply, source_store::SourceStore, testing::parse};

    /// A state with a value in every field.
    fn full() -> DocumentState {
        let store = SourceStore::complete("[[n]]\n").unwrap();
        let document = parse("[[n]]\n");
        let position = ReaderPosition {
            epoch: store.snapshot().epoch,
            view: ViewType::Rendered,
            source_byte: 1,
            reading: None,
            viewport_row: 0,
            horizontal: 0,
        };
        let mut resources = Resources::default();
        let mut id = 0;
        resources.wants(&document, None, &mut id);
        resources.answer(id, Reply::Missing);
        DocumentState {
            switching: Some(Switch {
                target: ViewType::Source,
                minimum_revision: 1,
            }),
            displayed: Some(store.snapshot()),
            source_snapshot: Some(store.snapshot()),
            last_document: Some(Arc::new(document)),
            saved_source_selection: Some((0, 1)),
            saved: [Some((position, 1)), None],
            arrival: Some((position, 1)),
            return_position: Some(position),
            action_status: ActionStatus::Done,
            resources,
            acknowledged: 1,
            failure: Some("failed".into()),
            last_scroll: Some(Point { x: 0, y: 1 }),
        }
    }

    /// The names of the fields of `state` that hold a value, apart from the
    /// acknowledged bytes.
    fn held(state: &DocumentState) -> Vec<&'static str> {
        let DocumentState {
            switching,
            displayed,
            source_snapshot,
            last_document,
            saved_source_selection,
            saved,
            arrival,
            return_position,
            action_status,
            resources,
            acknowledged: _,
            failure,
            last_scroll,
        } = state;
        [
            ("switching", switching.is_some()),
            ("displayed", displayed.is_some()),
            ("source_snapshot", source_snapshot.is_some()),
            ("last_document", last_document.is_some()),
            ("saved_source_selection", saved_source_selection.is_some()),
            ("saved", saved.iter().any(Option::is_some)),
            ("arrival", arrival.is_some()),
            ("return_position", return_position.is_some()),
            ("action_status", *action_status != ActionStatus::None),
            ("resources", resources.link_missing("n")),
            ("failure", failure.is_some()),
            ("last_scroll", last_scroll.is_some()),
        ]
        .into_iter()
        .filter_map(|(name, held)| held.then_some(name))
        .collect()
    }

    #[test]
    fn a_new_document_holds_nothing_and_an_edit_keeps_what_shows() {
        assert_eq!(held(&full()).len(), 12);
        let mut store = SourceStore::complete("text\n").unwrap();
        let complete = store.snapshot();
        store
            .replace(DocumentInput::Receiving("text\n".into()))
            .unwrap();
        for (source, acknowledged) in [(complete, 5), (store.snapshot(), 0)] {
            let state = DocumentState::new(&source);
            assert_eq!(held(&state), [""; 0]);
            assert_eq!(state.acknowledged, acknowledged);
            let state = full().edited(&source);
            assert_eq!(
                held(&state),
                [
                    "displayed",
                    "source_snapshot",
                    "last_document",
                    "action_status",
                    "resources",
                    "last_scroll"
                ]
            );
            assert_eq!(state.acknowledged, acknowledged);
        }
    }
}
