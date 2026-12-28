//! Source-addressed Markdown semantics, independent of widgets and geometry.
use std::{borrow::Borrow, collections::HashMap, iter, mem, ops::Range, slice, sync::Arc};

pub use canopy_xmark::Alignment;
use canopy_xmark::{
    BlockQuoteKind, CodeBlockKind, DefaultParserCallbacks, EmbedKind, Event, Limits, LinkTarget,
    LinkType, Options, Parser, Resume, Tag, TailMark, TailWatch, front_matter_properties,
    percent_decode, split_destination, split_wikilink,
};

use crate::{source_store::SourceSnapshot, units::EditKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Bounds on semantic tree construction and rich table adaptation.
pub struct ParseLimits {
    /// Maximum parser events consumed during semantic construction.
    pub max_nodes: usize,
    /// Maximum nested parser containers and inline constructs.
    pub max_depth: usize,
    /// Maximum cells admitted to one rich table.
    pub max_table_cells: usize,
}
impl Default for ParseLimits {
    fn default() -> Self {
        Self {
            max_nodes: 100_000,
            max_depth: 128,
            max_table_cells: 100_000,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
/// The readable payload represented by one reading unit.
pub enum UnitKind {
    /// Readable prose, including literal provisional syntax.
    Prose,
    /// Parser-normalized code, selectable as one card.
    Code,
    /// A completed table with normalized cell values.
    Table,
    /// Exact source retained for inspection or literal presentation.
    Source,
    /// A logical separator with no decoration in copied text.
    Separator,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Semantic emphasis independent of terminal geometry and palette.
pub enum InlineRole {
    /// Emphasized inline text.
    Emphasis,
    /// Strong inline emphasis.
    Strong,
    /// Inline code or math, without its delimiters.
    Code,
    /// Struck-through inline text.
    Strike,
    /// A parser link, or a recognized bare URL or mail address.
    Link,
    /// Obsidian's `==highlighted==` text, without its markers.
    Highlight,
    /// An Obsidian `#tag`.
    Tag,
    /// A checked task list marker (`[x] `).
    TaskDone,
    /// An unchecked task list marker (`[ ] `).
    TaskOpen,
}
#[derive(Clone, Debug, PartialEq, Eq)]
/// A UTF-8 byte range in a reading unit and its semantic role.
pub struct InlineSpan {
    /// UTF-8 byte range in the addressed readable text.
    pub range: Range<usize>,
    /// Semantic text role used during presentation.
    pub role: InlineRole,
    /// Associated actionable object, when admitted.
    pub object: Option<u64>,
}
#[derive(Clone, Debug)]
/// One source-addressed payload in document reading order.
pub struct ReadingUnit {
    /// Opaque identity that is never recycled within its source epoch.
    pub id: u64,
    /// Original UTF-8 source range for this construct.
    pub source: Range<usize>,
    /// Semantic construct or payload category.
    pub kind: UnitKind,
    /// Readable text, excluding generated terminal decoration.
    pub text: String,
    /// Whether selection includes this entire payload.
    pub atomic: bool,
    /// Semantic spans whose offsets address this readable payload.
    pub spans: Vec<InlineSpan>,
    /// UTF-8 offsets of LF bytes that wrap as prose when displayed.
    pub soft_breaks: Vec<usize>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// A UTF-8 byte offset in one identified reading unit.
pub struct ReadingPosition {
    /// Identity of the associated reading unit.
    pub unit_id: u64,
    /// UTF-8 byte offset within the unit readable payload.
    pub offset: usize,
}
#[derive(Clone, Debug, PartialEq, Eq)]
/// Two reading endpoints; either selection direction is valid.
pub struct ReadingRange {
    /// The selection anchor endpoint.
    pub start: ReadingPosition,
    /// The selection head endpoint.
    pub end: ReadingPosition,
}
#[derive(Clone, Debug)]
/// Parser-normalized code payload and its original fence information.
pub struct CodeBlock {
    /// The complete parser-decoded fence info string.
    pub info: String,
    /// Normalized code bytes, preserving content whitespace and final LF.
    pub payload: Arc<str>,
    /// Whether the trailing code block is still receiving content.
    pub receiving: bool,
}
#[derive(Clone, Debug)]
/// One readable Markdown cell with source-derived column identity.
pub struct TableCell {
    /// Stable source-derived key within the containing table.
    pub key: u64,
    /// Original cell bytes, absent for synthetic missing cells.
    pub source: Option<Range<usize>>,
    /// Readable text, excluding generated terminal decoration.
    pub text: String,
}
#[derive(Clone, Debug)]
/// One body row with stable source-derived identity.
pub struct TableRow {
    /// Stable source-derived key within the containing table.
    pub key: u64,
    /// Ordered cells, padded to the header column count.
    pub cells: Vec<TableCell>,
}
#[derive(Clone, Debug)]
/// Parser-normalized table data without terminal geometry.
pub struct MarkdownTable {
    /// Parser column alignments in header order.
    pub alignments: Vec<Alignment>,
    /// Whether source rows contain excess cells omitted by the parser.
    pub ignored_excess: bool,
    /// Ordered header cells that define column keys.
    pub headers: Vec<TableCell>,
    /// Ordered body rows, excluding the header.
    pub rows: Vec<TableRow>,
}
#[derive(Clone, Debug)]
/// The interpreted construct associated with one reading unit.
pub enum BlockKind {
    /// An ordinary paragraph or tight-list text leaf.
    Paragraph,
    /// A heading indexed by the outline and fragment resolver.
    Heading {
        /// Heading level from one through six.
        level: u8,
    },
    /// Parser-normalized code, selectable as one card.
    Code(CodeBlock),
    /// A completed table with normalized cell values.
    Table(MarkdownTable),
    /// Exact source retained for inspection or literal presentation.
    Source {
        /// Why the block shows as source rather than rendered, or empty for
        /// source that always shows as itself, such as HTML.
        reason: String,
    },
    /// A thematic rule without readable decoration.
    Rule,
    /// A labeled footnote block or reference.
    Footnote {
        /// The readable label or footnote identifier.
        label: String,
    },
    /// An image alone in its paragraph, which a host may supply.
    Image(EmbedBlock),
    /// An Obsidian `![[note]]` embed alone in its paragraph, whose note or
    /// section a host may supply.
    Embed(EmbedBlock),
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
/// An image or embed alone in its paragraph: `![alt](path)`, or Obsidian's
/// `![[path]]` with an optional `|width` or `|widthxheight` size in pixels.
///
/// The size applies to an image. A note embed ignores it.
pub struct EmbedBlock {
    /// The image's destination, and its alt text as the label.
    pub link: Link,
    /// The width the source asks for, in pixels.
    pub width: Option<u32>,
    /// The height the source asks for, in pixels.
    pub height: Option<u32>,
}
#[derive(Clone, Debug)]
/// One semantic leaf with source and container metadata.
pub struct Block {
    /// Opaque identity that is never recycled within its source epoch.
    pub id: u64,
    /// Original UTF-8 source range for this construct.
    pub source: Range<usize>,
    /// Semantic construct or payload category.
    pub kind: BlockKind,
    /// Identity of the associated reading unit.
    pub unit_id: u64,
    /// List and quote container nesting depth.
    pub depth: usize,
    /// Number of enclosing quote rails.
    pub quote_depth: usize,
    /// Uppercase alert label on the first leaf of an alert quote.
    pub quote_kind: Option<String>,
    /// Quote rails that continue past this block into the next, because
    /// both lie in the same quotes.
    pub quote_join: usize,
    /// The alert quotes this block lies in, outermost first.
    pub alerts: Vec<Alert>,
    /// A generated bullet or parser-derived ordered marker.
    pub list_marker: Option<String>,
    /// Whether this leaf remains open at the receiving boundary.
    pub provisional: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
/// A readable label and its original destination and title.
pub struct Link {
    /// The readable label or footnote identifier.
    pub label: String,
    /// The original parser-decoded URL destination. That of a bare mail
    /// address starts with `mailto:`.
    pub destination: String,
    /// The optional parser-decoded link title.
    pub title: String,
    /// Whether the source wrote a `[[target|label]]` wikilink, whose
    /// destination names a host document rather than a URL.
    pub wiki: bool,
}
impl Link {
    /// Classify the destination. A wikilink is always local to the host;
    /// other destinations resolve as [`resolve_link`] does.
    pub(crate) fn resolve(&self, base: Option<&url::Url>) -> ResolvedLink {
        if !self.wiki {
            return resolve_link(&self.destination, base);
        }
        if self.destination.chars().any(char::is_control) {
            return ResolvedLink::Unavailable("Link contains control characters".into());
        }
        let LinkTarget { path, fragment } = split_wikilink(&self.destination);
        match (path.is_empty(), fragment) {
            (true, Some(fragment)) => ResolvedLink::Fragment(fragment),
            (true, None) => ResolvedLink::Unavailable("Wikilink names no document".into()),
            (false, fragment) => ResolvedLink::Local(LocalLink {
                path,
                fragment,
                wiki: true,
            }),
        }
    }
}
#[derive(Clone, Debug)]
/// An explicit interaction target outside provisional content.
pub enum ObjectKind {
    /// A parser link, or a recognized bare URL or mail address.
    Link(Link),
    /// Parser-normalized code, selectable as one card.
    Code,
    /// A completed table with normalized cell values.
    Table,
    /// Exact source retained for inspection or literal presentation.
    Source,
    /// A labeled footnote block or reference.
    Footnote {
        /// The readable label or footnote identifier.
        label: String,
    },
}
#[derive(Clone, Debug)]
/// One source-addressed interaction target within a document epoch.
pub struct Object {
    /// Opaque identity that is never recycled within its source epoch.
    pub id: u64,
    /// Original UTF-8 source range for this construct.
    pub source: Range<usize>,
    /// Identity of the associated reading unit.
    pub unit_id: u64,
    /// Semantic construct or payload category.
    pub kind: ObjectKind,
}
#[derive(Clone, Debug)]
/// One heading, its source identity, and its disambiguated fragment.
pub struct OutlineEntry {
    /// Opaque identity that is never recycled within its source epoch.
    pub id: u64,
    /// Identity of the associated reading unit.
    pub unit_id: u64,
    /// Original UTF-8 source range for this construct.
    pub source: Range<usize>,
    /// Heading level from one through six.
    pub level: u8,
    /// Readable text, excluding generated terminal decoration.
    pub text: String,
    /// Lowercase heading fragment with source-order duplicate suffixes.
    pub slug: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
/// An Obsidian block id, `^id`, and the block it marks.
pub struct BlockAnchor {
    /// The id, without its `^`.
    pub id: String,
    /// The source of the marked block.
    pub source: Range<usize>,
}
#[derive(Clone, Debug)]
/// Immutable semantic interpretation of one accepted source revision.
pub struct DocumentSnapshot {
    /// Accepted bytes and lifecycle interpreted by this snapshot.
    pub source: SourceSnapshot,
    /// Construction bounds used for this snapshot.
    pub limits: ParseLimits,
    /// Semantic leaves in source order.
    pub blocks: Vec<Block>,
    /// Readable payloads in the same order as blocks.
    pub units: Vec<ReadingUnit>,
    /// Explicit targets admitted outside the provisional region.
    pub objects: Vec<Object>,
    /// Heading index in source order.
    pub outline: Vec<OutlineEntry>,
    /// Obsidian block ids in source order, each naming the block it marks.
    /// The first block with an id keeps it.
    pub block_anchors: Vec<BlockAnchor>,
    /// The trailing source region awaiting a closing boundary.
    pub provisional: Option<Range<usize>>,
    /// The bound that turned content into source cards, if one did, such
    /// as "table cell limit". The reader says the document is partial.
    pub degraded: Option<String>,
    /// Active source-role identities retained for the next publication.
    identities: HashMap<(usize, String, usize), u64>,
    /// Constant-time lookup from unit identity to reading-order index.
    unit_index: HashMap<u64, usize>,
    /// Worker-computed semantic allocation estimate, excluding accepted source.
    estimated_bytes: usize,
    /// The parse, which the next appended revision reuses.
    parse: Option<Arc<ParseCache>>,
    /// What edit units need of each block's syntax, in the order of
    /// `blocks`.
    syntax: Vec<LeafSyntax>,
}

/// What edit units need of one block's syntax, as the parser read it: its
/// edit kind, the bytes of its own text, the item of a list item's text, and
/// the containers that it lies in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LeafSyntax {
    /// The kind of edit unit the block makes alone.
    pub(crate) kind: EditKind,
    /// The bytes of the block's own text, if it has any. They may still lie
    /// outside the block's lines or off character boundaries, which edit
    /// units correct.
    pub(crate) own: Option<Range<usize>>,
    /// The list item whose text the block is, for a block of the
    /// [`EditKind::ListItem`] kind.
    pub(crate) item: Option<ItemSyntax>,
    /// The containers of the block, outermost first. A callout of only its
    /// marker line stands for its quote, so it does not lie in it.
    pub(crate) containers: Vec<BlockContainer>,
}

/// A construct that gives the lines of the blocks in it a prefix, by its
/// source start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BlockContainer {
    /// A quote or a callout, by its marker.
    Quote(usize),
    /// A list item, by the start of its [`ItemSyntax::range`].
    Item(usize),
    /// A footnote definition, by its label.
    Footnote(usize),
}

impl BlockContainer {
    /// Return the source start.
    pub(crate) fn start(self) -> usize {
        match self {
            Self::Quote(start) | Self::Item(start) | Self::Footnote(start) => start,
        }
    }
}

/// Return the quotes among `containers`, in their order.
fn quotes(containers: &[BlockContainer]) -> impl Iterator<Item = &BlockContainer> {
    containers
        .iter()
        .filter(|container| matches!(container, BlockContainer::Quote(_)))
}

/// What a new item after a list item needs of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ItemSyntax {
    /// The source bytes of the whole item, with its nested blocks: from the
    /// indent of its marker, or, for a task whose box ends its line, from the
    /// end of the box.
    pub(crate) range: Range<usize>,
    /// Whether blank lines set the items of its list apart.
    pub(crate) loose: bool,
}

impl DocumentSnapshot {
    /// What edit units need of the syntax of block `index`.
    pub(crate) fn syntax(&self, index: usize) -> Option<&LeafSyntax> {
        self.syntax.get(index)
    }
    /// Conservative owned semantic-model bytes, excluding accepted source and
    /// flattened parser input. This worker-computed observation is constant
    /// time.
    pub fn derived_bytes(&self) -> usize {
        self.estimated_bytes
    }

    /// Count model-owned payloads after parsing and identity reconciliation.
    fn estimate_bytes(&self) -> usize {
        use std::mem::size_of;
        let mut bytes = size_of::<Self>();
        for allocation in [
            self.blocks.capacity().saturating_mul(size_of::<Block>()),
            self.units
                .capacity()
                .saturating_mul(size_of::<ReadingUnit>()),
            self.objects.capacity().saturating_mul(size_of::<Object>()),
            self.outline
                .capacity()
                .saturating_mul(size_of::<OutlineEntry>()),
            self.block_anchors
                .capacity()
                .saturating_mul(size_of::<BlockAnchor>()),
            self.identities.capacity().saturating_mul(
                2 * (size_of::<((usize, String, usize), u64)>() + size_of::<usize>()),
            ),
            self.unit_index
                .capacity()
                .saturating_mul(2 * (size_of::<(u64, usize)>() + size_of::<usize>())),
            self.syntax
                .capacity()
                .saturating_mul(size_of::<LeafSyntax>()),
        ] {
            bytes = bytes.saturating_add(allocation);
        }
        for syntax in &self.syntax {
            bytes = bytes.saturating_add(
                syntax
                    .containers
                    .capacity()
                    .saturating_mul(size_of::<BlockContainer>()),
            );
        }
        for unit in &self.units {
            bytes = bytes
                .saturating_add(unit.text.capacity())
                .saturating_add(
                    unit.spans
                        .capacity()
                        .saturating_mul(size_of::<InlineSpan>()),
                )
                .saturating_add(
                    unit.soft_breaks
                        .capacity()
                        .saturating_mul(size_of::<usize>()),
                );
        }
        for block in &self.blocks {
            bytes = bytes
                .saturating_add(block.list_marker.as_ref().map_or(0, String::capacity))
                .saturating_add(block.quote_kind.as_ref().map_or(0, String::capacity));
            match &block.kind {
                BlockKind::Code(code) => {
                    bytes = bytes
                        .saturating_add(code.info.capacity())
                        .saturating_add(code.payload.len())
                        .saturating_add(2 * size_of::<usize>())
                }
                BlockKind::Table(table) => {
                    bytes = bytes
                        .saturating_add(
                            table
                                .alignments
                                .capacity()
                                .saturating_mul(size_of::<Alignment>()),
                        )
                        .saturating_add(
                            table
                                .headers
                                .capacity()
                                .saturating_mul(size_of::<TableCell>()),
                        )
                        .saturating_add(
                            table.rows.capacity().saturating_mul(size_of::<TableRow>()),
                        );
                    for cell in &table.headers {
                        bytes = bytes.saturating_add(cell.text.capacity());
                    }
                    for row in &table.rows {
                        bytes = bytes.saturating_add(
                            row.cells.capacity().saturating_mul(size_of::<TableCell>()),
                        );
                        for cell in &row.cells {
                            bytes = bytes.saturating_add(cell.text.capacity());
                        }
                    }
                }
                BlockKind::Source { reason } => bytes = bytes.saturating_add(reason.capacity()),
                BlockKind::Footnote { label } => bytes = bytes.saturating_add(label.capacity()),
                _ => {}
            }
        }
        for object in &self.objects {
            match &object.kind {
                ObjectKind::Link(link) => {
                    bytes = bytes
                        .saturating_add(link.label.capacity())
                        .saturating_add(link.destination.capacity())
                        .saturating_add(link.title.capacity())
                }
                ObjectKind::Footnote { label } => bytes = bytes.saturating_add(label.capacity()),
                _ => {}
            }
        }
        for heading in &self.outline {
            bytes = bytes
                .saturating_add(heading.text.capacity())
                .saturating_add(heading.slug.capacity());
        }
        for (_, role, _) in self.identities.keys() {
            bytes = bytes.saturating_add(role.capacity());
        }
        bytes
    }
    /// Look up one reading unit by its opaque identity.
    pub fn unit(&self, id: u64) -> Option<&ReadingUnit> {
        self.units.get(self.unit_position(id)?)
    }
    /// Reading-order index of a unit identity.
    pub(crate) fn unit_position(&self, id: u64) -> Option<usize> {
        self.unit_index.get(&id).copied()
    }
    /// Materialize the complete rendered copy projection.
    pub fn readable_text(&self) -> String {
        let mut text = String::new();
        for (i, unit) in self.units.iter().enumerate() {
            if i > 0 {
                text.push_str(self.separator(i));
            }
            text.push_str(&unit.text);
        }
        text
    }
    /// Return the readable separator before one source-ordered unit.
    pub(crate) fn separator(&self, index: usize) -> &'static str {
        if matches!(self.blocks[index].kind, BlockKind::Rule) {
            return "";
        }
        let previous = self.blocks[..index]
            .iter()
            .rev()
            .find(|block| !matches!(block.kind, BlockKind::Rule));
        match previous {
            None => "",
            Some(previous)
                if self.blocks[index].list_marker.is_some() && previous.list_marker.is_some() =>
            {
                "\n"
            }
            Some(_) => "\n\n",
        }
    }
    /// Materialize a displayed selection, expanding atomic cards.
    pub fn copy_range(&self, range: &ReadingRange) -> Option<String> {
        self.selected(range)?
            .try_fold(String::new(), |mut out, piece| {
                out.extend(piece?);
                Some(out)
            })
    }
    /// Return what `range` selects of each unit in reading order: the
    /// separator before the unit, which the first has none of, and its text.
    /// An atomic unit is selected whole, and an offset past the end of a unit
    /// takes its end. A text that would cut a character is `None`. Return
    /// `None` when the document does not hold both units of `range`.
    pub(crate) fn selected(
        &self,
        range: &ReadingRange,
    ) -> Option<impl Iterator<Item = Option<[&str; 2]>>> {
        let key = |position: ReadingPosition| {
            Some((self.unit_position(position.unit_id)?, position.offset))
        };
        let (a, b) = (key(range.start)?, key(range.end)?);
        let (start, end) = if a <= b { (a, b) } else { (b, a) };
        Some((start.0..=end.0).map(move |index| {
            let unit = &self.units[index];
            let from = if index == start.0 && !unit.atomic {
                start.1.min(unit.text.len())
            } else {
                0
            };
            let to = if index == end.0 && !unit.atomic {
                end.1.min(unit.text.len())
            } else {
                unit.text.len()
            };
            let separator = if index > start.0 {
                self.separator(index)
            } else {
                ""
            };
            Some([separator, unit.text.get(from..to)?])
        }))
    }
    /// Restore by identity, then containing source span, then the nearest
    /// source neighbor.
    pub fn resolve_anchor(
        &self,
        id: u64,
        source_start: usize,
        offset: usize,
    ) -> Option<ReadingPosition> {
        let unit = self
            .unit(id)
            .or_else(|| self.units.iter().find(|u| u.source.contains(&source_start)))
            .or_else(|| self.units.iter().find(|u| u.source.start >= source_start))
            .or_else(|| self.units.last())?;
        let mut at = offset.min(unit.text.len());
        while !unit.text.is_char_boundary(at) {
            at -= 1;
        }
        Some(ReadingPosition {
            unit_id: unit.id,
            offset: at,
        })
    }
}

#[derive(Clone, Debug)]
/// A bounded parser tree node with its original event range.
struct Node {
    /// Original UTF-8 event source span.
    range: Range<usize>,
    /// Owning construct tag for branch nodes.
    tag: Option<Tag<'static>>,
    /// Leaf event. Adjacent text events each have a node of their own.
    event: Option<Event<'static>>,
    /// Nested parser nodes in source order.
    children: Vec<Self>,
}
/// One parse's tree, and what the parse of an appended revision reuses.
struct Parsed {
    /// The tree, and what the revision keeps for the next, appended revision.
    cache: ParseCache,
    /// What the stream's open tail needs.
    watch: TailWatch,
}

/// What a revision's parse keeps for the next, appended revision.
#[derive(Debug)]
struct ParseCache {
    /// The top-level nodes.
    roots: Vec<Arc<Node>>,
    /// The events read through each top-level node, counted from the start
    /// of the document.
    events: Vec<usize>,
    /// Where the tail watch stood after each top-level node.
    marks: Vec<TailMark>,
    /// Every reference definition's source span.
    definitions: Vec<Range<usize>>,
    /// What the parser learned, for resuming after a prefix.
    resume: Resume,
}

/// Build a bounded source-addressed parser tree of `text` from `from`, a
/// line that starts a top-level block, after a prefix whose parse learned
/// `resume`, read `spent` events, and left its tail watch at `mark`.
fn tree(
    text: &str,
    limits: &ParseLimits,
    from: usize,
    resume: &Resume,
    (spent, mark): (usize, TailMark),
) -> Option<Parsed> {
    let mut roots = Vec::new();
    let mut root_events = Vec::new();
    let mut marks = Vec::new();
    let mut stack: Vec<Node> = Vec::new();
    let mut watch = TailWatch::after(mark);
    let mut count = spent;
    // The parser stops itself past the limits, before it builds the rest.
    let bounds = Limits {
        max_items: limits.max_nodes.saturating_sub(spent),
        max_depth: limits.max_depth,
    };
    let mut events = Parser::new_resumed(
        text,
        Options::obsidian(),
        bounds,
        from,
        resume,
        DefaultParserCallbacks,
    )
    .into_offset_iter();
    let definitions = events.reference_definitions().spans().to_vec();
    for (event, range) in events.by_ref() {
        watch.observe(&event, &range);
        count += 1;
        let node = match event {
            Event::Start(tag) => {
                stack.push(Node {
                    range,
                    tag: Some(tag.into_static()),
                    event: None,
                    children: Vec::new(),
                });
                continue;
            }
            Event::End(_) => stack.pop()?,
            event => Node {
                range,
                tag: None,
                event: Some(event.into_static()),
                children: Vec::new(),
            },
        };
        if let Some(parent) = stack.last_mut() {
            parent.children.push(node);
        } else {
            roots.push(Arc::new(node));
            root_events.push(count);
            marks.push(watch.mark());
        }
    }
    if events.limit_hit() {
        return None;
    }
    let resume = events.resume();
    Some(Parsed {
        cache: ParseCache {
            roots,
            events: root_events,
            marks,
            definitions,
            resume,
        },
        watch,
    })
}

/// Whether a line of `text` from `settle` can end a metadata block that starts
/// before it, now or when the text was `accepted` bytes long. Until such a line
/// arrives, the `---` that starts the block reads as a rule.
fn closes_metadata(text: &str, settle: usize, accepted: usize) -> bool {
    let closes = |tail: &str| {
        tail.split(['\n', '\r'])
            .any(|line| matches!(line.trim_end_matches(' '), "---" | "..."))
    };
    (closes(&text[settle..]) || closes(&text[settle..accepted]))
        && text[..settle]
            .split(['\n', '\r'])
            .any(|line| line.trim_end().ends_with("---"))
}

/// Parse `text`, the hidden text of `source`, reusing what the parse of
/// `previous` settled when `source` only appended to it.
///
/// Every top-level block but the last is settled by the next one, once the
/// first two lines of the next one have ended. Until then an append can turn
/// them into more of the block before: `|` after a table becomes a row, `#`
/// after a paragraph becomes `#tag`, and the second line of a table can stop
/// being its delimiters. An append that brings a definition, or the end of a
/// comment or of a metadata block, could change earlier blocks, and so parses
/// everything again.
fn parse_tree(
    text: &str,
    source: &SourceSnapshot,
    limits: &ParseLimits,
    previous: Option<&DocumentSnapshot>,
) -> Option<Parsed> {
    let resumable = previous.and_then(|previous| {
        let cache = previous.parse.as_ref()?;
        let appended = previous.source.epoch == source.epoch
            && previous.source.len() < source.len()
            && previous.degraded.is_none();
        // The parse of another epoch, such as the text before an edit,
        // addresses other bytes.
        if !appended {
            return None;
        }
        let line = |root: usize| {
            let start = cache.roots[root].range.start;
            text[..start].rfind(['\n', '\r']).map_or(0, |at| at + 1)
        };
        let accepted = previous.source.len();
        let started = |root: usize| {
            let lines = &text.as_bytes()[line(root)..accepted];
            let ends = lines.iter().enumerate().filter(|&(at, &byte)| {
                byte == b'\n' || byte == b'\r' && lines.get(at + 1) != Some(&b'\n')
            });
            ends.take(2).count() == 2
        };
        let keep = (1..cache.roots.len()).rev().find(|&root| started(root))?;
        let settle = line(keep);
        // A definition takes the lines under it that cannot interrupt a
        // paragraph, such as `2)`. Read from there, such a line would start a
        // block of its own.
        let above = &text[..settle];
        let above = above.strip_suffix('\n').unwrap_or(above);
        let above = above.strip_suffix('\r').unwrap_or(above);
        let above = above.rfind(['\n', '\r']).map_or(0, |at| at + 1);
        let under_definition = cache
            .definitions
            .iter()
            .any(|definition| definition.start < settle && definition.end > above);
        // Comments and inline footnotes reach across blocks: a comment's
        // markers pair over the whole text, and an inline footnote's note
        // ends the document. `text` no longer shows the markers of a comment
        // that the append closes, so the source tells.
        let safe = settle > 0
            && cache.roots[keep - 1].range.end <= settle
            && !under_definition
            && !source.text().contains("%%")
            && !text.contains("^[")
            && !text[settle..].contains("]:")
            && !closes_metadata(text, settle, accepted);
        safe.then_some((cache, keep, settle))
    });
    let Some((cache, keep, settle)) = resumable else {
        return tree(text, limits, 0, &Resume::default(), Default::default());
    };
    let before = cache.resume.before(settle);
    let after = (cache.events[keep - 1], cache.marks[keep - 1]);
    let Parsed {
        cache: suffix,
        watch,
    } = tree(text, limits, settle, &before, after)?;
    let mut roots = cache.roots[..keep].to_vec();
    roots.extend(suffix.roots);
    let mut events = cache.events[..keep].to_vec();
    events.extend(suffix.events);
    let mut marks = cache.marks[..keep].to_vec();
    marks.extend(suffix.marks);
    let mut definitions: Vec<_> = cache
        .definitions
        .iter()
        .filter(|definition| definition.start < settle)
        .cloned()
        .collect();
    definitions.extend(suffix.definitions);
    Some(Parsed {
        cache: ParseCache {
            roots,
            events,
            marks,
            definitions,
            resume: before.then(suffix.resume),
        },
        watch,
    })
}
/// The semantic tone of an alert, which sets its colour.
///
/// GitHub defines five alert kinds, and other tools, such as Obsidian,
/// MkDocs, Docusaurus, and reStructuredText, use overlapping vocabularies.
/// Each common label takes the tone of the GitHub kind closest in meaning.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AlertTone {
    /// Information worth noticing: note, info, todo, abstract, summary,
    /// tldr, quote, cite, and example.
    Note,
    /// Advice or success: tip, hint, success, check, and done.
    Tip,
    /// Information needed to succeed: important.
    Important,
    /// Something that needs attention: warning, attention, question, help,
    /// and faq.
    Warning,
    /// Risk or failure: caution, danger, error, failure, fail, missing, and
    /// bug.
    Caution,
}

impl From<BlockQuoteKind> for AlertTone {
    fn from(kind: BlockQuoteKind) -> Self {
        match kind {
            BlockQuoteKind::Note => Self::Note,
            BlockQuoteKind::Tip => Self::Tip,
            BlockQuoteKind::Important => Self::Important,
            BlockQuoteKind::Warning => Self::Warning,
            BlockQuoteKind::Caution => Self::Caution,
        }
    }
}

/// An alert quote a block lies in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Alert {
    /// The alert's tone.
    pub tone: AlertTone,
    /// The alert quote's rail, counting quote rails from the outermost.
    pub depth: usize,
}

/// The bullet of an item `list_depth` lists deep, counting from one: the
/// three glyphs cycle as lists nest. Quotes do not count.
pub(crate) fn bullet(list_depth: usize) -> &'static str {
    ["•", "◦", "▪"][list_depth.saturating_sub(1) % 3]
}

#[derive(Clone, Default)]
/// Container metadata inherited by semantic leaves.
struct Context {
    /// List nesting depth.
    list_depth: usize,
    /// Number of quote rails.
    quote_depth: usize,
    /// Optional first-leaf alert label.
    quote_kind: Option<String>,
    /// The enclosing quotes, list items, and footnotes, outermost first.
    containers: Vec<BlockContainer>,
    /// The alert quotes the leaf lies in, outermost first.
    alerts: Vec<Alert>,
    /// Generated list marker for the containing item.
    marker: Option<String>,
    /// The containing list item.
    item: Option<ItemSyntax>,
    /// Whether blank lines set apart the items of the innermost list.
    loose: bool,
    /// Source start of the enclosing construct.
    enclosing: usize,
    /// Label of the containing footnote definition.
    footnote: Option<String>,
}
#[derive(Clone)]
/// One interpreted leaf and its enclosing source context.
struct Leaf {
    /// The parser node interpreted as one reading unit.
    node: Node,
    /// Inherited list, quote, and footnote metadata.
    context: Context,
    /// For a paragraph of only a block id, the id and the source of the
    /// block before it, which the id names. The paragraph itself shows
    /// nothing.
    names: Option<BlockAnchor>,
    /// Whether the leaf stands for a callout of only its marker line, whose
    /// text is the callout's title.
    title: bool,
}
/// Flatten semantic leaves while retaining container metadata.
fn collect<N: Borrow<Node>>(nodes: &[N], context: &Context, out: &mut Vec<Leaf>) {
    for (index, node) in nodes.iter().enumerate() {
        let node = node.borrow();
        match node.tag.as_ref() {
            Some(Tag::List(number)) => {
                // A loose list holds the text of its items in paragraphs.
                let loose = node.children.iter().any(|item| {
                    item.children
                        .iter()
                        .any(|child| matches!(child.tag, Some(Tag::Paragraph)))
                });
                for (index, item) in node.children.iter().enumerate() {
                    let mut c = context.clone();
                    c.list_depth += 1;
                    c.loose = loose;
                    c.marker = Some(number.map_or_else(
                        || bullet(c.list_depth).into(),
                        |n| format!("{}.", n.saturating_add(index as u64)),
                    ));
                    c.enclosing = node.range.start;
                    collect(slice::from_ref(item), &c, out);
                }
            }
            Some(Tag::Item) => {
                let start = out.len();
                let mut c = context.clone();
                c.enclosing = node.range.start;
                c.containers.push(BlockContainer::Item(node.range.start));
                c.item = Some(ItemSyntax {
                    range: node.range.clone(),
                    loose: c.loose,
                });
                let mut inline = Vec::new();
                for child in &node.children {
                    if is_block(child) {
                        flush_inline(&mut inline, &c, out);
                        collect(slice::from_ref(child), &c, out);
                    } else {
                        inline.push(child.clone());
                    }
                }
                flush_inline(&mut inline, &c, out);
                // Only the first leaf of this item owns its marker. Nested
                // lists retain their own markers; quotes keep this item's
                // list depth.
                for leaf in out[start..]
                    .iter_mut()
                    .filter(|leaf| leaf.context.list_depth == c.list_depth)
                    .skip(1)
                {
                    leaf.context.marker = None;
                }
            }
            Some(quote @ (Tag::BlockQuote(_) | Tag::Callout(_))) => {
                let start = out.len();
                let mut c = context.clone();
                c.quote_depth += 1;
                c.enclosing = node.range.start;
                c.containers.push(BlockContainer::Quote(node.range.start));
                collect(&node.children, &c, out);
                // A GitHub alert names its kind, and a callout its label and
                // title.
                let (kind, label, mut title) = match quote {
                    Tag::Callout(callout) => (
                        callout.kind,
                        callout.label.to_string(),
                        callout.title.as_deref().map(str::to_owned),
                    ),
                    Tag::BlockQuote(Some(kind)) => (*kind, format!("{kind:?}"), None),
                    _ => continue,
                };
                // A callout of only its marker line shows its title as its
                // one line, under its label, or its label alone.
                if out.len() == start {
                    let start = node.range.start;
                    out.push(Leaf {
                        node: Node {
                            range: node.range.clone(),
                            tag: Some(Tag::Paragraph),
                            event: None,
                            children: vec![Node {
                                range: start..start,
                                tag: None,
                                event: Some(Event::Text(title.take().unwrap_or_default().into())),
                                children: Vec::new(),
                            }],
                        },
                        context: c.clone(),
                        names: None,
                        title: true,
                    });
                }
                // A callout's own title stands in place of its kind.
                if let Some(first) = out.get_mut(start) {
                    first.context.quote_kind = Some(title.unwrap_or_else(|| label.to_uppercase()));
                }
                let alert = Alert {
                    tone: kind.into(),
                    depth: c.quote_depth,
                };
                // Nested alerts collected first, so this one goes in front.
                for leaf in &mut out[start..] {
                    leaf.context.alerts.insert(0, alert);
                }
            }
            Some(Tag::FootnoteDefinition(label)) => {
                let mut c = context.clone();
                c.footnote = Some(label.to_string());
                c.enclosing = node.range.start;
                c.containers
                    .push(BlockContainer::Footnote(node.range.start));
                collect(&node.children, &c, out);
            }
            // A block id between blocks names the block before it.
            None if matches!(node.event, Some(Event::BlockId(_))) => {
                let (Some(Event::BlockId(id)), Some(previous)) =
                    (&node.event, index.checked_sub(1))
                else {
                    continue;
                };
                out.push(Leaf {
                    node: node.clone(),
                    context: context.clone(),
                    names: Some(BlockAnchor {
                        id: id.to_string(),
                        source: nodes[previous].borrow().range.clone(),
                    }),
                    title: false,
                });
            }
            _ if is_block(node) => out.push(Leaf {
                node: node.clone(),
                context: context.clone(),
                names: None,
                title: false,
            }),
            _ => {
                if node.tag.is_some() {
                    collect(&node.children, context, out);
                } else if !matches!(node.event, Some(Event::SoftBreak | Event::HardBreak)) {
                    out.push(Leaf {
                        node: node.clone(),
                        context: context.clone(),
                        names: None,
                        title: false,
                    });
                }
            }
        }
    }
}
/// Wrap a tight-list inline run as one prose leaf.
fn flush_inline(inline: &mut Vec<Node>, context: &Context, out: &mut Vec<Leaf>) {
    if inline.is_empty() {
        return;
    }
    let range = inline.first().unwrap().range.start..inline.last().unwrap().range.end;
    out.push(Leaf {
        node: Node {
            range,
            tag: Some(Tag::Paragraph),
            event: None,
            children: mem::take(inline),
        },
        context: context.clone(),
        names: None,
        title: false,
    });
}
/// Identify parser constructs that establish reading-unit boundaries.
fn is_block(node: &Node) -> bool {
    matches!(
        node.tag,
        Some(
            Tag::Paragraph
                | Tag::Heading { .. }
                | Tag::CodeBlock(_)
                | Tag::Table(_)
                | Tag::HtmlBlock
                | Tag::MetadataBlock(_)
                | Tag::List(_)
                | Tag::BlockQuote(_)
                | Tag::Callout(_)
                | Tag::FootnoteDefinition(_)
        )
    ) || matches!(node.event, Some(Event::Rule))
}

/// Worker-local semantic construction and identity reconciliation.
struct Builder<'a> {
    /// The semantic snapshot under construction.
    document: DocumentSnapshot,
    /// Latest published identity baseline from this epoch.
    previous: Option<&'a DocumentSnapshot>,
    /// Bounds controlling rich semantic adaptation.
    limits: &'a ParseLimits,
    /// Containers of the last block pushed.
    containers: Vec<BlockContainer>,
}
impl Builder<'_> {
    /// Interpret a table leaf, or a source card past the cell limit.
    fn table_leaf(&mut self, leaf: &Leaf, alignments: &[Alignment], text: &str) -> Interpreted {
        if count_cells(&leaf.node) > self.limits.max_table_cells {
            self.document.degraded = Some("table cell limit".into());
            return (
                BlockKind::Source {
                    reason: "Table cell limit".into(),
                },
                UnitKind::Source,
                text[leaf.node.range.clone()].to_owned(),
                true,
            );
        }
        let table = self.table(&leaf.node, alignments, leaf.context.enclosing);
        let payload = table_text(&table);
        (BlockKind::Table(table), UnitKind::Table, payload, true)
    }
    /// Interpret front matter of simple properties as a table of them.
    fn front_matter(&mut self, leaf: &Leaf) -> Option<Interpreted> {
        let properties = front_matter_properties(&raw_text(&leaf.node.children))?;
        let table = self.properties_table(&properties, &leaf.node.range, leaf.context.enclosing);
        let payload = table_text(&table);
        Some((BlockKind::Table(table), UnitKind::Table, payload, true))
    }
    /// A two-column table of front matter properties.
    fn properties_table(
        &mut self,
        properties: &[(String, String)],
        source: &Range<usize>,
        enclosing: usize,
    ) -> MarkdownTable {
        let headers = ["Property", "Value"]
            .iter()
            .enumerate()
            .map(|(index, text)| TableCell {
                key: self.id(source.start, &format!("column:{index}"), enclosing),
                source: None,
                text: (*text).to_owned(),
            })
            .collect::<Vec<_>>();
        let rows = properties
            .iter()
            .enumerate()
            .map(|(row, (key, value))| TableRow {
                key: self.id(source.start + row, "row", source.start),
                cells: [key, value]
                    .iter()
                    .zip(&headers)
                    .map(|(text, header)| TableCell {
                        key: header.key,
                        source: None,
                        text: (*text).clone(),
                    })
                    .collect(),
            })
            .collect();
        MarkdownTable {
            alignments: vec![Alignment::None, Alignment::None],
            ignored_excess: false,
            headers,
            rows,
        }
    }
    /// Index a block id, unless an earlier block already holds it.
    fn anchor(&mut self, id: String, source: Range<usize>) {
        if !self
            .document
            .block_anchors
            .iter()
            .any(|anchor| anchor.id == id)
        {
            self.document.block_anchors.push(BlockAnchor { id, source });
        }
    }
    /// Index the block id that ends a block's inline `nodes`, if one does.
    fn trailing_id(&mut self, nodes: &[Node], source: &Range<usize>) {
        if let Some(Event::BlockId(id)) = nodes.last().and_then(|node| node.event.as_ref()) {
            self.anchor(id.to_string(), source.clone());
        }
    }
    /// Reuse the latest active identity or allocate a never-recycled one.
    fn id(&mut self, start: usize, role: &str, enclosing: usize) -> u64 {
        let key = (start, role.to_owned(), enclosing);
        if let Some(id) = self.document.identities.get(&key) {
            return *id;
        }
        let id = self
            .previous
            .filter(|p| p.source.epoch == self.document.source.epoch)
            .and_then(|p| p.identities.get(&key))
            .copied()
            .unwrap_or_else(|| self.document.source.allocate_id());
        self.document.identities.insert(key, id);
        id
    }
    /// Adapt one parser leaf to a readable unit and admitted objects.
    fn leaf(&mut self, leaf: &Leaf, text: &str) {
        let range = leaf.node.range.clone();
        let provisional = self
            .document
            .provisional
            .as_ref()
            .is_some_and(|p| range.start >= p.start);
        let raw = &text[range.clone()];
        let context = &leaf.context;
        let mut spans = Vec::new();
        let mut links = Vec::new();
        let mut soft_breaks = Vec::new();
        let literal = provisional
            && matches!(
                leaf.node.tag,
                Some(Tag::Table(_) | Tag::HtmlBlock | Tag::MetadataBlock(_))
            )
            || provisional
                && matches!(
                    leaf.node.tag,
                    Some(Tag::CodeBlock(CodeBlockKind::Fenced(_)))
                )
                && !raw.contains(['\n', '\r']);
        let (mut kind, unit_kind, payload, atomic) = if literal {
            (
                BlockKind::Source {
                    reason: "Receiving syntax".into(),
                },
                UnitKind::Prose,
                text[range.start..].to_owned(),
                false,
            )
        } else {
            match leaf.node.tag.as_ref() {
                Some(Tag::CodeBlock(code)) => {
                    let payload = raw_text(&leaf.node.children);
                    let info = match code {
                        CodeBlockKind::Fenced(info) => info.to_string(),
                        CodeBlockKind::Indented => String::new(),
                    };
                    (
                        BlockKind::Code(CodeBlock {
                            info,
                            payload: Arc::from(payload.as_str()),
                            receiving: provisional,
                        }),
                        UnitKind::Code,
                        payload,
                        true,
                    )
                }
                Some(Tag::Table(alignments)) => self.table_leaf(leaf, alignments, text),
                // Front matter of simple properties reads as a table of them.
                Some(Tag::MetadataBlock(_)) => {
                    self.front_matter(leaf).unwrap_or_else(|| source_leaf(raw))
                }
                Some(Tag::HtmlBlock) => source_leaf(raw),
                _ if matches!(leaf.node.event, Some(Event::Rule)) => {
                    (BlockKind::Rule, UnitKind::Separator, String::new(), false)
                }
                _ => match lone_embed(&leaf.node) {
                    Some((image, note)) => {
                        // It reads, and copies, as an inline image does.
                        let payload = image_text(&image.link.label, &image.link.destination);
                        let kind = if note {
                            BlockKind::Embed(image)
                        } else {
                            BlockKind::Image(image)
                        };
                        // The block is one whole payload, its alt text.
                        (kind, UnitKind::Prose, payload, true)
                    }
                    None => {
                        let payload = inline(
                            &leaf.node.children,
                            &mut spans,
                            &mut links,
                            &mut soft_breaks,
                        );
                        self.trailing_id(&leaf.node.children, &range);
                        let kind = match leaf.node.tag.as_ref() {
                            Some(Tag::Heading { level, .. }) => BlockKind::Heading {
                                level: *level as u8,
                            },
                            _ => BlockKind::Paragraph,
                        };
                        (kind, UnitKind::Prose, payload, false)
                    }
                },
            }
        };
        if matches!(kind, BlockKind::Paragraph)
            && let Some(label) = &context.footnote
        {
            kind = BlockKind::Footnote {
                label: label.clone(),
            };
        }
        let role = match &kind {
            BlockKind::Paragraph => "paragraph",
            BlockKind::Heading { .. } => "heading",
            BlockKind::Code(_) => "code",
            BlockKind::Table(_) => "table",
            BlockKind::Source { .. } if !atomic => "literal",
            BlockKind::Source { .. } => "source",
            BlockKind::Rule => "rule",
            BlockKind::Footnote { .. } => "footnote",
            BlockKind::Image(_) => "image",
            BlockKind::Embed(_) => "embed",
        };
        let id = self.id(range.start, role, context.enclosing);
        let unit_id = self.id(range.start, &format!("unit:{role}"), context.enclosing);
        if !provisional {
            if matches!(
                kind,
                BlockKind::Code(_)
                    | BlockKind::Table(_)
                    | BlockKind::Source { .. }
                    | BlockKind::Image(_)
                    | BlockKind::Embed(_)
            ) {
                let object_id = self.id(range.start, &format!("object:{role}"), context.enclosing);
                self.document.objects.push(Object {
                    id: object_id,
                    source: range.clone(),
                    unit_id,
                    kind: match &kind {
                        BlockKind::Code(_) => ObjectKind::Code,
                        BlockKind::Table(_) => ObjectKind::Table,
                        // An image or embed follows as its link does.
                        BlockKind::Image(image) | BlockKind::Embed(image) => {
                            ObjectKind::Link(image.link.clone())
                        }
                        _ => ObjectKind::Source,
                    },
                });
            }
            for pending in links {
                let object_id = self.id(pending.source.start, "link", range.start);
                if let Some(span) = spans.get_mut(pending.span) {
                    span.object = Some(object_id);
                }
                self.document.objects.push(Object {
                    id: object_id,
                    source: pending.source,
                    unit_id,
                    kind: pending.kind,
                });
            }
        }
        if let BlockKind::Heading { level } = &kind {
            self.document.outline.push(OutlineEntry {
                id,
                unit_id,
                source: range.clone(),
                level: *level,
                text: payload.clone(),
                slug: heading_id(leaf.node.tag.as_ref()),
            });
        }
        if let Some(last) = self.document.blocks.last_mut() {
            last.quote_join = quotes(&self.containers)
                .zip(quotes(&context.containers))
                .take_while(|(a, b)| a == b)
                .count();
        }
        self.containers.clone_from(&context.containers);
        self.document
            .syntax
            .push(leaf_syntax(leaf, &kind, literal, text));
        self.document.blocks.push(Block {
            id,
            source: range.clone(),
            kind,
            unit_id,
            depth: context.list_depth + context.quote_depth,
            quote_depth: context.quote_depth,
            quote_kind: context.quote_kind.clone(),
            quote_join: 0,
            alerts: context.alerts.clone(),
            list_marker: context.marker.clone(),
            provisional,
        });
        self.document
            .unit_index
            .insert(unit_id, self.document.units.len());
        self.document.units.push(ReadingUnit {
            id: unit_id,
            source: range,
            kind: unit_kind,
            text: payload,
            atomic,
            spans,
            soft_breaks,
        });
    }
    /// Adapt parser table structure without splitting source on pipes.
    fn table(&mut self, node: &Node, alignments: &[Alignment], enclosing: usize) -> MarkdownTable {
        let columns = alignments.len();
        let mut headers = Vec::new();
        let mut rows = Vec::new();
        let mut ignored_excess = false;
        for row in &node.children {
            if !matches!(row.tag, Some(Tag::TableHead | Tag::TableRow)) {
                continue;
            }
            // The parser drops cells past the header's count, and says so.
            ignored_excess |= row
                .children
                .iter()
                .any(|cell| matches!(cell.event, Some(Event::IgnoredCells(_))));
            let mut cells = Vec::new();
            for (index, cell) in row
                .children
                .iter()
                .filter(|n| matches!(n.tag, Some(Tag::TableCell)))
                .take(columns)
                .enumerate()
            {
                let source = (!cell.range.is_empty()).then(|| cell.range.clone());
                let key = self.id(
                    if matches!(row.tag, Some(Tag::TableHead)) {
                        cell.range.start
                    } else {
                        node.range.start
                    },
                    &format!("column:{index}"),
                    enclosing,
                );
                cells.push(TableCell {
                    key,
                    source,
                    text: plain(&cell.children),
                });
            }
            while cells.len() < columns {
                let index = cells.len();
                let key = self.id(node.range.start, &format!("column:{index}"), enclosing);
                cells.push(TableCell {
                    key,
                    source: None,
                    text: String::new(),
                });
            }
            if matches!(row.tag, Some(Tag::TableHead)) {
                headers = cells;
            } else {
                let key = self.id(row.range.start, "row", node.range.start);
                rows.push(TableRow { key, cells });
            }
        }
        // Column identity belongs to the header, including synthetic missing
        // values.
        for row in &mut rows {
            for (cell, header) in row.cells.iter_mut().zip(&headers) {
                cell.key = header.key;
            }
        }
        MarkdownTable {
            alignments: alignments.to_vec(),
            ignored_excess,
            headers,
            rows,
        }
    }
    /// Preserve all accepted bytes when semantic construction reaches a bound.
    fn source_fallback(&mut self, text: &str, reason: &str) {
        let range = 0..text.len();
        let id = self.id(0, "source", 0);
        let unit_id = self.id(0, "unit:source", 0);
        self.document.blocks.push(Block {
            id,
            source: range.clone(),
            kind: BlockKind::Source {
                reason: reason.into(),
            },
            unit_id,
            depth: 0,
            quote_depth: 0,
            quote_kind: None,
            quote_join: 0,
            alerts: Vec::new(),
            list_marker: None,
            provisional: false,
        });
        self.document.syntax.push(LeafSyntax {
            kind: EditKind::Source,
            own: None,
            item: None,
            containers: Vec::new(),
        });
        self.document
            .unit_index
            .insert(unit_id, self.document.units.len());
        self.document.units.push(ReadingUnit {
            id: unit_id,
            source: range.clone(),
            kind: UnitKind::Source,
            text: text.into(),
            atomic: true,
            spans: Vec::new(),
            soft_breaks: Vec::new(),
        });
        if self.document.source.lifecycle.is_complete() {
            let object_id = self.id(0, "object:source", 0);
            self.document.objects.push(Object {
                id: object_id,
                source: range,
                unit_id,
                kind: ObjectKind::Source,
            });
        }
    }
}

