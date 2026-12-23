//! The records that the reader's query commands return to scripts.
//!
//! Each struct and enum is one Luau type, whose declaration its derive writes
//! from the name, the fields, and their documentation. A field is nil, and
//! `None` in Rust, when the reader has nothing for it. No text in a record is
//! longer than 256 bytes: a longer one ends in an ellipsis there.

use std::ops::Range;

use canopy::{ScriptEnum, ScriptRecord};
use canopy_widgets::regex_search::{SearchCase, SearchMode};

use super::ReaderPosition;
use crate::{
    FinishOutcome, Follow, Mode, ViewType, document, search, source_store::Lifecycle,
    units::EditKind,
};

/// Maximum UTF-8 bytes of any text in a record.
pub(super) const TEXT_LIMIT: usize = 256;

/// Copy `text` within [`TEXT_LIMIT`], and end a text that it cuts with an
/// ellipsis.
pub(super) fn bounded(text: &str) -> String {
    if text.len() <= TEXT_LIMIT {
        return text.to_owned();
    }
    let end = text.floor_char_boundary(TEXT_LIMIT - '…'.len_utf8());
    format!("{}…", &text[..end])
}

/// A half-open range of UTF-8 bytes.
#[derive(Clone, Debug, PartialEq, Eq, ScriptRecord)]
pub struct ByteRange {
    /// Offset of the first byte, from 0.
    pub start: usize,
    /// Offset after the last byte.
    pub end: usize,
}

impl From<&Range<usize>> for ByteRange {
    fn from(range: &Range<usize>) -> Self {
        Self {
            start: range.start,
            end: range.end,
        }
    }
}

/// A half-open range of characters.
#[derive(Clone, Debug, PartialEq, Eq, ScriptRecord)]
pub struct CharRange {
    /// Offset of the first character, from 0.
    pub start: usize,
    /// Offset after the last character.
    pub end: usize,
}

impl From<&Range<usize>> for CharRange {
    fn from(range: &Range<usize>) -> Self {
        Self {
            start: range.start,
            end: range.end,
        }
    }
}

/// A half-open range of rows of the rendered document.
#[derive(Clone, Debug, PartialEq, Eq, ScriptRecord)]
pub struct RowRange {
    /// The first row, from 0.
    pub start: u32,
    /// The row after the last one.
    pub end: u32,
}

impl From<&Range<u32>> for RowRange {
    fn from(range: &Range<u32>) -> Self {
        Self {
            start: range.start,
            end: range.end,
        }
    }
}

/// How far the producer of a text has come.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ScriptEnum)]
pub enum LifecycleState {
    /// The text can still grow.
    Receiving,
    /// The text is complete, and its last revision does not show yet.
    Finishing,
    /// The text is complete.
    Complete,
    /// The producer stopped early, and the text keeps what it had.
    Aborted,
}

/// How far the producer of a text has come, and why it stopped.
#[derive(Clone, Debug, PartialEq, Eq, ScriptRecord)]
pub struct MarkdownLifecycle {
    /// How far the producer has come.
    pub state: LifecycleState,
    /// Why the producer stopped, present when the state is aborted.
    pub reason: Option<String>,
}

impl From<&Lifecycle> for MarkdownLifecycle {
    fn from(lifecycle: &Lifecycle) -> Self {
        let (state, reason) = match lifecycle {
            Lifecycle::Receiving => (LifecycleState::Receiving, None),
            Lifecycle::Complete(FinishOutcome::Completed) => (LifecycleState::Complete, None),
            Lifecycle::Complete(FinishOutcome::Aborted(reason)) => {
                (LifecycleState::Aborted, Some(bounded(reason)))
            }
        };
        Self { state, reason }
    }
}

/// The place in the text that the view shows.
#[derive(Clone, Debug, PartialEq, Eq, ScriptRecord)]
pub struct ReaderAnchor {
    /// The epoch of the text.
    pub epoch: u64,
    /// The view that the place belongs to.
    pub view: ViewType,
    /// The source byte at the place, or the nearest one.
    pub source_byte: usize,
    /// The reading unit at the place. Only the rendered view has one.
    pub unit_id: Option<u64>,
    /// The byte of the unit's readable text at the place, present with
    /// `unit_id`.
    pub unit_offset: Option<usize>,
    /// The row of the view that shows the place, from 0.
    pub viewport_row: u32,
    /// The cells that the view is scrolled to the right.
    pub horizontal: u32,
}

