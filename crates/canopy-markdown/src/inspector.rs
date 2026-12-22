//! Private modal readers. Host actions leave through an owned bounded mailbox.

use std::{
    cell::RefCell,
    collections::VecDeque,
    io::Error as IoError,
    mem::{self, size_of},
    ops::Range,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use canopy::{
    Context, ContextExt, EventOutcome, NodeId, NodeName, Register, Setup, TypedId, ViewContext,
    ViewContextExt, Widget,
    commands::CommandStatus,
    derive_commands,
    error::{Error, Result},
    input::{
        BindingAction, BindingOptions, BindingPhase, BindingTier, Event, FrameworkBindingGroup,
        InputSpec, ModalBindings, ModalOptions, ModalToken,
        key::{Key, KeyCode},
    },
    layout::{Direction, Layout, LayoutOverride},
    render::Render,
    runtime::{NodeWakeHandle, NoticePost, PollLifetime, WakeOutcome},
};
use canopy_widgets::{
    Container, TableView, Text,
    editor::{LineNumbers, WrapMode},
    table::{CellKey, PreparedTable, TableEvent, TableOverlay, TableViewOptions},
};

use crate::{
    ViewType,
    document::ParseLimits,
    executor::{MarkdownExecutor, PreparedView, SearchOutput, WorkHandle, WorkRequest, WorkSearch},
    presentation::GeometryKey,
    search::{SearchLimits, SearchQuery},
    source_store::{SourceSnapshot, SourceStore},
    source_view::{MarkdownSource, SourceAnchor, SourceOptions},
    widget::invalid,
};

/// Maximum host actions retained before the controller drains the mailbox.
const EVENT_COUNT: usize = 32;
/// Maximum aggregate bytes retained by inspector host actions. Frozen source
/// requests charge their entire shared source, even when selecting a small
/// range.
const EVENT_BYTES: usize = 16 * 1024 * 1024;
/// Default output budget for standalone inspector tests.
#[cfg(test)]
const DEFAULT_COPY_BYTES: usize = 4 * 1024 * 1024;

/// Pinned reader content.
pub enum InspectorContent {
    /// A complete code-block payload with its fence language.
    Code {
        /// The original code-fence information string.
        info: String,
        /// Exact normalized parser payload, including its final newline.
        text: Arc<str>,
    },
    /// The exact accepted Markdown source revision.
    Source {
        /// The immutable accepted source revision pinned at inspector entry.
        snapshot: SourceSnapshot,
    },
    /// A keyed table that may receive newer prepared cell publications.
    Table {
        /// Prepared keyed table geometry and its immutable data snapshot.
        table: Arc<PreparedTable>,
    },
    /// A fixed full label and original and resolved destinations.
    Link {
        /// The complete link label.
        label: String,
        /// The destination written in the Markdown source.
        original: String,
        /// The host-resolved destination, when resolution succeeded.
        resolved: Option<String>,
        /// Whether this explicit destination may produce a host Open request.
        allow_open: bool,
    },
}

/// An explicit action for the owning Markdown controller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InspectorEvent {
    /// Dismiss the inspector and restore document focus.
    Close,
    /// Copy these complete immutable bytes through the host.
    CopyText(String),
    /// Serialize this exact frozen selection on the owning document's lane.
    CopySource {
        /// Immutable source retained until the controller admits the copy.
        text: Arc<str>,
        /// Exact UTF-8 byte interval selected at activation.
        range: Range<usize>,
    },
    /// Follow the inspected link.
    Open,
}

/// Bounded immutable actions awaiting the owner poll.
#[derive(Default)]
struct Mailbox {
    /// Complete host actions retained in FIFO order.
    events: VecDeque<InspectorEvent>,
    /// Aggregate immutable text bytes charged to pending actions.
    bytes: usize,
}
impl Mailbox {
    /// Whether one complete action fits without displacing queued actions.
    fn has_capacity(&self, bytes: usize) -> bool {
        self.events.len() < EVENT_COUNT && self.bytes.saturating_add(bytes) <= EVENT_BYTES
    }
    /// Queue one complete action only when both mailbox bounds permit it.
    fn push(&mut self, event: InspectorEvent) -> Result<()> {
        let bytes = event_bytes(&event);
        if !self.has_capacity(bytes) {
            return Err(Error::app(IoError::other(
                "inspector request queue is full",
            )));
        }
        self.bytes += bytes;
        self.events.push_back(event);
        Ok(())
    }
    /// Drain at most the requested actions and release their byte accounting.
    fn take(&mut self, limit: usize) -> Vec<InspectorEvent> {
        let events: Vec<_> = self.events.drain(..limit.min(self.events.len())).collect();
        for event in &events {
            self.bytes -= event_bytes(event);
        }
        events
    }
}
/// Return the immutable text bytes charged to one pending host action.
fn event_bytes(event: &InspectorEvent) -> usize {
    match event {
        InspectorEvent::CopyText(text) => text.len(),
        InspectorEvent::CopySource { text, .. } => text.len(),
        _ => 0,
    }
}

/// Controller access to one modal inspector and its action mailbox.
#[derive(Clone)]
pub struct InspectorHandle {
    /// The root node of this inspector modal subtree.
    pub node: TypedId<Inspector>,
    /// The framework modal scope retired during dismissal.
    token: ModalToken,
    /// An incarnation-aware wake for this inspector overlay.
    wake: NodeWakeHandle,
    /// Shared bounded actions consumed by the Markdown controller.
    mailbox: Rc<RefCell<Mailbox>>,
}
impl InspectorHandle {
    /// Signal from the owner's unmount hook. The later poll observes commit or
    /// rollback.
    pub fn wake(&self) -> Result<WakeOutcome> {
        self.wake.wake()
    }
    /// The visible reader has prepared content and no pending search or detail.
    pub fn ready(&self, ctx: &dyn ViewContext) -> Result<bool> {
        ctx.with_widget(self.node, |inspector: &Inspector| {
            Ok(inspector.stage.ready() && !matches!(inspector.search, Search::Running(_)))
        })
    }
    /// Conservative retained storage, including shared snapshots. This does not
    /// scan document text or table cells and excludes executor-owned jobs.
    pub fn resource_bytes(&self, ctx: &dyn ViewContext) -> Result<usize> {
        ctx.with_widget(self.node, |inspector: &Inspector| {
            let mut bytes = size_of::<Inspector>()
                .saturating_add(inspector.mailbox.borrow().bytes)
                .saturating_add(inspector.pending_copy.as_ref().map_or(0, String::capacity));
            bytes = bytes.saturating_add(match inspector.stage.snapshot() {
                Some(snapshot) => snapshot.len(),
                None => inspector.full_copy.as_ref().map_or(0, |text| text.len()),
            });
            bytes = bytes
                .saturating_add(inspector.open_url.as_ref().map_or(0, String::capacity))
                .saturating_add(
                    inspector
                        .prompt
                        .as_ref()
                        .map_or(0, |prompt| prompt.value.capacity()),
                );
            if let Some(table) = inspector.stage.table() {
                bytes =
                    bytes.saturating_add(ctx.with_widget(table, |table: &TableView| {
                        Ok(table.table().derived_bytes())
                    })?);
            }
            if let Some(source) = inspector.stage.source_reader() {
                bytes =
                    bytes.saturating_add(ctx.with_widget(source, |source: &MarkdownSource| {
                        Ok(source.derived_bytes())
                    })?);
            }
            Ok(bytes)
        })
    }
    /// Drain a bounded action batch for the owning controller.
    pub fn take_events(&self, limit: usize) -> Vec<InspectorEvent> {
        let events = self.mailbox.borrow_mut().take(limit);
        if !events.is_empty() {
            // Released capacity lets a retained copy continue without a timer.
            drop(self.wake.wake());
        }
        events
    }
    /// Transfer accepted actions before normal dismissal reclaims the modal.
    /// Deferred table copies follow the already queued actions; table
    /// activation is superseded by dismissal.
    pub(crate) fn take_closing_events(&self, ctx: &mut dyn Context) -> Result<Vec<InspectorEvent>> {
        let mut events = self.take_events(EVENT_COUNT);
        ctx.with_widget_mut(self.node, |inspector: &mut Inspector, ctx| {
            if let Some(text) = inspector.pending_copy.take() {
                events.push(InspectorEvent::CopyText(text));
            }
            if let Some(table) = inspector.stage.table() {
                let pending = ctx.update(table, |table: &mut TableView| {
                    table.take_events(EVENT_COUNT)
                })?;
                for event in pending {
                    if let TableEvent::Copy { text, .. } = event
                        && inspector.allow_copy
                        && text.len() <= inspector.copy_limit
                    {
                        events.push(InspectorEvent::CopyText(text));
                    }
                }
            }
            Ok(())
        })?;
        Ok(events)
    }
    /// Publish a newer prepared table without replacing the surrounding modal.
    pub fn publish_table(&self, ctx: &mut dyn Context, table: Arc<PreparedTable>) -> Result<()> {
        ctx.with_widget_mut(self.node, |inspector: &mut Inspector, ctx| {
            inspector.publish_table(ctx, table)
        })
    }
    #[cfg(test)]
    pub fn set_capabilities(
        &self,
        ctx: &mut dyn Context,
        allow_copy: bool,
        copy_limit: usize,
    ) -> Result<()> {
        ctx.with_widget_mut(self.node, |inspector: &mut Inspector, ctx| {
            if let Some(table) = inspector.stage.table() {
                ctx.update(table, |table: &mut TableView| {
                    table.set_copy_enabled(allow_copy);
                    table.set_copy_limit(copy_limit.min(EVENT_BYTES));
                })?;
            }
            inspector.allow_copy = allow_copy;
            inspector.copy_limit = copy_limit.min(EVENT_BYTES);
            Ok(())
        })
    }
    /// Reveal a one-based source line now or after its reader becomes ready.
    pub fn reveal_line(&self, ctx: &mut dyn Context, line: usize) -> Result<()> {
        ctx.with_widget_mut(self.node, |inspector: &mut Inspector, ctx| {
            inspector.reveal = Some(InspectorReveal::Line(line));
            inspector.apply_reveal(ctx)
        })
    }
    /// Reveal an exact source byte now or after its reader becomes ready.
    pub fn reveal_source_byte(&self, ctx: &mut dyn Context, byte: usize) -> Result<()> {
        ctx.with_widget_mut(self.node, |inspector: &mut Inspector, ctx| {
            inspector.reveal = Some(InspectorReveal::Byte(byte));
            inspector.apply_reveal(ctx)
        })
    }
    /// Select and reveal a keyed cell in the mounted table reader.
    pub fn reveal_cell(&self, ctx: &mut dyn Context, cell: &CellKey) -> Result<()> {
        ctx.with_widget_mut(self.node, |inspector: &mut Inspector, ctx| {
            if let Some(table) = inspector.stage.table() {
                ctx.with_widget_mut(table, |table: &mut TableView, ctx| {
                    table.set_cursor(ctx, cell)
                })?;
            }
            Ok(())
        })
    }
    /// Paint `overlay` over the table the inspector shows, if it shows one.
    pub fn set_table_overlay(&self, ctx: &mut dyn Context, overlay: TableOverlay) -> Result<()> {
        ctx.with_widget_mut(self.node, |inspector: &mut Inspector, ctx| {
            if let Some(table) = inspector.stage.table() {
                ctx.update(table, |table: &mut TableView| table.set_overlay(overlay))?;
            }
            Ok(())
        })
    }
    /// Center what the inspector shows at its natural width, or fill.
    pub fn set_centered(&self, ctx: &mut dyn Context, centered: bool) -> Result<()> {
        ctx.with_widget_mut(self.node, |inspector: &mut Inspector, ctx| {
            inspector.set_centered(ctx, centered)
        })
    }
    /// Show or hide a table's row-number gutter.
    pub fn set_row_numbers(&self, ctx: &mut dyn Context, show: bool) -> Result<()> {
        ctx.with_widget_mut(self.node, |inspector: &mut Inspector, ctx| {
            inspector.set_row_numbers(ctx, show)
        })
    }
    /// Return whether the inspector can copy what it selects.
    pub fn can_copy(&self, ctx: &dyn ViewContext) -> Result<bool> {
        ctx.with_widget(self.node, |inspector: &Inspector| {
            Ok(inspector.copy_status(ctx)? == CommandStatus::Enabled)
        })
    }
    /// Copy what the inspector selects: the selected text or cells, the cell
    /// under the cursor, or the whole content.
    pub fn copy_selection(&self, ctx: &mut dyn Context) -> Result<()> {
        ctx.with_widget_mut(self.node, |inspector: &mut Inspector, ctx| {
            inspector.copy_selection(ctx)
        })
    }
    /// Defer modal closure and subtree reclamation until the dispatch finishes.
    pub fn close(&self, ctx: &mut dyn Context) -> Result<()> {
        ctx.close_modal(self.token)?;
        ctx.remove_after_dispatch(self.node.into())
    }
}

