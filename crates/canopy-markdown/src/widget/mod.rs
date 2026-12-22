//! The shared document controller, publication policy, and fixed reader chrome.

use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    fmt::{self, Display},
    ops::Range,
    rc::Rc,
    result::Result as StdResult,
    sync::Arc,
    time::Duration,
};

use canopy::{
    Context, EventOutcome, NodeId, NodeName, Register, Setup, TypedId, ViewContext, Widget,
    commands::{ArgValue, CommandStatus, CommandTarget},
    derive_commands,
    error::{Error, Result},
    geom::{Line, Point, Rect, Size},
    input::{Event, Intent, IntentName, IntentSpec, NavIntent, key::Key, mouse},
    layout::{
        Constraint, Direction, Edges, Layout, MeasureConstraints, Measurement, RevealAlign,
        ScrollOp, View,
    },
    render::Render,
    runtime::{NodeWakeHandle, NoticePost, PollLifetime, WidgetSemantics},
    status::StatusItem,
};
use canopy_widgets::{
    Confirm, Container, Editor, SearchBar, TableView,
    editor::{LineNumbers, WrapMode},
    mosaic::{Tier, tier_for},
    scrollbar::Scrollbar,
    table::{self, CellKey, PreparedTable, TableLayoutOptions, TableOverlay},
    view_search,
};

use self::{matches::Matches, submission::Submission};
use crate::{
    DocumentInput, FinishOutcome, Follow, MarkdownOptions, Mode, ViewType,
    document::{
        BlockKind, DocumentSnapshot, Link, LocalLink, ObjectKind, ParseLimits, ReadingPosition,
        ReadingRange, ResolvedLink, cell_spans, parse_document,
    },
    executor::{
        CopyInput, PreparedView, SearchOutput, WorkHandle, WorkRequest, WorkResult, WorkSearch,
    },
    host::{
        HostAction, HostOutcome, HostReply, HostRequest, Requests, Resource, ResourceKind,
        ResourceRequest,
    },
    inspector::{Inspector, InspectorContent, InspectorEvent, InspectorHandle, InspectorOptions},
    presentation::{EmbedInfo, GeometryKey, Supplied},
    search::{SearchAddress, SearchCase, SearchLimits, SearchMatch, SearchMode, SearchQuery},
    source_store::{Lifecycle, SourceSnapshot, SourceStore},
    source_view::{MarkdownSource, SourceAnchor, SourceOptions},
    surface::{Focus, Interaction, Pending, PendingMark, RenderedSurface, SurfaceState},
    units::EditUnit,
};

/// A view-independent persisted reading location within one document epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReaderPosition {
    /// Document epoch; replacement invalidates the position.
    pub epoch: u64,
    /// View that produced the position.
    pub view: ViewType,
    /// Exact or nearest source byte location.
    pub source_byte: usize,
    /// Precise rendered location, when captured from that representation.
    pub reading: Option<ReadingPosition>,
    /// Desired viewport row of the location.
    pub viewport_row: u32,
    /// Horizontal viewport offset for an unwrapped view.
    pub horizontal: u32,
}

/// Where a Rendered search match lies, so a reload of the document can
/// make the same match current again.
///
/// A host that edits the source between taking and keeping a place shifts
/// `source_byte` through the edit, as it shifts a [`ReaderPosition`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MatchPlace {
    /// The source byte the match maps to. Matches in a block without exact
    /// source offsets, such as a table's cells, share the block's start.
    pub source_byte: usize,
    /// How many earlier matches map to the same byte.
    pub rank: usize,
}

/// Nodes mounted under one persistent reader root.
struct Nodes {
    /// Stack that holds the reader column and, over it, an open inspector.
    layers: NodeId,
    /// Common allocation that hosts exactly one visible reading surface.
    body: NodeId,
    /// Persistent rendered surface, with optional cached prepared geometry.
    rendered: NodeId,
    /// Lazily mounted source surface, removed when its inactive cache is
    /// oversized.
    source: Option<NodeId>,
    /// Optional built-in query field and status row.
    search: NodeId,
    /// Fixed view control and lifecycle status row.
    _chrome: NodeId,
}
/// Pinned inspector provenance, independent of subsequent publications.
#[derive(Clone)]
struct OpenInspector {
    /// Modal handle used for events, readiness, and dismissal.
    handle: InspectorHandle,
    /// Pinned inspected object, or None for the full source.
    object: Option<u64>,
    /// Source identity captured when this inspector opened.
    epoch: u64,
    /// Displayed revision captured when this inspector opened.
    revision: u64,
    /// Destination of the link the inspector shows, which its Open follows.
    link: Option<ResolvedLink>,
}
/// One logical switch; the outgoing displayed revision is pinned until it
/// commits.
struct Switch {
    /// Requested representation awaiting an atomic prepared publication.
    target: ViewType,
    /// Outgoing revision that the target must reach before committing.
    minimum_revision: u64,
}
/// State painted by the fixed view control without reading the owner's widget
/// slot.
#[derive(Default)]
struct ChromeState {
    /// Current bounded-by-source lifecycle and action status label.
    text: String,
    /// Whether the view control currently admits switching.
    enabled: bool,
    /// Representation currently taking reader input.
    active: ViewType,
}

/// An asynchronous Markdown reader with sibling Rendered and Source surfaces.
pub struct Markdown {
    /// Host capabilities, shared work service, and presentation preferences.
    options: MarkdownOptions,
    /// Exact immutable accepted source and producer lifecycle.
    store: SourceStore,
    /// Representation currently displayed and taking input.
    active: ViewType,
    /// Optional fixed-minimum target awaiting preparation.
    switching: Option<Switch>,
    /// Current Rendered presentation and mutable reader overlays.
    shared: Rc<RefCell<SurfaceState>>,
    /// Mounted child identities, absent before mounting.
    nodes: Option<Nodes>,
    /// Non-owning wake for worker completion and allocation changes.
    wake: Option<NodeWakeHandle>,
    /// This reader's bounded shared-executor lane.
    lane: Option<WorkHandle>,
    /// Exact source snapshot represented by the active publication.
    displayed: Option<SourceSnapshot>,
    /// Last published Source snapshot, also retained while Source is inactive.
    source_snapshot: Option<SourceSnapshot>,
    /// Last published semantics, retained independently of cached geometry;
    /// any cached Rendered presentation is built from this document.
    last_document: Option<Arc<DocumentSnapshot>>,
    /// Byte endpoints preserved when inactive Source geometry is evicted.
    saved_source_selection: Option<(usize, usize)>,
    /// Whether current source, geometry, or query still needs submission,
    /// and the identity of the request the lane last admitted.
    submission: Submission,
    /// Owner generation used to reject stale view and geometry results.
    generation: u64,
    /// Width of the body that the layout is for, or zero before the first.
    geometry_width: u32,
    /// Block mosaics of the terminal's glyphs that the layout is for.
    mosaic: Tier,
    /// Retained query and explicit matching policy.
    query: SearchQuery,
    /// Monotonic identity of the current query.
    query_generation: u64,
    /// The query's matches in the active view and the current one, or its
    /// error, or the place the next matches make current.
    matches: Matches,
    /// At most one lazily mounted modal inspector.
    inspector: Option<OpenInspector>,
    /// What the reader has done about each resource, by kind and
    /// destination: asked for it, or settled it.
    resource_states: HashMap<(ResourceKind, String), ResourceState>,
    /// Resource requests awaiting the host's reply, by id, with the kind
    /// and destination each names and its target.
    resource_requests: HashMap<u64, ((ResourceKind, String), LocalLink)>,
    /// The last resource request id; ids are never reused.
    resource_id: u64,
    /// Resource requests the displayed document has made.
    resource_asked: usize,
    /// What the host supplied for embeds and links, for layout.
    supplied: Arc<Supplied>,
    /// Bounded immutable effects awaiting host delivery or acknowledgement.
    requests: Requests,
    /// Latest status of an explicitly activated host effect.
    action_status: ActionStatus,
    /// Current worker or publication failure, which a notice reports.
    failure: Option<String>,
    /// The failure a notice last reported, so a failure that persists posts
    /// once.
    failure_reported: Option<String>,
    /// Shared chrome label read by its sibling widget.
    chrome: Rc<RefCell<ChromeState>>,
    /// Vertical scrollbar interaction state owned by the reader.
    vertical: Scrollbar,
    /// Horizontal scrollbar interaction state owned by the reader.
    horizontal: Scrollbar,
    /// Per-view logical anchors tagged with the navigation generation.
    saved: [Option<(ReaderPosition, u64)>; 2],
    /// Accepted byte count last seen at the visible tail.
    acknowledged: usize,
    /// One return anchor for a fragment or footnote jump.
    return_position: Option<ReaderPosition>,
    /// The position before each recent jump, oldest first, for the host's
    /// own history.
    jumps: VecDeque<ReaderPosition>,
    /// Last painted active viewport offset for follow observation.
    last_scroll: Option<Point>,
    /// Last painted allocation used to distinguish resize from navigation.
    last_size: Option<Size>,
    /// Suppresses navigation detection for the next programmatic restoration.
    restoring: bool,
    /// Whether pointer capture postpones a completed surface swap.
    deferred_publication: bool,
    /// The block editor's slot, and the edit in it.
    slot: slot::Edit,
    /// The dialog that asks before a discard drops changes, once mounted.
    confirm: Option<TypedId<Confirm>>,
    /// Edits of the text that the host has not taken, oldest first.
    edits: VecDeque<BlockEdit>,
    /// The notice of the host's lock on every change through the reader,
    /// which each change of the user that the lock refuses shows.
    lock: Option<String>,
}

/// One edit of the reader's text, for the host to apply to its own copy of
/// the text in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockEdit {
    /// The epoch of the text that `range` addresses.
    pub epoch: u64,
    /// The UTF-8 bytes of that text that `text` replaces.
    pub range: Range<usize>,
    /// The text that takes their place.
    pub text: String,
}

/// What the status shows of the reader's actions.
enum ActionNote {
    /// The progress of a running action.
    Progress(&'static str),
    /// Where the selected link leads.
    Link(String),
}

/// Convert an application-facing error into the common Canopy error type.
pub fn invalid(error: impl Display) -> Error {
    Error::app(error.to_string())
}
/// Map the two representations to their fixed saved-state slots.
fn index(view: ViewType) -> usize {
    usize::from(view == ViewType::Source)
}

/// Vertical and horizontal scrollbar targets, in reader-local coordinates.
type ScrollbarTracks = (Vec<(NodeId, Rect)>, Vec<(NodeId, Rect)>);

/// Jumps the reader keeps for its host before it drops the oldest.
const JUMP_LIMIT: usize = 32;
/// Resource requests awaiting replies at once.
const RESOURCE_LIMIT: usize = 8;
/// Resources one document asks for at most.
const RESOURCE_TOTAL: usize = 512;
/// Paragraphs an embed takes from its note at most.
const EMBED_PARAGRAPHS: usize = 200;

/// What the reader has done about one resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResourceState {
    /// Asked the host for it. With `again`, a recheck came while the answer
    /// was on its way, so the reader asks again once it arrives.
    Requested {
        /// Whether to ask again after the answer.
        again: bool,
    },
    /// Holds the host's answer; the request counted toward the bound.
    Answered,
    /// Never asked for, as for a remote image or one past the bound.
    Skipped,
}

impl ResourceState {
    /// Mark a recheck, and return whether the reader forgets the resource
    /// so that it asks again. A request in flight asks again once its answer
    /// arrives, and a skipped resource stays skipped.
    fn recheck(&mut self) -> bool {
        match self {
            Self::Answered => true,
            Self::Requested { again } => {
                *again = true;
                false
            }
            Self::Skipped => false,
        }
    }
}

/// What a document needs from its host: each link object's resource kind
/// (an image block's image, an embed's note, or a link check) and its link.
fn resource_wants(document: &DocumentSnapshot) -> impl Iterator<Item = (ResourceKind, &Link)> {
    document.objects.iter().filter_map(|object| {
        let ObjectKind::Link(link) = &object.kind else {
            return None;
        };
        let kind = document
            .unit_position(object.unit_id)
            .and_then(|index| document.blocks.get(index))
            .map_or(ResourceKind::Link, |block| match &block.kind {
                BlockKind::Image(_) => ResourceKind::Image,
                BlockKind::Embed(_) => ResourceKind::Note,
                _ => ResourceKind::Link,
            });
        Some((kind, link))
    })
}

/// The readable paragraphs of the section of `text` that `anchor` names: a
/// block by its `^id`, a heading and what follows it up to the next heading
/// as high, or the whole note without an anchor. A heading keeps its `#`
/// markers.
fn embedded_section(text: &str, anchor: Option<&str>) -> Vec<String> {
    let Ok(store) = SourceStore::complete(text.to_owned()) else {
        return Vec::new();
    };
    let document = parse_document(&store.snapshot(), &ParseLimits::default(), None);
    let range = match anchor {
        Some(anchor) => canopy_xmark::section(text, anchor),
        None => Some(0..text.len()),
    };
    let Some(range) = range else {
        return Vec::new();
    };
    document
        .blocks
        .iter()
        .zip(&document.units)
        .filter(|(block, _)| block.source.start >= range.start && block.source.end <= range.end)
        .map(|(block, unit)| match block.kind {
            BlockKind::Heading { level } => {
                format!("{} {}", "#".repeat(usize::from(level)), unit.text)
            }
            _ => unit.text.clone(),
        })
        .take(EMBED_PARAGRAPHS)
        .collect()
}
/// Conditional Rendered activation route that Source can decline.
const ACTIVATE: IntentName = IntentName::new("markdown.activate");
/// Conditional forward Rendered object traversal route.
const NEXT_OBJECT: IntentName = IntentName::new("markdown.object_next");
/// Conditional backward Rendered object traversal route.
const PREVIOUS_OBJECT: IntentName = IntentName::new("markdown.object_previous");