/// An inline target awaiting provisional admission and object identity.
struct PendingLink {
    /// Original inline source span.
    source: Range<usize>,
    /// Index of the corresponding readable style span.
    span: usize,
    /// The admitted interaction target payload.
    kind: ObjectKind,
}
/// Project parsed inline text and retain semantic spans.
fn inline(
    nodes: &[Node],
    spans: &mut Vec<InlineSpan>,
    links: &mut Vec<PendingLink>,
    soft_breaks: &mut Vec<usize>,
) -> String {
    let mut out = String::new();
    append_inline(nodes, &mut out, spans, links, soft_breaks);
    out
}
/// A leaf's interpretation: its block kind, unit kind, readable payload, and
/// whether selection takes the unit whole.
type Interpreted = (BlockKind, UnitKind, String, bool);
/// Show `raw` as a source card. The terminal shows HTML, and front matter
/// that is not simple properties, as source, so their cards need no
/// explanation.
fn source_leaf(raw: &str) -> Interpreted {
    (
        BlockKind::Source {
            reason: String::new(),
        },
        UnitKind::Source,
        raw.to_owned(),
        true,
    )
}
/// What edit units need of a leaf's syntax: its edit kind and its own text.
/// A `literal` leaf shows its receiving source as it stands.
fn leaf_syntax(leaf: &Leaf, kind: &BlockKind, literal: bool, text: &str) -> LeafSyntax {
    let range = &leaf.node.range;
    let kind = if literal {
        EditKind::Source
    } else {
        match (leaf.node.tag.as_ref(), kind) {
            (Some(Tag::CodeBlock(CodeBlockKind::Fenced(_))), _) => EditKind::FencedCode,
            (Some(Tag::CodeBlock(CodeBlockKind::Indented)), _) => EditKind::IndentedCode,
            (Some(Tag::MetadataBlock(_)), _) => EditKind::FrontMatter,
            (Some(Tag::HtmlBlock), _) => EditKind::Html,
            (_, BlockKind::Table(_)) => EditKind::Table,
            (_, BlockKind::Rule) => EditKind::Rule,
            (_, BlockKind::Source { .. }) => EditKind::Source,
            (_, BlockKind::Image(_)) => EditKind::Image,
            (_, BlockKind::Embed(_)) => EditKind::Embed,
            (Some(Tag::Heading { .. }), _) if atx_opening(&text[range.start..]).is_some() => {
                EditKind::AtxHeading
            }
            (Some(Tag::Heading { .. }), _) => EditKind::SetextHeading,
            (_, BlockKind::Footnote { .. }) => EditKind::Footnote,
            _ if leaf.title => EditKind::CalloutTitle,
            _ if leaf.context.marker.is_some() => EditKind::ListItem,
            _ => EditKind::Paragraph,
        }
    };
    let own = match kind {
        EditKind::Paragraph | EditKind::Footnote | EditKind::SetextHeading => {
            inline_extent(&leaf.node.children)
        }
        // A task of no text takes its text after its box.
        EditKind::ListItem => inline_extent(&leaf.node.children).or_else(|| {
            let task = leaf.node.children.iter().rfind(|node| {
                matches!(
                    node.event,
                    Some(Event::TaskListMarker(_) | Event::TaskState(_))
                )
            })?;
            Some(task.range.end..task.range.end)
        }),
        EditKind::AtxHeading => inline_extent(&leaf.node.children).or_else(|| {
            let at = range.start + atx_opening(&text[range.start..]).unwrap_or(0);
            Some(at..at)
        }),
        EditKind::CalloutTitle => callout_title(text, range.start),
        EditKind::IndentedCode => code_extent(&leaf.node.children, text),
        // A fence of no lines takes its first line at the end of its
        // opening line.
        EditKind::FencedCode => code_extent(&leaf.node.children, text).or_else(|| {
            let at = line_text_end(text, range.start);
            Some(at..at)
        }),
        _ => None,
    };
    let item = (kind == EditKind::ListItem)
        .then(|| leaf.context.item.clone())
        .flatten();
    let mut containers = leaf.context.containers.clone();
    if leaf.title {
        containers.pop();
    }
    LeafSyntax {
        kind,
        own,
        item,
        containers,
    }
}