/// What the inspector shows beneath its chrome, and what it waits for.
enum Stage {
    /// Not yet mounted.
    Unmounted,
    /// A loading message shows while a worker prepares this source.
    Preparing {
        /// The immutable source the worker prepares.
        source: SourceSnapshot,
        /// The mounted loading message.
        text: TypedId<Text>,
    },
    /// A prepared source reader.
    Source {
        /// The mounted reader.
        reader: TypedId<MarkdownSource>,
        /// The immutable source it shows.
        display: SourceSnapshot,
    },
    /// A keyed table that may receive newer prepared cell publications,
    /// and the detail of a cell it opened.
    Table {
        /// The mounted table.
        table: TypedId<TableView>,
        /// The cell detail over it.
        detail: Detail,
    },
    /// The first preparation failed: its message shows in place of the
    /// loading message.
    Failed {
        /// The mounted message.
        text: TypedId<Text>,
    },
}

/// What a newly prepared reader does to the node it takes the place of.
enum Replaced {
    /// Nothing.
    None,
    /// Hides it, as a cell detail hides its table.
    Hide(NodeId),
    /// Removes it, as a reader replaces its loading message.
    Remove(NodeId),
}

/// The detail of a table cell.
enum Detail {
    /// No detail: the table shows.
    None,
    /// A worker prepares the cell's value; the table still shows.
    Loading(SourceSnapshot),
    /// A source reader of the cell's value hides the table.
    Shown {
        /// The mounted reader.
        reader: TypedId<MarkdownSource>,
        /// The immutable source it shows.
        display: SourceSnapshot,
    },
}

/// A search of the shown source.
enum Search {
    /// No query waits for its matches, and no fresh matches wait for a
    /// step.
    Idle,
    /// The query waits for a worker to match it over the fixed source.
    Running(WorkSearch),
    /// The matches published, and the first forward match is not yet
    /// revealed.
    Fresh,
}

impl Stage {
    /// Whether the inspector shows its content, or its failure, and waits
    /// for no preparation.
    fn ready(&self) -> bool {
        match self {
            Self::Source { .. } | Self::Failed { .. } => true,
            Self::Table { detail, .. } => !matches!(detail, Detail::Loading(_)),
            Self::Unmounted | Self::Preparing { .. } => false,
        }
    }

    /// The mounted table.
    fn table(&self) -> Option<TypedId<TableView>> {
        match self {
            Self::Table { table, .. } => Some(*table),
            _ => None,
        }
    }

    /// The source reader that shows, the cell detail over a table included.
    fn source_reader(&self) -> Option<TypedId<MarkdownSource>> {
        match self {
            Self::Source { reader, .. }
            | Self::Table {
                detail: Detail::Shown { reader, .. },
                ..
            } => Some(*reader),
            _ => None,
        }
    }

    /// The immutable source the inspector prepares or shows.
    fn snapshot(&self) -> Option<&SourceSnapshot> {
        match self {
            Self::Preparing { source, .. }
            | Self::Table {
                detail: Detail::Loading(source),
                ..
            } => Some(source),
            Self::Source { display, .. }
            | Self::Table {
                detail: Detail::Shown { display, .. },
                ..
            } => Some(display),
            _ => None,
        }
    }
}
/// The operation requested by the temporary input prompt.
#[derive(Clone, Copy)]
enum PromptKind {
    /// Search prepared source.
    Search,
    /// Reveal a one-based logical source line.
    Line,
}
/// A source location to apply after asynchronous preparation.
#[derive(Clone, Copy)]
enum InspectorReveal {
    /// Reveal a one-based logical source line.
    Line(usize),
    /// Reveal an exact accepted source byte.
    Byte(usize),
}
/// Input for one bounded search or line-jump request.
struct Prompt {
    /// The operation performed when the prompt is submitted.
    kind: PromptKind,
    /// Current bounded prompt input.
    value: String,
}

/// Short controller-facing name for the command-owning overlay type.
pub type Inspector = MarkdownInspector;

/// A modal subtree with fixed payloads and explicitly routed host actions.
pub struct MarkdownInspector {
    /// Initial immutable content, consumed once during mounting.
    content: Option<InspectorContent>,
    /// Shared host preparation service used by the private inspector lane.
    executor: MarkdownExecutor,
    /// Node-lifetime wake used to detect owner removal and signal host actions.
    owner: NodeWakeHandle,
    /// Shared bounded actions consumed by the Markdown controller.
    mailbox: Rc<RefCell<Mailbox>>,
    /// An incarnation-aware wake for this inspector overlay.
    wake: Option<NodeWakeHandle>,
    /// What the inspector shows, and what it waits for.
    stage: Stage,
    /// Content container that also hosts nested cell details.
    reader_parent: Option<NodeId>,
    /// The fixed status and key-hint row.
    status: Option<TypedId<Text>>,
    /// Bounded source preparation lane owned by this overlay.
    lane: Option<WorkHandle>,
    /// Geometry, language, and syntax bounds for source preparation.
    source_options: SourceOptions,
    /// Temporary search or line-jump input, when active.
    prompt: Option<Prompt>,
    /// Original complete code payload or pinned URL for whole-content copying.
    full_copy: Option<Arc<str>>,
    /// Pinned destination admitted for an explicit host Open action.
    open_url: Option<String>,
    /// Latest preparation generation used to reject superseded results.
    generation: u64,
    /// The search of the shown source.
    search: Search,
    /// Whether the host admits clipboard actions from this inspector.
    allow_copy: bool,
    /// Maximum bytes in one accepted complete copy payload.
    copy_limit: usize,
    /// One accepted table copy awaiting capacity in the owner's action mailbox.
    pending_copy: Option<String>,
    /// Source location retained until its asynchronous reader is ready.
    reveal: Option<InspectorReveal>,
    /// Whether a table shows its row-number gutter.
    row_numbers: bool,
    /// Whether what the inspector shows centers at its natural width.
    centered: bool,
}

/// Host capabilities and preparation bounds for one inspector.
#[derive(Clone, Copy, Debug)]
pub struct InspectorOptions {
    /// Whether the host admits clipboard actions.
    pub allow_copy: bool,
    /// Maximum bytes in one accepted complete copy payload.
    pub copy_limit: usize,
    /// Largest source the inspector highlights.
    pub syntax_limit: usize,
    /// Whether a table shows its row-number gutter.
    pub row_numbers: bool,
    /// Whether what the inspector shows centers at its natural width.
    pub centered: bool,
}

#[derive_commands]
impl MarkdownInspector {
    /// The framework bindings admitted by this inspector modal.
    pub const BINDINGS: FrameworkBindingGroup = FrameworkBindingGroup::new("markdown_inspector");

    #[cfg(test)]
    pub fn open(
        ctx: &mut dyn Context,
        executor: MarkdownExecutor,
        content: InspectorContent,
    ) -> Result<InspectorHandle> {
        let parent = ctx.node_id();
        Self::open_configured(
            ctx,
            parent,
            executor,
            content,
            InspectorOptions {
                allow_copy: true,
                copy_limit: DEFAULT_COPY_BYTES,
                syntax_limit: 256 * 1024,
                row_numbers: true,
                centered: false,
            },
        )
    }
    /// Mount and open a modal with its host capabilities and preparation
    /// bounds.
    ///
    /// The inspector mounts in `parent`, a stack inside the calling owner,
    /// and fills it, so it takes the place of the reader it inspects. It has
    /// no frame or buttons of its own. The modal takes focus while it is
    /// open. It admits the host's bindings that name a path, and the keys of
    /// a menu they open, so a host's menus still reach it, while bindings
    /// with no path stay out.
    pub fn open_configured(
        ctx: &mut dyn Context,
        parent: NodeId,
        executor: MarkdownExecutor,
        content: InspectorContent,
        options: InspectorOptions,
    ) -> Result<InspectorHandle> {
        let owner_id = ctx.node_id();
        let owner = ctx.wake_handle(PollLifetime::Node)?;
        let mailbox = Rc::new(RefCell::new(Mailbox::default()));
        let inspector = Self::new(executor, owner, mailbox.clone(), content, options);
        let node = ctx.add_child(parent, inspector)?;
        let view: &dyn ViewContext = ctx;
        let (focus, wake) = view.with_widget(node, |widget: &Self| {
            Ok((
                widget.focus_target(),
                widget.wake.clone().expect("mounted inspector wake"),
            ))
        })?;
        let token = match ctx.open_modal(ModalOptions {
            owner: owner_id,
            modal: node.into(),
            initial_focus: focus.unwrap_or(node.into()),
            // The inspector takes the reader's place, so nothing beside it
            // dims.
            dim_target: None,
            bindings: ModalBindings::Scoped {
                groups: &[Self::BINDINGS],
            },
        }) {
            Ok(token) => token,
            Err(error) => {
                ctx.remove_subtree(node.into())?;
                return Err(error);
            }
        };
        Ok(InspectorHandle {
            node,
            token,
            wake,
            mailbox,
        })
    }