#[derive_commands]
impl Markdown {
    /// Construct a complete document. Preparation begins after allocation.
    pub fn new(source: String, options: MarkdownOptions) -> Result<Self> {
        let store =
            SourceStore::complete_with_limit(source, options.source_limit).map_err(invalid)?;
        Ok(Self::from_store(store, options, Follow::Paused))
    }
    /// Construct a receiving document that initially follows its tail.
    pub fn streaming(options: MarkdownOptions) -> Result<Self> {
        let store = SourceStore::receiving_with_limit(options.source_limit);
        Ok(Self::from_store(store, options, Follow::Following))
    }
    /// Initialize reader state without parsing or preparing document text.
    fn from_store(store: SourceStore, options: MarkdownOptions, follow: Follow) -> Self {
        let acknowledged = if matches!(store.snapshot().lifecycle, Lifecycle::Receiving) {
            0
        } else {
            store.snapshot().len()
        };
        let active = if options.source_only {
            ViewType::Source
        } else {
            options.initial_view
        };
        let shared = Rc::new(RefCell::new(SurfaceState::default()));
        {
            let mut state = shared.borrow_mut();
            state.follow = follow;
            state.rest(options.resting_mode);
        }
        Self {
            options,
            store,
            active,
            switching: None,
            shared,
            nodes: None,
            wake: None,
            lane: None,
            displayed: None,
            source_snapshot: None,
            last_document: None,
            saved_source_selection: None,
            submission: Submission::default(),
            generation: 1,
            geometry_width: 0,
            mosaic: Tier::Full,
            query: SearchQuery::default(),
            query_generation: 0,
            matches: Matches::default(),
            inspector: None,
            resource_states: HashMap::new(),
            resource_requests: HashMap::new(),
            resource_id: 0,
            resource_asked: 0,
            supplied: Arc::default(),
            requests: Requests::default(),
            action_status: ActionStatus::None,
            failure: None,
            failure_reported: None,
            chrome: Rc::new(RefCell::new(ChromeState::default())),
            vertical: Scrollbar::vertical("markdown/structure", '█'),
            horizontal: Scrollbar::horizontal("markdown/structure", '▄'),
            saved: [None, None],
            acknowledged,
            return_position: None,
            jumps: VecDeque::new(),
            last_scroll: None,
            last_size: None,
            restoring: false,
            deferred_publication: false,
            slot: slot::Edit::Idle,
            confirm: None,
            edits: VecDeque::new(),
            lock: None,
        }
    }
    /// Accept a complete UTF-8 chunk or reject it without changing the
    /// document.
    pub fn append(&mut self, ctx: &mut dyn Context, text: &str) -> Result<u64> {
        if self.store.append(text).map_err(invalid)? {
            self.schedule(ctx, false)?;
        }
        Ok(self.store.snapshot().revision)
    }
    /// Apply final EOF interpretation, including an explicitly aborted outcome.
    pub fn finish(&mut self, ctx: &mut dyn Context, outcome: FinishOutcome) -> Result<u64> {
        if self.store.finish(outcome) {
            self.schedule(ctx, true)?;
        }
        Ok(self.store.snapshot().revision)
    }
    /// Replace the document epoch, retaining host presentation and query
    /// preferences.
    pub fn replace(&mut self, ctx: &mut dyn Context, input: DocumentInput) -> Result<u64> {
        let receiving = matches!(input, DocumentInput::Receiving(_));
        self.store.replace(input).map_err(invalid)?;
        // A new text drops an open block editor and its draft.
        slot::close(self, ctx)?;
        self.dismiss_inspector(ctx)?;
        if let Some(nodes) = &self.nodes {
            ctx.with_widget_mut(nodes.rendered, |surface: &mut RenderedSurface, ctx| {
                surface.escape(ctx)
            })?;
        }
        if let Some(source) = self.nodes.as_ref().and_then(|n| n.source) {
            ctx.with_widget_mut(source, |source: &mut MarkdownSource, ctx| {
                source.cancel_drag(ctx)
            })?;
        }
        self.matches.invalidate(false);
        self.requests.replace();
        self.switching = None;
        self.displayed = None;
        self.source_snapshot = None;
        self.last_document = None;
        self.saved_source_selection = None;
        self.saved = [None, None];
        self.return_position = None;
        self.jumps.clear();
        // An action's status belongs to the document that took it.
        self.action_status = ActionStatus::None;
        // So do its images, which a new document asks for again.
        self.resource_states.clear();
        self.resource_requests.clear();
        self.resource_asked = 0;
        self.supplied = Arc::default();
        self.acknowledged = if receiving {
            0
        } else {
            self.store.snapshot().len()
        };
        self.failure = None;
        self.last_scroll = None;
        self.generation += 1;
        self.submission.invalidate();
        {
            let mut state = self.shared.borrow_mut();
            state.presentation = None;
            state.document = None;
            state.overlays = Default::default();
            let resting = state.resting;
            state.rest(resting);
            state.marked = None;
            state.clear_pending();
            state.cursor_scroll = None;
            state.follow = if receiving {
                Follow::Following
            } else {
                Follow::Paused
            };
            state.pending_open = None;
            state.navigation += 1;
        }
        if let Some(nodes) = &self.nodes {
            ctx.set_hidden(nodes.rendered, self.active != ViewType::Rendered)?;
            if let Some(source) = nodes.source {
                ctx.set_hidden(source, true)?;
            }
        }
        self.schedule(ctx, true)?;
        Ok(self.store.snapshot().epoch)
    }
    /// The presentation currently taking input.
    #[command]
    pub fn view_type(&self) -> ViewType {
        self.active
    }
    /// The requested view while preparation is pending.
    #[command]
    pub fn requested_view_type(&self) -> ViewType {
        self.switching.as_ref().map_or(self.active, |s| s.target)
    }
    /// Switch representation when no modal or drag owns the interaction.
    #[command]
    pub fn set_view_type(&mut self, ctx: &mut dyn Context, view: ViewType) -> Result<()> {
        if !self.can_switch(ctx)? {
            return Err(invalid(
                "Close the inspector or finish the drag before switching",
            ));
        }
        if view == ViewType::Rendered && self.options.source_only {
            return Err(invalid(
                "Rendered is unavailable for a partial source preview",
            ));
        }
        if view == self.active {
            self.switching = None;
            self.generation += 1;
            self.submission.invalidate();
            return self.schedule(ctx, true);
        }
        let position = self.position(ctx)?;
        self.saved[index(self.active)] = Some((position, self.shared.borrow().navigation));
        self.switching = Some(Switch {
            target: view,
            minimum_revision: self.displayed_revision(),
        });
        self.generation += 1;
        self.submission.invalidate();
        self.failure = None;
        if self.use_cached_view(ctx, view, position)? {
            return Ok(());
        }
        self.schedule(ctx, true)
    }

    /// Reuse an already mounted current-revision surface without redoing
    /// layout.
    fn use_cached_view(
        &mut self,
        ctx: &mut dyn Context,
        view: ViewType,
        position: ReaderPosition,
    ) -> Result<bool> {
        let source = self.store.snapshot();
        let available = match view {
            ViewType::Rendered => self.shared.borrow().presentation.as_ref().is_some_and(|p| {
                p.document.source.epoch == source.epoch
                    && p.document.source.revision == source.revision
                    && p.geometry == self.geometry()
            }),
            ViewType::Source => {
                if let Some(node) = self.nodes.as_ref().and_then(|n| n.source) {
                    ctx.with_widget(node, |s: &MarkdownSource| {
                        Ok(s.epoch() == source.epoch
                            && s.revision() == source.revision
                            && s.prepared_width() == self.geometry_width
                            && s.options() == &self.source_options())
                    })?
                } else {
                    false
                }
            }
        };
        if !available {
            return Ok(false);
        }
        let focused = self.holds_focus(ctx);
        self.active = view;
        self.switching = None;
        self.displayed = Some(source);
        self.matches.invalidate(true);
        self.clear_search_overlay();
        if let Some(nodes) = &self.nodes {
            ctx.set_hidden(nodes.rendered, view != ViewType::Rendered)?;
            if let Some(node) = nodes.source {
                ctx.set_hidden(node, view != ViewType::Source)?;
            }
        }
        if focused && let Some(node) = self.navigation_node() {
            ctx.set_focus(node)?;
        }
        if self.follow_state() == Follow::Following {
            self.reveal_tail(ctx)?;
        } else {
            let navigation = self.shared.borrow().navigation;
            let anchor = self.saved[index(view)]
                .filter(|(_, n)| *n == navigation)
                .map_or(position, |(p, _)| p);
            self.restore(ctx, anchor)?;
        }
        if self.query.text.is_empty() {
            self.submission.settle();
        } else {
            self.schedule(ctx, true)?;
        }
        self.trim_cache(ctx)?;
        self.update_chrome(ctx)?;
        self.wake_publication_host()?;
        Ok(true)
    }

