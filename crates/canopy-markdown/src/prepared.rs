//! The parse and the layout of a text that changes.

use std::sync::Arc;

use crate::{
    document::{DocumentSnapshot, ParseLimits, parse_document},
    presentation::{GeometryKey, PresentationSnapshot, Supplied},
    source_store::SourceSnapshot,
};

/// The parse and the layout of a text that changes, for a host that paints
/// documents itself. Each step reuses what the last one made: an append keeps
/// the parse of the blocks before it where it can, and only the blocks that
/// changed lay out again.
#[derive(Clone, Debug, Default)]
pub struct PreparedDocument {
    /// The bounds on each parse.
    limits: ParseLimits,
    /// The last parse.
    document: Option<Arc<DocumentSnapshot>>,
    /// The last layout.
    presentation: Option<Arc<PresentationSnapshot>>,
}

impl PreparedDocument {
    /// Start with nothing parsed, and parse each text within `limits`.
    pub fn new(limits: ParseLimits) -> Self {
        Self {
            limits,
            ..Self::default()
        }
    }

    /// Lay `source` out for `geometry`, with nothing supplied: an image shows
    /// its text, and a local link shows as live. Return the same `Arc` as the
    /// last call when neither the text nor the geometry changed.
    pub fn prepare(
        &mut self,
        source: &SourceSnapshot,
        geometry: GeometryKey,
    ) -> Arc<PresentationSnapshot> {
        let document = self.parse(source);
        if let Some(last) = &self.presentation
            && Arc::ptr_eq(&last.document, &document)
            && last.geometry == geometry
        {
            return last.clone();
        }
        self.lay_out(document, geometry, &Supplied::default())
    }

    /// Continue from the last parse and the last layout, which can be of other
    /// limits, another text, or another geometry. Without `document`, continue
    /// from the parse that `presentation` lays out.
    pub(crate) fn resume(
        limits: ParseLimits,
        document: Option<Arc<DocumentSnapshot>>,
        presentation: Option<Arc<PresentationSnapshot>>,
    ) -> Self {
        Self {
            limits,
            document: document.or_else(|| presentation.as_ref().map(|last| last.document.clone())),
            presentation,
        }
    }

    /// Return the parse of `source`: the last one, when it is of the same
    /// revision and the same limits.
    pub(crate) fn parse(&mut self, source: &SourceSnapshot) -> Arc<DocumentSnapshot> {
        if let Some(last) = &self.document
            && last.source.epoch == source.epoch
            && last.source.revision == source.revision
            && last.limits == self.limits
        {
            return last.clone();
        }
        let document = Arc::new(parse_document(
            source,
            &self.limits,
            self.document.as_deref(),
        ));
        self.document = Some(document.clone());
        document
    }

    /// Lay `document` out for `geometry`, with what the host `supplied`. This
    /// makes a new layout whatever the last one was, and shares with it the
    /// blocks that did not change.
    pub(crate) fn lay_out(
        &mut self,
        document: Arc<DocumentSnapshot>,
        geometry: GeometryKey,
        supplied: &Supplied,
    ) -> Arc<PresentationSnapshot> {
        let presentation = Arc::new(PresentationSnapshot::prepare(
            document,
            geometry,
            self.presentation.as_deref(),
            supplied,
        ));
        self.presentation = Some(presentation.clone());
        presentation
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FinishOutcome, source_store::SourceStore};

    /// A document with each kind of block that a stream leaves open.
    const TEXT: &str = "# Notes\n\nSee [the site][site].\n\n- one\n- two\n\n```luau\nlocal a = 1\n```\n\n| A | B |\n| - | - |\n| x | y |\n\n[site]: https://example.com\n";

    fn geometry(width: u32) -> GeometryKey {
        GeometryKey {
            width,
            ..GeometryKey::default()
        }
    }

    /// Return the text of each row of `presentation`.
    fn rows(presentation: &PresentationSnapshot) -> Vec<String> {
        (0..presentation.height())
            .map(|row| {
                presentation.row(row).map_or_else(String::new, |row| {
                    row.runs.iter().map(|run| run.text.as_str()).collect()
                })
            })
            .collect()
    }

    #[test]
    fn a_text_lays_out_again_only_when_it_or_its_geometry_changes() {
        let mut store = SourceStore::receiving();
        store.append("alpha\n\nbeta").unwrap();
        let mut prepared = PreparedDocument::new(ParseLimits::default());
        let first = prepared.prepare(&store.snapshot(), geometry(40));
        let again = prepared.prepare(&store.snapshot(), geometry(40));
        assert!(Arc::ptr_eq(&first, &again));

        let narrow = prepared.prepare(&store.snapshot(), geometry(20));
        assert_eq!(narrow.geometry.width, 20);
        assert!(
            Arc::ptr_eq(&first.document, &narrow.document),
            "a new width parses nothing"
        );

        store.append(" gamma").unwrap();
        let longer = prepared.prepare(&store.snapshot(), geometry(20));
        assert_eq!(longer.document.readable_text(), "alpha\n\nbeta gamma");
        assert_eq!(longer.stats.reused_blocks, 1, "the first block stays");
        assert_eq!(longer.stats.prepared_blocks, 1);

        store.finish(FinishOutcome::Completed);
        let ended = prepared.prepare(&store.snapshot(), geometry(20));
        assert!(!Arc::ptr_eq(&longer, &ended), "the end of a stream shows");
        store.set_text("other").unwrap();
        let other = prepared.prepare(&store.snapshot(), geometry(20));
        assert_eq!(other.document.readable_text(), "other");
    }

    #[test]
    fn a_grown_stream_lays_out_as_a_fresh_parse_does() {
        for size in [1, 7, 64] {
            let mut store = SourceStore::receiving();
            let mut grown = PreparedDocument::default();
            let mut end = 0;
            while end < TEXT.len() {
                end = TEXT.ceil_char_boundary(end + size);
                store.set_text(&TEXT[..end]).unwrap();
                let source = store.snapshot();
                assert_eq!(
                    rows(&grown.prepare(&source, geometry(40))),
                    rows(&PreparedDocument::default().prepare(&source, geometry(40))),
                    "in chunks of {size} at {end} bytes"
                );
            }
            store.finish(FinishOutcome::Completed);
            let whole = SourceStore::complete(TEXT).unwrap();
            assert_eq!(
                rows(&grown.prepare(&store.snapshot(), geometry(40))),
                rows(&PreparedDocument::default().prepare(&whole.snapshot(), geometry(40)))
            );
        }
    }

    #[test]
    fn a_resumed_document_continues_from_the_parse_of_its_layout() {
        let store = SourceStore::complete(TEXT).unwrap();
        let source = store.snapshot();
        let last = PreparedDocument::default().prepare(&source, geometry(40));
        let mut resumed =
            PreparedDocument::resume(ParseLimits::default(), None, Some(last.clone()));
        assert!(Arc::ptr_eq(&resumed.parse(&source), &last.document));
        let limits = ParseLimits {
            max_nodes: 1,
            ..ParseLimits::default()
        };
        let mut bounded = PreparedDocument::resume(limits, Some(last.document.clone()), None);
        assert!(
            bounded.parse(&source).degraded.is_some(),
            "other limits parse again"
        );
    }
}