    /// Construct unmounted inspector state around one immutable content
    /// request.
    fn new(
        executor: MarkdownExecutor,
        owner: NodeWakeHandle,
        mailbox: Rc<RefCell<Mailbox>>,
        content: InspectorContent,
        options: InspectorOptions,
    ) -> Self {
        Self {
            content: Some(content),
            executor,
            owner,
            mailbox,
            wake: None,
            stage: Stage::Unmounted,
            reader_parent: None,
            status: None,
            lane: None,
            source_options: SourceOptions {
                syntax_limit: options.syntax_limit,
                ..SourceOptions::default()
            },
            prompt: None,
            full_copy: None,
            open_url: None,
            generation: 0,
            search: Search::Idle,
            allow_copy: options.allow_copy,
            copy_limit: options.copy_limit.min(EVENT_BYTES),
            pending_copy: None,
            reveal: None,
            row_numbers: options.row_numbers,
            centered: options.centered,
        }
    }
    /// Apply a queued source location once the source reader has mounted.
    fn apply_reveal(&mut self, ctx: &mut dyn Context) -> Result<()> {
        let (Some(source), Some(reveal)) = (self.source_reader(), self.reveal) else {
            return Ok(());
        };
        ctx.with_widget_mut(source, |source: &mut MarkdownSource, ctx| {
            match reveal {
                InspectorReveal::Line(line) => source.jump_line(ctx, line.max(1)),
                InspectorReveal::Byte(byte) => source
                    .restore_anchor(
                        ctx,
                        SourceAnchor {
                            epoch: source.epoch(),
                            byte,
                        },
                    )
                    .map_err(Error::app)?,
            }
            Ok(())
        })?;
        self.reveal = None;
        Ok(())
    }
    /// Return the active source reader, preferring nested table cell detail.
    fn source_reader(&self) -> Option<TypedId<MarkdownSource>> {
        self.stage.source_reader()
    }
    /// Return the content node that receives reader focus, preferring nested
    /// cell detail.
    fn focus_target(&self) -> Option<NodeId> {
        match &self.stage {
            Stage::Source { reader, .. }
            | Stage::Table {
                detail: Detail::Shown { reader, .. },
                ..
            } => Some((*reader).into()),
            Stage::Table { table, .. } => Some((*table).into()),
            Stage::Preparing { text, .. } | Stage::Failed { text } => Some((*text).into()),
            Stage::Unmounted => None,
        }
    }
    /// Queue an immutable action and wake its owning controller.
    fn emit(&self, event: InspectorEvent) -> Result<()> {
        self.mailbox.borrow_mut().push(event)?;
        let _ = self.owner.wake()?;
        Ok(())
    }
    /// Retain accepted copy output until the owner drains enough mailbox space.
    fn emit_copy(&mut self, text: String) -> Result<bool> {
        if !self.mailbox.borrow().has_capacity(text.len()) {
            self.pending_copy = Some(text);
            return Ok(false);
        }
        self.emit(InspectorEvent::CopyText(text))?;
        Ok(true)
    }
    /// Clear the status row, and report an outcome or a failure as a notice,
    /// which shows as a toast.
    fn report(&self, ctx: &mut dyn Context, post: NoticePost) -> Result<()> {
        self.show_status(ctx, "")?;
        ctx.notify(post)
    }
    /// Replace the status row without rebuilding the content subtree. The row
    /// shows only while it has something to say: a prompt, progress, or the
    /// state of a search.
    fn show_status(&self, ctx: &mut dyn Context, value: impl Into<String>) -> Result<()> {
        if let Some(status) = self.status {
            let value = value.into();
            ctx.set_hidden(status.into(), value.is_empty())?;
            ctx.update(status, |text: &mut Text| text.set_text(value))?;
        }
        Ok(())
    }
    /// Center what the inspector shows at its natural width, or fill.
    fn set_centered(&mut self, ctx: &mut dyn Context, centered: bool) -> Result<()> {
        self.centered = centered;
        self.sync_centered(ctx)
    }
    /// Lay out the content as centered says. Content without a natural
    /// width, or wider than the inspector, fills it.
    fn sync_centered(&self, ctx: &mut dyn Context) -> Result<()> {
        let Some(parent) = self.reader_parent else {
            return Ok(());
        };
        ctx.set_layout_override(
            parent,
            LayoutOverride {
                center_natural: Some(self.centered),
                ..LayoutOverride::default()
            },
        )
    }
    /// Show or hide a table's row-number gutter.
    fn set_row_numbers(&mut self, ctx: &mut dyn Context, show: bool) -> Result<()> {
        self.row_numbers = show;
        if let Some(table) = self.stage.table() {
            ctx.update(table, |table: &mut TableView| table.set_row_numbers(show))?;
        }
        Ok(())
    }
    /// Restore focus to the current reader after dismissing a nested prompt or
    /// detail.
    fn restore_focus(&self, ctx: &mut dyn Context) -> Result<()> {
        if let Some(focus) = self.focus_target() {
            ctx.set_focus(focus)?;
        }
        Ok(())
    }
    /// Escape unwinds a prompt, a table's selection, a search, or a cell
    /// detail before dismissing the modal.
    #[command]
    pub fn dismiss(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if self.prompt.take().is_some() {
            self.report(ctx, NoticePost::info("Search canceled"))?;
            return self.restore_focus(ctx);
        }
        // The inspector's Escape outranks the table's, so it clears the table's
        // selection itself.
        if self.source_reader().is_none()
            && let Some(table) = self.stage.table()
            && ctx.with_widget_mut(table, |table: &mut TableView, ctx| {
                table.clear_selection(ctx)
            })?
        {
            return Ok(());
        }
        if let Some(source) = self.source_reader() {
            let matches =
                ctx.with_widget(
                    source,
                    |source: &MarkdownSource| Ok(source.search_matches()),
                )?;
            if matches > 0 {
                ctx.with_widget_mut(source, |source: &mut MarkdownSource, ctx| {
                    source.clear_search(ctx);
                    Ok(())
                })?;
                self.search = Search::Idle;
                self.generation += 1;
                self.report(ctx, NoticePost::info("Search cleared"))?;
                return Ok(());
            }
        }
        if let Stage::Table { table, detail } = &mut self.stage {
            match mem::replace(detail, Detail::None) {
                Detail::Loading(_) => {
                    self.generation += 1;
                    self.report(ctx, NoticePost::info("Cell detail canceled"))?;
                    return self.restore_focus(ctx);
                }
                Detail::Shown { reader, .. } => {
                    let table = *table;
                    self.generation += 1;
                    self.search = Search::Idle;
                    ctx.remove_after_dispatch(reader.into())?;
                    ctx.set_hidden(table.into(), false)?;
                    return self.restore_focus(ctx);
                }
                Detail::None => {}
            }
        }
        self.emit(InspectorEvent::Close)
    }
    /// Queue frozen selection bytes in activation order. Serialization belongs
    /// to the document so accepted copies survive normal modal dismissal.
    fn request_source_copy(&self, text: Arc<str>, range: Range<usize>) -> Result<()> {
        if !self.allow_copy {
            return Err(Error::app(IoError::other("clipboard actions are disabled")));
        }
        let selected = text
            .get(range.clone())
            .ok_or_else(|| invalid("Invalid source selection"))?;
        if selected.len() > self.copy_limit {
            return Err(invalid(format!("Copy exceeds {} bytes", self.copy_limit)));
        }
        self.emit(InspectorEvent::CopySource { text, range })
    }
    /// Describe whether this reader offers host clipboard actions.
    fn copy_status(&self, _ctx: &dyn ViewContext) -> Result<CommandStatus> {
        Ok(
            if self.allow_copy
                && !matches!(self.stage, Stage::Failed { .. })
                && (self.full_copy.is_some()
                    || self.source_reader().is_some()
                    || self.stage.table().is_some())
            {
                CommandStatus::Enabled
            } else {
                CommandStatus::Disabled("clipboard actions are disabled".into())
            },
        )
    }
    /// Describe whether a prepared source can accept a search query.
    fn search_status(&self, _ctx: &dyn ViewContext) -> Result<CommandStatus> {
        Ok(if self.source_reader().is_some() {
            CommandStatus::Enabled
        } else {
            CommandStatus::Disabled("no searchable reader is ready".into())
        })
    }
    /// Describe whether a source reader can accept line or match navigation.
    fn line_status(&self, _ctx: &dyn ViewContext) -> Result<CommandStatus> {
        Ok(if self.source_reader().is_some() {
            CommandStatus::Enabled
        } else {
            CommandStatus::Disabled("no source reader is ready".into())
        })
    }
    /// Describe whether the pinned link destination permits a host Open action.
    fn open_status(&self, _ctx: &dyn ViewContext) -> Result<CommandStatus> {
        Ok(if self.open_url.is_some() {
            CommandStatus::Enabled
        } else {
            CommandStatus::Disabled("this destination cannot be opened".into())
        })
    }
    /// Copy the current selection or keyed table cell.
    #[command(enabled = "copy_status")]
    pub fn copy_selection(&mut self, ctx: &mut dyn Context) -> Result<()> {
        let source = self.source_reader();
        if let Some(source) = source {
            let input = ctx.with_widget(source, |source: &MarkdownSource| {
                let text = source.source_text();
                let selected = source.selection_range();
                let range = if selected.is_empty() {
                    0..text.len()
                } else {
                    selected
                };
                Ok((text, range))
            })?;
            return self.request_source_copy(input.0, input.1);
        }
        if let Some(table) = self.stage.table() {
            ctx.with_widget_mut(table, |table: &mut TableView, ctx| table.copy_current(ctx))?;
            return self.drain_table(ctx);
        }
        self.copy_all(ctx)
    }
    /// Copy complete immutable content, preserving its bytes.
    #[command(enabled = "copy_status")]
    pub fn copy_all(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if let Some(text) = &self.full_copy {
            return self.request_source_copy(text.clone(), 0..text.len());
        }
        let source = self.source_reader();
        if let Some(source) = source {
            let text =
                ctx.with_widget(source, |source: &MarkdownSource| Ok(source.source_text()))?;
            let range = 0..text.len();
            return self.request_source_copy(text, range);
        }
        if let Some(id) = self.stage.table() {
            ctx.with_widget_mut(id, |table: &mut TableView, ctx| table.copy_all(ctx))?;
            return self.drain_table(ctx);
        }
        Ok(())
    }
    /// Request the pinned resolved destination. Only an explicit action reaches
    /// the host.
    #[command(enabled = "open_status")]
    pub fn open_url(&self) -> Result<()> {
        if self.open_url.is_some() {
            self.emit(InspectorEvent::Open)?;
        }
        Ok(())
    }
    /// Focus a bounded prompt for source search.
    #[command(enabled = "search_status")]
    pub fn search(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.prompt = Some(Prompt {
            kind: PromptKind::Search,
            value: String::new(),
        });
        ctx.set_focus(ctx.node_id())?;
        self.show_status(ctx, "Find: ")
    }
    /// Focus the one-based source line prompt.
    #[command(enabled = "line_status")]
    pub fn line(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.prompt = Some(Prompt {
            kind: PromptKind::Line,
            value: String::new(),
        });
        ctx.set_focus(ctx.node_id())?;
        self.show_status(ctx, "Line: ")
    }
    /// Reveal the next or previous prepared source match.
    #[command(enabled = "line_status")]
    pub fn next_match(&mut self, ctx: &mut dyn Context, delta: i32) -> Result<()> {
        let source = self.source_reader();
        if let Some(source) = source {
            let delta = if matches!(self.search, Search::Fresh) && delta > 0 {
                delta - 1
            } else {
                delta
            };
            ctx.with_widget_mut(source, |source: &mut MarkdownSource, ctx| {
                source.search_next(ctx, delta);
                Ok(())
            })?;
            if matches!(self.search, Search::Fresh) {
                self.search = Search::Idle;
            }
        }
        Ok(())
    }
    /// Republish a matching table identity while retaining the modal and keyed
    /// selection.
    pub fn publish_table(&self, ctx: &mut dyn Context, prepared: Arc<PreparedTable>) -> Result<()> {
        if let Some(table) = self.stage.table() {
            ctx.with_widget_mut(table, |table: &mut TableView, ctx| {
                if table.table().data().dataset() != prepared.data().dataset() {
                    return Err(invalid("table inspector identity changed"));
                }
                table.publish(ctx, prepared)
            })?;
        }
        Ok(())
    }
    /// Forward immutable table copies and prepare explicitly activated cell
    /// details.
    fn drain_table(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if self.pending_copy.is_some() {
            return Ok(());
        }
        let Some(table) = self.stage.table() else {
            return Ok(());
        };
        for _ in 0..EVENT_COUNT {
            let event = ctx.update(table, |table: &mut TableView| table.take_events(1).pop())?;
            let Some(event) = event else { break };
            match event {
                TableEvent::Copy { text, .. } => {
                    if self.allow_copy && text.len() <= self.copy_limit && !self.emit_copy(text)? {
                        break;
                    }
                }
                TableEvent::Activate { cell, .. } => {
                    let text = ctx.with_widget(table, |table: &TableView| {
                        Ok(table
                            .table()
                            .data()
                            .cell(&cell)
                            .map(|cell| cell.shared_text()))
                    })?;
                    if let Some(text) = text {
                        self.open_detail(ctx, text)?;
                    }
                }
            }
        }
        Ok(())
    }
    /// Submit a pinned cell value for asynchronous source-reader preparation.
    fn open_detail(&mut self, ctx: &mut dyn Context, text: Arc<str>) -> Result<()> {
        // Preparation is submitted through the same lane. The table remains
        // mounted.
        let store = SourceStore::complete(text).map_err(invalid)?;
        let Stage::Table { detail, .. } = &mut self.stage else {
            return Ok(());
        };
        *detail = Detail::Loading(store.snapshot());
        self.source_options.language = None;
        self.submit(ctx)?;
        self.show_status(ctx, "Preparing cell detail…")
    }
    /// Submit the latest fixed source and optional query through the inspector
    /// lane.
    fn submit(&mut self, ctx: &dyn ViewContext) -> Result<()> {
        let Some(source) = self.stage.snapshot().cloned() else {
            return Ok(());
        };
        let Some(lane) = &self.lane else {
            return Ok(());
        };
        self.generation += 1;
        let width = ctx.view().content.w.saturating_sub(4).max(1);
        lane.submit(WorkRequest {
            source,
            view: ViewType::Source,
            geometry: GeometryKey {
                width,
                ..GeometryKey::default()
            },
            source_options: self.source_options.clone(),
            previous: None,
            previous_document: None,
            previous_source: None,
            limits: ParseLimits::default(),
            generation: self.generation,
            search: match &self.search {
                Search::Running(search) => Some(search.clone()),
                Search::Idle | Search::Fresh => None,
            },
            supplied: Arc::default(),
        })
        .map_err(Error::app)
    }
}