    /// Retain only inactive geometry that fits the host's cache budget.
    fn trim_cache(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if self.active == ViewType::Source {
            let oversized = self
                .shared
                .borrow()
                .presentation
                .as_ref()
                .is_some_and(|p| p.derived_bytes() > self.options.cache_limit);
            if oversized {
                self.shared.borrow_mut().presentation = None;
            }
        } else if let Some(node) = self.nodes.as_ref().and_then(|n| n.source) {
            let (bytes, selection) = ctx.with_widget(node, |source: &MarkdownSource| {
                Ok((source.derived_bytes(), source.selection_bytes()))
            })?;
            if bytes > self.options.cache_limit {
                self.saved_source_selection = Some(selection);
                self.nodes.as_mut().expect("mounted source").source = None;
                ctx.remove_after_dispatch(node)?;
            }
        }
        Ok(())
    }
    /// Toggle Source and Rendered; a second invocation cancels a pending
    /// switch.
    #[command(enabled = "toggle_status")]
    pub fn toggle_view_type(&mut self, ctx: &mut dyn Context) -> Result<()> {
        let target = if self.switching.is_some() {
            self.active
        } else if self.active == ViewType::Rendered {
            ViewType::Source
        } else {
            ViewType::Rendered
        };
        self.set_view_type(ctx, target)
    }
    /// Whether the view toggle is currently available.
    pub fn can_toggle_view_type(&self, ctx: &dyn ViewContext) -> Result<bool> {
        Ok(self.can_switch(ctx)? && !self.options.source_only)
    }
    /// Use the same admission policy for view commands and contextual help.
    fn toggle_status(&self, ctx: &dyn ViewContext) -> Result<CommandStatus> {
        Ok(if self.can_toggle_view_type(ctx)? {
            CommandStatus::Enabled
        } else {
            CommandStatus::Disabled(
                "View switching is unavailable during an inspector, drag, or partial preview"
                    .into(),
            )
        })
    }
    /// Reject switches while a modal or any reader drag owns interaction.
    fn can_switch(&self, ctx: &dyn ViewContext) -> Result<bool> {
        Ok(self.inspector.is_none() && !self.slot.shows() && !self.drag_active(ctx)?)
    }
    /// Whether any Rendered, scrollbar, or mounted Source drag owns the
    /// pointer.
    fn drag_active(&self, ctx: &dyn ViewContext) -> Result<bool> {
        if self.shared.borrow().dragging() || self.bar_dragging(ctx) {
            return Ok(true);
        }
        match self.nodes.as_ref().and_then(|n| n.source) {
            Some(node) => ctx.with_widget(node, |source: &MarkdownSource| {
                Ok(source.selection_drag_active())
            }),
            None => Ok(false),
        }
    }
    /// Whether a reader scrollbar drags its thumb. A drag lasts only while
    /// the reader holds the capture: a modal that takes it, as help does,
    /// ends the drag, though the scrollbar sees so only as it next draws or
    /// handles an event.
    fn bar_dragging(&self, ctx: &dyn ViewContext) -> bool {
        (self.vertical.is_dragging() || self.horizontal.is_dragging()) && ctx.has_mouse_capture()
    }
    /// Whether the active Source surface holds or is dragging a selection.
    fn source_selecting(&self, ctx: &dyn ViewContext) -> Result<bool> {
        if self.active != ViewType::Source {
            return Ok(false);
        }
        match self.navigation_node() {
            Some(node) => ctx.with_widget(node, |source: &MarkdownSource| {
                Ok(!source.selection_range().is_empty() || source.selection_drag_active())
            }),
            None => Ok(false),
        }
    }
    /// Restrict a partial document to its exact retained source range.
    pub fn set_source_only(
        &mut self,
        ctx: &mut dyn Context,
        source_only: bool,
        status: Option<String>,
    ) -> Result<()> {
        if source_only
            && (self.active != ViewType::Source || self.requested_view_type() != ViewType::Source)
        {
            self.set_view_type(ctx, ViewType::Source)?;
        }
        self.options.source_only = source_only;
        self.options.status = status;
        self.update_chrome(ctx)
    }
    /// Change source wrap and number preferences without resetting the
    /// document.
    pub fn set_source_options(
        &mut self,
        ctx: &mut dyn Context,
        wrap: WrapMode,
        numbers: LineNumbers,
    ) -> Result<()> {
        self.options.source_wrap = wrap;
        self.options.line_numbers = numbers;
        // An open table shows row numbers whenever source shows line
        // numbers, so one preference numbers both.
        if let Some(open) = &self.inspector {
            open.handle
                .set_row_numbers(ctx, numbers != LineNumbers::None)?;
        }
        self.generation += 1;
        self.submission.invalidate();
        self.schedule(ctx, true)
    }
    /// Center the reader's content, as [`MarkdownOptions::centered`] says,
    /// without resetting the document.
    pub fn set_centered(&mut self, ctx: &mut dyn Context, centered: bool) -> Result<()> {
        if self.options.centered == centered {
            return Ok(());
        }
        self.options.centered = centered;
        if let Some(open) = &self.inspector {
            open.handle.set_centered(ctx, centered)?;
        }
        self.generation += 1;
        self.schedule(ctx, true)
    }
    /// Enter or leave the block cursor of the rendered view. In the Source
    /// view, with a block editor open, or with an inspector over the reader
    /// for `Interact`, it changes nothing.
    #[command]
    pub fn set_mode(&mut self, ctx: &mut dyn Context, mode: Mode) -> Result<()> {
        if self.active == ViewType::Source
            || self.slot.is_open()
            || (mode == Mode::Interact && self.inspector.is_some())
        {
            return Ok(());
        }
        if mode == Mode::Interact {
            if let Some(nodes) = &self.nodes {
                ctx.with_widget_mut(nodes.rendered, |surface: &mut RenderedSurface, ctx| {
                    surface.enter_interact(ctx)
                })?;
            }
        } else if self.shared.borrow_mut().leave() {
            ctx.release_mouse()?;
        }
        self.update_chrome(ctx)
    }
    /// Enter the block cursor without pausing follow until the cursor moves.
    /// It marks the first unit with a row in view, or the unit it marked
    /// before if that unit still shows.
    #[command(enabled = "interact_status")]
    pub fn interact(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.set_mode(ctx, Mode::Interact)
    }
    /// Mark the edit unit that holds source byte `byte`, or else the next
    /// unit, or else the one before, and show it in the block cursor. Before
    /// the document's first presentation shows, the reader marks the unit
    /// once it does, as for a host that restores a place after a reload.
    #[command]
    pub fn select_block_at(&mut self, ctx: &mut dyn Context, byte: usize) -> Result<()> {
        // An open block editor keeps its unit.
        if self.slot.is_open() {
            return Ok(());
        }
        let epoch = self.epoch();
        let shown = self
            .shared
            .borrow()
            .presentation
            .as_ref()
            .is_some_and(|p| p.document.source.epoch == epoch);
        if !shown {
            self.shared.borrow_mut().ask_mark(PendingMark {
                epoch,
                byte,
                row: None,
                mode: Mode::Interact,
            });
            return Ok(());
        }
        if self.active == ViewType::Rendered
            && let Some(nodes) = &self.nodes
        {
            ctx.with_widget_mut(nodes.rendered, |surface: &mut RenderedSurface, ctx| {
                surface.select_block_at(ctx, byte)
            })?;
        }
        self.update_chrome(ctx)
    }
    /// Return whether a step of `nav` moves within the rendered view, its
    /// text selection or its block cursor, rather than scrolling it. A host
    /// that binds the reader's keys to moves of its own asks this first.
    #[must_use]
    pub fn claims(&self, nav: NavIntent) -> bool {
        self.active == ViewType::Rendered && self.shared.borrow().claims(nav)
    }
    /// Return the edit unit that the block cursor marks, or `None` outside
    /// the block cursor or with no unit.
    pub fn selected_block(&self) -> Option<EditUnit> {
        self.shared.borrow_mut().marked_unit().map(|(unit, _)| unit)
    }
    /// Return the accepted source text: the text of the current document,
    /// with every commit and direct edit in it.
    pub fn accepted_source(&self) -> Arc<str> {
        self.store.snapshot().text()
    }
    /// Open the block editor on the marked unit, in place of its rows, at
    /// the start of its own text. With no unit, open an empty editor at the
    /// end of the text. It does nothing without a block editor in the
    /// options, while an inspector is open, or while an edit awaits its
    /// layout. While the host locks blocks, it shows the lock's notice.
    #[command(enabled = "block_status")]
    pub fn edit_block(&mut self, ctx: &mut dyn Context) -> Result<()> {
        slot::open(self, ctx, slot::Opening::Unit)
    }
    /// Open an empty block editor after the marked unit, in insert mode for
    /// a vi editor. A commit puts its text after the unit as a new block,
    /// with a blank line between them, in the quotes and list items of the
    /// unit's first block. After the text of a list item, the editor opens
    /// on the marker of the next item instead, with the next number of an
    /// ordered list and an open box after a task, and a commit puts the item
    /// after the whole item, at its level. A text whose marker the user
    /// deleted is a paragraph there instead, in the containers of the item.
    /// A blank text, or a marker alone, adds nothing. With no unit, the new
    /// block goes at the end of the text. It does nothing where
    /// `edit_block` does nothing, and shows the lock's notice as it does.
    #[command(enabled = "block_status")]
    pub fn append_block(&mut self, ctx: &mut dyn Context) -> Result<()> {
        slot::open(self, ctx, slot::Opening::After)
    }
    /// Delete the marked unit as one edit, with the blank lines that set it
    /// apart on one side, so the units around it stay apart. The block
    /// cursor then marks the unit after it, or else the one before it. It
    /// does nothing where `edit_block` does nothing, or outside the block
    /// cursor, and shows the lock's notice as it does.
    #[command(enabled = "block_status")]
    pub fn delete_block(&mut self, ctx: &mut dyn Context) -> Result<()> {
        slot::delete(self, ctx)
    }
    /// Commit the block editor: record its text as an edit when it differs
    /// from the text before the edit, and close it once the edit's layout
    /// shows. A commit with no change records nothing. While the host locks
    /// blocks, it shows the lock's notice.
    #[command]
    pub fn commit_block(&mut self, ctx: &mut dyn Context) -> Result<()> {
        slot::commit(self, ctx)
    }
    /// Close the block editor and drop the changes since the last
    /// checkpoint. With such changes, ask first unless `confirmed`. While
    /// the host locks blocks, it shows the lock's notice.
    /// @param confirmed Whether to drop the changes without asking.
    #[command]
    pub fn discard_block(&mut self, ctx: &mut dyn Context, confirmed: bool) -> Result<()> {
        slot::discard(self, ctx, confirmed)
    }
    /// Mark the block editor's text as kept: a later discard returns to it,
    /// and commits it when it differs from the text before the edit.
    /// Neither copy of the text changes until the editor closes.
    #[command]
    pub fn checkpoint_block(&mut self, ctx: &mut dyn Context) -> Result<()> {
        slot::checkpoint(self, ctx)
    }
    /// Return the edit that a commit of the block editor would make now:
    /// its range and the editor's text, so a host can save the document as
    /// it would be after a commit. Return `None` while no editor is open.
    pub fn block_draft(&self, ctx: &dyn ViewContext) -> Option<BlockEdit> {
        slot::draft(self, ctx)
    }
    /// Return the byte of the reader's text that UTF-8 byte `offset` of the
    /// block editor's text takes once the edit commits: the start of
    /// [`Self::block_draft`]'s range, plus the lead and the line prefixes of
    /// a new block, such as its quote markers. A host uses it to find the
    /// editor's cursor in its own copy of the text. Return `None` while no
    /// editor is open.
    pub fn block_source_offset(&self, ctx: &dyn ViewContext, offset: usize) -> Option<usize> {
        slot::source_offset(self, ctx, offset)
    }
    /// Return the block editor while it is open, so a host can put text in
    /// it. A committed editor that still shows while its text's layout
    /// prepares is closed.
    pub fn block_editor(&self) -> Option<TypedId<Editor>> {
        self.slot.open().map(|slot| slot.editor)
    }
    /// Return whether the block editor is open. A committed editor that
    /// still shows while its text's layout prepares is closed.
    #[command]
    pub fn block_open(&self) -> bool {
        self.slot.is_open()
    }
    /// Move focus to the open block editor.
    #[command]
    pub fn focus_block(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if let Some(slot) = self.slot.open() {
            ctx.set_focus(slot.editor)?;
        }
        Ok(())
    }
    /// Stop every change through the reader, or allow them again with
    /// `None`: commit, discard, `apply_edit`, and opening the block editor.
    /// A host locks the reader while a captured voice target must stay
    /// valid. Each change of the user that the lock refuses shows `notice`
    /// as an info notice, so the user learns why `e`, `Esc`, or a discard
    /// did nothing. A refused `apply_edit` returns its error and shows no
    /// notice, since the host calls it.
    /// @param notice The notice of the lock, or nil to unlock.
    #[command]
    pub fn lock_blocks(&mut self, notice: Option<String>) {
        self.lock = notice;
    }
    /// Return whether the host stops changes through the reader.
    #[command]
    pub fn blocks_locked(&self) -> bool {
        self.lock.is_some()
    }
    /// Show the notice of the host's lock, and return whether the lock
    /// holds.
    fn refused_by_lock(&self, ctx: &mut dyn Context) -> Result<bool> {
        let Some(notice) = &self.lock else {
            return Ok(false);
        };
        ctx.notify(NoticePost::info(notice.clone()))?;
        Ok(true)
    }
    /// Take the edits that the host has not applied, oldest first. The host
    /// applies each to its own text, in order, before it reads that text
    /// again. The publication wake says when an edit waits.
    pub fn take_edits(&mut self) -> Vec<BlockEdit> {
        self.edits.drain(..).collect()
    }
    /// Replace bytes `from..to` of the text of `epoch` with `text`, as a
    /// commit of the block editor does, and record the edit. The view stays
    /// rendered, and once the new text's layout shows, the cursor marks the
    /// unit at `from`, on the screen row of the unit that held it.
    ///
    /// An edit of an old epoch, a range off character boundaries or across a
    /// CRLF pair, a text past the source limit, a locked reader, and an open
    /// block editor change nothing, and return an error.
    /// @param epoch The epoch of the text that the range addresses.
    /// @param from The first byte to replace.
    /// @param to The byte after the last to replace.
    /// @param text The text that takes their place.
    #[command]
    pub fn apply_edit(
        &mut self,
        ctx: &mut dyn Context,
        epoch: u64,
        from: usize,
        to: usize,
        text: String,
    ) -> Result<()> {
        if self.lock.is_some() {
            return Err(invalid("The host locked block edits"));
        }
        if self.block_open() {
            return Err(invalid("A block editor is open"));
        }
        // The unit's screen row, from the shown layout. While an earlier
        // edit awaits its layout, the shown rows are stale, so the edit
        // takes the row that the earlier one keeps.
        let waiting = match self.shared.borrow().pending() {
            Pending::Edit(mark) => Some(mark.row),
            Pending::None | Pending::Mark(_) => None,
        };
        let row = waiting.unwrap_or_else(|| {
            self.nodes.as_ref().and_then(|nodes| {
                let view = ctx.view_of(nodes.rendered)?;
                slot::unit_row(
                    &mut self.shared.borrow_mut(),
                    from,
                    view.scroll.y,
                    view.content.h,
                )
            })
        });
        self.edit_text(
            ctx,
            BlockEdit {
                epoch,
                range: from..to,
                text,
            },
            from,
            row,
        )
    }
    /// Make `edit` as a new epoch of the text, record it for the host, and
    /// keep the shown frame until the new text's layout shows. Then the
    /// cursor marks the unit at byte `first` of the new text, with that
    /// unit's first row on screen row `row`.
    fn edit_text(
        &mut self,
        ctx: &mut dyn Context,
        edit: BlockEdit,
        first: usize,
        row: Option<u32>,
    ) -> Result<()> {
        let snapshot = self.store.snapshot();
        if edit.epoch != snapshot.epoch {
            return Err(invalid("The edit belongs to a replaced text"));
        }
        if !matches!(snapshot.lifecycle, Lifecycle::Complete(_)) {
            return Err(invalid(
                "A document that is still arriving cannot be edited",
            ));
        }
        let source = snapshot.text();
        let range = edit.range.clone();
        let splits = |at: usize| {
            source.as_bytes().get(at.wrapping_sub(1)) == Some(&b'\r')
                && source.as_bytes().get(at) == Some(&b'\n')
        };
        // A range past the end has no character boundary there.
        if range.start > range.end
            || !source.is_char_boundary(range.start)
            || !source.is_char_boundary(range.end)
            || splits(range.start)
            || splits(range.end)
        {
            return Err(invalid(
                "The edit's range is not a range of whole characters",
            ));
        }
        let mut text = String::with_capacity(source.len() - range.len() + edit.text.len());
        text.push_str(&source[..range.start]);
        text.push_str(&edit.text);
        text.push_str(&source[range.end..]);
        let len = text.len();
        self.store
            .replace(DocumentInput::Complete(text))
            .map_err(invalid)?;
        let epoch = self.store.snapshot().epoch;
        self.dismiss_inspector(ctx)?;
        self.matches.invalidate(false);
        self.requests.replace();
        self.switching = None;
        self.saved_source_selection = None;
        self.saved = [None, None];
        self.return_position = None;
        self.jumps.clear();
        self.acknowledged = len;
        self.failure = None;
        self.generation += 1;
        self.submission.invalidate();
        self.clear_search_overlay();
        {
            let mut state = self.shared.borrow_mut();
            state.clear_marks();
            let mode = state.mode();
            state.await_edit(PendingMark {
                epoch,
                byte: first,
                row,
                mode,
            });
        }
        self.edits.push_back(edit);
        self.schedule(ctx, true)?;
        self.wake_publication_host()
    }
    /// Extend or start rendered text selection at the reading position.
    #[command(enabled = "rendered_action_status")]
    pub fn select_text(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if self.active != ViewType::Rendered || self.inspector.is_some() || self.slot.is_open() {
            return Ok(());
        }
        if let Some(nodes) = &self.nodes {
            ctx.with_widget_mut(nodes.rendered, |surface: &mut RenderedSurface, ctx| {
                surface.start_selection(ctx)
            })?;
        }
        Ok(())
    }
    /// End the innermost thing in the rendered view: the text selection,
    /// then the object cursor, and then the block cursor, unless the view
    /// rests in it. Return whether anything ended, so a host can give an Esc
    /// that ends nothing a meaning of its own.
    #[command]
    pub fn escape(&mut self, ctx: &mut dyn Context) -> Result<bool> {
        // Esc that the block editor leaves, with no other work, commits it.
        // A committed editor takes no keys, so Esc reaches the reader.
        if self.slot.is_open() {
            slot::commit(self, ctx)?;
            return Ok(true);
        }
        // A drag that rendering found orphaned still holds the capture, so
        // both bars cancel, and either drag ending releases it.
        let bar = self.vertical.cancel_drag() | self.horizontal.cancel_drag();
        let mut ended = false;
        if bar && ctx.has_mouse_capture() {
            ctx.release_mouse()?;
            ended = true;
        }
        if let Some(nodes) = &self.nodes {
            if self.active == ViewType::Rendered {
                ended |= ctx
                    .with_widget_mut(nodes.rendered, |surface: &mut RenderedSurface, ctx| {
                        surface.escape(ctx)
                    })?;
            } else if let Some(source) = nodes.source {
                ctx.with_widget_mut(source, |source: &mut MarkdownSource, ctx| {
                    source.cancel_drag(ctx)
                })?;
            }
        }
        self.update_chrome(ctx)?;
        Ok(ended)
    }
    /// Visit the next actionable object in the block cursor, which moves to
    /// the object's unit, or leave through normal focus traversal.
    #[command(enabled = "rendered_action_status")]
    pub fn next_object(&mut self, ctx: &mut dyn Context, delta: i32) -> Result<()> {
        if self.active != ViewType::Rendered || self.slot.is_open() {
            return Ok(());
        }
        if let Some(nodes) = &self.nodes {
            ctx.with_widget_mut(nodes.rendered, |surface: &mut RenderedSurface, ctx| {
                surface.object_next(ctx, delta, true)
            })?;
        }
        Ok(())
    }
    /// Resume tail following explicitly.
    #[command(enabled = "follow_status")]
    pub fn follow(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if self.inspector.is_some() || self.slot.is_open() {
            return Ok(());
        }
        self.shared.borrow_mut().follow = Follow::Following;
        self.reveal_tail(ctx)?;
        self.update_chrome(ctx)
    }
    /// Current follow policy.
    #[command]
    pub fn follow_state(&self) -> Follow {
        self.shared.borrow().follow
    }
    /// Accepted source revision, including a Finish transition.
    #[command]
    pub fn accepted_revision(&self) -> u64 {
        self.store.snapshot().revision
    }
    /// Revision painted by the active representation.
    #[command]
    pub fn displayed_revision(&self) -> u64 {
        self.displayed.as_ref().map_or(0, |s| s.revision)
    }
    /// Current document epoch.
    #[command]
    pub fn epoch(&self) -> u64 {
        self.store.snapshot().epoch
    }
    /// Whether the active view has caught up with accepted input and requested
    /// geometry.
    #[command]
    pub fn ready(&self) -> bool {
        self.displayed
            .as_ref()
            .is_some_and(|s| s.epoch == self.epoch() && s.revision == self.accepted_revision())
            && !self.submission.is_due()
            && !self.lane.as_ref().is_some_and(|lane| lane.is_pending())
            && self.switching.is_none()
            && self.failure.is_none()
    }
    /// The actual scrolling surface, when it is mounted.
    pub fn navigation_node(&self) -> Option<NodeId> {
        self.nodes.as_ref().and_then(|n| {
            if self.active == ViewType::Source {
                n.source
            } else {
                Some(n.rendered)
            }
        })
    }
    /// The source view that takes the keys and events which reach the reader
    /// itself: while it shows a document as source, and holds the focus.
    fn forwarding_source(&self, ctx: &dyn ViewContext) -> Option<NodeId> {
        (self.displayed.is_some() && self.active == ViewType::Source && ctx.is_focused())
            .then(|| self.navigation_node())
            .flatten()
    }
    /// The view of the scrolling surface, when it is mounted.
    fn active_view(&self, ctx: &dyn ViewContext) -> Option<View> {
        self.navigation_node().and_then(|node| ctx.view_of(node))
    }
    /// Current vertical viewport offset in terminal rows.
    pub fn view_offset(&self, ctx: &dyn ViewContext) -> u32 {
        self.active_view(ctx).map_or(0, |view| view.scroll.y)
    }
    /// Scroll the active view while preserving object cursor and follow
    /// policy. The block cursor stays on a unit in view.
    pub fn scroll_view(&mut self, ctx: &mut dyn Context, op: ScrollOp) -> Result<()> {
        let Some(node) = self.navigation_node() else {
            return Ok(());
        };
        let before = ctx.view_of(node).map(|v| v.scroll);
        ctx.scroll_node(node, op)?;
        self.sync_cursor(ctx)?;
        if let Some(view) = ctx.view_of(node)
            && before != Some(view.scroll)
        {
            self.view_moved(&view);
        }
        self.update_chrome(ctx)
    }
    /// Whether the reader or its active view holds the focus.
    fn holds_focus(&self, ctx: &dyn ViewContext) -> bool {
        ctx.is_focused()
            || self
                .navigation_node()
                .is_some_and(|node| ctx.is_on_focus_path(node))
    }
    /// Record that the reader moved the view. The move is navigation, it
    /// cancels a search reveal that still waits, and it pauses follow when
    /// the view leaves the tail.
    fn view_moved(&self, view: &View) {
        let mut state = self.shared.borrow_mut();
        state.navigation += 1;
        state.search_reveal = false;
        if view.scroll.y.saturating_add(view.content.h) < view.canvas.h {
            state.follow = Follow::Paused;
        }
    }
    /// Keep the block cursor on a unit in view after the rendered view
    /// moved.
    fn sync_cursor(&self, ctx: &mut dyn Context) -> Result<()> {
        if self.active == ViewType::Rendered
            && let Some(nodes) = &self.nodes
        {
            ctx.with_widget_mut(nodes.rendered, |surface: &mut RenderedSurface, ctx| {
                surface.sync_cursor(ctx)
            })?;
        }
        Ok(())
    }
    /// Capture the current logical viewport anchor.
    pub fn position(&self, ctx: &dyn ViewContext) -> Result<ReaderPosition> {
        if self.displayed.is_none() {
            return Ok(ReaderPosition {
                epoch: self.epoch(),
                view: self.active,
                source_byte: 0,
                reading: None,
                viewport_row: 0,
                horizontal: 0,
            });
        }
        let scroll = self
            .active_view(ctx)
            .map_or(Point { x: 0, y: 0 }, |view| view.scroll);
        let source_byte = if self.active == ViewType::Source {
            if let Some(node) = self.navigation_node() {
                ctx.with_widget(node, |source: &MarkdownSource| {
                    Ok(source.source_anchor_at(scroll).byte)
                })?
            } else {
                0
            }
        } else {
            self.shared
                .borrow()
                .presentation
                .as_ref()
                .and_then(|p| p.source_at_row(scroll.y))
                .unwrap_or(0)
        };
        let reading = if self.active == ViewType::Rendered {
            if let Some(node) = self.navigation_node() {
                ctx.with_widget(node, |surface: &RenderedSurface| {
                    Ok(surface.viewport_anchor(scroll))
                })?
            } else {
                None
            }
        } else {
            None
        };
        // The reading anchor's own byte, so the byte and the viewport row
        // describe one row, and a position restores exactly without its
        // reading identity, as it must after a reload.
        let source_byte = reading
            .and_then(|(position, _)| {
                self.shared
                    .borrow()
                    .presentation
                    .as_ref()?
                    .source_at_reading(position)
            })
            .unwrap_or(source_byte);
        Ok(ReaderPosition {
            epoch: self.epoch(),
            view: self.active,
            source_byte,
            reading: reading.map(|(p, _)| p),
            viewport_row: reading.map_or(0, |(_, row)| row),
            horizontal: scroll.x,
        })
    }
    /// Restore a same-epoch logical source location in the active view.
    pub fn restore_position(
        &mut self,
        ctx: &mut dyn Context,
        position: ReaderPosition,
    ) -> Result<()> {
        if position.epoch != self.epoch() {
            return Err(invalid("Reading position belongs to a replaced document"));
        }
        self.shared.borrow_mut().search_reveal = false;
        self.restore(ctx, position)
    }
    /// Restore a logical anchor through the target surface's prepared geometry.
    fn restore(&mut self, ctx: &mut dyn Context, position: ReaderPosition) -> Result<()> {
        if let Some(node) = self.navigation_node() {
            if self.active == ViewType::Source {
                let anchor = SourceAnchor {
                    epoch: self.epoch(),
                    byte: position.source_byte,
                };
                let point = ctx.with_widget(node, |source: &MarkdownSource| {
                    source.point_for_anchor(anchor).map_err(invalid)
                })?;
                let width = self
                    .nodes
                    .as_ref()
                    .and_then(|nodes| ctx.view_of(nodes.body))
                    .map_or(1, |view| view.content.w.max(1));
                ctx.with_widget_mut(node, |_: &mut MarkdownSource, ctx| {
                    ctx.reveal_area(
                        Rect::new(position.horizontal, point.y, width, 1),
                        RevealAlign::Top(position.viewport_row),
                    );
                    Ok(())
                })?;
            } else {
                ctx.with_widget_mut(node, |surface: &mut RenderedSurface, ctx| {
                    if let Some(reading) = position.reading
                        && surface.restore_viewport_anchor(ctx, reading, position.viewport_row)?
                    {
                        return Ok(());
                    }
                    surface.reveal_source(ctx, position.source_byte, position.viewport_row)
                })?;
            }
        }
        self.restoring = true;
        Ok(())
    }
    /// Retain a literal or fh-compatible smart-case regex query.
    ///
    /// Once the Rendered matches publish, the first match at or below the
    /// top of the view becomes current and the reader reveals it, as a text
    /// view does. Reader navigation before then, a followed tail, or
    /// [`Self::keep_search_position`] leaves the reader where it is. Then no
    /// match is current until the next step, except the one that a kept
    /// position names.
    pub fn set_search(&mut self, ctx: &mut dyn Context, query: String, regex: bool) -> Result<()> {
        if query.len() > self.options.query_limit {
            return Err(invalid("Search query exceeds the configured limit"));
        }
        self.query = SearchQuery {
            text: query,
            mode: if regex {
                SearchMode::Regex
            } else {
                SearchMode::Literal
            },
            case: if regex {
                SearchCase::Smart
            } else {
                SearchCase::Sensitive
            },
        };
        self.matches.requery();
        self.query_generation += 1;
        self.shared.borrow_mut().search_reveal = !self.query.text.is_empty();
        self.clear_search_overlay();
        if let Some(node) = self.nodes.as_ref().and_then(|nodes| nodes.source) {
            ctx.with_widget_mut(node, |source: &mut MarkdownSource, ctx| {
                source.clear_search(ctx);
                Ok(())
            })?;
        }
        self.submission.invalidate();
        self.schedule(ctx, true)
    }
    /// Edit the built-in search field using literal matching.
    #[command]
    pub fn search_changed(&mut self, ctx: &mut dyn Context, query: String) -> Result<()> {
        self.set_search(ctx, query, false)
    }
    /// Show the built-in search field, retaining the current query.
    #[command]
    pub fn start_search(&mut self, ctx: &mut dyn Context) -> Result<()> {
        // The block editor has a search of its own.
        if self.slot.is_open() {
            return Ok(());
        }
        self.shared.borrow_mut().follow = Follow::Paused;
        if let Some(nodes) = &self.nodes {
            let query = self.query.text.clone();
            ctx.with_widget_mut(nodes.search, |bar: &mut SearchBar, ctx| {
                bar.open(ctx, &query)
            })?;
        }
        Ok(())
    }
    /// Finish typing while retaining the query and its highlights.
    #[command]
    pub fn submit_search(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if let Some(node) = self.navigation_node() {
            ctx.set_focus(node)?;
        }
        Ok(())
    }
    /// Drop the query and close the built-in field.
    #[command]
    pub fn clear_search(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.set_search(ctx, String::new(), false)?;
        if let Some(nodes) = &self.nodes {
            ctx.with_widget_mut(nodes.search, |bar: &mut SearchBar, ctx| bar.close(ctx))?;
        }
        Ok(())
    }
    /// Count of retained matches in the active projection.
    #[command]
    pub fn search_matches(&self) -> usize {
        self.matches.count(self.active)
    }
    /// One-based current match, or zero while there is none.
    #[command]
    pub fn search_position(&self) -> usize {
        self.matches.current().map_or(0, |i| i + 1)
    }
    /// Return where the current Rendered match lies, for
    /// [`Self::keep_search_position`]. Source keeps no place, so a reload
    /// leaves no Source match current.
    pub fn search_place(&self) -> Option<MatchPlace> {
        if self.active != ViewType::Rendered {
            return None;
        }
        let index = self.matches.current()?;
        let state = self.shared.borrow();
        let bytes = match_bytes(&state);
        let source_byte = *bytes.get(index)?;
        let rank = bytes[..index]
            .iter()
            .rev()
            .take_while(|&&byte| byte == source_byte)
            .count();
        Some(MatchPlace { source_byte, rank })
    }
    /// Cancel the reveal that the held query's next matches would make, as
    /// when a host reloads the document and restores its own position. Call
    /// it after [`Self::set_search`], which drops a kept place.
    ///
    /// The match at `place`, which [`Self::search_place`] gave before the
    /// reload, is the match of that rank among those at its byte, or else
    /// the first after it, or the first match when none follows:
    ///
    /// - While the Rendered matches wait, the next matches make the match at
    ///   `place` current, or none with no `place`.
    /// - With Rendered matches published, the match at `place` becomes current
    ///   at once, or none with no `place`.
    /// - Source keeps no place, and a failed query has no matches, so the call
    ///   leaves their current match as it is.
    pub fn keep_search_position(&mut self, place: Option<MatchPlace>) {
        self.shared.borrow_mut().search_reveal = false;
        match self.matches.keep(place) {
            Some(place) => self.restore_kept_match(place),
            None if self.matches.rendered().is_some() => self.show_current(),
            None => {}
        }
    }
    /// Whether a query waits for its first matches in the active view.
    #[command]
    pub fn search_pending(&self) -> bool {
        !self.query.text.is_empty() && self.matches.waits(self.active)
    }
    /// The current query error without changing the retained query.
    pub fn search_error(&self) -> Option<&str> {
        self.matches.error()
    }
    /// Visit a retained match in the active representation.
    #[command(enabled = "search_step_status")]
    pub fn search_next(&mut self, ctx: &mut dyn Context, delta: i32) -> Result<()> {
        if self.slot.is_open() {
            return Ok(());
        }
        let Some(next) = view_search::step(self.matches.current(), self.search_matches(), delta)
        else {
            return Ok(());
        };
        self.shared.borrow_mut().search_reveal = false;
        {
            let mut state = self.shared.borrow_mut();
            state.follow = Follow::Paused;
            state.navigation += 1;
        }
        if self.active == ViewType::Source {
            self.matches.set_current(Some(next));
            if let Some(node) = self.navigation_node() {
                ctx.with_widget_mut(node, |source: &mut MarkdownSource, ctx| {
                    source.activate_match(ctx, next);
                    Ok(())
                })?;
            }
        } else {
            self.reveal_rendered_match(ctx, next)?;
        }
        self.update_chrome(ctx)
    }
    /// Open the selected link, code, table, or source inspector: the object
    /// cursor's object. In the block cursor without one, take the marked
    /// unit's own card, such as its code or table, or else the first object
    /// in the unit. In Scroll, take the first object of the document, unless
    /// a search is current.
    #[command(enabled = "rendered_action_status")]
    pub fn activate(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if self.active != ViewType::Rendered || self.slot.is_open() {
            return Ok(());
        }
        let p = self.shared.borrow().presentation.clone();
        let Some(p) = p else { return Ok(()) };
        let active = self.shared.borrow().object();
        let marked = self.shared.borrow_mut().marked_unit();
        let id = active.or_else(|| match &marked {
            Some((unit, _)) => unit_object(&p.document, unit),
            None if self.matches.current().is_some() => None,
            None => p.document.objects.first().map(|o| o.id),
        });
        let Some(object) = id
            .and_then(|id| p.document.objects.iter().find(|o| o.id == id))
            .cloned()
        else {
            return Ok(());
        };
        let block = p
            .document
            .blocks
            .iter()
            .find(|b| b.unit_id == object.unit_id);
        let mut inspected = None;
        let content = match &object.kind {
            ObjectKind::Code => {
                let Some(BlockKind::Code(code)) = block.map(|b| &b.kind) else {
                    return Ok(());
                };
                InspectorContent::Code {
                    info: code.info.clone(),
                    text: code.payload.clone(),
                }
            }
            ObjectKind::Table => {
                let Some(table) = p
                    .prepared_table(object.unit_id)
                    .and_then(|table| full_table(&table))
                else {
                    return Ok(());
                };
                InspectorContent::Table { table }
            }
            // The fallback for a document past a bound covers the whole
            // source, which the source inspector shows exactly.
            ObjectKind::Source if object.source == (0..p.document.source.len()) => {
                InspectorContent::Source {
                    snapshot: p.document.source.clone(),
                }
            }
            // A source card, such as an HTML block, shows its own bytes.
            ObjectKind::Source => {
                let Some(text) = p.document.source.slice(object.source.clone()) else {
                    return Ok(());
                };
                InspectorContent::Code {
                    info: String::new(),
                    text: Arc::from(text),
                }
            }
            ObjectKind::Footnote { label } => {
                let byte = p.document.blocks.iter().find_map(|b| {
                    if let BlockKind::Footnote { label: other } = &b.kind {
                        (other == label).then_some(b.source.start)
                    } else {
                        None
                    }
                });
                if let Some(byte) = byte {
                    self.jump_source(ctx, byte)?;
                }
                return Ok(());
            }
            ObjectKind::Link(link) => {
                let resolved = link.resolve(self.base_url().as_ref());
                if let ResolvedLink::Fragment(anchor) = &resolved {
                    if let Some(byte) = self.anchor_byte(anchor) {
                        self.jump_source(ctx, byte)?;
                    }
                    return Ok(());
                }
                if self.options.follow_links
                    && self.follow_link(&resolved, p.document.source.revision, Some(object.id))?
                {
                    return self.update_chrome(ctx);
                }
                let (shown, allow_open) = match &resolved {
                    ResolvedLink::External(url) => (Some(url.to_string()), self.options.browser),
                    ResolvedLink::Local(local) => {
                        (Some(local_display(local)), self.options.local_links)
                    }
                    ResolvedLink::Unavailable(reason) => {
                        self.refuse_action(ctx, reason)?;
                        (None, false)
                    }
                    ResolvedLink::Fragment(_) => unreachable!("fragments jump above"),
                };
                let content = InspectorContent::Link {
                    label: link.label.clone(),
                    original: link.destination.clone(),
                    resolved: shown,
                    allow_open,
                };
                inspected = Some(resolved);
                content
            }
        };
        self.open_inspector(
            ctx,
            content,
            Some(object.id),
            p.document.source.revision,
            inspected,
        )?;
        self.sync_inspector_marks(ctx)?;
        if let Some(found) = self.current_match()
            && let Some(open) = &self.inspector
        {
            match found.address {
                SearchAddress::CodeLine { unit_id, line } if unit_id == object.unit_id => {
                    open.handle.reveal_line(ctx, line + 1)?
                }
                SearchAddress::SourceCardLine { unit_id, .. } if unit_id == object.unit_id => {
                    if let Some(range) = &found.source_range {
                        open.handle.reveal_source_byte(ctx, range.start)?;
                    }
                }
                SearchAddress::TableCell {
                    unit_id,
                    row_key: Some(row),
                    column_key,
                } if unit_id == object.unit_id => open.handle.reveal_cell(
                    ctx,
                    &CellKey {
                        row: row.to_string().into(),
                        column: column_key.to_string().into(),
                    },
                )?,
                _ => {}
            }
        }
        Ok(())
    }
    /// Inspect a pinned snapshot of the displayed source.
    #[command]
    pub fn inspect_source(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if self.inspector.is_some() || self.slot.is_open() {
            return Ok(());
        }
        let Some(snapshot) = self.displayed.clone() else {
            return Ok(());
        };
        let revision = snapshot.revision;
        self.open_inspector(
            ctx,
            InspectorContent::Source { snapshot },
            None,
            revision,
            None,
        )
    }
    /// Lazily mount one pinned modal and pause following on explicit
    /// inspection.
    fn open_inspector(
        &mut self,
        ctx: &mut dyn Context,
        content: InspectorContent,
        object: Option<u64>,
        revision: u64,
        link: Option<ResolvedLink>,
    ) -> Result<()> {
        if self.inspector.is_some() {
            return Err(invalid("Close the current inspector first"));
        }
        self.shared.borrow_mut().follow = Follow::Paused;
        // The inspector lies over the whole reader, its status row included.
        let layers = self
            .nodes
            .as_ref()
            .map(|nodes| nodes.layers)
            .ok_or_else(|| invalid("The reader is not mounted"))?;
        let handle = Inspector::open_configured(
            ctx,
            layers,
            self.options.executor.clone(),
            content,
            InspectorOptions {
                allow_copy: self.options.clipboard,
                copy_limit: self.options.copy_limit,
                syntax_limit: self.options.syntax_limit,
                row_numbers: self.options.line_numbers != LineNumbers::None,
                centered: self.options.centered,
            },
        )?;
        self.inspector = Some(OpenInspector {
            handle,
            object,
            epoch: self.epoch(),
            revision,
            link,
        });
        self.update_chrome(ctx)
    }
    /// Close the active inspector and restore the document's focus.
    #[command]
    pub fn dismiss_inspector(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if let Some(open) = self.inspector.take() {
            let mut failure = None;
            for event in open.handle.take_closing_events(ctx)? {
                if let Err(error) = self.apply_inspector_event(ctx, event, &open) {
                    failure = Some(error.to_string());
                }
            }
            open.handle.close(ctx)?;
            if let Some(failure) = failure {
                self.fail_action(ctx, &failure)?;
            }
        }
        self.update_chrome(ctx)
    }
    /// Admit explicit inspector effects on the document's ordered action lane.
    fn apply_inspector_event(
        &mut self,
        ctx: &mut dyn Context,
        event: InspectorEvent,
        open: &OpenInspector,
    ) -> Result<()> {
        let revision = open.revision;
        if open.epoch != self.epoch() {
            return Ok(());
        }
        match event {
            InspectorEvent::Close => self.dismiss_inspector(ctx)?,
            InspectorEvent::CopyText(text) => {
                self.queue_copy(ctx, CopyInput::Text(text.into()), None, revision)?;
            }
            InspectorEvent::CopySource { text, range } => {
                self.queue_copy(ctx, CopyInput::Source { text, range }, None, revision)?;
            }
            InspectorEvent::Open => {
                if let Some(link) = &open.link {
                    self.follow_link(link, revision, None)?;
                }
            }
        }
        Ok(())
    }
    /// Where the selected link leads, so it can be checked before it is
    /// followed.
    fn selected_destination(&self) -> Option<String> {
        let shared = self.shared.borrow();
        let id = shared.object()?;
        let p = shared.presentation.as_ref()?;
        let ObjectKind::Link(link) = &p.document.objects.iter().find(|o| o.id == id)?.kind else {
            return None;
        };
        Some(match link.resolve(self.base_url().as_ref()) {
            ResolvedLink::Fragment(anchor) => format!("#{anchor}"),
            ResolvedLink::External(url) => url.to_string(),
            ResolvedLink::Local(local) => local_display(&local),
            ResolvedLink::Unavailable(reason) => reason,
        })
    }
    /// Ask the host to follow a link it can service: a URL through its
    /// browser, a document of its own through its local links. Returns
    /// whether a request went out.
    fn follow_link(
        &mut self,
        link: &ResolvedLink,
        revision: u64,
        object: Option<u64>,
    ) -> Result<bool> {
        let (action, status) = match link {
            ResolvedLink::External(url) if self.options.browser => {
                (HostAction::OpenUrl(url.to_string()), "Opening")
            }
            ResolvedLink::Local(local) if self.options.local_links => {
                (HostAction::OpenLocal(local.clone()), "Following")
            }
            _ => return Ok(false),
        };
        let reserved = self
            .requests
            .reserve(self.epoch(), revision, object, self.options.action_limit)
            .ok_or_else(|| invalid("The host request queue is full"))?;
        self.requests.publish(reserved.id, action);
        self.action_status = ActionStatus::Busy(status);
        self.wake_publication_host()?;
        Ok(true)
    }
    /// Reveal what a link's `#` anchor names: a block by its `^id`, or a
    /// heading by its fragment slug or by its text without regard to case.
    /// Returns whether one matched.
    ///
    /// The host navigates here, so it keeps its own history: the reveal
    /// records no jump and leaves no return position.
    pub fn reveal_anchor(&mut self, ctx: &mut dyn Context, anchor: &str) -> Result<bool> {
        let Some(byte) = self.anchor_byte(anchor) else {
            return Ok(false);
        };
        self.go_to_source(ctx, byte)?;
        Ok(true)
    }
    /// Return where the shown document's section for `anchor` starts.
    fn anchor_byte(&self, anchor: &str) -> Option<usize> {
        let p = self.shared.borrow().presentation.clone()?;
        canopy_xmark::section(&p.document.source.text(), anchor).map(|section| section.start)
    }
    /// Save one return location and navigate to an accepted source byte.
    fn jump_source(&mut self, ctx: &mut dyn Context, byte: usize) -> Result<()> {
        let before = self.position(ctx)?;
        if self.jumps.len() == JUMP_LIMIT {
            self.jumps.pop_front();
        }
        self.jumps.push_back(before);
        self.return_position = Some(before);
        self.go_to_source(ctx, byte)
    }
    /// Navigate to an accepted source byte.
    fn go_to_source(&mut self, ctx: &mut dyn Context, byte: usize) -> Result<()> {
        self.shared.borrow_mut().follow = Follow::Paused;
        self.shared.borrow_mut().navigation += 1;
        self.shared.borrow_mut().search_reveal = false;
        self.restore(
            ctx,
            ReaderPosition {
                epoch: self.epoch(),
                view: self.active,
                source_byte: byte,
                reading: None,
                viewport_row: 0,
                horizontal: 0,
            },
        )
    }
    /// Drain requests for what the displayed document needs from the host:
    /// each image block's image, each embed's note, and whether each local
    /// link names anything, each once per document. Remote images are never
    /// fetched; they keep their alt text. Without the `resources` option,
    /// nothing is asked.
    pub fn take_resource_requests(&mut self) -> Vec<ResourceRequest> {
        let mut requests = Vec::new();
        if !self.options.resources {
            return requests;
        }
        let Some(p) = self.shared.borrow().presentation.clone() else {
            return requests;
        };
        if p.document.source.epoch != self.epoch() {
            return requests;
        }
        let base = self.base_url();
        for (kind, link) in resource_wants(&p.document) {
            let key = (kind, link.destination.clone());
            if self.resource_states.contains_key(&key) {
                continue;
            }
            if self.resource_requests.len() >= RESOURCE_LIMIT {
                break;
            }
            let ResolvedLink::Local(target) = link.resolve(base.as_ref()) else {
                self.resource_states.insert(key, ResourceState::Skipped);
                continue;
            };
            // Past the bound, a resource keeps its text, as a remote one does.
            if self.resource_asked >= RESOURCE_TOTAL {
                self.resource_states.insert(key, ResourceState::Skipped);
                continue;
            }
            self.resource_asked += 1;
            self.resource_id += 1;
            self.resource_states
                .insert(key.clone(), ResourceState::Requested { again: false });
            self.resource_requests
                .insert(self.resource_id, (key, target.clone()));
            requests.push(ResourceRequest {
                id: self.resource_id,
                epoch: self.epoch(),
                target,
                destination: link.destination.clone(),
                kind,
            });
        }
        requests
    }
    /// Whether the displayed document still waits for a resource: an image,
    /// an embed, or a link check, not yet asked for, or asked for and
    /// unanswered.
    #[command]
    pub fn resources_pending(&self) -> bool {
        if !self.options.resources {
            return false;
        }
        let shared = self.shared.borrow();
        let Some(p) = shared.presentation.as_ref() else {
            return false;
        };
        resource_wants(&p.document).any(|(kind, link)| {
            matches!(
                self.resource_states.get(&(kind, link.destination.clone())),
                None | Some(ResourceState::Requested { .. })
            )
        })
    }
    /// Take the host's answer to a resource request. An answer for another
    /// document, or for an unknown request, changes nothing. An image lays
    /// out again at its own aspect, an embed shows the section its anchor
    /// names, a link that names nothing shows faint, and a failure shows its
    /// reason.
    pub fn supply_resource(
        &mut self,
        ctx: &mut dyn Context,
        id: u64,
        resource: Resource,
    ) -> Result<()> {
        let Some(((kind, destination), target)) = self.resource_requests.remove(&id) else {
            return Ok(());
        };
        let key = (kind, destination.clone());
        if self.resource_states.get(&key) == Some(&ResourceState::Requested { again: true }) {
            // A recheck came while this answer was on its way, so the
            // answer shows and the reader asks again.
            self.resource_states.remove(&key);
            self.resource_asked = self.resource_asked.saturating_sub(1);
        } else {
            self.resource_states.insert(key, ResourceState::Answered);
        }
        if kind == ResourceKind::Link {
            // A link lays out again only when whether it names anything
            // changed, as a recheck can find.
            let missing = matches!(resource, Resource::Missing);
            if missing == self.supplied.missing_links.contains(&destination) {
                return Ok(());
            }
            let supplied = Arc::make_mut(&mut self.supplied);
            if missing {
                supplied.missing_links.insert(destination);
            } else {
                supplied.missing_links.remove(&destination);
            }
            self.generation += 1;
            return self.schedule(ctx, true);
        }
        let supplied = Arc::make_mut(&mut self.supplied);
        let embed = match resource {
            Resource::Image(image) => {
                let info = EmbedInfo::Size {
                    width: image.width(),
                    height: image.height(),
                };
                self.shared
                    .borrow_mut()
                    .overlays
                    .images
                    .insert(destination.clone(), image);
                info
            }
            Resource::Text(text) => {
                EmbedInfo::Text(embedded_section(&text, target.fragment.as_deref()).into())
            }
            Resource::Missing => EmbedInfo::Failed("not found".into()),
            Resource::Found => EmbedInfo::Failed("nothing to show".into()),
            Resource::Failed(reason) => EmbedInfo::Failed(reason),
        };
        supplied.embeds.insert(destination, embed);
        self.generation += 1;
        self.schedule(ctx, true)
    }
    /// Ask the host again for the displayed document's resources of `kinds`,
    /// as when the files they name may have appeared, gone, or changed. The
    /// next [`Self::take_resource_requests`] asks for them; what the reader
    /// shows stays until their new answers arrive.
    pub fn recheck_resources(&mut self, kinds: &[ResourceKind]) {
        let mut forgotten = 0;
        self.resource_states.retain(|(kind, _), state| {
            if !kinds.contains(kind) || !state.recheck() {
                return true;
            }
            forgotten += 1;
            false
        });
        // What is asked again counts toward the document's bound again.
        self.resource_asked = self.resource_asked.saturating_sub(forgotten);
    }
    /// Ask the host again for the displayed document's resources of `kind`
    /// at `destinations`, as [`Self::recheck_resources`] does for every
    /// resource of a kind. A destination names a resource as its
    /// [`ResourceRequest::destination`] did. A destination the document does
    /// not request is ignored.
    pub fn recheck_destinations<S: AsRef<str>>(
        &mut self,
        kind: ResourceKind,
        destinations: impl IntoIterator<Item = S>,
    ) {
        let mut forgotten = 0;
        for destination in destinations {
            let key = (kind, destination.as_ref().to_owned());
            if self
                .resource_states
                .get_mut(&key)
                .is_some_and(ResourceState::recheck)
            {
                self.resource_states.remove(&key);
                forgotten += 1;
            }
        }
        // What is asked again counts toward the document's bound again.
        self.resource_asked = self.resource_asked.saturating_sub(forgotten);
    }
    /// Whether a local link to `destination` shows faint, because the host
    /// found nothing it names.
    #[must_use]
    pub fn link_missing(&self, destination: &str) -> bool {
        self.supplied.missing_links.contains(destination)
    }
    /// Drain the positions the reader left by its own jumps (fragments,
    /// block and heading anchors, and footnotes), oldest first.
    /// The reader keeps at most a few; a host with a history drains them
    /// each turn.
    pub fn take_jumps(&mut self) -> Vec<ReaderPosition> {
        self.jumps.drain(..).collect()
    }
    /// Return once from a fragment or footnote jump.
    #[command]
    pub fn return_from_jump(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if self.slot.is_open() {
            return Ok(());
        }
        if let Some(position) = self.return_position.take() {
            self.restore(ctx, position)?;
        }
        Ok(())
    }
    /// Copy the reader's own item: the text selection, else the active
    /// object's default payload, else the marked unit's exact source.
    fn copy(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if self.displayed.is_none() || self.slot.is_open() {
            return Ok(());
        }
        if self.active == ViewType::Source {
            let Some(node) = self.navigation_node() else {
                return Ok(());
            };
            let (text, range) = ctx.with_widget(node, |source: &MarkdownSource| {
                Ok((source.source_text(), source.selection_range()))
            })?;
            return self.queue_copy(
                ctx,
                CopyInput::Source { text, range },
                None,
                self.displayed_revision(),
            );
        }
        let Some(p) = self.shared.borrow().presentation.clone() else {
            return Ok(());
        };
        let selection = self.shared.borrow().selection().cloned();
        if let Some(selection) = selection {
            return self.queue_copy(
                ctx,
                CopyInput::Reading {
                    document: p.document.clone(),
                    selection: Some(selection),
                },
                None,
                p.document.source.revision,
            );
        }
        let selected = self.shared.borrow().object();
        if let Some(object) = selected.and_then(|id| p.document.objects.iter().find(|o| o.id == id))
        {
            return self.queue_copy(
                ctx,
                CopyInput::Object {
                    document: p.document.clone(),
                    object_id: object.id,
                },
                Some(object.id),
                p.document.source.revision,
            );
        }
        // The block cursor's unit copies as its exact source.
        let marked = self.shared.borrow_mut().marked_unit();
        if let Some((unit, _)) = marked {
            return self.queue_copy(
                ctx,
                CopyInput::Source {
                    text: p.document.source.text(),
                    range: unit.range,
                },
                None,
                p.document.source.revision,
            );
        }
        Ok(())
    }
    /// Return whether the reader has an item to copy: a text selection, the
    /// object cursor's object, the unit the block cursor marks, or what an
    /// open inspector selects.
    pub fn has_item(&self, ctx: &dyn ViewContext) -> Result<bool> {
        if !self.options.clipboard || self.displayed.is_none() {
            return Ok(false);
        }
        if let Some(open) = &self.inspector {
            return open.handle.can_copy(ctx);
        }
        if self.active == ViewType::Source {
            return match self.navigation_node() {
                Some(node) => ctx.with_widget(node, |source: &MarkdownSource| {
                    Ok(!source.selection_range().is_empty())
                }),
                None => Ok(false),
            };
        }
        // A search match can mark an object while scrolling, but only
        // Interact selects one, or the unit its block cursor marks.
        let mut shared = self.shared.borrow_mut();
        Ok(shared.presentation.is_some()
            && match shared.interaction() {
                Interaction::Scroll { .. } => false,
                Interaction::Block {
                    focus: Focus::Object(_) | Focus::Selecting { .. },
                } => true,
                Interaction::Block { focus: Focus::Unit } => shared.marked_unit().is_some(),
            })
    }
    /// Copy the item [`Self::has_item`] finds. With none, copy nothing.
    #[command(enabled = "item_status")]
    pub fn copy_item(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if !self.has_item(ctx)? {
            return Ok(());
        }
        match &self.inspector {
            Some(open) => open.handle.copy_selection(ctx),
            None => self.copy(ctx),
        }
    }
    /// Copy the exact displayed source, including its final newline.
    #[command(enabled = "copy_status")]
    pub fn copy_source(&mut self, ctx: &mut dyn Context) -> Result<()> {
        let Some(snapshot) = self.displayed.clone() else {
            return Ok(());
        };
        let text = snapshot.text();
        let len = text.len();
        self.queue_copy(
            ctx,
            CopyInput::Source {
                text,
                range: 0..len,
            },
            None,
            snapshot.revision,
        )
    }
    /// Admit `copy_item` while [`Self::has_item`] finds an item.
    fn item_status(&self, ctx: &dyn ViewContext) -> Result<CommandStatus> {
        Ok(if self.has_item(ctx)? {
            CommandStatus::Enabled
        } else {
            CommandStatus::Disabled("Nothing is selected".into())
        })
    }
    /// Admit copying only with a host service and a displayed source revision.
    fn copy_status(&self, _: &dyn ViewContext) -> Result<CommandStatus> {
        Ok(if !self.options.clipboard {
            CommandStatus::Disabled("The host has no clipboard service".into())
        } else if self.displayed.is_none() {
            CommandStatus::Disabled("No document revision has been displayed".into())
        } else {
            CommandStatus::Enabled
        })
    }
    /// Admit `interact` in the rendered view, outside the block cursor.
    fn interact_status(&self, _: &dyn ViewContext) -> Result<CommandStatus> {
        Ok(if self.active == ViewType::Source {
            CommandStatus::Disabled("The block cursor belongs to Rendered".into())
        } else if self.shared.borrow().mode() == Mode::Interact {
            CommandStatus::Disabled("The block cursor is on".into())
        } else {
            CommandStatus::Enabled
        })
    }
    /// Admit the commands that change blocks when the options hold a block
    /// editor. Without one they do nothing.
    fn block_status(&self, _: &dyn ViewContext) -> Result<CommandStatus> {
        Ok(if self.options.block_editor.is_some() {
            CommandStatus::Enabled
        } else {
            CommandStatus::Disabled("Blocks need a block editor".into())
        })
    }
    /// Admit `follow` while the reader can follow and does not.
    fn follow_status(&self, _: &dyn ViewContext) -> Result<CommandStatus> {
        Ok(if self.inspector.is_some() || self.slot.is_open() {
            CommandStatus::Disabled("Following waits for the inspector or block editor".into())
        } else if self.shared.borrow().follow == Follow::Following {
            CommandStatus::Disabled("The reader follows its tail".into())
        } else {
            CommandStatus::Enabled
        })
    }
    /// Admit `search_next` while a search has matches to visit.
    fn search_step_status(&self, _: &dyn ViewContext) -> Result<CommandStatus> {
        Ok(if !self.slot.is_open() && self.search_matches() > 0 {
            CommandStatus::Enabled
        } else {
            CommandStatus::Disabled("No search matches".into())
        })
    }
    /// Expose active-surface admission for explicit Rendered commands.
    fn rendered_action_status(&self, _: &dyn ViewContext) -> Result<CommandStatus> {
        Ok(if self.rendered_actions_available() {
            CommandStatus::Enabled
        } else {
            CommandStatus::Disabled("Rendered actions require a prepared Rendered view".into())
        })
    }
    /// Admit Rendered actions only while prepared Rendered content is active.
    fn rendered_actions_available(&self) -> bool {
        self.active == ViewType::Rendered
            && self.displayed.is_some()
            && !self.slot.is_open()
            && self.shared.borrow().presentation.is_some()
    }
    /// Reserve a host action before submitting bounded immutable copy work.
    fn queue_copy(
        &mut self,
        ctx: &mut dyn Context,
        input: CopyInput,
        object: Option<u64>,
        revision: u64,
    ) -> Result<()> {
        if !self.options.clipboard {
            return Err(invalid("The host has no clipboard service"));
        }
        let lane = self
            .lane
            .as_ref()
            .ok_or_else(|| invalid("The reader is not mounted"))?;
        let context = self
            .requests
            .reserve(self.epoch(), revision, object, self.options.action_limit)
            .ok_or_else(|| invalid("The host request queue is full"))?;
        let result = lane.submit_copy(context.id, input, self.options.copy_limit);
        if let Err(error) = result {
            self.requests.cancel(context.id);
            return Err(invalid(error));
        }
        self.action_status = ActionStatus::Busy("Copying");
        self.update_chrome(ctx)
    }
    /// Drain complete immutable requests once. The host performs each action
    /// and replies.
    pub fn take_requests(&mut self, limit: usize) -> Vec<HostRequest> {
        self.requests.take(limit)
    }
    /// Complete one host effect; duplicate and replaced-document replies are
    /// ignored.
    pub fn complete_request(&mut self, ctx: &mut dyn Context, reply: HostReply) -> Result<()> {
        if let Some(context) = self.requests.complete(reply.id)
            && context.epoch == self.epoch()
        {
            match reply.outcome {
                HostOutcome::Success => self.action_status = ActionStatus::Done,
                HostOutcome::Rejected(reason) => self.refuse_action(ctx, &reason)?,
                HostOutcome::Failed(reason) => self.fail_action(ctx, &reason)?,
            }
        }
        self.update_chrome(ctx)
    }