impl From<ReaderPosition> for ReaderAnchor {
    fn from(position: ReaderPosition) -> Self {
        Self {
            epoch: position.epoch,
            view: position.view,
            source_byte: position.source_byte,
            unit_id: position.reading.map(|reading| reading.unit_id),
            unit_offset: position.reading.map(|reading| reading.offset),
            viewport_row: position.viewport_row,
            horizontal: position.horizontal,
        }
    }
}

/// The unit that the block cursor marks.
#[derive(Clone, Debug, PartialEq, Eq, ScriptRecord)]
pub struct MarkedBlock {
    /// The whole source lines of the unit.
    pub range: ByteRange,
    /// The bytes of the unit's own text, without the marks around it. Absent
    /// for a unit with no own text, such as a rule.
    pub own: Option<ByteRange>,
    /// The kind of block that the unit holds.
    pub kind: EditKind,
    /// The rows that show the unit.
    pub rows: RowRange,
}

/// The editor that is open in place of a block.
#[derive(Clone, Debug, PartialEq, Eq, ScriptRecord)]
pub struct BlockEditorState {
    /// The source bytes that the edit replaces, empty for a new block.
    pub range: ByteRange,
    /// Whether the editor makes a new block.
    pub new_block: bool,
    /// Whether the edit is committed, and only waits for its layout.
    pub committed: bool,
}

/// The inspector that is open over the reader.
#[derive(Clone, Debug, PartialEq, Eq, ScriptRecord)]
pub struct InspectorState {
    /// The epoch of the text that the inspector shows.
    pub epoch: u64,
    /// The revision of the text that the inspector shows.
    pub revision: u64,
    /// The inspected object, absent when the inspector shows the whole
    /// source.
    pub object_id: Option<u64>,
}

/// How much of the text a search has covered.
#[derive(Clone, Debug, PartialEq, Eq, ScriptRecord)]
pub struct SearchCoverage {
    /// Whether the search examined the whole text.
    pub complete: bool,
    /// How many matches the reader keeps.
    pub retained: usize,
    /// How many matches the search found.
    pub count: usize,
    /// Whether the search found more matches than the reader keeps. Only the
    /// rendered view tells.
    pub storage_limited: Option<bool>,
    /// How many bytes of readable text the search examined. Only the rendered
    /// view tells.
    pub scanned_bytes: Option<usize>,
}

/// How much of the text the reader shows as a document.
#[derive(Clone, Debug, PartialEq, Eq, ScriptRecord)]
pub struct MarkdownCoverage {
    /// Whether the host keeps the reader in the source view.
    pub source_only: bool,
    /// Whether a bound of the parser left some of the text as source.
    pub semantic_degraded: bool,
    /// Whether a bound of the layout left out the end of the document.
    pub presentation_truncated: bool,
    /// How much a search has covered. Absent without the matches of a query.
    pub search: Option<SearchCoverage>,
}