impl Register for Inspector {
    fn register(setup: &mut Setup) -> Result<()> {
        MarkdownSource::register(setup)?;
        TableView::register(setup)?;
        setup.add_commands::<Self>()?;
        // The inspector, and a source reader in it. A table takes `:` for its
        // own prompt, so the line prompt binds on the source reader alone.
        let inspector = "**/markdown_inspector/**/";
        let source = "**/markdown_inspector/**/markdown_source/";
        for (path, key, description, call, phase) in [
            (
                inspector,
                "/",
                "Find text",
                Self::call_search(),
                BindingPhase::AfterWidget,
            ),
            (
                inspector,
                "?",
                "Find text",
                Self::call_search(),
                BindingPhase::AfterWidget,
            ),
            (
                inspector,
                "n",
                "Next match",
                Self::call_next_match(1),
                BindingPhase::AfterWidget,
            ),
            (
                inspector,
                "N",
                "Previous match",
                Self::call_next_match(-1),
                BindingPhase::AfterWidget,
            ),
            (
                inspector,
                "Esc",
                "Close detail or inspector",
                Self::call_dismiss(),
                BindingPhase::AfterWidget,
            ),
            (
                inspector,
                "ctrl-c",
                "Copy selection",
                Self::call_copy_selection(),
                BindingPhase::BeforeWidget,
            ),
            (
                inspector,
                "ctrl-o",
                "Open URL",
                Self::call_open_url(),
                BindingPhase::BeforeWidget,
            ),
            (
                inspector,
                "ctrl-f",
                "Find text",
                Self::call_search(),
                BindingPhase::BeforeWidget,
            ),
            (
                source,
                ":",
                "Jump to line",
                Self::call_line(),
                BindingPhase::AfterWidget,
            ),
            (
                inspector,
                "F3",
                "Next match",
                Self::call_next_match(1),
                BindingPhase::BeforeWidget,
            ),
            (
                inspector,
                "shift-F3",
                "Previous match",
                Self::call_next_match(-1),
                BindingPhase::BeforeWidget,
            ),
        ] {
            setup.bind(
                InputSpec::Key(Key::parse_spec(key)?),
                BindingOptions::new(BindingTier::Framework(Self::BINDINGS), description)
                    .with_path(path.parse()?)
                    .with_phase(phase),
                BindingAction::Command(call),
            )?;
        }
        // Its y, and the keys of its table, are application bindings, in the
        // reader's default keys.
        Ok(())
    }
}