    /// Record a failed action, and report it as an error notice.
    fn fail_action(&mut self, ctx: &mut dyn Context, reason: &str) -> Result<()> {
        self.action_status = ActionStatus::Failed(reason.into());
        ctx.notify(NoticePost::error(reason))
    }

    /// Record an action that something refused, and report it as a warning
    /// notice.
    fn refuse_action(&mut self, ctx: &mut dyn Context, reason: &str) -> Result<()> {
        self.action_status = ActionStatus::Rejected(reason.into());
        ctx.notify(NoticePost::warning(reason))
    }

    /// Latest truthful status of a requested host action.
    #[command]
    pub fn action_status(&self) -> String {
        self.action_status.to_string()
    }
    /// Whether an inspector is open over the reader.
    pub fn inspector_open(&self) -> bool {
        self.inspector.is_some()
    }
    /// Whether an open inspector has published all requested preparation.
    pub fn inspector_ready(&self, ctx: &dyn ViewContext) -> Result<bool> {
        self.inspector
            .as_ref()
            .map_or(Ok(false), |open| open.handle.ready(ctx))
    }
    /// Read bounded reader state without exposing the document payload.
    #[command]
    pub fn state(&self, ctx: &dyn ViewContext) -> Result<ArgValue> {
        queries::state(self, ctx)
    }
    /// Read a bounded page of rendered objects with its snapshot revision.
    #[command]
    pub fn object_window(&self, offset: usize, limit: usize) -> ArgValue {
        queries::objects(self, offset, limit)
    }
    /// Read a bounded page of matches in the active search projection.
    #[command]
    pub fn search_window(&self, offset: usize, limit: usize) -> ArgValue {
        queries::search(self, offset, limit)
    }
    /// Retry the accepted source after a worker failure.
    #[command]
    pub fn retry(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.failure = None;
        self.submission.invalidate();
        self.schedule(ctx, true)
    }