/// Return the length of the ATX heading opening at the start of `line`: up
/// to three spaces, one to six `#` marks, and the spaces or tabs after them.
/// Return `None` if `line` opens no ATX heading.
fn atx_opening(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let indent = bytes.iter().take(4).take_while(|&&b| b == b' ').count();
    if indent > 3 {
        return None;
    }
    let marks = bytes[indent..].iter().take_while(|&&b| b == b'#').count();
    let after = indent + marks;
    if !(1..=6).contains(&marks)
        || !matches!(bytes.get(after), None | Some(b' ' | b'\t' | b'\n' | b'\r'))
    {
        return None;
    }
    let space = bytes[after..]
        .iter()
        .take_while(|&&b| b == b' ' || b == b'\t')
        .count();
    Some(after + space)
}

/// Return the bytes of a leaf's readable inline content: from its first
/// child to its last, without a task marker before it, a block id after
/// it, or line breaks and blanks at its ends.
fn inline_extent(children: &[Node]) -> Option<Range<usize>> {
    let content = |node: &&Node| {
        !matches!(
            node.event,
            Some(
                Event::SoftBreak
                    | Event::HardBreak
                    | Event::TaskListMarker(_)
                    | Event::TaskState(_)
            )
        )
    };
    let first = children.iter().find(content)?;
    let last = children
        .iter()
        .rev()
        .filter(|node| !matches!(node.event, Some(Event::BlockId(_))))
        .find(content)?;
    (first.range.start <= last.range.end).then_some(first.range.start..last.range.end)
}