impl Widget for Inspector {
    fn name(&self) -> NodeName {
        NodeName::convert("markdown_inspector")
    }
    fn layout(&self) -> Layout {
        Layout::fill()
    }
    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }
    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        // The layer lets the reader's rules style what the inspector holds,
        // such as a table's header. The reader's ground lets a host's rules
        // for the reader reach the inspector in its place.
        render.push_layer("markdown_inspector");
        render.fill("markdown", ctx.view().outer_rect_local(), ' ')
    }
    fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.wake = Some(ctx.wake_handle(PollLifetime::Node)?);
        self.lane = Some(self.executor.register(self.wake.clone()).map_err(invalid)?);
        let content = self
            .content
            .take()
            .ok_or_else(|| invalid("inspector already mounted"))?;
        // The inspector takes the reader's place with no frame of its own.
        let body = ctx.add_child(
            ctx.node_id(),
            Container::new(Layout::fill().direction(Direction::Column)),
        )?;
        let reader_parent = ctx.add_child(body, Container::new(Layout::fill()))?;
        self.reader_parent = Some(reader_parent.into());
        self.sync_centered(ctx)?;
        self.source_options.wrap = WrapMode::None;
        self.source_options.line_numbers = LineNumbers::Absolute;
        let pending = match content {
            InspectorContent::Code { info, text } => {
                self.full_copy = Some(text.clone());
                self.source_options.language = Some(Arc::from(info));
                Some(SourceStore::complete(text).map_err(invalid)?.snapshot())
            }
            InspectorContent::Source { snapshot } => Some(snapshot),
            InspectorContent::Table { table } => {
                let table = ctx.add_child(
                    reader_parent,
                    TableView::new(
                        table,
                        TableViewOptions {
                            copy_bytes: self.copy_limit,
                            // The default queue bound would reject any
                            // admitted copy larger than itself.
                            event_bytes: EVENT_BYTES,
                            ..TableViewOptions::default()
                        },
                    ),
                )?;
                ctx.update(table, |table: &mut TableView| {
                    table.set_event_wake(self.wake.clone().expect("mounted wake"));
                    table.set_copy_enabled(self.allow_copy);
                    table.set_row_numbers(self.row_numbers);
                })?;
                self.stage = Stage::Table {
                    table,
                    detail: Detail::None,
                };
                None
            }
            InspectorContent::Link {
                label,
                original,
                resolved,
                allow_open,
            } => {
                self.full_copy = Some(Arc::from(resolved.as_deref().unwrap_or(&original)));
                if allow_open {
                    self.open_url = resolved.clone();
                }
                let text = format!(
                    "Label:\n{label}\n\nOriginal URL:\n{original}\n\nResolved URL:\n{}",
                    resolved.as_deref().unwrap_or("Unresolved")
                );
                self.source_options.language = None;
                Some(SourceStore::complete(text).map_err(invalid)?.snapshot())
            }
        };
        if let Some(source) = pending {
            let text =
                ctx.add_child(reader_parent, Text::new("Preparing…").with_focusable(true))?;
            self.stage = Stage::Preparing { source, text };
            self.submit(ctx)?;
        }
        // The status row shows a prompt or the outcome of an action, and
        // hides otherwise.
        let status = ctx.add_child(body, Text::new(""))?;
        ctx.set_layout_override(
            status.into(),
            Layout::column().flex_horizontal(1).fixed_height(1).into(),
        )?;
        ctx.set_hidden(status.into(), true)?;
        self.status = Some(status);
        Ok(())
    }
    fn poll(&mut self, ctx: &mut dyn Context) -> Result<Option<Duration>> {
        if self.owner.wake()? == WakeOutcome::Expired {
            self.lane = None;
            ctx.remove_after_dispatch(ctx.node_id())?;
            return Ok(None);
        }
        // A retained copy keeps later table events queued in order, but it
        // does not hold back source preparation.
        if let Some(text) = self.pending_copy.take() {
            self.emit_copy(text)?;
        }
        self.drain_table(ctx)?;
        if let Some(result) = self.lane.as_ref().and_then(WorkHandle::take_completed) {
            if let Some(lane) = &self.lane {
                lane.acknowledge(None);
            }
            if result.tags.generation != self.generation {
                return Ok(None);
            }
            let search_result = result.search;
            if matches!(self.search, Search::Running(_)) {
                self.search = Search::Idle;
                if let (Some(source), Some(matches)) = (self.source_reader(), search_result) {
                    match matches {
                        Ok(SearchOutput::Source(matches)) => {
                            let count = matches.ranges.len();
                            let complete = matches.complete;
                            ctx.with_widget_mut(source, |source: &mut MarkdownSource, _| {
                                source.publish_matches(matches).map_err(invalid)
                            })?;
                            self.search = Search::Fresh;
                            self.show_status(
                                ctx,
                                format!(
                                    "{count} matches{}",
                                    if complete { "" } else { " (partial coverage)" }
                                ),
                            )?;
                        }
                        Err(error) => self.show_status(ctx, error)?,
                        _ => {}
                    }
                } else if let Err(error) = &result.result {
                    self.report(ctx, NoticePost::error(format!("Search failed: {error}")))?;
                }
                return Ok(None);
            }
            match result.result {
                Ok(PreparedView::Source(prepared)) => {
                    // Only a preparation waits for a reader.
                    if !matches!(
                        self.stage,
                        Stage::Preparing { .. }
                            | Stage::Table {
                                detail: Detail::Loading(_),
                                ..
                            }
                    ) {
                        return Ok(None);
                    }
                    let was_focused = self
                        .focus_target()
                        .is_some_and(|node| ctx.is_on_focus_path(node));
                    let source = MarkdownSource::from_prepared(*prepared);
                    let limited = source.syntax_limited();
                    let parent = self.reader_parent.expect("mounted reader parent");
                    let reader = ctx.add_child(parent, source)?;
                    let (stage, replaced) = match mem::replace(&mut self.stage, Stage::Unmounted) {
                        Stage::Table {
                            table,
                            detail: Detail::Loading(display),
                        } => (
                            Stage::Table {
                                table,
                                detail: Detail::Shown { reader, display },
                            },
                            Replaced::Hide(table.into()),
                        ),
                        Stage::Preparing { source, text } => (
                            Stage::Source {
                                reader,
                                display: source,
                            },
                            Replaced::Remove(text.into()),
                        ),
                        stage => (stage, Replaced::None),
                    };
                    self.stage = stage;
                    match replaced {
                        Replaced::Hide(node) => {
                            ctx.set_hidden(node, true)?;
                        }
                        Replaced::Remove(node) => ctx.remove_subtree(node)?,
                        Replaced::None => {}
                    }
                    if was_focused {
                        ctx.set_focus(reader.into())?;
                    }
                    self.apply_reveal(ctx)?;
                    self.show_status(
                        ctx,
                        if limited {
                            "Plain text · syntax limit"
                        } else {
                            ""
                        },
                    )?;
                }
                Ok(PreparedView::Rendered(_)) => {}
                Err(error) => {
                    let message = format!("Preparation failed: {error}");
                    match &mut self.stage {
                        Stage::Preparing { text, .. } => {
                            let text = *text;
                            ctx.update(text, |text: &mut Text| text.set_text(message.clone()))?;
                            self.stage = Stage::Failed { text };
                        }
                        Stage::Table { detail, .. } => *detail = Detail::None,
                        _ => {}
                    }
                    self.report(ctx, NoticePost::error(message))?;
                }
            }
        }
        Ok(None)
    }
    fn on_unmount(&mut self, _ctx: &mut dyn Context) {
        self.lane = None;
    }
    fn key_outcome(&self, key: Key, _ctx: &dyn ViewContext) -> EventOutcome {
        if self.prompt.is_some()
            && !key.mods.ctrl
            && !key.mods.alt
            && matches!(
                key.key,
                KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Enter | KeyCode::Esc
            )
        {
            EventOutcome::Handle
        } else {
            EventOutcome::Ignore
        }
    }
    fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        let Event::Key(key) = event else {
            return Ok(if matches!(event, Event::Mouse(_)) {
                EventOutcome::Handle
            } else {
                EventOutcome::Ignore
            });
        };
        if self.key_outcome(*key, ctx) == EventOutcome::Ignore {
            return Ok(EventOutcome::Ignore);
        }
        if key.key == KeyCode::Esc {
            self.dismiss(ctx)?;
            return Ok(EventOutcome::Handle);
        }
        let prompt = self.prompt.as_mut().expect("prompt key");
        match key.key {
            KeyCode::Backspace => {
                prompt.value.pop();
            }
            KeyCode::Char(ch) if prompt.value.len() + ch.len_utf8() <= 4096 => {
                prompt.value.push(ch)
            }
            KeyCode::Enter => {
                let prompt = self.prompt.take().expect("prompt");
                let status = match prompt.kind {
                    PromptKind::Line => {
                        let line = match prompt.value.parse::<usize>() {
                            Ok(line) if line > 0 => line,
                            _ => {
                                self.prompt = Some(prompt);
                                self.show_status(ctx, "Enter a one-based line number")?;
                                return Ok(EventOutcome::Handle);
                            }
                        };
                        if let Some(source) = self.source_reader() {
                            ctx.with_widget_mut(source, |source: &mut MarkdownSource, ctx| {
                                source.jump_line(ctx, line);
                                Ok(())
                            })?;
                        }
                        format!("Line {line}")
                    }
                    PromptKind::Search => {
                        if self.source_reader().is_some() {
                            self.search = Search::Running(WorkSearch {
                                query: SearchQuery {
                                    text: prompt.value.clone(),
                                    ..SearchQuery::default()
                                },
                                generation: self.generation + 1,
                                limits: SearchLimits::default(),
                            });
                            self.submit(ctx)?;
                        }
                        format!("Find: {}", prompt.value)
                    }
                };
                self.restore_focus(ctx)?;
                self.show_status(ctx, status)?;
                return Ok(EventOutcome::Handle);
            }
            _ => {}
        }
        let prompt = self.prompt.as_ref().expect("prompt retained");
        self.show_status(
            ctx,
            format!(
                "{}: {}",
                if matches!(prompt.kind, PromptKind::Search) {
                    "Find"
                } else {
                    "Line"
                },
                prompt.value
            ),
        )?;
        Ok(EventOutcome::Handle)
    }
}

#[cfg(test)]
mod tests {
    use canopy::{runtime::TurnInput, testing::harness::Harness};

    use super::*;
    use crate::executor::{ExecutorOptions, ManualExecutor};