    /// The host base for relative links, ignoring an unparsable preference.
    fn base_url(&self) -> Option<url::Url> {
        self.options
            .base_url
            .as_deref()
            .and_then(|base| url::Url::parse(base).ok())
    }
    /// Capture Source layout and syntax preferences for worker preparation.
    fn source_options(&self) -> SourceOptions {
        SourceOptions {
            wrap: self.options.source_wrap,
            line_numbers: self.options.line_numbers,
            syntax_limit: self.options.syntax_limit,
            ..Default::default()
        }
    }
    /// Capture all preferences that influence Rendered layout geometry.
    fn geometry(&self) -> GeometryKey {
        GeometryKey {
            width: self.geometry_width,
            glyphs: self.options.glyphs,
            prose_width: self.options.prose_width,
            centered: self.options.centered,
            syntax_limit: self.options.syntax_limit,
            mosaic: self.mosaic,
            ..Default::default()
        }
    }
    /// Take the body's width and the terminal's glyphs, and owe a layout for
    /// them when either changed.
    ///
    /// A body without a width is that of a hidden reader. It keeps its layout,
    /// which still fits when the reader shows again at the same width.
    fn adopt_geometry(&mut self, ctx: &dyn ViewContext) {
        let width = self
            .nodes
            .as_ref()
            .and_then(|nodes| ctx.view_of(nodes.body))
            .map(|view| view.content.w)
            .filter(|width| *width > 0)
            .unwrap_or(self.geometry_width);
        let mosaic = tier_for(ctx.glyphs());
        if width != self.geometry_width || mosaic != self.mosaic {
            self.geometry_width = width;
            self.mosaic = mosaic;
            self.generation += 1;
            self.submission.resubmit();
        }
    }
    /// Mark replaceable work dirty and request immediate or coalesced owner
    /// polling.
    fn schedule(&mut self, ctx: &mut dyn Context, immediate: bool) -> Result<()> {
        self.submission
            .schedule(immediate, ctx.now() + self.options.coalesce);
        ctx.request_poll()
    }
    /// Admit the latest source, geometry, query, and published semantic bases.
    fn submit_work(&mut self, ctx: &dyn ViewContext) -> Result<()> {
        if self.geometry_width == 0 {
            return Ok(());
        }
        let source = self.store.snapshot();
        let target = self.requested_view_type();
        let geometry = self.geometry();
        let key = (
            source.epoch,
            source.revision,
            target,
            geometry,
            self.generation,
            self.query_generation,
        );
        if self.submission.dedupe(key) {
            return Ok(());
        }
        let previous = self.shared.borrow().presentation.clone();
        let search = Some(WorkSearch {
            query: self.query.clone(),
            generation: self.query_generation,
            limits: SearchLimits {
                max_query_bytes: self.options.query_limit,
                max_matches: self.options.search_limit,
                max_scan_bytes: self.options.source_limit,
            },
        });
        let previous_source = self
            .source_snapshot
            .as_ref()
            .filter(|old| old.epoch == source.epoch)
            .map(SourceSnapshot::text);
        let request = WorkRequest {
            previous_source,
            source,
            view: target,
            geometry,
            source_options: self.source_options(),
            previous,
            previous_document: self.last_document.clone(),
            limits: self.options.parse_limits,
            generation: self.generation,
            search,
            supplied: self.supplied.clone(),
        };
        let Some(lane) = &self.lane else {
            return Ok(());
        };
        match lane.submit(request) {
            Ok(()) => self.submission.sent(key),
            Err(error) => {
                self.failure = Some(error.to_string());
                self.submission
                    .refused(ctx.now() + self.options.coalesce.max(Duration::from_millis(1)));
            }
        }
        Ok(())
    }
    /// Validate a completion and reconcile current reader state before atomic
    /// publication.
    fn receive(&mut self, ctx: &mut dyn Context, result: WorkResult) -> Result<()> {
        let tags = &result.tags;
        if tags.epoch != self.epoch()
            || tags.view != self.requested_view_type()
            || tags.geometry != self.geometry()
            || tags.source_options != self.source_options()
            || tags.generation != self.generation
            || self
                .displayed
                .as_ref()
                .is_some_and(|shown| shown.epoch == tags.epoch && tags.revision < shown.revision)
            || self
                .switching
                .as_ref()
                .is_some_and(|s| tags.revision < s.minimum_revision)
        {
            self.submission.resubmit();
            return Ok(());
        }
        let prepared = match result.result {
            Ok(prepared) => prepared,
            Err(error) => {
                self.failure = Some(error.to_string());
                self.switching = None;
                self.submission.settle();
                // A commit whose text cannot be laid out ends its slot, and
                // block steps work on the shown layout again; the text and
                // the host's queued edits keep the edit.
                self.shared.borrow_mut().edit_failed();
                if self.slot.is_committed() {
                    slot::close(self, ctx)?;
                }
                self.wake_publication_host()?;
                return Ok(());
            }
        };
        let position = self.position(ctx)?;
        let was_focused = self.holds_focus(ctx);
        // A pending mark enters the block cursor as `set_mode` would.
        let may_enter = self.inspector.is_none();
        let Some(nodes) = &mut self.nodes else {
            return Ok(());
        };
        match prepared {
            PreparedView::Rendered(p) => {
                self.last_document = Some(p.document.clone());
                let clear = ctx
                    .with_widget_mut(nodes.rendered, |surface: &mut RenderedSurface, ctx| {
                        surface.publish(ctx, p.clone(), may_enter)
                    })?;
                if clear {
                    ctx.notify(NoticePost::info(
                        "Selection cleared because its displayed text changed",
                    ))?;
                }
                if let Some(open) = &self.inspector
                    && let Some(id) = open.object
                {
                    match p.document.objects.iter().find(|o| o.id == id) {
                        Some(object) if matches!(object.kind, ObjectKind::Table) => {
                            if let Some(table) = p
                                .prepared_table(object.unit_id)
                                .and_then(|table| full_table(&table))
                            {
                                open.handle.publish_table(ctx, table)?;
                            }
                        }
                        None => {
                            self.dismiss_inspector(ctx)?;
                            ctx.notify(NoticePost::info("The inspected object changed"))?;
                        }
                        _ => {}
                    }
                }
            }
            PreparedView::Source(prepared) => {
                if let Some(source) = nodes.source {
                    if let Err(error) = ctx
                        .with_widget_mut(source, |source: &mut MarkdownSource, _| {
                            source.publish(*prepared).map_err(invalid)
                        })
                    {
                        self.failure = Some(error.to_string());
                        self.submission.resubmit();
                        self.wake_publication_host()?;
                        return Ok(());
                    }
                } else {
                    let mut source = MarkdownSource::from_prepared(*prepared);
                    if let Some((anchor, head)) = self.saved_source_selection.take() {
                        source.set_selection(anchor, head).map_err(invalid)?;
                    }
                    let source = ctx.add_child(nodes.body, source)?;
                    nodes.source = Some(source.into());
                }
                self.source_snapshot = Some(result.source.clone());
            }
        }
        // A committed slot shows its text until the text's layout shows. An
        // open slot keeps its place in a new layout of the same text.
        if tags.view == ViewType::Rendered {
            if self.slot.is_committed() {
                slot::close(self, ctx)?;
            } else {
                slot::layout_parts(self, ctx)?;
            }
        }
        let switched = self.switching.take().is_some();
        self.active = tags.view;
        self.displayed = Some(result.source);
        self.failure = None;
        if let Some(nodes) = &self.nodes {
            ctx.set_hidden(nodes.rendered, self.active != ViewType::Rendered)?;
            if let Some(source) = nodes.source {
                ctx.set_hidden(source, self.active != ViewType::Source)?;
            }
        }
        if switched {
            self.matches.invalidate(true);
            self.show_current();
            if was_focused && let Some(node) = self.navigation_node() {
                ctx.set_focus(node)?;
            }
        }
        if self.shared.borrow().follow == Follow::Following {
            self.reveal_tail(ctx)?;
        } else if switched || self.active == ViewType::Source {
            let navigation = self.shared.borrow().navigation;
            let restore = if switched {
                self.saved[index(self.active)]
                    .filter(|(_, n)| *n == navigation)
                    .map_or(position, |p| p.0)
            } else {
                position
            };
            self.restore(ctx, restore)?;
        }
        if tags.query_generation == Some(self.query_generation) {
            if let Some(search) = result.search {
                self.apply_search(ctx, search)?;
            }
        } else {
            self.submission.resubmit();
        }
        if self.accepted_revision() > self.displayed_revision() {
            self.submission.resubmit();
        }
        // A republished table drops its marks, which the matches of this
        // publication replace.
        self.sync_inspector_marks(ctx)?;
        self.trim_cache(ctx)?;
        self.update_chrome(ctx)?;
        self.wake_publication_host()
    }
    /// Show the Rendered matches in an open table inspector, as the table's
    /// preview shows them.
    fn sync_inspector_marks(&self, ctx: &mut dyn Context) -> Result<()> {
        let Some((open, id)) = self
            .inspector
            .as_ref()
            .and_then(|open| Some((open, open.object?)))
        else {
            return Ok(());
        };
        let state = self.shared.borrow();
        let Some(p) = state.presentation.as_ref() else {
            return Ok(());
        };
        let Some(object) = p
            .document
            .objects
            .iter()
            .find(|o| o.id == id && matches!(o.kind, ObjectKind::Table))
        else {
            return Ok(());
        };
        let marks = p.table_search_marks(object.unit_id, &state.overlays);
        drop(state);
        open.handle
            .set_table_overlay(ctx, TableOverlay::new(None, marks))
    }
    /// Signal the host after publication has accepted a result or changed the
    /// displayed view or failure state, and when a host request is ready, so
    /// a host that polls only when woken takes it at once.
    fn wake_publication_host(&self) -> Result<()> {
        if let Some(wake) = &self.options.publication_wake {
            wake.wake()?;
        }
        Ok(())
    }
    /// Install bounded matches or a query error in place of all prior match
    /// state, without stealing prompt focus. A new query's first Rendered
    /// matches reveal the first one at or below the top, as
    /// [`Self::set_search`] describes; later publications keep the current
    /// match where it still is.
    fn apply_search(
        &mut self,
        ctx: &mut dyn Context,
        search: StdResult<SearchOutput, String>,
    ) -> Result<()> {
        // A kept place applies to the first matches that publish, whatever
        // they hold.
        let output = match search {
            Ok(output) => output,
            Err(error) => {
                self.matches.fail(error);
                self.shared.borrow_mut().search_reveal = false;
                self.clear_search_overlay();
                return Ok(());
            }
        };
        match output {
            SearchOutput::Source(matches) => {
                self.shared.borrow_mut().search_reveal = false;
                self.matches.publish_source(matches.clone());
                if let Some(node) = self.nodes.as_ref().and_then(|n| n.source) {
                    ctx.with_widget_mut(node, |source: &mut MarkdownSource, _| {
                        source.publish_matches(matches).map_err(invalid)
                    })?;
                }
            }
            SearchOutput::Rendered(results) => {
                let ranges = reading_ranges(self.last_document.as_deref(), &results.matches);
                self.shared.borrow_mut().overlays.search = ranges;
                if let Some(place) = self.matches.publish_rendered(results) {
                    self.restore_kept_match(place);
                }
                self.show_current();
                self.reveal_first_match(ctx)?;
            }
        }
        Ok(())
    }
    /// Drop the Rendered match highlights.
    fn clear_search_overlay(&self) {
        let mut state = self.shared.borrow_mut();
        state.overlays.search.clear();
        state.overlays.search_current = None;
    }
    /// Show the current Rendered match as the overlay's.
    fn show_current(&self) {
        self.shared.borrow_mut().overlays.search_current = self.matches.rendered_current();
    }
    /// The current Rendered match.
    fn current_match(&self) -> Option<&SearchMatch> {
        self.matches
            .rendered()?
            .matches
            .get(self.matches.rendered_current()?)
    }
    /// Make the first Rendered match at or below the top of the view current
    /// and reveal it, once for each new query. Reader input since the query,
    /// or a followed tail, leaves the reader where it is.
    fn reveal_first_match(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if self.follow_state() == Follow::Following {
            self.shared.borrow_mut().search_reveal = false;
            return Ok(());
        }
        let top = self
            .nodes
            .as_ref()
            .and_then(|nodes| ctx.view_of(nodes.rendered))
            .map_or(0, |view| view.scroll.y);
        let first = {
            let state = self.shared.borrow();
            if !state.search_reveal {
                return Ok(());
            }
            // A publication without matches, as of a document still
            // arriving, leaves the reveal for the matches to come.
            let Some(p) = state.presentation.as_ref() else {
                return Ok(());
            };
            let rows = state
                .overlays
                .search
                .iter()
                .map(|range| p.row_for_unit(range.start.unit_id, range.start.offset));
            let Some(first) = view_search::first_at_or_below(rows, top) else {
                return Ok(());
            };
            first
        };
        {
            let mut state = self.shared.borrow_mut();
            state.search_reveal = false;
            state.navigation += 1;
        }
        self.reveal_rendered_match(ctx, first)
    }
    /// Make the Rendered match at `place` current, without a reveal, as
    /// [`Self::keep_search_position`] describes.
    fn restore_kept_match(&mut self, place: MatchPlace) {
        let state = self.shared.borrow();
        let bytes = match_bytes(&state);
        if bytes.is_empty() {
            return;
        }
        let first = bytes.partition_point(|&byte| byte < place.source_byte);
        let same = bytes[first..]
            .iter()
            .take_while(|&&byte| byte == place.source_byte)
            .count();
        let index = (first + place.rank.min(same)) % bytes.len();
        drop(state);
        self.matches.set_current(Some(index));
        self.show_current();
    }
    /// Make Rendered match `index` current, mark the object it lies in, and
    /// reveal it as every searchable view does.
    fn reveal_rendered_match(&mut self, ctx: &mut dyn Context, index: usize) -> Result<()> {
        // The reader's search does nothing while the block editor is open.
        if self.slot.is_open() {
            return Ok(());
        }
        let Some(found) = self
            .matches
            .rendered()
            .and_then(|r| r.matches.get(index))
            .cloned()
        else {
            return Ok(());
        };
        self.matches.set_current(Some(index));
        self.show_current();
        let presentation = self.shared.borrow().presentation.clone();
        let row = {
            let mut state = self.shared.borrow_mut();
            let Some(p) = presentation else {
                return Ok(());
            };
            let unit = found.address.unit_id();
            // The block cursor moves to the match's unit.
            if let Some(index) = state.unit_of_reading(unit) {
                state.mark(index, true);
            }
            let object = match found.address {
                SearchAddress::Unit { .. } => p.document.unit(unit).and_then(|unit| {
                    unit.spans
                        .iter()
                        .filter(|span| {
                            span.range.start < found.range.end && found.range.start < span.range.end
                        })
                        .find_map(|span| span.object)
                }),
                _ => p
                    .document
                    .objects
                    .iter()
                    .find(|o| o.unit_id == unit)
                    .map(|o| o.id),
            };
            state.set_object(object);
            state.overlays.search.get(index).map_or(0, |range| {
                p.row_for_unit(range.start.unit_id, range.start.offset)
            })
        };
        if let Some(node) = self.navigation_node() {
            ctx.with_widget_mut(node, |_: &mut RenderedSurface, ctx| {
                ctx.reveal_area(Rect::new(0, row, 1, 1), view_search::REVEAL);
                Ok(())
            })?;
        }
        Ok(())
    }
    /// Reveal the last readable row using the active surface's prepared
    /// geometry.
    fn reveal_tail(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if let Some(node) = self.navigation_node() {
            let row = if self.active == ViewType::Source {
                ctx.with_widget(node, |source: &MarkdownSource| {
                    source
                        .point_for_anchor(SourceAnchor {
                            epoch: source.epoch(),
                            byte: source.source_text().len(),
                        })
                        .map(|p| p.y)
                        .map_err(invalid)
                })?
            } else {
                self.shared
                    .borrow()
                    .presentation
                    .as_ref()
                    .map_or(0, |p| p.height().saturating_sub(1))
            };
            if self.active == ViewType::Source {
                ctx.with_widget_mut(node, |_: &mut MarkdownSource, ctx| {
                    ctx.reveal_area(Rect::new(0, row, 1, 1), RevealAlign::Nearest);
                    Ok(())
                })?;
            } else {
                ctx.with_widget_mut(node, |_: &mut RenderedSurface, ctx| {
                    ctx.reveal_area(Rect::new(0, row, 1, 1), RevealAlign::Nearest);
                    Ok(())
                })?;
            }
        }
        self.restoring = true;
        Ok(())
    }
    /// Whether completed input still awaits its final displayed revision.
    fn finishing(&self, accepted: &SourceSnapshot) -> bool {
        matches!(
            accepted.lifecycle,
            Lifecycle::Complete(FinishOutcome::Completed)
        ) && self.displayed_revision() < accepted.revision
    }
    /// Return the reader's status items, which a host shows in place of its
    /// status row: what keeps the document from showing whole or current, a
    /// failure, the outcome of the last action, and where a selected link
    /// leads. A reader that shows its document whole and current says
    /// nothing.
    fn status_items(&self) -> Vec<StatusItem> {
        let item = |id: &'static str, priority: i32, style: &'static str, text: String| {
            StatusItem::new(id)
                .at_end()
                .priority(priority)
                .span(style, text)
        };
        let snapshot = self.store.snapshot();
        let mut items = Vec::new();
        match &snapshot.lifecycle {
            Lifecycle::Receiving => {
                items.push(item("markdown.receiving", 20, "label", "receiving".into()));
            }
            Lifecycle::Complete(FinishOutcome::Aborted(reason)) => {
                items.push(item(
                    "markdown.aborted",
                    57,
                    "warning",
                    format!("aborted: {reason}"),
                ));
            }
            Lifecycle::Complete(FinishOutcome::Completed) => {}
        }
        if let Some(reason) = self.partial_reason() {
            items.push(item(
                "markdown.partial",
                55,
                "warning",
                format!("partial: {reason}"),
            ));
        }
        if let Some(new_bytes) = self.unseen_bytes(&snapshot) {
            items.push(item(
                "markdown.new",
                20,
                "label",
                format!("{new_bytes} new bytes"),
            ));
        }
        if let Some(status) = &self.options.status {
            items.push(item("markdown.host", 20, "label", status.clone()));
        }
        match self.action_note() {
            Some(ActionNote::Progress(progress)) => {
                items.push(item("markdown.action", 35, "text", progress.to_owned()));
            }
            Some(ActionNote::Link(destination)) => {
                items.push(item(
                    "markdown.link",
                    15,
                    "label",
                    format!("→ {destination}"),
                ));
            }
            None => {}
        }
        items
    }
    /// What the rendered view leaves out, so a reader knows to look at the
    /// source.
    fn partial_reason(&self) -> Option<String> {
        if self.active != ViewType::Rendered {
            return None;
        }
        let shared = self.shared.borrow();
        let shown = shared.presentation.as_ref()?;
        shown
            .document
            .degraded
            .clone()
            .or_else(|| shown.truncated.then(|| "layout limit".to_owned()))
    }
    /// The accepted bytes that a paused reader has not shown, if any.
    fn unseen_bytes(&self, snapshot: &SourceSnapshot) -> Option<usize> {
        let new_bytes = snapshot.len().saturating_sub(self.acknowledged);
        (new_bytes > 0 && self.shared.borrow().follow == Follow::Paused).then_some(new_bytes)
    }
    /// The progress of a running action, or else where the selected link
    /// leads. The host reports a success in its own way, and a notice
    /// reports a failure, so neither shows.
    fn action_note(&self) -> Option<ActionNote> {
        match self.action_status {
            ActionStatus::Busy(status) => Some(ActionNote::Progress(status)),
            _ => self.selected_destination().map(ActionNote::Link),
        }
    }
    /// Refresh fixed status and query chrome without changing document state.
    fn update_chrome(&self, ctx: &mut dyn Context) -> Result<()> {
        let snapshot = self.store.snapshot();
        let lifecycle = match &snapshot.lifecycle {
            Lifecycle::Receiving => "Receiving".to_owned(),
            Lifecycle::Complete(FinishOutcome::Completed) if self.finishing(&snapshot) => {
                "Finishing".into()
            }
            Lifecycle::Complete(FinishOutcome::Completed) => "Complete".into(),
            Lifecycle::Complete(FinishOutcome::Aborted(reason)) => format!("Aborted: {reason}"),
        };
        let partial = self
            .partial_reason()
            .map_or(String::new(), |reason| format!(" · Partial: {reason}"));
        let label = if self.active == ViewType::Source {
            "Rendered | [Source]"
        } else {
            "[Rendered] | Source"
        };
        let update = if self.switching.is_some() {
            " · Switching"
        } else if self.displayed_revision() < snapshot.revision || self.submission.is_due() {
            " · Updating"
        } else {
            ""
        };
        let follow = if self.shared.borrow().follow == Follow::Following {
            "Following"
        } else {
            "Paused"
        };
        let mode = if self.active == ViewType::Source {
            "Source"
        } else if self.slot.shows() {
            "Editing"
        } else if self.shared.borrow().mode() == Mode::Interact {
            "Interact"
        } else {
            "Scroll"
        };
        let new = self
            .unseen_bytes(&snapshot)
            .map_or(String::new(), |new_bytes| {
                format!(" · {new_bytes} new bytes")
            });
        let text = format!(
            "{label}  {mode} · {lifecycle}{partial} · {follow}{update}{new}{}{}",
            self.options
                .status
                .as_ref()
                .map_or(String::new(), |s| format!(" · {s}")),
            match self.action_note() {
                Some(ActionNote::Progress(progress)) => format!(" · {progress}"),
                Some(ActionNote::Link(destination)) => format!(" · → {destination}"),
                None => String::new(),
            }
        );
        let enabled = self.can_toggle_view_type(ctx)?;
        *self.chrome.borrow_mut() = ChromeState {
            text,
            enabled,
            active: self.active,
        };
        if !self.options.external_search
            && let Some(nodes) = &self.nodes
        {
            let count = self.search_matches();
            let status = self.matches.error().map(str::to_owned).unwrap_or_else(|| {
                format!(
                    "{} of {} · {:?}",
                    self.search_position(),
                    count,
                    self.active
                )
            });
            ctx.with_widget_mut(nodes.search, |bar: &mut SearchBar, ctx| {
                bar.set_status(ctx, status, count > 0)
            })?;
        }
        Ok(())
    }
    /// Compute scrollbar tracks from the current active child allocation.
    fn tracks(&self, ctx: &dyn ViewContext) -> ScrollbarTracks {
        // An open inspector covers the document, whose position it hides,
        // and the block editor's context does not scroll.
        if self.inspector.is_some() || self.slot.shows() {
            return (vec![], vec![]);
        }
        let Some(node) = self.navigation_node() else {
            return (vec![], vec![]);
        };
        let Some(view) = ctx.view_of(node) else {
            return (vec![], vec![]);
        };
        let owner = ctx.view().outer;
        let x = (view.content.tl.x - owner.tl.x).max(0) as u32;
        let y = (view.content.tl.y - owner.tl.y).max(0) as u32;
        (
            vec![(node, Rect::new(x + view.content.w, y, 1, view.content.h))],
            vec![(node, Rect::new(x, y + view.content.h, view.content.w, 1))],
        )
    }
}