/// Return the bytes of a code block's lines: from its first line to the end
/// of the text of its last, or `None` for a block of no lines.
fn code_extent(children: &[Node], text: &str) -> Option<Range<usize>> {
    let start = children.first()?.range.start;
    let mut end = children.last()?.range.end;
    if text[..end].ends_with("\r\n") {
        end -= 2;
    } else if text[..end].ends_with(['\n', '\r']) {
        end -= 1;
    }
    (start <= end).then_some(start..end)
}

/// Return the bytes of the title on the marker line of a callout that starts
/// at `start`: after `[!label]` and any fold sign, and before blanks at the
/// end of the line. A callout of no title gives an empty range at the end of
/// its marker.
fn callout_title(text: &str, start: usize) -> Option<Range<usize>> {
    let end = line_text_end(text, start);
    let line = &text[start..end];
    let open = line.find("[!")?;
    let close = open + line[open..].find(']')? + 1;
    let after = line[close..]
        .strip_prefix(['-', '+'])
        .unwrap_or(&line[close..]);
    let title = after.trim_start_matches([' ', '\t']);
    let from = start + (line.len() - title.len());
    let to = start + line.trim_end_matches([' ', '\t']).len();
    Some(if from < to {
        from..to
    } else {
        let at = start + (line.len() - after.len());
        at..at
    })
}