    struct Owner {
        inspector: Option<InspectorHandle>,
    }
    impl Widget for Owner {
        // The inspector mounts in its owner, over the owner's own drawing.
        fn layout(&self) -> Layout {
            Layout::fill().direction(Direction::Stack)
        }
        fn name(&self) -> NodeName {
            NodeName::convert("inspector_owner")
        }
        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            true
        }
        fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
            render.fill("text", ctx.view().outer_rect_local(), '~')
        }
        fn on_unmount(&mut self, _ctx: &mut dyn Context) {
            if let Some(inspector) = &self.inspector {
                inspector.wake().expect("wake overlay during owner unmount");
            }
        }
    }
    struct TestRoot;
    impl Widget for TestRoot {
        fn layout(&self) -> Layout {
            Layout::fill().direction(Direction::Stack)
        }
        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            ctx.add_child(ctx.node_id(), Owner { inspector: None })?;
            Ok(())
        }
    }
    pub(super) fn fixture(
        content: InspectorContent,
    ) -> Result<(Harness, NodeId, InspectorHandle, ManualExecutor)> {
        let (executor, manual) = MarkdownExecutor::manual(ExecutorOptions::default());
        let mut harness = Harness::builder(TestRoot)
            .register::<Inspector>()
            .script("table-keys", "table_view.default_bindings()")
            .size(80, 24)
            .build()?;
        let owner = harness.find_nodes("**/inspector_owner/")?[0];
        let handle = harness.canopy.with_context(owner, |ctx| {
            ctx.with_widget_mut(owner, |owner: &mut Owner, ctx| {
                let handle = Inspector::open(ctx, executor, content)?;
                owner.inspector = Some(handle.clone());
                Ok(handle)
            })
        })?;
        harness.canopy.turn(TurnInput::Prepare)?;
        Ok((harness, owner, handle, manual))
    }
    pub(super) fn source() -> InspectorContent {
        InspectorContent::Source {
            snapshot: SourceStore::complete("first\nsecond\n").unwrap().snapshot(),
        }
    }
    #[test]
    fn the_inspector_covers_its_owner_between_controls_and_in_empty_reader_rows() -> Result<()> {
        let (mut harness, owner, handle, _) = fixture(source())?;
        harness.render()?;
        let (owner, inspector) = harness.canopy.with_root_context(|ctx| {
            Ok((
                ctx.view_of(owner).unwrap().outer,
                ctx.view_of(handle.node.into()).unwrap().outer,
            ))
        })?;
        assert_eq!(
            inspector, owner,
            "the inspector fills its owner, and only it"
        );
        for row in harness.tbuf().lines() {
            assert!(
                !row.contains('~'),
                "the owner's drawing leaked through the inspector: {row}"
            );
        }
        Ok(())
    }

    #[test]
    fn owner_removal_reclaims_the_inspector_without_a_timer() -> Result<()> {
        let (mut harness, owner, handle, _) = fixture(source())?;
        harness
            .canopy
            .with_root_context(|ctx| ctx.remove_subtree(owner))?;
        harness.canopy.turn(TurnInput::Prepare)?;
        assert!(harness.find_nodes("**/markdown_inspector/")?.is_empty());
        assert_eq!(handle.wake()?, WakeOutcome::Expired);
        Ok(())
    }
    #[test]
    fn rolled_back_owner_removal_keeps_the_modal_alive() -> Result<()> {
        let (mut harness, owner, handle, _) = fixture(source())?;
        let result = harness.canopy.with_root_context(|ctx| {
            ctx.edit_structure(&mut |ctx| {
                ctx.remove_subtree(owner)?;
                Err(Error::Invalid("rollback fixture".into()))
            })
        });
        assert!(result.is_err());
        harness.canopy.turn(TurnInput::Prepare)?;
        assert_eq!(harness.find_nodes("**/markdown_inspector/")?.len(), 1);
        assert_ne!(handle.wake()?, WakeOutcome::Expired);
        harness.key(KeyCode::Esc)?;
        assert_eq!(handle.take_events(2), vec![InspectorEvent::Close]);
        Ok(())
    }
    #[test]
    fn hiding_and_detaching_owner_preserve_node_lifetime_inspector() -> Result<()> {
        let (mut harness, owner, handle, _) = fixture(source())?;
        harness.canopy.with_root_context(|ctx| {
            ctx.set_hidden(owner, true)?;
            ctx.detach(owner)
        })?;
        handle.wake()?;
        harness.canopy.turn(TurnInput::Prepare)?;
        // The inspector travels with its detached owner, and lives on.
        assert_ne!(handle.wake()?, WakeOutcome::Expired);
        harness.canopy.with_root_context(|ctx| {
            let root = ctx.root_id();
            ctx.attach(root, owner)?;
            ctx.set_hidden(owner, false)
        })?;
        harness.canopy.turn(TurnInput::Prepare)?;
        assert_eq!(harness.find_nodes("**/markdown_inspector/")?.len(), 1);
        Ok(())
    }
    #[test]
    fn loading_overlay_closes_and_releases_queued_work() -> Result<()> {
        let (mut harness, _, handle, manual) = fixture(InspectorContent::Code {
            info: "rust".into(),
            text: Arc::from("let x = 1;\n"),
        })?;
        harness.key(KeyCode::Esc)?;
        assert_eq!(handle.take_events(1), vec![InspectorEvent::Close]);
        harness.canopy.with_root_context(|ctx| handle.close(ctx))?;
        assert!(!manual.run_next());
        assert!(harness.find_nodes("**/markdown_inspector/")?.is_empty());
        Ok(())
    }
    #[test]
    fn a_canceled_search_reports_as_a_notice_and_clears_the_status() -> Result<()> {
        let mut store = SourceStore::receiving();
        store.append("one\ntwo\n").unwrap();
        let (mut harness, _, handle, manual) = fixture(InspectorContent::Source {
            snapshot: store.snapshot(),
        })?;
        assert!(manual.run_next());
        harness.canopy.turn(TurnInput::Prepare)?;
        let status = |harness: &mut Harness| -> Result<bool> {
            harness.canopy.with_context(handle.node, |ctx| {
                let status = ctx.with_widget(handle.node, |inspector: &Inspector| {
                    Ok(NodeId::from(inspector.status.expect("a status row")))
                })?;
                Ok(ctx.view_of(status).is_some_and(|view| view.outer.h > 0))
            })
        };
        harness.canopy.with_context(handle.node, |ctx| {
            ctx.with_widget_mut(handle.node, |inspector: &mut Inspector, ctx| {
                inspector.search(ctx)
            })
        })?;
        harness.render()?;
        assert!(status(&mut harness)?, "the prompt shows in the status row");
        harness.canopy.with_context(handle.node, |ctx| {
            ctx.with_widget_mut(handle.node, |inspector: &mut Inspector, ctx| {
                inspector.dismiss(ctx)
            })
        })?;
        harness.render()?;
        assert!(!status(&mut harness)?, "the status row clears");
        let notice = harness.canopy.notices().last().cloned().expect("a notice");
        assert_eq!(notice.message, "Search canceled");
        Ok(())
    }
    #[test]
    fn pinned_source_copy_is_exact_and_worker_prepared() -> Result<()> {
        let mut store = SourceStore::receiving();
        store.append("é\r\n\tend\n").unwrap();
        let pinned = store.snapshot();
        let (mut harness, _, handle, manual) =
            fixture(InspectorContent::Source { snapshot: pinned })?;
        store.append("new").unwrap();
        assert!(manual.run_next());
        harness.canopy.turn(TurnInput::Prepare)?;
        harness.canopy.with_context(handle.node, |ctx| {
            ctx.with_widget_mut(handle.node, |inspector: &mut Inspector, ctx| {
                inspector.copy_all(ctx)
            })
        })?;
        assert_eq!(
            handle.take_events(8),
            vec![InspectorEvent::CopySource {
                text: Arc::from("é\r\n\tend\n"),
                range: 0..9,
            }]
        );
        assert!(
            !manual.run_next(),
            "the owner serializes the frozen copy once"
        );
        Ok(())
    }
    #[test]
    fn source_copy_admission_preserves_requests_and_rejects_mailbox_overflow() -> Result<()> {
        let (mut harness, _, handle, _) = fixture(InspectorContent::Code {
            info: String::new(),
            text: Arc::from(""),
        })?;
        harness.canopy.with_context(handle.node, |ctx| {
            ctx.with_widget_mut(handle.node, |inspector: &mut Inspector, ctx| {
                for index in 0..4 {
                    inspector.full_copy = Some(Arc::from(
                        char::from(b'a' + index)
                            .to_string()
                            .repeat(DEFAULT_COPY_BYTES),
                    ));
                    inspector.copy_all(ctx)?;
                }
                inspector.full_copy = Some(Arc::from("e".repeat(DEFAULT_COPY_BYTES)));
                assert!(
                    inspector
                        .copy_all(ctx)
                        .unwrap_err()
                        .to_string()
                        .contains("queue is full")
                );
                Ok(())
            })
        })?;
        let first = handle.take_events(EVENT_COUNT);
        assert_eq!(first.len(), 4);
        for (index, event) in first.into_iter().enumerate() {
            let InspectorEvent::CopySource { text, range } = event else {
                panic!("copy event")
            };
            assert_eq!(range, 0..DEFAULT_COPY_BYTES);
            assert_eq!(text.len(), DEFAULT_COPY_BYTES);
            assert!(text.bytes().all(|byte| byte == b'a' + index as u8));
        }
        // A rejected request can be retried after the owner releases capacity.
        harness.canopy.with_context(handle.node, |ctx| {
            ctx.with_widget_mut(handle.node, |inspector: &mut Inspector, ctx| {
                inspector.copy_all(ctx)
            })
        })?;
        let last = handle.take_events(EVENT_COUNT);
        assert_eq!(last.len(), 1);
        let InspectorEvent::CopySource { text, .. } = &last[0] else {
            panic!("copy event")
        };
        assert_eq!(text.len(), DEFAULT_COPY_BYTES);
        assert!(text.bytes().all(|byte| byte == b'e'));
        Ok(())
    }
    #[test]
    fn configured_copy_limit_never_admits_output_larger_than_the_mailbox() -> Result<()> {
        let (executor, _) = MarkdownExecutor::manual(ExecutorOptions::default());
        let mut harness = Harness::builder(TestRoot)
            .register::<Inspector>()
            .size(80, 24)
            .build()?;
        let owner = harness.find_nodes("**/inspector_owner/")?[0];
        let handle = harness.canopy.with_context(owner, |ctx| {
            Inspector::open_configured(
                ctx,
                owner,
                executor,
                InspectorContent::Code {
                    info: String::new(),
                    text: Arc::from(""),
                },
                InspectorOptions {
                    allow_copy: true,
                    copy_limit: usize::MAX,
                    syntax_limit: 0,
                    row_numbers: true,
                    centered: false,
                },
            )
        })?;
        harness.canopy.turn(TurnInput::Prepare)?;
        for bytes in [EVENT_BYTES, EVENT_BYTES + 1] {
            let admission = harness.canopy.with_context(handle.node, |ctx| {
                ctx.with_widget_mut(handle.node, |inspector: &mut Inspector, ctx| {
                    assert_eq!(inspector.copy_limit, EVENT_BYTES);
                    inspector.full_copy = Some(Arc::from("x".repeat(bytes)));
                    inspector.copy_all(ctx)
                })
            });
            let events = handle.take_events(EVENT_COUNT);
            if bytes == EVENT_BYTES {
                admission?;
                assert_eq!(events.len(), 1);
                let InspectorEvent::CopySource { text, .. } = &events[0] else {
                    panic!("copy event")
                };
                assert_eq!(text.len(), EVENT_BYTES);
            } else {
                assert!(admission.unwrap_err().to_string().contains("Copy exceeds"));
                assert!(events.is_empty());
                harness.canopy.with_root_context(|ctx| {
                    ctx.with_widget(handle.node, |inspector: &Inspector| {
                        assert!(
                            inspector
                                .request_source_copy(inspector.full_copy.clone().unwrap(), 0..1)
                                .unwrap_err()
                                .to_string()
                                .contains("queue is full")
                        );
                        Ok(())
                    })
                })?;
            }
            harness.canopy.with_root_context(|ctx| {
                ctx.with_widget(handle.node, |inspector: &Inspector| {
                    assert!(inspector.pending_copy.is_none());
                    Ok(())
                })
            })?;
        }
        Ok(())
    }
    #[test]
    fn prompt_escape_does_not_dismiss_and_admission_matches() -> Result<()> {
        let (mut harness, _, handle, manual) = fixture(source())?;
        assert!(manual.run_next());
        harness.canopy.turn(TurnInput::Prepare)?;
        harness.key(Key::parse_spec("ctrl-f")?)?;
        harness.type_text("second")?;
        harness.key(KeyCode::Esc)?;
        assert!(handle.take_events(4).is_empty());
        harness.key(KeyCode::Esc)?;
        assert_eq!(handle.take_events(4), vec![InspectorEvent::Close]);
        Ok(())
    }
    #[test]
    fn mailbox_limits_preserve_complete_requests() {
        let mut mailbox = Mailbox::default();
        assert!(
            mailbox
                .push(InspectorEvent::CopyText("x".repeat(EVENT_BYTES + 1)))
                .is_err()
        );
        assert!(mailbox.events.is_empty());
        for _ in 0..EVENT_COUNT {
            mailbox.push(InspectorEvent::Close).unwrap();
        }
        assert!(mailbox.push(InspectorEvent::Close).is_err());
        assert_eq!(mailbox.take(1), vec![InspectorEvent::Close]);
        mailbox.push(InspectorEvent::Close).unwrap();
    }
}

#[cfg(test)]
mod interaction_tests {
    #[cfg(feature = "syntax")]
    use canopy::testing::harness::Harness;
    use canopy::{commands::CommandTarget, input::key, runtime::TurnInput};

    use super::{tests::fixture, *};

    #[test]
    #[cfg(feature = "syntax")]
    fn code_inspector_uses_shared_fence_grammar_resolution() -> Result<()> {
        use canopy::style::PartialStyle;

        // The initial caret restyles byte zero; inspect a different keyword.
        for (info, text, token, highlighted) in [
            (
                "rust,ignore",
                "fn main() { let value = 42; }\n",
                "let",
                true,
            ),
            (
                "luau",
                "local value: number = 42\nreturn value\n",
                "return",
                true,
            ),
            (
                "Python extra words",
                "def main(): return 42\n",
                "return",
                true,
            ),
            ("C++", "int main() { return 0; }\n", "return", true),
            (
                "nosuchlang",
                "fn main() { let value = 42; }\n",
                "let",
                false,
            ),
        ] {
            let (mut harness, _, handle, manual) = fixture(InspectorContent::Code {
                info: info.into(),
                text: Arc::from(text),
            })?;
            assert!(manual.run_next());
            harness.canopy.turn(TurnInput::Prepare)?;
            harness.render()?;
            let keyword = harness.canopy.style().resolve("syntax/keyword/plain");
            assert_eq!(
                harness
                    .tbuf()
                    .contains_text_style(token, &PartialStyle::new().fg(keyword.fg)),
                highlighted,
                "fence info {info:?}"
            );
            harness.with_unique(|source: &mut MarkdownSource, _| {
                assert_eq!(source.options().language.as_deref(), Some(info));
                assert_eq!(source.source_text().as_ref(), text);
                Ok(())
            })?;
            assert!(harness.canopy.with_root_context(|ctx| handle.ready(ctx))?);
            assert!(!manual.run_next());
        }
        Ok(())
    }