/// Map Rendered matches to the reading ranges they highlight, one per match
/// and in the same order.
///
/// A match in a code or source line marks its own text, at its line's offset
/// in the unit, and a match in a table cell at its cell's offset. Matches
/// arrive in reading order, so each line offset resumes from the one before
/// in the same unit, and the scan stays linear. A table's cell offsets are
/// found once for all its matches.
fn reading_ranges(
    document: Option<&DocumentSnapshot>,
    matches: &[SearchMatch],
) -> Vec<ReadingRange> {
    // The unit, line index, and byte offset of the last line found.
    let mut cursor: Option<(u64, usize, usize)> = None;
    // The unit of the last table found, and where each cell starts in it.
    let mut table: Option<(u64, CellStarts)> = None;
    matches
        .iter()
        .map(|found| {
            let unit_id = found.address.unit_id();
            let text = document
                .and_then(|document| document.unit(unit_id))
                .map_or("", |unit| unit.text.as_str());
            let range = match found.address {
                SearchAddress::Unit { .. } => found.range.clone(),
                SearchAddress::CodeLine { line, .. }
                | SearchAddress::SourceCardLine { line, .. } => {
                    let (mut at_line, mut at) = match cursor {
                        Some((unit, at_line, at)) if unit == unit_id && at_line <= line => {
                            (at_line, at)
                        }
                        _ => (0, 0),
                    };
                    while at_line < line
                        && let Some(end) = text[at..].find('\n')
                    {
                        at += end + 1;
                        at_line += 1;
                    }
                    cursor = Some((unit_id, at_line, at));
                    at + found.range.start..at + found.range.end
                }
                SearchAddress::TableCell {
                    row_key,
                    column_key,
                    ..
                } => {
                    if table.as_ref().is_none_or(|(unit, _)| *unit != unit_id) {
                        table = Some((unit_id, cell_starts(document, unit_id)));
                    }
                    let start = table
                        .as_ref()
                        .and_then(|(_, starts)| starts.get(&(row_key, column_key)).copied());
                    match start {
                        Some(start) => start + found.range.start..start + found.range.end,
                        None => 0..text.len(),
                    }
                }
            };
            ReadingRange {
                start: ReadingPosition {
                    unit_id,
                    offset: range.start,
                },
                end: ReadingPosition {
                    unit_id,
                    offset: range.end,
                },
            }
        })
        .collect()
}