/// The state of a reader. It never holds the text.
#[derive(Clone, Debug, PartialEq, Eq, ScriptRecord)]
pub struct MarkdownState {
    /// The identity of the text. Another text, or an edit, starts a new epoch,
    /// and a text that grows keeps its own.
    pub epoch: u64,
    /// The view that shows.
    pub active_view: ViewType,
    /// The view that was last asked for, which shows once its layout is ready.
    pub requested_view: ViewType,
    /// The mode of the rendered view.
    pub rendered_mode: Mode,
    /// The latest revision that the reader accepted.
    pub accepted_revision: u64,
    /// The revision that shows. Absent until the text shows.
    pub displayed_revision: Option<u64>,
    /// The revision of the latest layout of the rendered view.
    pub rendered_revision: Option<u64>,
    /// The revision that the source view holds.
    pub source_revision: Option<u64>,
    /// How far the producer has come, as the reader shows it.
    pub lifecycle: MarkdownLifecycle,
    /// How far the producer has come, by the accepted revision.
    pub accepted_lifecycle: MarkdownLifecycle,
    /// How far the producer had come, by the revision that shows.
    pub displayed_lifecycle: Option<MarkdownLifecycle>,
    /// Whether new text moves the view to its end.
    pub follow: Follow,
    /// The place in the text that the view shows.
    pub anchor: ReaderAnchor,
    /// Whether text is selected in the view that shows.
    pub selection: bool,
    /// The object that the object cursor selects.
    pub active_object: Option<u64>,
    /// The unit that the block cursor marks.
    pub block: Option<MarkedBlock>,
    /// The editor that is open in place of a block.
    pub block_editor: Option<BlockEditorState>,
    /// How many edits wait for the host.
    pub edits: usize,
    /// Whether the host stops changes through the reader.
    pub locked: bool,
    /// The inspector that is open over the reader.
    pub inspector: Option<InspectorState>,
    /// The progress or the outcome of the latest action, such as a copy.
    pub action_status: String,
    /// Why the text could not be prepared.
    pub failure: Option<String>,
    /// Why the query of the search is invalid.
    pub search_error: Option<String>,
    /// Whether the view shows the accepted revision at the requested size.
    pub ready: bool,
    /// Whether a switch of the view waits for its layout.
    pub switching: bool,
    /// Bytes of the accepted text.
    pub accepted_bytes: usize,
    /// Pieces in which the accepted text arrived.
    pub accepted_chunks: usize,
    /// Bytes of the copy that joins the pieces, 0 until something needs it.
    pub flattened_bytes: usize,
    /// Estimated bytes of the parsed document.
    pub model_bytes: usize,
    /// Estimated bytes of the layout of the rendered view.
    pub rendered_layout_bytes: usize,
    /// Estimated bytes that the source view derived from the text.
    pub source_derived_bytes: usize,
    /// Estimated bytes of the view that does not show.
    pub cached_bytes: usize,
    /// Estimated bytes of the open inspector.
    pub inspector_bytes: usize,
    /// How many inspectors are open: 0 or 1.
    pub inspector_count: usize,
    /// Whether the open inspector shows what it was asked for.
    pub inspector_ready: bool,
    /// The bytes of the text that shows. Absent until the text shows.
    pub displayed_source_range: Option<ByteRange>,
    /// What the host says about the text, such as the part of a file that it
    /// holds.
    pub status: Option<String>,
    /// How much of the text the reader shows as a document.
    pub coverage: MarkdownCoverage,
}

/// What an object of the rendered document is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ScriptEnum)]
pub enum MarkdownObjectKind {
    /// A link.
    Link,
    /// A block of code.
    Code,
    /// A table.
    Table,
    /// Text that shows as source.
    Source,
    /// A footnote, or a reference to one.
    Footnote,
}

/// One object of the rendered document.
#[derive(Clone, Debug, PartialEq, Eq, ScriptRecord)]
pub struct MarkdownObject {
    /// The identity of the object in its epoch.
    pub id: u64,
    /// The reading unit that holds the object.
    pub unit_id: u64,
    /// What the object is.
    pub kind: MarkdownObjectKind,
    /// The text of a link, the label of a footnote, or the name of the kind.
    pub label: String,
    /// Where a link leads, as the text writes it. Absent for other kinds.
    pub destination: Option<String>,
    /// The source bytes of the object.
    pub source: ByteRange,
    /// Whether the object cursor selects the object.
    pub active: bool,
}

impl MarkdownObject {
    /// Show `object`, which the object cursor selects when `active`.
    pub(super) fn new(object: &document::Object, active: bool) -> Self {
        let (kind, label, destination) = match &object.kind {
            document::ObjectKind::Link(link) => (
                MarkdownObjectKind::Link,
                link.label.as_str(),
                Some(link.destination.as_str()),
            ),
            document::ObjectKind::Code => (MarkdownObjectKind::Code, "Code block", None),
            document::ObjectKind::Table => (MarkdownObjectKind::Table, "Table", None),
            document::ObjectKind::Source => (MarkdownObjectKind::Source, "Source", None),
            document::ObjectKind::Footnote { label } => {
                (MarkdownObjectKind::Footnote, label.as_str(), None)
            }
        };
        Self {
            id: object.id,
            unit_id: object.unit_id,
            kind,
            label: bounded(label),
            destination: destination.map(bounded),
            source: (&object.source).into(),
            active,
        }
    }
}

/// One page of the objects of the rendered document, in order.
#[derive(Clone, Debug, PartialEq, Eq, ScriptRecord)]
pub struct ObjectWindow {
    /// The epoch of the document.
    pub epoch: u64,
    /// The revision of the document. Absent before its first layout.
    pub revision: Option<u64>,
    /// The view that has the objects, which is always the rendered one.
    pub view: ViewType,
    /// The index of the first item, from 0. It is never past `total`.
    pub offset: usize,
    /// How many items the page can hold.
    pub limit: usize,
    /// How many objects the document has.
    pub total: usize,
    /// The offset of the next page. Absent on the last one, and on a page that
    /// holds nothing.
    pub next: Option<usize>,
    /// The objects of the page.
    pub items: Vec<MarkdownObject>,
}