    #[test]
    #[cfg(feature = "syntax")]
    fn code_inspector_recolors_across_palettes_without_repreparation() -> Result<()> {
        use canopy::style::{PartialStyle, themes};

        let (mut harness, _, handle, manual) = fixture(InspectorContent::Code {
            info: "rust".into(),
            text: Arc::from("fn main() { let answer = 42; }\n"),
        })?;
        assert!(manual.run_next());
        harness.canopy.turn(TurnInput::Prepare)?;
        let identity = |harness: &mut Harness| {
            harness.with_unique(|source: &mut MarkdownSource, ctx| {
                Ok((
                    ctx.node_id(),
                    source.source_text().as_ptr(),
                    source.epoch(),
                    source.revision(),
                    source.prepared_width(),
                    source.derived_bytes(),
                    ctx.view().canvas,
                ))
            })
        };
        let prepared_identity = identity(&mut harness)?;
        let mut foregrounds = Vec::new();
        for palette in [
            themes::default_dark(),
            themes::solarized_light(),
            themes::default_dark(),
        ] {
            harness.canopy.set_theme(palette);
            harness.render()?;
            let keyword = harness.canopy.style().resolve("syntax/keyword/plain");
            foregrounds.push(keyword.fg.clone());
            // Keep the syntax oracle outside the initial caret cell.
            assert!(
                harness
                    .tbuf()
                    .contains_text_style("let", &PartialStyle::new().fg(keyword.fg))
            );
            assert_eq!(identity(&mut harness)?, prepared_identity);
            assert!(harness.canopy.with_root_context(|ctx| handle.ready(ctx))?);
            assert!(
                !manual.run_next(),
                "a palette switch must not schedule source preparation"
            );
        }
        assert_ne!(foregrounds[0], foregrounds[1]);
        assert_eq!(foregrounds[0], foregrounds[2]);
        Ok(())
    }