/// Return the end of the text of the line that holds byte `at`: the first
/// line terminator at or after it, or the end of `text`.
pub(crate) fn line_text_end(text: &str, at: usize) -> usize {
    text[at..]
        .find(['\n', '\r'])
        .map_or(text.len(), |offset| at + offset)
}

/// The unique GitHub id the parser gave a heading, or "" for a heading of no
/// text.
fn heading_id(tag: Option<&Tag<'_>>) -> String {
    match tag {
        Some(Tag::Heading { id: Some(id), .. }) => id.to_string(),
        _ => String::new(),
    }
}
/// An image's readable text: its label, then its destination unless the
/// label already names it, as an unlabelled embed's does.
fn image_text(label: &str, destination: &str) -> String {
    if label.is_empty() || label == destination {
        destination.to_owned()
    } else {
        format!("{label} ({destination})")
    }
}
/// The image or embed a paragraph holds alone, beside whitespace, and
/// whether it embeds a note.
fn lone_embed(node: &Node) -> Option<(EmbedBlock, bool)> {
    if !matches!(node.tag, Some(Tag::Paragraph)) {
        return None;
    }
    let mut rest = node.children.iter().filter(|child| {
        !matches!(child.event, Some(Event::SoftBreak | Event::HardBreak))
            && !matches!(&child.event, Some(Event::Text(text)) if text.trim().is_empty())
    });
    let image = rest.next()?;
    if rest.next().is_some() {
        return None;
    }
    let label = plain(&image.children);
    match &image.tag {
        Some(Tag::Image {
            dest_url, title, ..
        }) => Some((
            EmbedBlock {
                link: Link {
                    label,
                    destination: dest_url.to_string(),
                    title: title.to_string(),
                    wiki: false,
                },
                width: None,
                height: None,
            },
            false,
        )),
        Some(Tag::Embed(embed)) => Some((
            EmbedBlock {
                link: Link {
                    label,
                    destination: embed.target.to_string(),
                    title: String::new(),
                    wiki: true,
                },
                width: embed.width,
                height: embed.height,
            },
            embed.kind == EmbedKind::Note,
        )),
        _ => None,
    }
}
/// Append readable inline content without interpreting terminal controls.
fn append_inline(
    nodes: &[Node],
    out: &mut String,
    spans: &mut Vec<InlineSpan>,
    links: &mut Vec<PendingLink>,
    soft_breaks: &mut Vec<usize>,
) {
    for node in nodes {
        let start = out.len();
        if let Some(tag) = &node.tag {
            let (child_spans, child_links) = (spans.len(), links.len());
            append_inline(&node.children, out, spans, links, soft_breaks);
            let image = match tag {
                Tag::Image { dest_url, .. } => Some(dest_url.as_ref()),
                Tag::Embed(embed) => Some(embed.target.as_ref()),
                _ => None,
            };
            if let Some(destination) = image {
                let label = out[start..].to_owned();
                out.truncate(start);
                spans.truncate(child_spans);
                links.truncate(child_links);
                out.push_str(&image_text(&label, destination));
            }
            let role = match tag {
                Tag::Emphasis => Some(InlineRole::Emphasis),
                Tag::Strong => Some(InlineRole::Strong),
                Tag::Strikethrough => Some(InlineRole::Strike),
                Tag::Highlight => Some(InlineRole::Highlight),
                Tag::Link { .. } => Some(InlineRole::Link),
                _ => None,
            };
            if let Some(role) = role {
                let span = spans.len();
                spans.push(InlineSpan {
                    range: start..out.len(),
                    role,
                    object: None,
                });
                if let Tag::Link {
                    link_type,
                    dest_url,
                    title,
                    ..
                } = tag
                {
                    links.push(PendingLink {
                        source: node.range.clone(),
                        span,
                        kind: ObjectKind::Link(Link {
                            label: out[start..].into(),
                            destination: match link_type {
                                LinkType::Email => format!("mailto:{dest_url}"),
                                _ => dest_url.to_string(),
                            },
                            title: title.to_string(),
                            wiki: matches!(link_type, LinkType::WikiLink { .. }),
                        }),
                    });
                }
            }
        } else {
            match &node.event {
                Some(Event::Text(text)) => out.push_str(text),
                Some(Event::Hashtag(name)) => {
                    out.push('#');
                    out.push_str(name);
                    spans.push(InlineSpan {
                        range: start..out.len(),
                        role: InlineRole::Tag,
                        object: None,
                    });
                }
                // A block id names its block, and shows nothing.
                Some(Event::BlockId(_)) => {}
                // Math shows as code.
                Some(Event::InlineMath(text) | Event::DisplayMath(text)) => {
                    out.push_str(text);
                    spans.push(InlineSpan {
                        range: start..out.len(),
                        role: InlineRole::Code,
                        object: None,
                    });
                }
                Some(Event::InlineHtml(text)) => out.push_str(text),
                Some(Event::Code(text)) => {
                    out.push_str(text);
                    spans.push(InlineSpan {
                        range: start..out.len(),
                        role: InlineRole::Code,
                        object: None,
                    });
                }
                Some(Event::SoftBreak) => {
                    soft_breaks.push(out.len());
                    out.push('\n');
                }
                Some(Event::HardBreak) => out.push('\n'),
                Some(Event::TaskListMarker(done)) => {
                    let marker = if *done { "[x] " } else { "[ ] " };
                    out.push_str(marker);
                    spans.push(InlineSpan {
                        range: start..out.len(),
                        role: if *done {
                            InlineRole::TaskDone
                        } else {
                            InlineRole::TaskOpen
                        },
                        object: None,
                    });
                }
                // Another state reads as Obsidian writes it.
                Some(Event::TaskState(state)) => {
                    out.push('[');
                    out.push(*state);
                    out.push_str("] ");
                }
                Some(Event::FootnoteReference(label)) => {
                    out.push('[');
                    out.push_str(label);
                    out.push(']');
                    let span = spans.len();
                    spans.push(InlineSpan {
                        range: start..out.len(),
                        role: InlineRole::Link,
                        object: None,
                    });
                    links.push(PendingLink {
                        source: node.range.clone(),
                        span,
                        kind: ObjectKind::Footnote {
                            label: label.to_string(),
                        },
                    });
                }
                _ => {}
            }
        }
    }
}
/// The text of literal content, such as code or front matter, as written.
fn raw_text(nodes: &[Node]) -> String {
    nodes
        .iter()
        .filter_map(|node| match &node.event {
            Some(Event::Text(text)) => Some(&**text),
            _ => None,
        })
        .collect()
}
/// Project readable payload without retaining interaction metadata.
fn plain(nodes: &[Node]) -> String {
    inline(nodes, &mut Vec::new(), &mut Vec::new(), &mut Vec::new())
}
/// Count parser table cells before rich adaptation.
fn count_cells(node: &Node) -> usize {
    usize::from(matches!(node.tag, Some(Tag::TableCell)))
        + node.children.iter().map(count_cells).sum::<usize>()
}
/// Where one table cell's text lies in its table's readable text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CellSpan {
    /// Body row index, or `None` for the header.
    pub(crate) row: Option<usize>,
    /// Key of the body row, or `None` for the header.
    pub(crate) row_key: Option<u64>,
    /// Column index.
    pub(crate) column: usize,
    /// Key of the cell.
    pub(crate) key: u64,
    /// Bytes of the cell in the table's readable text.
    pub(crate) text: Range<usize>,
}

/// Return where each cell's text lies in the readable text that
/// [`table_text`] builds, header first and in reading order.
pub(crate) fn cell_spans(table: &MarkdownTable) -> Vec<CellSpan> {
    let mut spans = Vec::new();
    let mut at = 0;
    let lines = iter::once((None, &table.headers)).chain(
        table
            .rows
            .iter()
            .enumerate()
            .map(|(i, r)| (Some((i, r.key)), &r.cells)),
    );
    for (index, (row, cells)) in lines.enumerate() {
        at += usize::from(index > 0);
        for (column, cell) in cells.iter().enumerate() {
            at += usize::from(column > 0);
            spans.push(CellSpan {
                row: row.map(|(i, _)| i),
                row_key: row.map(|(_, key)| key),
                column,
                key: cell.key,
                text: at..at + cell.text.len(),
            });
            at += cell.text.len();
        }
    }
    spans
}

/// Join a table's cells into readable text: tabs between cells and newlines
/// between rows, as [`cell_spans`] places them.
fn table_text(table: &MarkdownTable) -> String {
    let mut out = String::new();
    for (index, cells) in iter::once(&table.headers)
        .chain(table.rows.iter().map(|r| &r.cells))
        .enumerate()
    {
        if index > 0 {
            out.push('\n');
        }
        for (column, cell) in cells.iter().enumerate() {
            if column > 0 {
                out.push('\t');
            }
            out.push_str(&cell.text);
        }
    }
    out
}