/// What the address of a match names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ScriptEnum)]
pub enum SearchAddressKind {
    /// The source text, in the source view.
    SourceBytes,
    /// The text of a reading unit.
    Unit,
    /// A line of a card of code, or of a card of source.
    Line,
    /// A cell of a table.
    TableCell,
}

/// The place that holds a match. The kind says which of the other fields are
/// present.
#[derive(Clone, Debug, PartialEq, Eq, ScriptRecord)]
pub struct SearchAddress {
    /// What the address names.
    pub kind: SearchAddressKind,
    /// The reading unit. Absent for source bytes.
    pub unit_id: Option<u64>,
    /// The line in the card, from 0. Present for a line.
    pub line: Option<usize>,
    /// The row of the table. Absent for a cell of the header.
    pub row_key: Option<u64>,
    /// The column of the table. Present for a table cell.
    pub column_key: Option<u64>,
}

impl SearchAddress {
    /// The address of a match in the source view.
    pub(super) const SOURCE_BYTES: Self = Self {
        kind: SearchAddressKind::SourceBytes,
        unit_id: None,
        line: None,
        row_key: None,
        column_key: None,
    };

    /// Show the address of a match in the rendered view.
    pub(super) fn new(address: &search::SearchAddress) -> Self {
        let place = Self {
            unit_id: Some(address.unit_id()),
            ..Self::SOURCE_BYTES
        };
        match address {
            search::SearchAddress::Unit { .. } => Self {
                kind: SearchAddressKind::Unit,
                ..place
            },
            search::SearchAddress::CodeLine { line, .. }
            | search::SearchAddress::SourceCardLine { line, .. } => Self {
                kind: SearchAddressKind::Line,
                line: Some(*line),
                ..place
            },
            search::SearchAddress::TableCell {
                row_key,
                column_key,
                ..
            } => Self {
                kind: SearchAddressKind::TableCell,
                row_key: *row_key,
                column_key: Some(*column_key),
                ..place
            },
        }
    }
}

/// One match of a search.
#[derive(Clone, Debug, PartialEq, Eq, ScriptRecord)]
pub struct SearchMatch {
    /// The place that holds the match.
    pub address: SearchAddress,
    /// The bytes of the match in the text at its address. For source bytes,
    /// these are bytes of the source.
    pub range: ByteRange,
    /// The characters of the match in its line. Absent in the source view.
    pub char_range: Option<CharRange>,
}

impl SearchMatch {
    /// Show the match of `range` in the source view.
    pub(super) fn in_source(range: &Range<usize>) -> Self {
        Self {
            address: SearchAddress::SOURCE_BYTES,
            range: range.into(),
            char_range: None,
        }
    }

    /// Show a match in the rendered view.
    pub(super) fn in_rendered(found: &search::SearchMatch) -> Self {
        Self {
            address: SearchAddress::new(&found.address),
            range: (&found.range).into(),
            char_range: Some((&found.char_range).into()),
        }
    }
}

/// One page of the matches in the view that shows, in order.
#[derive(Clone, Debug, PartialEq, Eq, ScriptRecord)]
pub struct SearchWindow {
    /// The epoch of the text that the search examined.
    pub epoch: u64,
    /// The revision of the text that the search examined. Without the matches
    /// of a query, it is the revision that shows, if one does.
    pub revision: Option<u64>,
    /// The view that has the matches.
    pub view: ViewType,
    /// The index of the first item, from 0. It is never past `total`.
    pub offset: usize,
    /// How many items the page can hold.
    pub limit: usize,
    /// How many matches the reader keeps.
    pub total: usize,
    /// The offset of the next page. Absent on the last one, and on a page that
    /// holds nothing.
    pub next: Option<usize>,
    /// The matches of the page.
    pub items: Vec<SearchMatch>,
    /// The text or the expression of the query.
    pub query: String,
    /// Bytes of the whole query, which `query` can cut.
    pub query_bytes: usize,
    /// How the query reads its text.
    pub mode: SearchMode,
    /// How the query matches the case of letters.
    pub case: SearchCase,
    /// The count of changes of the query.
    pub generation: u64,
    /// The generation of the query that found the matches. Absent without the
    /// matches of a query.
    pub result_generation: Option<u64>,
    /// How much the search has covered. Absent without the matches of a query.
    pub coverage: Option<SearchCoverage>,
    /// The index of the current match, from 0.
    pub current: Option<usize>,
    /// Why the query is invalid.
    pub error: Option<String>,
}