    #[test]
    fn readiness_tracks_worker_publication_without_polling_timers() -> Result<()> {
        let snapshot = SourceStore::complete("source text").unwrap().snapshot();
        let (mut harness, _, handle, manual) = fixture(InspectorContent::Source { snapshot })?;
        harness.canopy.with_root_context(|ctx| {
            assert!(!handle.ready(ctx)?);
            Ok(())
        })?;
        assert!(manual.run_next());
        harness.canopy.turn(TurnInput::Prepare)?;
        harness.canopy.with_root_context(|ctx| {
            assert!(handle.ready(ctx)?);
            assert!(handle.resource_bytes(ctx)? >= "source text".len());
            Ok(())
        })?;
        harness.key(Key::parse_spec("ctrl-f")?)?;
        harness.type_text("text")?;
        harness.key(key::KeyCode::Enter)?;
        harness.canopy.with_root_context(|ctx| {
            assert!(!handle.ready(ctx)?);
            Ok(())
        })?;
        assert!(manual.run_next());
        harness.canopy.turn(TurnInput::Prepare)?;
        harness.canopy.with_root_context(|ctx| {
            assert!(handle.ready(ctx)?);
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn queued_line_reveal_applies_after_source_preparation() -> Result<()> {
        let snapshot = SourceStore::complete("a\r\nneedle\n").unwrap().snapshot();
        let (mut harness, _, handle, manual) = fixture(InspectorContent::Source { snapshot })?;
        harness
            .canopy
            .with_root_context(|ctx| handle.reveal_line(ctx, 2))?;
        assert!(manual.run_next());
        harness.canopy.turn(TurnInput::Prepare)?;
        harness.with_unique(|source: &mut MarkdownSource, _| {
            assert_eq!(source.source_anchor().byte, 3);
            Ok(())
        })?;
        harness
            .canopy
            .with_root_context(|ctx| handle.reveal_source_byte(ctx, 5))?;
        harness.with_unique(|source: &mut MarkdownSource, _| {
            assert_eq!(source.source_anchor().byte, 5);
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn prompt_submission_reports_its_own_operation() -> Result<()> {
        let snapshot = SourceStore::complete("a\nb\nc\n").unwrap().snapshot();
        let (mut harness, _, _, manual) = fixture(InspectorContent::Source { snapshot })?;
        assert!(manual.run_next());
        harness.canopy.turn(TurnInput::Prepare)?;
        harness.key(':')?;
        harness.type_text("2")?;
        harness.key(key::KeyCode::Enter)?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("Line 2"));
        assert!(!harness.tbuf().contains_text("Find: 2"));

        harness.key(Key::parse_spec("ctrl-f")?)?;
        harness.type_text("b")?;
        harness.key(key::KeyCode::Enter)?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("Find: b"));
        Ok(())
    }

    #[test]
    fn source_search_is_worker_prepared_and_escape_clears_it_first() -> Result<()> {
        let snapshot = SourceStore::complete("first\nneedle\nlast\nneedle\n")
            .unwrap()
            .snapshot();
        let (mut harness, _, handle, manual) = fixture(InspectorContent::Source { snapshot })?;
        assert!(manual.run_next());
        harness.canopy.turn(TurnInput::Prepare)?;
        harness.key(key::Key::parse_spec("ctrl-f")?)?;
        harness.type_text("needle")?;
        harness.key(key::KeyCode::Enter)?;
        assert!(manual.run_next());
        harness.canopy.turn(TurnInput::Prepare)?;
        harness.with_unique(|source: &mut MarkdownSource, _| {
            assert_eq!(source.search_matches(), 2);
            assert_eq!(source.source_anchor().byte, 0);
            Ok(())
        })?;
        harness.key(key::KeyCode::F(3))?;
        harness.with_unique(|source: &mut MarkdownSource, _| {
            assert_eq!(source.source_anchor().byte, 6);
            Ok(())
        })?;
        harness.key(key::KeyCode::F(3))?;
        harness.with_unique(|source: &mut MarkdownSource, _| {
            assert_eq!(source.source_anchor().byte, 18);
            Ok(())
        })?;
        harness.key(key::KeyCode::Esc)?;
        assert!(handle.take_events(4).is_empty());
        harness.key(key::KeyCode::Esc)?;
        assert_eq!(handle.take_events(4), vec![InspectorEvent::Close]);
        Ok(())
    }

    #[test]
    fn regression_a_failed_first_preparation_shows_its_error_and_is_ready() -> Result<()> {
        let (mut harness, _, handle, manual) = fixture(InspectorContent::Code {
            info: "rust".into(),
            text: Arc::from("let x = 1;\n"),
        })?;
        manual
            .start_next()
            .expect("the first preparation")
            .fail("boom");
        harness.canopy.turn(TurnInput::Prepare)?;
        harness.render()?;
        assert!(harness.canopy.with_root_context(|ctx| handle.ready(ctx))?);
        assert!(!harness.tbuf().contains_text("Preparing"));
        assert!(harness.tbuf().contains_text("boom"));
        harness.canopy.with_context(handle.node, |ctx| {
            for call in [Inspector::call_copy_all(), Inspector::call_search()] {
                let status = ctx
                    .command_status(&call.with_target(CommandTarget::Exact(handle.node.into())))?;
                assert_ne!(status, CommandStatus::Enabled);
            }
            Ok(())
        })?;
        harness.key(KeyCode::Esc)?;
        assert_eq!(handle.take_events(4), vec![InspectorEvent::Close]);
        Ok(())
    }

    #[test]
    fn link_open_requires_explicit_action_and_uses_pinned_url() -> Result<()> {
        let (mut harness, _, handle, manual) = fixture(InspectorContent::Link {
            label: "A full label".into(),
            original: "../target".into(),
            resolved: Some("https://example.test/target".into()),
            allow_open: true,
        })?;
        assert!(handle.take_events(4).is_empty());
        assert!(manual.run_next());
        harness.canopy.turn(TurnInput::Prepare)?;
        assert!(handle.take_events(4).is_empty());
        harness.key(key::Key::parse_spec("ctrl-o")?)?;
        assert_eq!(handle.take_events(4), vec![InspectorEvent::Open]);
        Ok(())
    }

    #[test]
    fn disabled_clipboard_disables_command_admission() -> Result<()> {
        let (mut harness, _, handle, _) = fixture(InspectorContent::Code {
            info: "".into(),
            text: Arc::from("code"),
        })?;
        harness
            .canopy
            .with_root_context(|ctx| handle.set_capabilities(ctx, false, 10))?;
        harness.canopy.with_context(handle.node, |ctx| {
            assert_eq!(
                ctx.command_status(
                    &Inspector::call_copy_all()
                        .with_target(CommandTarget::Exact(handle.node.into()))
                )?
                .label(),
                "disabled"
            );
            Ok(())
        })?;
        assert!(handle.take_events(4).is_empty());
        Ok(())
    }
}

#[cfg(test)]
mod table_tests {
    use canopy::{input::key::KeyCode, runtime::TurnInput, testing::harness::Harness};
    use canopy_widgets::table::{
        self, TableCell, TableColumn, TableData, TableLayoutOptions, TableRow,
    };

    use super::{tests::fixture, *};

    fn prepared(dataset: &str, revision: u64, value: &str) -> Arc<PreparedTable> {
        let data = TableData::new(
            dataset,
            revision,
            vec![TableColumn::new("column", "Header")],
            vec![TableRow::new("row", vec![TableCell::plain(value)])],
        )
        .unwrap();
        Arc::new(table::prepare(Arc::new(data), TableLayoutOptions::default()).unwrap())
    }
    /// Open `table` centered, and return the table's span and the
    /// inspector's.
    fn centered_spans(table: Arc<PreparedTable>) -> Result<((i32, i32), (i32, i32))> {
        let (mut harness, _, handle, _) = fixture(InspectorContent::Table { table })?;
        harness
            .canopy
            .with_context(handle.node, |ctx| handle.set_centered(ctx, true))?;
        harness.render()?;
        harness.canopy.with_root_context(|ctx| {
            let table = ctx.with_widget(handle.node, |inspector: &Inspector| {
                match inspector.stage.table() {
                    Some(table) => Ok(NodeId::from(table)),
                    _ => Err(Error::Invalid("the inspector shows a table".into())),
                }
            })?;
            let span = |node: NodeId| {
                let rect = ctx.view_of(node).unwrap().outer;
                (rect.tl.x, rect.tl.x + rect.w as i32)
            };
            Ok((span(table), span(handle.node.into())))
        })
    }
    #[test]
    fn a_centered_inspector_centers_a_narrow_table_and_fills_with_a_wide_one() -> Result<()> {
        let (table, inspector) = centered_spans(prepared("table", 1, "cell"))?;
        assert!(
            table.0 > inspector.0,
            "a narrow table moves in from the left"
        );
        assert_eq!(table.1, inspector.1, "and reaches the right edge");
        let columns = (0..8)
            .map(|i| TableColumn::new(format!("c{i}"), format!("column {i}")))
            .collect();
        let cells = (0..8)
            .map(|_| TableCell::plain("a value of some width"))
            .collect();
        let data = TableData::new("wide", 1, columns, vec![TableRow::new("row", cells)]).unwrap();
        let wide = Arc::new(table::prepare(Arc::new(data), TableLayoutOptions::default()).unwrap());
        let (table, inspector) = centered_spans(wide)?;
        assert_eq!(
            table, inspector,
            "a table wider than the inspector fills it"
        );
        Ok(())
    }
    #[test]
    fn the_reader_fills_the_inspector_until_a_status_takes_the_last_row() -> Result<()> {
        let (mut harness, _, handle, _) = fixture(InspectorContent::Table {
            table: prepared("table", 1, "cell"),
        })?;
        harness.render()?;
        let rows = |harness: &mut Harness| {
            harness.canopy.with_root_context(|ctx| {
                let (reader, status) = ctx.with_widget(handle.node, |inspector: &Inspector| {
                    Ok((
                        inspector.reader_parent.unwrap(),
                        NodeId::from(inspector.status.unwrap()),
                    ))
                })?;
                let inspector = ctx.view_of(handle.node.into()).unwrap().outer;
                let reader = ctx.view_of(reader).unwrap().outer;
                let status = ctx.view_of(status).map(|view| view.outer);
                Ok((inspector, reader, status))
            })
        };
        let (inspector, reader, status) = rows(&mut harness)?;
        assert_eq!(reader, inspector, "no frame or buttons surround the table");
        assert!(status.is_none_or(|status| status.h == 0), "{status:?}");

        harness.canopy.with_root_context(|ctx| {
            ctx.with_widget_mut(handle.node, |inspector: &mut Inspector, ctx| {
                inspector.show_status(ctx, "Copied")
            })
        })?;
        harness.render()?;
        let (inspector, reader, status) = rows(&mut harness)?;
        let status = status.expect("the status shows");
        assert_eq!(status.h, 1);
        assert_eq!(reader.h, inspector.h - 1);
        assert_eq!(
            i64::from(status.tl.y),
            i64::from(inspector.tl.y) + i64::from(inspector.h) - 1,
            "the status takes the last row"
        );
        Ok(())
    }

    #[test]
    fn routed_copy_preserves_table_rectangle_selection() -> Result<()> {
        let data = TableData::new(
            "table",
            1,
            vec![
                TableColumn::new("stage", "Stage"),
                TableColumn::new("state", "State"),
            ],
            vec![
                TableRow::new(
                    "source",
                    vec![TableCell::plain("Source"), TableCell::plain("ready")],
                ),
                TableRow::new(
                    "parse",
                    vec![TableCell::plain("Parse"), TableCell::plain("ready")],
                ),
            ],
        )
        .unwrap();
        let table =
            Arc::new(table::prepare(Arc::new(data), TableLayoutOptions::default()).unwrap());
        let (mut harness, _, handle, _) = fixture(InspectorContent::Table { table })?;
        harness.key(Key::parse_spec("shift-Right")?)?;
        harness.key(Key::parse_spec("shift-Down")?)?;
        harness.key('y')?;
        assert_eq!(
            handle.take_events(4),
            vec![InspectorEvent::CopyText(
                "Source\tready\nParse\tready\n".into()
            )]
        );
        Ok(())
    }

    #[test]
    fn escape_clears_a_table_selection_before_it_closes_the_inspector() -> Result<()> {
        let (mut harness, _, handle, _) = fixture(InspectorContent::Table {
            table: prepared("table", 1, "cell"),
        })?;
        harness.key('V')?;
        harness.key(KeyCode::Esc)?;
        assert!(handle.take_events(4).is_empty());
        harness.with_unique(|table: &mut TableView, _| {
            assert!(table.selection().is_empty());
            Ok(())
        })?;
        harness.key(KeyCode::Esc)?;
        assert_eq!(handle.take_events(4), vec![InspectorEvent::Close]);
        Ok(())
    }

    #[test]
    fn colon_opens_the_coordinate_prompt_of_a_table() -> Result<()> {
        let (mut harness, _, handle, _) = fixture(InspectorContent::Table {
            table: prepared("table", 1, "cell"),
        })?;
        harness.key(':')?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("Go to row,column:"));
        harness.key(KeyCode::Esc)?;
        harness.render()?;
        assert!(!harness.tbuf().contains_text("Go to row,column:"));
        assert!(
            handle.take_events(4).is_empty(),
            "the prompt takes the first escape"
        );
        Ok(())
    }

    #[test]
    fn table_copy_above_the_default_table_queue_bound_reaches_the_owner() -> Result<()> {
        let value = "x".repeat(2 * 1024 * 1024);
        let (mut harness, _, handle, _) = fixture(InspectorContent::Table {
            table: prepared("table", 1, &value),
        })?;
        harness.key('y')?;
        assert_eq!(handle.take_events(4), vec![InspectorEvent::CopyText(value)]);
        Ok(())
    }

    #[test]
    fn table_copies_wait_for_mailbox_capacity_without_dropping_events() -> Result<()> {
        let (mut harness, _, handle, _) = fixture(InspectorContent::Table {
            table: prepared("table", 1, "cell"),
        })?;
        harness.canopy.with_context(handle.node, |ctx| {
            ctx.with_widget_mut(handle.node, |inspector: &mut Inspector, ctx| {
                for _ in 0..EVENT_COUNT {
                    inspector.mailbox.borrow_mut().push(InspectorEvent::Close)?;
                }
                let Some(table) = inspector.stage.table() else {
                    panic!("table reader")
                };
                ctx.with_widget_mut(table, |table: &mut TableView, ctx| {
                    table.copy_cell(ctx)?;
                    table.copy_cell(ctx)
                })?;
                inspector.drain_table(ctx)?;
                assert_eq!(inspector.pending_copy.as_deref(), Some("cell"));
                ctx.with_widget(table, |table: &TableView| {
                    assert_eq!(table.pending_events().0, 1);
                    Ok(())
                })
            })
        })?;
        assert_eq!(handle.take_events(EVENT_COUNT).len(), EVENT_COUNT);
        harness.canopy.turn(TurnInput::Prepare)?;
        assert_eq!(
            handle.take_events(EVENT_COUNT),
            vec![
                InspectorEvent::CopyText("cell".into()),
                InspectorEvent::CopyText("cell".into()),
            ]
        );
        Ok(())
    }

    #[test]
    fn cell_detail_is_pinned_and_escape_restores_updated_keyed_table() -> Result<()> {
        let (mut harness, _, handle, manual) = fixture(InspectorContent::Table {
            table: prepared("table", 1, "old\r\ncell"),
        })?;
        harness.key(KeyCode::Enter)?;
        harness.canopy.turn(TurnInput::Prepare)?;
        assert!(manual.run_next());
        harness.canopy.turn(TurnInput::Prepare)?;
        harness
            .canopy
            .with_root_context(|ctx| handle.publish_table(ctx, prepared("table", 2, "new")))?;
        harness.with_unique(|source: &mut MarkdownSource, _| {
            assert_eq!(&*source.source_text(), "old\r\ncell");
            Ok(())
        })?;
        harness.key(KeyCode::Esc)?;
        assert!(handle.take_events(4).is_empty());
        harness.with_unique(|table: &mut TableView, _| {
            assert_eq!(table.table().data().revision(), 2);
            assert_eq!(table.cursor().unwrap().row.as_ref(), "row");
            Ok(())
        })?;
        assert!(harness.find_nodes("**/markdown_source/")?.is_empty());
        harness.key(KeyCode::Esc)?;
        assert_eq!(handle.take_events(4), vec![InspectorEvent::Close]);
        Ok(())
    }
    #[test]
    fn escape_cancels_pending_cell_preparation_without_closing_modal() -> Result<()> {
        let (mut harness, _, handle, manual) = fixture(InspectorContent::Table {
            table: prepared("table", 1, "cell"),
        })?;
        harness.key(KeyCode::Enter)?;
        harness.canopy.turn(TurnInput::Prepare)?;
        harness.key(KeyCode::Esc)?;
        assert!(handle.take_events(4).is_empty());
        manual.run_until_idle();
        harness.canopy.turn(TurnInput::Prepare)?;
        assert!(harness.find_nodes("**/markdown_source/")?.is_empty());
        harness.key(KeyCode::Esc)?;
        assert_eq!(handle.take_events(4), vec![InspectorEvent::Close]);
        Ok(())
    }
    #[test]
    fn regression_a_failed_cell_detail_leaves_a_table_that_takes_keys() -> Result<()> {
        let (mut harness, _, handle, manual) = fixture(InspectorContent::Table {
            table: prepared("table", 1, "cell"),
        })?;
        harness.key(KeyCode::Enter)?;
        harness.canopy.turn(TurnInput::Prepare)?;
        manual
            .start_next()
            .expect("the detail preparation")
            .fail("boom");
        harness.canopy.turn(TurnInput::Prepare)?;
        harness.render()?;
        assert!(harness.canopy.with_root_context(|ctx| handle.ready(ctx))?);
        assert!(!harness.tbuf().contains_text("Preparing"));
        let notice = harness.canopy.notices().last().cloned().expect("a notice");
        assert!(notice.message.contains("boom"), "{}", notice.message);
        harness.key('y')?;
        assert_eq!(
            handle.take_events(4),
            vec![InspectorEvent::CopyText("cell".into())]
        );
        harness.key(KeyCode::Esc)?;
        assert_eq!(handle.take_events(4), vec![InspectorEvent::Close]);
        Ok(())
    }
    #[test]
    fn table_republication_rejects_a_different_dataset() -> Result<()> {
        let (mut harness, _, handle, _) = fixture(InspectorContent::Table {
            table: prepared("table", 1, "cell"),
        })?;
        assert!(
            harness
                .canopy
                .with_root_context(
                    |ctx| handle.publish_table(ctx, prepared("other", 2, "different"))
                )
                .is_err_and(|error| error.is_notice())
        );
        harness.with_unique(|table: &mut TableView, _| {
            assert_eq!(table.table().data().dataset().as_ref(), "table");
            Ok(())
        })?;
        Ok(())
    }
}