/// Parse one accepted revision. Limits degrade accepted content to recoverable
/// source cards.
pub fn parse_document(
    source: &SourceSnapshot,
    limits: &ParseLimits,
    previous: Option<&DocumentSnapshot>,
) -> DocumentSnapshot {
    let text = source.text();
    let mut builder = Builder {
        document: DocumentSnapshot {
            source: source.clone(),
            limits: *limits,
            blocks: Vec::new(),
            units: Vec::new(),
            objects: Vec::new(),
            outline: Vec::new(),
            block_anchors: Vec::new(),
            provisional: None,
            degraded: None,
            identities: HashMap::new(),
            unit_index: HashMap::new(),
            estimated_bytes: 0,
            parse: None,
            syntax: Vec::new(),
        },
        previous,
        limits,
        containers: Vec::new(),
    };
    // Comments are hidden before parsing. Every byte keeps its offset, so
    // source ranges still index `text`, which source cards show.
    let parsed = canopy_xmark::hide_comments(&text, Options::obsidian());
    let Some(Parsed { cache, watch }) = parse_tree(&parsed, source, limits, previous) else {
        builder.document.degraded = Some("node or depth limit".into());
        builder.source_fallback(&text, "Semantic node or depth limit");
        builder.document.estimated_bytes = builder.document.estimate_bytes();
        return builder.document;
    };
    let mut leaves = Vec::new();
    collect(&cache.roots, &Context::default(), &mut leaves);
    let tail = (!source.lifecycle.is_complete())
        .then(|| watch.open_tail(&parsed, &cache.definitions))
        .flatten();
    builder.document.provisional = tail.as_ref().map(|tail| tail.start..text.len());
    if let Some(region) = &builder.document.provisional {
        let excluded: Vec<_> = cache
            .definitions
            .iter()
            .filter(|r| r.start >= region.start)
            .cloned()
            .collect();
        if !excluded.is_empty() {
            let mut bytes = parsed.as_bytes().to_vec();
            for range in excluded {
                for byte in &mut bytes[range] {
                    if *byte != b'\n' && *byte != b'\r' {
                        *byte = b' ';
                    }
                }
            }
            let masked =
                String::from_utf8(bytes).expect("offset-preserving ASCII masks preserve UTF-8");
            if let Some(masked) = tree(&masked, limits, 0, &Resume::default(), Default::default()) {
                leaves.clear();
                collect(&masked.cache.roots, &Context::default(), &mut leaves);
            }
            let range = region.clone();
            let line_start = text[..range.start].rfind('\n').map_or(0, |at| at + 1);
            let quote_depth = tail.as_ref().map_or(0, |tail| tail.quote_depth);
            leaves.push(Leaf {
                node: Node {
                    range,
                    tag: Some(Tag::HtmlBlock),
                    event: None,
                    children: Vec::new(),
                },
                names: None,
                title: false,
                context: Context {
                    quote_depth,
                    enclosing: line_start,
                    ..Context::default()
                },
            });
        }
    }
    leaves.sort_by_key(|leaf| leaf.node.range.start);
    for leaf in &leaves {
        // A paragraph of only a block id marks the block before it, and
        // shows nothing itself.
        if let Some(named) = &leaf.names {
            builder.anchor(named.id.clone(), named.source.clone());
            continue;
        }
        builder.leaf(leaf, &text);
    }
    builder.document.parse = Some(Arc::new(cache));
    builder.document.estimated_bytes = builder.document.estimate_bytes();
    builder.document
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// A destination classified without filesystem inference or shell
/// interpolation.
pub(crate) enum ResolvedLink {
    /// A heading or block of the document itself, which the reader jumps to.
    Fragment(String),
    /// An HTTP(S) or `mailto:` URL, which the runtime opens.
    External(url::Url),
    /// A document of the host's own, which only the host can find.
    Local(LocalLink),
    /// A destination that nothing opens, and why.
    Unavailable(String),
}
#[derive(Clone, Debug, PartialEq, Eq)]
/// A link to a document of the host's own: a relative or absolute path, a
/// `file:` URL, or a wikilink. The reader never touches the filesystem; the
/// host decides what the path names.
pub struct LocalLink {
    /// The path without its fragment, percent-decoded unless a wikilink
    /// wrote it.
    pub path: String,
    /// The heading or block anchor after `#`, if any, percent-decoded unless
    /// a wikilink wrote it.
    pub fragment: Option<String>,
    /// Whether a wikilink named the document. Its path may omit an
    /// extension, and the host may resolve it by name.
    pub wiki: bool,
}
/// Resolve without filesystem inference. Only control-free HTTP(S) and
/// `mailto:` URLs open. Without a base URL, a relative path or `file:` URL is
/// local to the host.
pub(crate) fn resolve_link(destination: &str, base: Option<&url::Url>) -> ResolvedLink {
    if destination.chars().any(char::is_control) {
        return ResolvedLink::Unavailable("URL contains control characters".into());
    }
    if let Some(fragment) = destination.strip_prefix('#') {
        let fragment = percent_decode(fragment);
        if fragment.is_empty() {
            return ResolvedLink::Unavailable("Link names no anchor".into());
        }
        return ResolvedLink::Fragment(fragment);
    }
    let parsed = match (url::Url::parse(destination), base) {
        (Err(url::ParseError::RelativeUrlWithoutBase), Some(base)) => base.join(destination),
        (Err(url::ParseError::RelativeUrlWithoutBase), None) => return local_link(destination),
        (parsed, _) => parsed,
    };
    match parsed {
        Ok(url) if matches!(url.scheme(), "http" | "https") && url.host_str().is_some() => {
            ResolvedLink::External(url)
        }
        Ok(url) if url.scheme() == "mailto" => ResolvedLink::External(url),
        Ok(url) if url.scheme() == "file" => local_link(&url[url::Position::BeforePath..]),
        Ok(url) => ResolvedLink::Unavailable(format!("{}: links do not open", url.scheme())),
        Err(url::ParseError::RelativeUrlWithCannotBeABaseBase) => {
            ResolvedLink::Unavailable("Relative URL needs a valid host base URL".into())
        }
        Err(error) => ResolvedLink::Unavailable(format!("Link is not a valid URL: {error}")),
    }
}
/// Split a local destination into its decoded path and fragment.
fn local_link(destination: &str) -> ResolvedLink {
    let LinkTarget { path, fragment } = split_destination(destination);
    if path.is_empty() {
        return ResolvedLink::Unavailable("Link names no document".into());
    }
    ResolvedLink::Local(LocalLink {
        path,
        fragment,
        wiki: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FinishOutcome, source_store::SourceStore};
    fn complete(text: &str) -> DocumentSnapshot {
        parse_document(
            &SourceStore::complete(text).unwrap().snapshot(),
            &ParseLimits::default(),
            None,
        )
    }
    fn receiving(text: &str) -> DocumentSnapshot {
        let mut s = SourceStore::receiving();
        s.append(text).unwrap();
        parse_document(&s.snapshot(), &ParseLimits::default(), None)
    }
    /// What a document reads as, apart from its identities.
    fn reading(doc: &DocumentSnapshot) -> String {
        let mut out = format!("{:?}\n{:?}\n", doc.provisional, doc.degraded);
        for (block, unit) in doc.blocks.iter().zip(&doc.units) {
            // Table cells carry identities, which a fresh parse allocates
            // anew.
            let kind = format!("{:?}", block.kind);
            let mut kind = kind.as_str();
            let mut plain = String::new();
            while let Some(at) = kind.find("key: ") {
                plain.push_str(&kind[..at]);
                kind = kind[at + 5..].trim_start_matches(|c: char| c.is_ascii_digit());
            }
            plain.push_str(kind);
            out.push_str(&format!(
                "{:?} {plain} {:?} {:?} {:?}\n",
                block.source, block.quote_kind, block.alerts, unit.text
            ));
        }
        for entry in &doc.outline {
            out.push_str(&format!("{} {}\n", entry.slug, entry.text));
        }
        for anchor in &doc.block_anchors {
            out.push_str(&format!("{} {:?}\n", anchor.id, anchor.source));
        }
        for object in &doc.objects {
            out.push_str(&format!("{:?} {:?}\n", object.source, object.kind));
        }
        out
    }
    #[test]
    fn a_parse_of_another_epoch_is_never_resumed() {
        // An edit makes a shorter text in a new epoch, while the reader still
        // holds the parse of the longer one.
        let long = complete("# One\n\nalpha beta gamma delta\n\nlast paragraph here\n");
        let short = SourceStore::complete("x\n").unwrap();
        let document = parse_document(&short.snapshot(), &ParseLimits::default(), Some(&long));
        assert_eq!(document.blocks.len(), 1);
        assert_eq!(document.units[0].text, "x");
    }

    #[test]
    fn cell_spans_place_each_cell_in_its_tables_text() {
        let doc = complete(
            "---\ntitle: A\nnote: B b\n---\n\n| H1 | H2 |\n| - | - |\n| a | bb |\n|  | c\tc |\n",
        );
        let mut tables = 0;
        for block in &doc.blocks {
            let BlockKind::Table(table) = &block.kind else {
                continue;
            };
            tables += 1;
            let text = &doc.unit(block.unit_id).unwrap().text;
            assert_eq!(text, &table_text(table));
            let cells = iter::once(&table.headers)
                .chain(table.rows.iter().map(|row| &row.cells))
                .flatten();
            let spans = cell_spans(table);
            assert_eq!(spans.len(), cells.clone().count());
            for (span, cell) in spans.iter().zip(cells) {
                assert_eq!(&text[span.text.clone()], cell.text, "{span:?}");
                assert_eq!(span.key, cell.key);
            }
        }
        assert_eq!(tables, 2, "front matter and a pipe table");
    }

    #[test]
    fn an_inline_footnote_reads_as_a_footnote() {
        let doc = complete("Text^[an inline note].\n\nAfter.\n");
        let readable: Vec<&str> = doc.units.iter().map(|unit| unit.text.as_str()).collect();
        assert_eq!(readable, ["Text[inline-1].", "an inline note", "After."]);
        assert!(matches!(doc.blocks[1].kind, BlockKind::Footnote { .. }));
    }
    #[test]
    fn a_stream_parsed_in_pieces_reads_as_a_whole_parse() {
        let text = "# Intro\n\nSee [the site][site], a note[^n], and #tag.\n\n[site]: https://example.com\n\n[^n]: The note.\n\n# Intro\n\n> [!tip] Water\n> Drink.\n\n- one\n- two ^two\n\n^list\n\n| a | b |\n| - | - |\n| 1 | 2 | 3 |\n\n```rust\nfn main() {}\n```\n\nAgain [site] and[^n] [[Note#Intro]].\n\n## Later\n\nA long paragraph\nthat wraps\nover lines.\n\n# Intro\n";
        let mut store = SourceStore::receiving();
        let mut previous: Option<DocumentSnapshot> = None;
        for chunk in text.as_bytes().chunks(7) {
            store.append(str::from_utf8(chunk).unwrap()).unwrap();
            let snapshot = store.snapshot();
            let pieces = parse_document(&snapshot, &ParseLimits::default(), previous.as_ref());
            let whole = parse_document(&snapshot, &ParseLimits::default(), None);
            assert_eq!(
                reading(&pieces),
                reading(&whole),
                "at {} bytes",
                snapshot.len()
            );
            previous = Some(pieces);
        }
    }
    #[test]
    fn an_append_can_still_change_the_blocks_before_it() {
        // Lines that first read as a block of their own, and then go on with
        // the block before them.
        let texts = [
            "Intro.\n\n| A | B |\n| - | - |\n| x | y |\n",
            "Intro.\n\nSee\n#tag here\n",
            "Intro.\n\n> Quoted\n#tag here\n",
            "Intro.\n\nSee\n***bold** and italic*\n",
            "Intro.\n\nSee\n```a` code\n",
            "Intro.\n\nSee\n<divine> words\n",
            "Intro.\n\n1. one\n\n2. two\n",
            // The second line of a table can break it.
            "Intro.\n\nSee\n| A |\n| - | b\n",
            "Intro.\n\n> Quoted\n| A |\n> | - | b\n",
            // A definition takes a line that cannot interrupt a paragraph.
            "Intro.\n\n[site]: /url\n2) two\n\nEnd.\n",
            "Intro.\n\n[site]: /url\n-\n\nEnd.\n",
            "Intro.\n\n[site]: /url\n\"\nEnd\"\n",
            // A comment shows its marker until it ends.
            "Intro.\n\n%%\n\nHidden.\n\n%%\n\nEnd.\n",
            // A metadata block reads as a rule and text until it ends.
            "Intro.\n\n---\nkey: value\n\n# Part\n\nmore\n---\n\nEnd.\n",
        ];
        for text in texts {
            let mut store = SourceStore::receiving();
            let mut previous: Option<DocumentSnapshot> = None;
            for ch in text.chars() {
                store.append(ch.encode_utf8(&mut [0; 4])).unwrap();
                let snapshot = store.snapshot();
                let pieces = parse_document(&snapshot, &ParseLimits::default(), previous.as_ref());
                let whole = parse_document(&snapshot, &ParseLimits::default(), None);
                assert_eq!(
                    reading(&pieces),
                    reading(&whole),
                    "{text:?} at {} bytes",
                    snapshot.len()
                );
                previous = Some(pieces);
            }
        }
    }
    fn assert_spans(doc: &DocumentSnapshot) {
        let text = doc.source.text();
        for range in doc
            .blocks
            .iter()
            .map(|b| &b.source)
            .chain(doc.units.iter().map(|u| &u.source))
            .chain(doc.objects.iter().map(|o| &o.source))
        {
            assert!(range.start <= range.end && range.end <= text.len());
            assert!(text.is_char_boundary(range.start));
            assert!(text.is_char_boundary(range.end));
        }
        for unit in &doc.units {
            for span in &unit.spans {
                assert!(unit.text.get(span.range.clone()).is_some());
            }
        }
    }
    #[test]
    fn independent_readable_and_exact_source_goldens() {
        let text = "AT &amp; T **bold**.\r\n\r\n# Heading\r\n\r\n![cat](img/cat.png)\r\n";
        let doc = complete(text);
        assert_eq!(
            doc.readable_text(),
            "AT & T bold.\n\nHeading\n\ncat (img/cat.png)"
        );
        assert_eq!(&*doc.source.text(), text);
        assert_eq!(doc.outline[0].slug, "heading");
        assert_spans(&doc);
        let first = &doc.units[0];
        assert_eq!(
            first
                .spans
                .iter()
                .find(|s| s.role == InlineRole::Strong)
                .map(|s| &first.text[s.range.clone()]),
            Some("bold")
        );
        let range = ReadingRange {
            start: ReadingPosition {
                unit_id: first.id,
                offset: 0,
            },
            end: ReadingPosition {
                unit_id: first.id,
                offset: 6,
            },
        };
        assert_eq!(doc.copy_range(&range).as_deref(), Some("AT & T"));
    }
    #[test]
    fn parser_table_grammar_missing_and_ignored_cells() {
        let text = "| A | B |\n| - | - |\n| a\\|b | `c` | ignored |\n| short |\n";
        let doc = complete(text);
        assert_eq!(doc.readable_text(), "A\tB\na|b\tc\nshort\t");
        let BlockKind::Table(table) = &doc.blocks[0].kind else {
            panic!("table");
        };
        assert!(table.ignored_excess);
        assert_eq!(table.rows[0].cells.len(), 2);
        assert_eq!(table.rows[1].cells[1].text, "");
        assert_eq!(table.rows[1].cells[1].source, None);
        assert_eq!(table.rows[0].cells[0].key, table.headers[0].key);
        assert_spans(&doc);
        let bad = complete("A | B\n---\nx | y\n");
        assert!(
            !bad.blocks
                .iter()
                .any(|b| matches!(b.kind, BlockKind::Table(_)))
        );
    }
    #[test]
    fn receiving_tables_are_entire_literal_until_a_following_block_or_finish() {
        for tail in ["", "\n", "\n\n", "\n\n\n"] {
            let text = format!("A | B\n- | -\nx | y{tail}");
            let doc = receiving(&text);
            assert_eq!(doc.readable_text(), text);
            assert!(doc.objects.is_empty());
            assert!(!doc.units[0].atomic);
        }
        let text = "A | B\n- | -\nx | y\n\nafter\n";
        let doc = receiving(text);
        assert!(matches!(doc.blocks[0].kind, BlockKind::Table(_)));
        assert!(
            doc.objects
                .iter()
                .any(|o| matches!(o.kind, ObjectKind::Table))
        );
        let doc = complete("A | B\n- | -\nx | y");
        assert_eq!(doc.readable_text(), "A\tB\nx\ty");
    }
    #[test]
    fn references_admit_only_after_their_closing_boundary() {
        let prefix = "[label][r]\n\n[r]: https://example.com";
        for tail in ["", "\n", "\n  \"title\""] {
            let text = format!("{prefix}{tail}");
            let doc = receiving(&text);
            assert!(doc.objects.is_empty(), "{text:?}: {:?}", doc.objects);
            assert_eq!(doc.units[0].text, "[label][r]");
            assert_eq!(
                doc.units.last().unwrap().text,
                format!("[r]: https://example.com{tail}")
            );
        }
        for tail in ["\n\n", "\n\nnext"] {
            let doc = receiving(&format!("{prefix}{tail}"));
            let link = doc
                .objects
                .iter()
                .find_map(|o| {
                    if let ObjectKind::Link(link) = &o.kind {
                        Some(link)
                    } else {
                        None
                    }
                })
                .unwrap();
            assert_eq!(link.label, "label");
            assert_eq!(link.destination, "https://example.com");
        }
        let doc = complete(&format!("{prefix}\n\n[r]: https://second.invalid\n"));
        assert!(doc.objects.iter().any(
            |o| matches!(&o.kind,ObjectKind::Link(link) if link.destination=="https://example.com")
        ));
    }
    #[test]
    fn code_closure_payload_and_atomic_copy() {
        let doc = receiving("```rust\r\nx\r\n```\r\n");
        assert_eq!(doc.provisional, None);
        let BlockKind::Code(code) = &doc.blocks[0].kind else {
            panic!("code");
        };
        assert_eq!(&*code.payload, "x\n");
        assert!(!code.receiving);
        let unit = &doc.units[0];
        let range = ReadingRange {
            start: ReadingPosition {
                unit_id: unit.id,
                offset: 1,
            },
            end: ReadingPosition {
                unit_id: unit.id,
                offset: 1,
            },
        };
        assert_eq!(doc.copy_range(&range).as_deref(), Some("x\n"));
        assert!(receiving("```ru").objects.is_empty());
        assert_eq!(receiving("```ru").units[0].text, "```ru");
        let doc = receiving("```ru\nx");
        assert!(matches!(&doc.blocks[0].kind,BlockKind::Code(code) if code.receiving));
        assert!(doc.objects.is_empty());
        assert!(
            matches!(&complete("```\n").blocks[0].kind,BlockKind::Code(code) if code.payload.is_empty())
        );
    }
    #[test]
    fn receiving_fences_require_parser_closure_and_a_complete_closing_line() {
        for text in [
            "```\nx\n```",
            "```\nx\n    ```\n",
            "```\nx\n> ```\n",
            "> ```\n> x\n>     ```\n",
        ] {
            let doc = receiving(text);
            assert!(doc.provisional.is_some(), "{text:?}");
            assert!(doc.objects.is_empty(), "{text:?}");
            assert!(matches!(&doc.blocks[0].kind, BlockKind::Code(code) if code.receiving));
            assert_eq!(&*doc.source.text(), text);
        }
        for text in [
            "```\nx\n```\n",
            "```\nx\n   ```\n",
            "~~~\nx\n~~~~\r\n",
            "> > ```\n> > x\n> > ```\n",
            "- ```\n  x\n  ```\n",
        ] {
            let doc = receiving(text);
            assert_eq!(doc.provisional, None, "{text:?}");
            assert!(matches!(&doc.blocks[0].kind, BlockKind::Code(code) if !code.receiving));
            assert!(
                doc.objects
                    .iter()
                    .any(|object| matches!(object.kind, ObjectKind::Code))
            );
        }
        let mut source = SourceStore::receiving();
        source.append("```\nx\n```").unwrap();
        let first = parse_document(&source.snapshot(), &ParseLimits::default(), None);
        assert!(first.objects.is_empty());
        source.append("suffix\n").unwrap();
        let next = parse_document(&source.snapshot(), &ParseLimits::default(), Some(&first));
        assert!(next.objects.is_empty());
        assert_eq!(next.units[0].text, "x\n```suffix\n");
        source.finish(FinishOutcome::Completed);
        let finished = parse_document(&source.snapshot(), &ParseLimits::default(), Some(&next));
        assert!(finished.provisional.is_none());
        assert_eq!(
            finished.readable_text(),
            complete("```\nx\n```suffix\n").readable_text()
        );
    }
    #[test]
    fn identities_grow_reclassify_and_never_recycle() {
        let mut source = SourceStore::receiving();
        source.append("same\n\ntext").unwrap();
        let first = parse_document(&source.snapshot(), &ParseLimits::default(), None);
        source.append(" grows").unwrap();
        let second = parse_document(&source.snapshot(), &ParseLimits::default(), Some(&first));
        assert_eq!(first.units[0].id, second.units[0].id);
        assert_eq!(first.units[1].id, second.units[1].id);
        source.append("\n----\n").unwrap();
        let third = parse_document(&source.snapshot(), &ParseLimits::default(), Some(&second));
        assert_ne!(second.units[1].id, third.units[1].id);
        assert_eq!(first.units[0].id, third.units[0].id);
        let independently_rejected =
            parse_document(&source.snapshot(), &ParseLimits::default(), None);
        assert_ne!(third.units[1].id, independently_rejected.units[1].id);
    }
    #[test]
    fn whitespace_only_lines_are_blank_boundaries() {
        let doc = receiving("see https://example.com\n \t\n");
        assert_eq!(doc.provisional, None);
        assert!(
            doc.objects
                .iter()
                .any(|object| matches!(object.kind, ObjectKind::Link(_)))
        );
        assert!(
            receiving("see https://example.com\n  ")
                .provisional
                .is_some()
        );
    }
    #[test]
    fn short_fixtures_all_utf8_splits_and_codepoint_appends_finish_like_static() {
        let fixtures = [
            "",
            "é\r\n\t終😀",
            "Title\n===\n",
            "[x][r]\n\n[r]: /target\n\n",
            "| A | B |\n| - | - |\n| x | y |\n",
            "```luau\nprint('é')\n```",
            "- **a**\n- b\n",
            "e\u{301} &amp; `x`\n",
        ];
        for text in fixtures {
            let expected = complete(text).readable_text();
            for split in (0..=text.len()).filter(|i| text.is_char_boundary(*i)) {
                let mut source = SourceStore::receiving();
                let mut prior = None;
                for chunk in [&text[..split], "", &text[split..]] {
                    source.append(chunk).unwrap();
                    let next =
                        parse_document(&source.snapshot(), &ParseLimits::default(), prior.as_ref());
                    assert_spans(&next);
                    prior = Some(next);
                }
                source.finish(FinishOutcome::Completed);
                let doc =
                    parse_document(&source.snapshot(), &ParseLimits::default(), prior.as_ref());
                assert_eq!(doc.readable_text(), expected, "{text:?} split {split}");
                assert_eq!(&*doc.source.text(), text);
            }
            let mut source = SourceStore::receiving();
            let mut previous = None;
            for ch in text.chars() {
                source.append(ch.encode_utf8(&mut [0; 4])).unwrap();
                let doc = parse_document(
                    &source.snapshot(),
                    &ParseLimits::default(),
                    previous.as_ref(),
                );
                assert_spans(&doc);
                previous = Some(doc);
            }
            source.finish(FinishOutcome::Aborted("interrupted".into()));
            assert_eq!(
                parse_document(
                    &source.snapshot(),
                    &ParseLimits::default(),
                    previous.as_ref()
                )
                .readable_text(),
                expected
            );
        }
    }
    #[test]
    fn limits_degrade_without_dropping_accepted_source() {
        let text = "one\n\ntwo\n";
        let source = SourceStore::complete(text).unwrap();
        for max_nodes in [0, 1, 2] {
            let doc = parse_document(
                &source.snapshot(),
                &ParseLimits {
                    max_nodes,
                    ..Default::default()
                },
                None,
            );
            assert!(doc.degraded.is_some());
            assert_eq!(doc.readable_text(), text);
        }
        let source = SourceStore::complete("A | B\n- | -\nx | y").unwrap();
        let doc = parse_document(
            &source.snapshot(),
            &ParseLimits {
                max_table_cells: 3,
                ..Default::default()
            },
            None,
        );
        assert!(doc.degraded.is_some());
        assert_eq!(doc.readable_text(), &*source.snapshot().text());
    }
    #[test]
    fn heading_slug_duplicates_links_and_url_policy() {
        let doc = complete(
            "# Héllo, World!\n\n# Héllo, World!\n\nhttps://example.com/a_(b). `https://code.invalid`\n",
        );
        assert_eq!(
            doc.outline
                .iter()
                .map(|h| h.slug.as_str())
                .collect::<Vec<_>>(),
            ["héllo-world", "héllo-world-1"]
        );
        let links: Vec<_> = doc
            .objects
            .iter()
            .filter_map(|o| {
                if let ObjectKind::Link(l) = &o.kind {
                    Some(l.destination.as_str())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(links, ["https://example.com/a_(b)"]);
        let base = url::Url::parse("https://example.com/docs/").unwrap();
        assert!(
            matches!(resolve_link("../a",Some(&base)),ResolvedLink::External(url) if url.as_str()=="https://example.com/a")
        );
        for (written, opens) in [
            ("mailto:a@b.test", "mailto:a@b.test"),
            (
                "MAILTO:a@b.test?subject=x y",
                "mailto:a@b.test?subject=x%20y",
            ),
        ] {
            assert!(
                matches!(resolve_link(written, Some(&base)), ResolvedLink::External(url) if url.as_str() == opens),
                "{written}"
            );
        }
        assert!(matches!(resolve_link("#part",None),ResolvedLink::Fragment(s) if s=="part"));
        assert!(
            matches!(resolve_link("#Far%20Away",None),ResolvedLink::Fragment(s) if s=="Far Away")
        );
        assert!(matches!(
            resolve_link("#", None),
            ResolvedLink::Unavailable(_)
        ));
        for value in [
            "javascript:alert(1)",
            "https://example.com/\n",
            "mailto:a@b.test\n",
        ] {
            assert!(matches!(
                resolve_link(value, None),
                ResolvedLink::Unavailable(_)
            ));
        }
        for base in [None, Some(&base)] {
            assert_eq!(
                resolve_link("https://a.test:port/", base),
                ResolvedLink::Unavailable("Link is not a valid URL: invalid port number".into())
            );
        }
    }
    #[test]
    fn a_link_in_the_label_of_an_image_is_text() {
        let doc = complete("a ![b [c](one.md) d](image.png) and *e* [f](two.md)\n");
        let links: Vec<_> = doc
            .objects
            .iter()
            .filter_map(|object| match &object.kind {
                ObjectKind::Link(link) => Some((link.label.as_str(), link.destination.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(links, [("f", "two.md")]);
        let unit = &doc.units[0];
        let linked: Vec<_> = unit
            .spans
            .iter()
            .filter(|span| span.object.is_some())
            .map(|span| (&unit.text[span.range.clone()], span.role))
            .collect();
        assert_eq!(linked, [("f", InlineRole::Link)]);
    }
    #[test]
    fn wikilinks_and_relative_paths_resolve_to_host_documents() {
        let doc = complete(
            "[[work/verber|Verber]] [[Note#Plans]] [[#Local Part]] [m](my%20note.md#a%20b)\n",
        );
        let links: Vec<_> = doc
            .objects
            .iter()
            .filter_map(|o| match &o.kind {
                ObjectKind::Link(link) => Some(link.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            links
                .iter()
                .map(|l| (l.label.as_str(), l.wiki))
                .collect::<Vec<_>>(),
            [
                ("Verber", true),
                ("Note › Plans", true),
                ("Local Part", true),
                ("m", false)
            ]
        );
        let local = |path: &str, fragment: Option<&str>, wiki| {
            ResolvedLink::Local(LocalLink {
                path: path.into(),
                fragment: fragment.map(Into::into),
                wiki,
            })
        };
        let resolved: Vec<_> = links.iter().map(|l| l.resolve(None)).collect();
        assert_eq!(
            resolved,
            [
                local("work/verber", None, true),
                local("Note", Some("Plans"), true),
                ResolvedLink::Fragment("Local Part".into()),
                local("my note.md", Some("a b"), false),
            ]
        );
        assert_eq!(
            resolve_link("/tmp/file", None),
            local("/tmp/file", None, false)
        );
        assert_eq!(
            resolve_link("file:///tmp/a%20b.md?q#x", None),
            local("/tmp/a b.md", Some("x"), false)
        );
        // An empty fragment names no anchor.
        assert_eq!(
            resolve_link("note.md#", None),
            local("note.md", None, false)
        );
        // A base URL still makes relative paths URLs, but not wikilinks.
        let base = url::Url::parse("https://example.com/docs/").unwrap();
        assert!(matches!(
            links[3].resolve(Some(&base)),
            ResolvedLink::External(_)
        ));
        assert_eq!(
            links[0].resolve(Some(&base)),
            local("work/verber", None, true)
        );
    }
    #[test]
    fn block_ids_mark_their_blocks_and_leave_the_readable_text() {
        let text = "Para one ^p1\n\n- item a ^li\n- item b\n\n^list\n\n| a |\n| - |\n| 1 |\n\n^tab\n\n## Head ^h\n\nx^y and ^bad! and ^p1 dup ^p1\n";
        let doc = complete(text);
        let ids: Vec<(&str, &str)> = doc
            .block_anchors
            .iter()
            .map(|anchor| {
                (
                    anchor.id.as_str(),
                    text[anchor.source.clone()].lines().next().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            ids,
            [
                ("p1", "Para one ^p1"),
                ("li", "item a ^li"),
                ("list", "- item a ^li"),
                ("tab", "| a |"),
                ("h", "## Head ^h"),
            ]
        );
        let readable: Vec<&str> = doc.units.iter().map(|unit| unit.text.as_str()).collect();
        assert!(readable.contains(&"Para one"));
        assert!(readable.contains(&"item a"));
        assert!(
            !readable
                .iter()
                .any(|text| *text == "^list" || *text == "^tab")
        );
        // Only a whole trailing marker counts; the first holder of an id keeps
        // it.
        assert!(readable.contains(&"x^y and ^bad! and ^p1 dup"));
        assert_eq!(doc.outline[0].text, "Head");
        assert_eq!(doc.outline[0].slug, "head");
        // A `^` in code is its text.
        let code = complete("Run `git log feature ^main`\n\n`^abc`\n");
        assert!(code.block_anchors.is_empty());
        let readable: Vec<&str> = code.units.iter().map(|unit| unit.text.as_str()).collect();
        assert_eq!(readable, ["Run git log feature ^main", "^abc"]);
    }
    #[test]
    fn an_image_alone_in_its_paragraph_is_an_image_block() {
        let doc = complete(
            "![Diagram](a.png)\n\n![[b.png|300]]\n\n![[c.png|300x200]]\n\n![[d.png|Caption]]\n\nText ![inline](e.png) here.\n",
        );
        let images: Vec<_> = doc
            .blocks
            .iter()
            .filter_map(|block| match &block.kind {
                BlockKind::Image(image) => Some((
                    image.link.label.as_str(),
                    image.link.destination.as_str(),
                    image.link.wiki,
                    image.width,
                    image.height,
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            images,
            [
                ("Diagram", "a.png", false, None, None),
                ("b.png", "b.png", true, Some(300), None),
                ("c.png", "c.png", true, Some(300), Some(200)),
                ("Caption", "d.png", true, None, None),
            ]
        );
        // An image block is a link object, and reads as its alt text.
        assert!(
            doc.objects
                .iter()
                .any(|o| matches!(&o.kind, ObjectKind::Link(link) if link.destination == "a.png"))
        );
        assert!(
            doc.units
                .iter()
                .any(|unit| unit.text == "Diagram (a.png)" && unit.atomic)
        );
        // An image in running text keeps its text form.
        assert!(
            doc.units
                .iter()
                .any(|unit| unit.text == "Text inline (e.png) here.")
        );
    }
    #[test]
    fn obsidian_inline_marks_highlight_tag_and_hide_comments() {
        let doc = complete(
            "Read ==this== now %%not this%% and #project/x, not C# or #1 or https://x.org/#y.\n\nMath $x^2$ here.\n",
        );
        let unit = &doc.units[0];
        assert_eq!(
            unit.text,
            "Read this now and #project/x, not C# or #1 or https://x.org/#y."
        );
        let marked = |role: InlineRole| {
            unit.spans
                .iter()
                .filter(|span| span.role == role)
                .map(|span| &unit.text[span.range.clone()])
                .collect::<Vec<_>>()
        };
        assert_eq!(marked(InlineRole::Highlight), ["this"]);
        assert_eq!(marked(InlineRole::Tag), ["#project/x"]);
        assert_eq!(doc.units[1].text, "Math x^2 here.");
        assert!(
            doc.units[1]
                .spans
                .iter()
                .any(|span| span.role == InlineRole::Code
                    && doc.units[1].text[span.range.clone()] == *"x^2")
        );
        // An unclosed marker stays as written, as does one beside a space.
        assert_eq!(
            complete("a == b and 50%% off\n").units[0].text,
            "a == b and 50%% off"
        );
        let spaced = complete("if x == 1 or y == 2\n");
        assert_eq!(spaced.units[0].text, "if x == 1 or y == 2");
        assert!(spaced.units[0].spans.is_empty());
        assert_eq!(complete("a ==b == c\n").units[0].text, "a ==b == c");
        assert_eq!(complete("a====b\n").units[0].text, "a====b");
        // Code shows its marks as written.
        let code = complete("```\nif a == b == c {} %% x %%\n```\n");
        assert_eq!(code.units[0].text, "if a == b == c {} %% x %%\n");
    }

    #[test]
    fn comments_that_span_blocks_hide_them() {
        let doc = complete(
            "Before.\n\n%%\nHidden.\n\n- hidden item\n\n%%\n\n%%one paragraph%%\n\nAfter.\n",
        );
        let readable: Vec<&str> = doc.units.iter().map(|unit| unit.text.as_str()).collect();
        assert_eq!(readable, ["Before.", "After."]);
    }

    #[test]
    fn percent_signs_in_code_open_no_comment() {
        let doc = complete(
            "`%%…%%` marks a comment.\n\n%%a%% shows the rest.\n\n```\n%%\n```\n\nAfter.\n",
        );
        let readable: Vec<&str> = doc.units.iter().map(|unit| unit.text.as_str()).collect();
        assert_eq!(
            readable,
            [
                "%%…%% marks a comment.",
                "shows the rest.",
                "%%\n",
                "After."
            ]
        );
    }

    #[test]
    fn callouts_take_their_titles_and_front_matter_reads_as_properties() {
        let doc = complete(
            "---\ntitle: \"Trip\"\ntags: [a, b]\naliases:\n  - one\n  - two\n---\n\n> [!tip]- Pack light\n> Take less.\n",
        );
        let BlockKind::Table(table) = &doc.blocks[0].kind else {
            panic!("front matter reads as a table: {:?}", doc.blocks[0].kind);
        };
        let rows: Vec<(&str, &str)> = table
            .rows
            .iter()
            .map(|row| (row.cells[0].text.as_str(), row.cells[1].text.as_str()))
            .collect();
        assert_eq!(
            rows,
            [("title", "Trip"), ("tags", "a, b"), ("aliases", "one, two")]
        );
        let quote = doc
            .blocks
            .iter()
            .find(|block| block.quote_kind.is_some())
            .unwrap();
        assert_eq!(quote.quote_kind.as_deref(), Some("Pack light"));
        // Front matter with nested maps stays source.
        let nested = complete("---\nmeta:\n  depth: 2\n---\n\nText.\n");
        assert!(matches!(nested.blocks[0].kind, BlockKind::Source { .. }));
    }
    #[test]
    fn heading_slugs_disambiguate_generated_suffixes_and_literal_headings() {
        for (text, expected) in [
            ("# A\n# A\n# A-1\n# A\n", vec!["a", "a-1", "a-1-1", "a-2"]),
            ("# A-1\n# A\n# A\n", vec!["a-1", "a", "a-2"]),
        ] {
            let doc = complete(text);
            assert_eq!(
                doc.outline
                    .iter()
                    .map(|heading| heading.slug.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
        }
    }
    #[test]
    fn rules_contribute_no_decoration_or_extra_copy_separators() {
        let doc = complete("---\n\none\n\n---\n\ntwo\n\n---\n");
        assert_eq!(doc.readable_text(), "one\n\ntwo");
        let range = ReadingRange {
            start: ReadingPosition {
                unit_id: doc.units[0].id,
                offset: 0,
            },
            end: ReadingPosition {
                unit_id: doc.units.last().unwrap().id,
                offset: 0,
            },
        };
        assert_eq!(doc.copy_range(&range).as_deref(), Some("one\n\ntwo"));
    }
    #[test]
    fn table_reference_changes_values_under_existing_keys() {
        let mut source = SourceStore::receiving();
        source
            .append("A | B\n- | -\n[x][r] | y\n\nafter\n\n")
            .unwrap();
        let first = parse_document(&source.snapshot(), &ParseLimits::default(), None);
        source.append("[r]: https://example.com\n\n").unwrap();
        let next = parse_document(&source.snapshot(), &ParseLimits::default(), Some(&first));
        let (BlockKind::Table(a), BlockKind::Table(b)) =
            (&first.blocks[0].kind, &next.blocks[0].kind)
        else {
            panic!("tables");
        };
        assert_eq!(first.blocks[0].id, next.blocks[0].id);
        assert_eq!(a.rows[0].key, b.rows[0].key);
        assert_eq!(a.headers[0].key, b.headers[0].key);
        assert_eq!(a.rows[0].cells[0].text, "[x][r]");
        assert_eq!(b.rows[0].cells[0].text, "x");
    }
    #[test]
    fn limits_at_n_minus_one_n_and_n_plus_one() {
        let source = SourceStore::complete("a").unwrap().snapshot();
        for (max_nodes, degraded) in [(2, true), (3, false), (4, false)] {
            assert_eq!(
                parse_document(
                    &source,
                    &ParseLimits {
                        max_nodes,
                        ..Default::default()
                    },
                    None
                )
                .degraded
                .is_some(),
                degraded
            );
        }
        for (max_depth, degraded) in [(0, true), (1, false), (2, false)] {
            assert_eq!(
                parse_document(
                    &source,
                    &ParseLimits {
                        max_depth,
                        ..Default::default()
                    },
                    None
                )
                .degraded
                .is_some(),
                degraded
            );
        }
        let source = SourceStore::complete("A | B\n- | -\nx | y")
            .unwrap()
            .snapshot();
        for (max_table_cells, degraded) in [(3, true), (4, false), (5, false)] {
            assert_eq!(
                parse_document(
                    &source,
                    &ParseLimits {
                        max_table_cells,
                        ..Default::default()
                    },
                    None
                )
                .degraded
                .is_some(),
                degraded
            );
        }
    }

    #[test]
    fn duplicate_trailing_definition_stays_visible_without_changing_first_destination() {
        let text =
            "[x][r]\n\n[r]: https://first.invalid\n\n[r]: https://second.invalid\n  \"title\"";
        let doc = receiving(text);
        assert_eq!(
            doc.units.last().unwrap().text,
            "[r]: https://second.invalid\n  \"title\""
        );
        let links: Vec<_> = doc
            .objects
            .iter()
            .filter_map(|o| {
                if let ObjectKind::Link(link) = &o.kind {
                    Some(link.destination.as_str())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(links, ["https://first.invalid"]);
    }

    #[test]
    fn inline_html_breaks_alerts_and_ordered_lists_have_explicit_semantics() {
        let doc = complete(
            "hello <b>world</b>\nsoft  \nhard\n\n> [!NOTE]\n> caution\n\n3. three\n4. four\n",
        );
        assert_eq!(doc.units[0].text, "hello <b>world</b>\nsoft\nhard");
        assert_eq!(doc.units[0].soft_breaks, [18]);
        assert_eq!(doc.blocks[1].quote_kind.as_deref(), Some("NOTE"));
        assert_eq!(doc.blocks[1].quote_depth, 1);
        assert_eq!(doc.blocks[2].list_marker.as_deref(), Some("3."));
        assert_eq!(doc.blocks[3].list_marker.as_deref(), Some("4."));
    }
    #[test]
    fn a_callout_in_a_list_item_keeps_its_quote() {
        let doc = complete("- item\n  > [!note]\n  > body\n");
        assert_eq!(doc.units[0].text, "item");
        assert_eq!(doc.blocks[0].quote_kind, None);
        assert_eq!(doc.units[1].text, "body");
        assert_eq!(doc.blocks[1].quote_kind.as_deref(), Some("NOTE"));
        assert_eq!(doc.blocks[1].quote_depth, 1);
    }
    #[test]
    fn a_callout_of_only_its_marker_line_keeps_that_line() {
        let doc = complete("> [!tip]- Remember water\n");
        assert_eq!(doc.blocks[0].quote_kind.as_deref(), Some("TIP"));
        assert_eq!(doc.units[0].text, "Remember water", "the title is its line");
        for (text, kind) in [("> [!tip]\n", "TIP"), ("> [!info]-\n", "INFO")] {
            let doc = complete(text);
            assert_eq!(
                doc.blocks.len(),
                1,
                "{text:?}: a bare marker shows its label"
            );
            assert_eq!(doc.blocks[0].quote_kind.as_deref(), Some(kind));
            assert_eq!(doc.units[0].text, "");
        }
        let doc = complete("> [!tip] Water\n>\n> body\n");
        assert_eq!(doc.blocks[0].quote_kind.as_deref(), Some("Water"));
        assert_eq!(
            doc.units[0].text, "body",
            "with a body, the title labels it"
        );
    }

    #[test]
    fn common_alert_labels_take_the_tone_of_the_closest_github_kind() {
        use super::{Alert, AlertTone};

        for (label, tone) in [
            ("NOTE", AlertTone::Note),
            ("info", AlertTone::Note),
            ("Tip", AlertTone::Tip),
            ("success", AlertTone::Tip),
            ("IMPORTANT", AlertTone::Important),
            ("question", AlertTone::Warning),
            ("danger", AlertTone::Caution),
            ("bug", AlertTone::Caution),
        ] {
            assert_eq!(
                BlockQuoteKind::from_label(label).map(AlertTone::from),
                Some(tone),
                "{label}"
            );
        }
        assert_eq!(BlockQuoteKind::from_label("unknown"), None);

        let doc = complete("> [!info]-\n> body text\n>\n> second\n");
        assert_eq!(doc.blocks[0].quote_kind.as_deref(), Some("INFO"));
        assert_eq!(doc.units[0].text, "body text", "the marker line goes");
        let alert = [Alert {
            tone: AlertTone::Note,
            depth: 1,
        }];
        assert_eq!(doc.blocks[0].alerts, alert);
        assert_eq!(doc.blocks[1].alerts, alert, "every block of the alert");
        assert_eq!(doc.blocks[1].quote_kind, None, "only the first is labelled");

        let doc = complete("> [!WARNING]\n> careful\n");
        assert_eq!(doc.blocks[0].quote_kind.as_deref(), Some("WARNING"));
        assert_eq!(
            doc.blocks[0].alerts.first().map(|alert| alert.tone),
            Some(AlertTone::Warning)
        );

        let doc = complete("> [!unknown]\n> stays text\n");
        assert_eq!(doc.blocks[0].alerts, []);
        assert!(doc.units[0].text.starts_with("[!unknown]"));

        let doc = complete("> [!tip]\n> outer\n>\n> > [!danger]\n> > inner\n");
        let tones: Vec<_> = doc
            .blocks
            .iter()
            .map(|block| {
                block
                    .alerts
                    .iter()
                    .map(|alert| (alert.tone, alert.depth))
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(
            tones,
            [
                vec![(AlertTone::Tip, 1)],
                vec![(AlertTone::Tip, 1), (AlertTone::Caution, 2)],
            ],
            "a nested alert keeps its own tone, and the outer rail keeps its"
        );
    }
    #[test]
    fn quote_join_counts_the_quotes_a_block_shares_with_the_next() {
        let doc = complete("> a\n>\n> > b\n>\n> c\n\n> d\n\ne\n");
        let joins: Vec<_> = doc.blocks.iter().map(|block| block.quote_join).collect();
        assert_eq!(joins, [1, 1, 0, 0, 0]);
    }
    #[test]
    fn loose_list_continuations_do_not_repeat_item_markers() {
        let doc = complete(
            "1. first\n\n   continuation\n\n   - nested\n\n     nested continuation\n\n   > quoted\n   >\n   > quote continuation\n\n2. next\n",
        );
        assert_eq!(
            doc.blocks
                .iter()
                .map(|block| block.list_marker.as_deref())
                .collect::<Vec<_>>(),
            [Some("1."), None, Some("◦"), None, None, None, Some("2.")]
        );
        assert_eq!(doc.blocks[1].depth, doc.blocks[0].depth);
        assert_eq!(doc.blocks[3].depth, doc.blocks[2].depth);
        assert_eq!(doc.blocks[4].quote_depth, 1);
        assert_eq!(doc.blocks[5].quote_depth, 1);
    }
    #[test]
    fn regression_a_bullet_counts_lists_and_not_quotes() {
        for (text, markers) in [
            ("> - a\n", &["•"][..]),
            ("- > - a\n", &["◦"]),
            ("> > - a\n", &["•"]),
            ("- a\n  - b\n    - c\n      - d\n", &["•", "◦", "▪", "•"]),
        ] {
            let doc = complete(text);
            let found: Vec<_> = doc
                .blocks
                .iter()
                .filter_map(|block| block.list_marker.as_deref())
                .collect();
            assert_eq!(found, markers, "{text:?}");
        }
    }
    #[test]
    fn explicit_html_and_nested_quote_fences_close_before_finish() {
        for html in [
            "<!-- comment -->",
            "<?instruction?>",
            "<![CDATA[x]]>",
            "<!DOCTYPE html>",
            "<SCRIPT>\nx\n</SCRIPT>",
        ] {
            assert_eq!(receiving(html).provisional, None, "{html}");
        }
        let doc = receiving("> > ```rust\n> > x\n> > ```\n");
        assert_eq!(doc.provisional, None);
        assert!(matches!(&doc.blocks[0].kind,BlockKind::Code(code) if &*code.payload=="x\n"));
        let doc = receiving("> [r]: https://example.com");
        assert_eq!(doc.blocks[0].quote_depth, 1);
        assert!(doc.objects.is_empty());
    }
    #[test]
    fn bare_url_object_spans_are_exact_and_distinct() {
        let text = "&amp; https://example.com/a_(b). https://example.com/a_(b)\n";
        let doc = complete(text);
        assert_eq!(doc.objects.len(), 2);
        assert_ne!(doc.objects[0].id, doc.objects[1].id);
        for object in &doc.objects {
            assert_eq!(&text[object.source.clone()], "https://example.com/a_(b)");
        }
    }
}