/// Where each cell of a table starts in its unit's readable text, by row
/// and cell key.
type CellStarts = HashMap<(Option<u64>, u64), usize>;

/// Return where each cell of the table in `unit_id` starts in the unit's
/// readable text.
fn cell_starts(document: Option<&DocumentSnapshot>, unit_id: u64) -> CellStarts {
    document
        .and_then(|document| document.blocks.iter().find(|b| b.unit_id == unit_id))
        .and_then(|block| match &block.kind {
            BlockKind::Table(table) => Some(
                cell_spans(table)
                    .into_iter()
                    .map(|cell| ((cell.row_key, cell.key), cell.text.start))
                    .collect(),
            ),
            _ => None,
        })
        .unwrap_or_default()
}

/// Lay out a previewed table for its inspector, which shows every value in
/// full: values wrap within their columns, and the grid scrolls sideways when
/// the columns are wider than the inspector.
fn full_table(preview: &PreparedTable) -> Option<Arc<PreparedTable>> {
    table::prepare(
        preview.data().clone(),
        TableLayoutOptions {
            glyphs: preview.glyphs(),
            wrap: true,
            ..TableLayoutOptions::default()
        },
    )
    .ok()
    .map(Arc::new)
}

impl Widget for Markdown {
    fn status(&self, _ctx: &dyn ViewContext) -> Vec<StatusItem> {
        self.status_items()
    }
    fn layout(&self) -> Layout {
        Layout::fill().direction(Direction::Column)
    }
    /// The reader centers its own blocks, so under an unbounded width it
    /// offers no natural width for a parent to center.
    fn measure(&self, c: MeasureConstraints) -> Measurement {
        if c.width == Constraint::Unbounded {
            return c.clamp(Size::ZERO);
        }
        c.wrap()
    }
    fn accept_focus(&self, _: &dyn ViewContext) -> bool {
        true
    }
    fn owns_scrollbars(&self) -> bool {
        true
    }
    fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
        let owner = ctx.node_id();
        let wake = ctx.wake_handle(PollLifetime::Node)?;
        self.wake = Some(wake.clone());
        self.shared.borrow_mut().wake = Some(wake.clone());
        self.lane = Some(
            self.options
                .executor
                .register(Some(wake))
                .map_err(invalid)?,
        );
        let target = CommandTarget::Exact(owner);
        // The reader column, and over it an open inspector. The stack is a
        // child of its own, so a host's layout override on the reader leaves
        // it whole.
        let layers = ctx.add_child(
            owner,
            Container::new(Layout::fill().direction(Direction::Stack)).with_name("markdown_layers"),
        )?;
        let reader = ctx.add_child(
            layers,
            Container::new(Layout::fill().direction(Direction::Column))
                .with_name("markdown_reader"),
        )?;
        let search = ctx.add_child(
            reader,
            SearchBar::new()
                .with_on_change(Self::spec_search_changed().call().with_target(target))
                .with_on_submit(Self::call_submit_search().with_target(target))
                .with_on_cancel(Self::call_clear_search().with_target(target)),
        )?;
        ctx.set_hidden(search, true)?;
        let body = ctx.add_child(reader, Container::stack().with_name("markdown_body"))?;
        // The override replaces the container's own layout, so it names the
        // stack again: the source surface lies over the rendered one.
        ctx.set_layout_override(
            body,
            Layout::fill()
                .direction(Direction::Stack)
                .padding(Edges {
                    left: 0,
                    right: 1,
                    top: 0,
                    bottom: 1,
                })
                .into(),
        )?;
        // The poll lays the document out again for a new width.
        ctx.observe_layout(body)?;
        let rendered = ctx.add_child(body, RenderedSurface::new(self.shared.clone()))?;
        let chrome = ctx.add_child(
            reader,
            Chrome {
                state: self.chrome.clone(),
                owner,
            },
        )?;
        ctx.set_hidden(chrome, !self.options.status_row)?;
        self.nodes = Some(Nodes {
            layers: layers.into(),
            body: body.into(),
            rendered: rendered.into(),
            source: None,
            search: search.into(),
            _chrome: chrome.into(),
        });
        self.update_chrome(ctx)?;
        ctx.request_poll()
    }
    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        render.fill("markdown", ctx.view().outer_rect_local(), ' ')?;
        // New glyphs can leave every size as it was, so no layout polls for
        // them.
        if tier_for(render.glyphs()) != self.mosaic
            && let Some(wake) = &self.wake
        {
            let _ = wake.wake()?;
        }
        if self.follow_state() == Follow::Following && self.source_selecting(ctx)? {
            self.shared.borrow_mut().follow = Follow::Paused;
            if let Some(wake) = &self.wake {
                let _ = wake.wake()?;
            }
        }
        if self.deferred_publication
            && let Some(wake) = &self.wake
        {
            let _ = wake.wake()?;
        }
        let (vertical, horizontal) = self.tracks(ctx);
        self.vertical.render(render, ctx, &vertical)?;
        self.horizontal.render(render, ctx, &horizontal)?;
        if let Some(view) = self.active_view(ctx) {
            if self
                .last_scroll
                .is_some_and(|previous| previous != view.scroll)
                && self.last_size == Some(view.content_size())
                && !self.restoring
            {
                self.shared.borrow_mut().navigation += 1;
                if view.scroll.y.saturating_add(view.content.h) < view.canvas.h {
                    self.shared.borrow_mut().follow = Follow::Paused;
                }
                if let Some(wake) = &self.wake {
                    let _ = wake.wake()?;
                }
            }
            self.last_scroll = Some(view.scroll);
            self.last_size = Some(view.content_size());
            self.restoring = false;
            if view.scroll.y.saturating_add(view.content.h) >= view.canvas.h
                && let Some(displayed) = &self.displayed
            {
                self.acknowledged = displayed.len();
            }
        }
        Ok(())
    }
    fn poll(&mut self, ctx: &mut dyn Context) -> Result<Option<Duration>> {
        if self.lane.is_none() {
            self.lane = Some(
                self.options
                    .executor
                    .register(self.wake.clone())
                    .map_err(invalid)?,
            );
        }
        self.adopt_geometry(ctx);
        if self.displayed.is_some() && self.source_selecting(ctx)? {
            self.shared.borrow_mut().follow = Follow::Paused;
        }
        let mut action_failure = None;
        if let Some(open) = &self.inspector {
            let events = open.handle.take_events(32);
            let mut open = open.clone();
            for event in events {
                if let Err(error) = self.apply_inspector_event(ctx, event, &open) {
                    action_failure = Some(error.to_string());
                }
                // Once the inspector closes, an Open after its Close follows
                // nothing.
                if self.inspector.is_none() {
                    open.link = None;
                }
            }
        }
        if self.shared.borrow().cursor_scroll.is_some() {
            self.sync_cursor(ctx)?;
        }
        let pending = self.shared.borrow_mut().pending_open.take();
        if let Some(object) = pending {
            // A failed pointer activation is a status, not a reason to skip
            // this turn's worker completions.
            self.shared.borrow_mut().set_object(Some(object));
            if let Err(error) = self.activate(ctx) {
                action_failure = Some(error.to_string());
            }
        }
        self.deferred_publication = self.drag_active(ctx)?;
        let completed = if self.deferred_publication {
            None
        } else {
            self.lane.as_ref().and_then(WorkHandle::take_completed)
        };
        if let Some(result) = completed {
            let outcome = self.receive(ctx, result);
            if let Some(lane) = &self.lane {
                lane.acknowledge_document(
                    self.shared.borrow().presentation.clone(),
                    self.source_snapshot.as_ref().map(SourceSnapshot::text),
                    self.last_document.clone(),
                );
            }
            outcome?;
        }
        while let Some(copy) = self.lane.as_ref().and_then(WorkHandle::take_copy_completed) {
            match copy.result {
                Ok(text) => {
                    if self.requests.publish(copy.id, HostAction::CopyText(text)) {
                        self.action_status = ActionStatus::Busy("Copy ready");
                        self.wake_publication_host()?;
                    }
                }
                Err(error) => {
                    self.requests.cancel(copy.id);
                    self.fail_action(ctx, &error.to_string())?;
                }
            }
        }
        if let Some(failure) = action_failure {
            self.fail_action(ctx, &failure)?;
        }
        // A failure that persists, as a submit retries, posts once.
        if self.failure != self.failure_reported {
            if let Some(failure) = &self.failure {
                ctx.notify(NoticePost::error(failure.clone()))?;
            }
            self.failure_reported.clone_from(&self.failure);
        }
        if self.submission.is_due() {
            if let Some(deadline) = self.submission.deadline()
                && deadline > ctx.now()
            {
                self.update_chrome(ctx)?;
                return Ok(Some(deadline.duration_since(ctx.now())));
            }
            self.submit_work(ctx)?;
        }
        self.update_chrome(ctx)?;
        Ok(if self.submission.is_due() && self.geometry_width > 0 {
            Some(self.options.coalesce.max(Duration::from_millis(1)))
        } else {
            None
        })
    }
    fn on_unmount(&mut self, _: &mut dyn Context) {
        if let Some(open) = &self.inspector {
            drop(open.handle.wake());
        }
        self.lane = None;
        self.submission.resubmit();
    }
    fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        if let Event::Mouse(event) = event {
            let (vertical, horizontal) = self.tracks(ctx);
            let before = self.active_view(ctx).map(|view| view.scroll);
            let handled = self.vertical.handle_mouse(ctx, event, &vertical)?
                == EventOutcome::Handle
                || self.horizontal.handle_mouse(ctx, event, &horizontal)? == EventOutcome::Handle;
            if handled {
                if let Some(view) = self.active_view(ctx)
                    && before != Some(view.scroll)
                {
                    self.sync_cursor(ctx)?;
                    self.view_moved(&view);
                }
                return Ok(EventOutcome::Handle);
            }
        }
        match self.forwarding_source(ctx) {
            Some(source) => ctx.with_widget_mut(source, |source: &mut MarkdownSource, ctx| {
                source.on_event(event, ctx)
            }),
            None => Ok(EventOutcome::Ignore),
        }
    }
    fn accepts_key(&self, key: Key, ctx: &dyn ViewContext) -> bool {
        self.forwarding_source(ctx).is_some_and(|source| {
            ctx.with_widget(source, |source: &MarkdownSource| {
                Ok(source.accepts_key(key, ctx))
            })
            .unwrap_or(false)
        })
    }
    fn on_key(&mut self, key: Key, ctx: &mut dyn Context) -> Result<()> {
        let Some(source) = self.forwarding_source(ctx) else {
            return Ok(());
        };
        ctx.with_widget_mut(source, |source: &mut MarkdownSource, ctx| {
            if source.accepts_key(key, ctx) {
                source.on_key(key, ctx)?;
            }
            Ok(())
        })
    }
    fn accepts_intent(&self, intent: Intent, ctx: &dyn ViewContext) -> bool {
        // A prompt is a sibling of the reading surface. Reader navigation must
        // not claim its ordinary text keys when bubbling through the
        // controller.
        if !self.holds_focus(ctx) {
            return false;
        }
        let nav = match intent {
            Intent::Nav(nav) => nav,
            Intent::Named(name) => {
                return matches!(name, ACTIVATE | NEXT_OBJECT | PREVIOUS_OBJECT)
                    && self.rendered_actions_available();
            }
        };
        // Source's vi editor owns line and edge motions, but it has no
        // paging, so the reader pages its view.
        if self.active == ViewType::Source {
            return matches!(nav, NavIntent::PageUp | NavIntent::PageDown);
        }
        if self.shared.borrow().claims(nav) {
            return true;
        }
        self.navigation_node()
            .and_then(|node| ctx.scroll_outcome(node, nav.scroll_op()))
            .is_some_and(|outcome| outcome == canopy::ChangeOutcome::Changed)
    }
    fn on_intent(&mut self, intent: Intent, ctx: &mut dyn Context) -> Result<()> {
        let nav = match intent {
            Intent::Nav(nav) => nav,
            Intent::Named(_) if !self.rendered_actions_available() => return Ok(()),
            Intent::Named(ACTIVATE) => return self.activate(ctx),
            Intent::Named(NEXT_OBJECT) => return self.next_object(ctx, 1),
            Intent::Named(PREVIOUS_OBJECT) => return self.next_object(ctx, -1),
            Intent::Named(_) => return Ok(()),
        };
        if self.active == ViewType::Rendered {
            if let Some(nodes) = &self.nodes {
                ctx.with_widget_mut(nodes.rendered, |surface: &mut RenderedSurface, ctx| {
                    surface.navigate(ctx, nav)
                })?;
            }
        } else {
            self.scroll_view(ctx, nav.scroll_op())?;
        }
        Ok(())
    }
    fn semantics(&self, _: &dyn ViewContext) -> Result<WidgetSemantics> {
        Ok(WidgetSemantics {
            role: Some("markdown-reader".into()),
            label: Some("Markdown".into()),
            value: Some(format!(
                "{:?} {} / {} · {:?}",
                self.active,
                self.displayed_revision(),
                self.accepted_revision(),
                self.follow_state()
            )),
            selected: Some(self.shared.borrow().selection().is_some()),
            ..Default::default()
        })
    }
    fn name(&self) -> NodeName {
        NodeName::convert("markdown")
    }
}

/// Return the object that activating `unit` opens: the card of one of its
/// blocks, such as its code, table, source, or image, or else its first
/// object.
fn unit_object(document: &DocumentSnapshot, unit: &EditUnit) -> Option<u64> {
    let blocks = document.blocks.get(unit.blocks.clone())?;
    let inside = |unit_id: u64| blocks.iter().any(|block| block.unit_id == unit_id);
    document
        .objects
        .iter()
        .find(|object| blocks.iter().any(|block| block.source == object.source))
        .or_else(|| {
            document
                .objects
                .iter()
                .find(|object| inside(object.unit_id))
        })
        .map(|object| object.id)
}

/// Return the source byte of each Rendered match, in order.
fn match_bytes(state: &SurfaceState) -> Vec<usize> {
    let Some(p) = state.presentation.as_ref() else {
        return Vec::new();
    };
    state
        .overlays
        .search
        .iter()
        .map(|range| p.source_at_reading(range.start).unwrap_or(0))
        .collect()
}

/// The status of the latest host action that the reader asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum ActionStatus {
    /// No action, or one of a replaced document.
    #[default]
    None,
    /// The action goes on, or its result waits for the host.
    Busy(&'static str),
    /// The host performed it.
    Done,
    /// It failed, for this reason, which a notice reports.
    Failed(String),
    /// Something refused it, for this reason, which a notice reports.
    Rejected(String),
}

impl Display for ActionStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => Ok(()),
            Self::Busy(status) => f.write_str(status),
            Self::Done => f.write_str("Done"),
            Self::Failed(reason) => write!(f, "Failed: {reason}"),
            Self::Rejected(reason) => write!(f, "Rejected: {reason}"),
        }
    }
}

/// The reader's default keys, which a host takes with
/// `markdown.default_bindings()`, or replaces with its own.
const DEFAULT_BINDINGS: &str = include_str!("bindings.luau");

impl Register for Markdown {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        Editor::register(setup)?;
        Inspector::register(setup)?;
        TableView::register(setup)?;
        Confirm::register(setup)?;
        crate::register_styles(setup);
        for (name, description) in [
            (ACTIVATE, "Inspect the selected Rendered object"),
            (NEXT_OBJECT, "Next Rendered object or focus target"),
            (PREVIOUS_OBJECT, "Previous Rendered object or focus target"),
        ] {
            setup.register_intent(IntentSpec::new(name, description)?)?;
        }
        setup.register_default_bindings("markdown", DEFAULT_BINDINGS)
    }
}

/// A fixed, pointer-activated view control that does not steal listing focus.
struct Chrome {
    /// Reader-owned label and toggle state, read without borrowing the owner.
    state: Rc<RefCell<ChromeState>>,
    /// Exact Markdown command target for pointer view selection.
    owner: NodeId,
}
impl Widget for Chrome {
    fn layout(&self) -> Layout {
        Layout::row().flex_horizontal(1).fixed_height(1)
    }
    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let size = ctx.view().content_size();
        render.fill("markdown/status", ctx.view().outer_rect_local(), ' ')?;
        render.text("markdown/status", Line::new(0, 0, size.w), &{
            let state = self.state.borrow();
            if size.w < 22 {
                if state.active == ViewType::Source {
                    "Source".to_string()
                } else {
                    "Rendered".to_string()
                }
            } else {
                state.text.clone()
            }
        })
    }
    fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        if let Event::Mouse(event) = event
            && event.action == mouse::Action::Down
            && event.button == mouse::Button::Left
            && event.location.x < 21
            && self.state.borrow().enabled
        {
            ctx.post(
                &Markdown::call_toggle_view_type().with_target(CommandTarget::Exact(self.owner)),
            )?;
            return Ok(EventOutcome::Handle);
        }
        Ok(EventOutcome::Ignore)
    }
    fn semantics(&self, _: &dyn ViewContext) -> Result<WidgetSemantics> {
        Ok(WidgetSemantics {
            role: Some("view-toggle".into()),
            label: Some("Rendered / Source".into()),
            value: Some(self.state.borrow().text.clone()),
            ..Default::default()
        })
    }
    fn name(&self) -> NodeName {
        NodeName::convert("markdown_status")
    }
}

/// The destination a local link names, as the inspector shows it.
fn local_display(link: &LocalLink) -> String {
    let anchor = link
        .fragment
        .as_ref()
        .map_or(String::new(), |fragment| format!("#{fragment}"));
    if link.wiki {
        format!("[[{}{anchor}]]", link.path)
    } else {
        format!("{}{anchor}", link.path)
    }
}

mod matches;
mod slot;
mod submission;

#[cfg(test)]
mod cursor_tests;
#[cfg(test)]
mod edit_props;
#[cfg(test)]
mod slot_tests;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;

mod queries;
