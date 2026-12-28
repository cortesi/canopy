//! Immutable Markdown geometry. Preparation owns wrapping; painting visits only
//! visible rows.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    mem::{discriminant, take},
    ops::Range,
    rc::Rc,
    sync::Arc,
};

use canopy::{
    error::Result,
    geom::{Line, Point, Rect, Size},
    icon::Icon,
    render::{GraphicId, GraphicPlacement, MAX_PLACEHOLDER_DIM, Render},
    rgb,
    style::{Attr, AttrSet, Color, Mix, Paint, PartialStyle, StyleRules, themes::Palette},
    text::{self, SpanLine},
};
#[cfg(feature = "syntax")]
use canopy_widgets::highlight::Grammar;
use canopy_widgets::{
    BigFace, BigSize, BigText,
    highlight::SpanStyle,
    image::{DynamicImage, RgbaImage},
    image_cells,
    mosaic::{self, Cell, Tier, tier_for},
    table::{
        self, CellMark, CellRange, FlowOptions, FlowTable, PreparedTable, TableAlignment,
        TableCell, TableColumn, TableData, TableGlyphs, TableLayoutOptions, TableOverlay, TableRow,
        TableSelection, TableWindow,
    },
    view_search,
};

use crate::document::{
    AlertTone, Alignment, Block, BlockKind, CellSpan, CodeBlock, DocumentSnapshot, EmbedBlock,
    InlineRole, ObjectKind, ReadingPosition, ReadingRange, ReadingUnit, bullet, cell_spans,
};

/// Bounded row count for one derived presentation.
const MAX_PREPARED_ROWS: usize = 262_144;
/// How far the object cursor's ground leans from the background toward the
/// accent. Panels and selections share one color in some themes, so a tint
/// keeps the cursor apart from code cards and inline code.
const OBJECT_TINT: f32 = 0.25;
/// How far the block cursor's ground leans from the background toward the
/// accent, where blocks have no margin for its bar. It stays fainter than the
/// object cursor's ground, which lies inside it.
const BLOCK_TINT: f32 = 0.15;
/// Every readable byte of a unit, for whole-unit overlay tests.
const WHOLE_UNIT: Range<usize> = 0..usize::MAX;
/// Rows an image block takes at most.
const IMAGE_ROWS: u32 = 16;
/// Largest pixel edge uploaded over Kitty graphics so embedded photos stay
/// well within terminal image storage quotas (<= 16 MiB RGBA8 per image).
const MAX_KITTY_EDGE: u32 = 2048;
/// Rows a note embed shows, its title included, before an ellipsis ends it.
const EMBED_ROWS: usize = 24;
/// Mosaic grids the reader keeps before it draws them again.
const IMAGE_GRID_LIMIT: usize = 64;
/// Rows of the area that a big heading lays out in, more than any face of
/// the smallest size takes.
const BIG_HEADING_ROWS: u32 = 8;
/// How far a link that names nothing mixes the accent toward the page.
const MISSING_QUIET: f32 = 0.5;
/// How far a highlight's ground mixes the page toward yellow.
const HIGHLIGHT_TINT: f32 = 0.28;
/// How far a tag's cyan mixes toward the page.
const TAG_QUIET: f32 = 0.2;
/// How far a card's ground mixes the panel ground toward the text colour.
const CARD_LIFT: f32 = 0.06;
/// The hue of every heading, before it fits the palette's ground.
const HEADING_HUE: Color = rgb!("#a99be1");
/// Least contrast of the heading hue with the ground, the WCAG ratio for body
/// text.
const HEADING_CONTRAST: f32 = 4.5;
/// How far each heading level from the third mixes the heading hue toward
/// the ground.
const HEADING_STEP: f32 = 0.06;
/// How much further a heading's markers and underline mix toward the ground.
const HEADING_QUIET: f32 = 0.3;
/// How far an inspected table's header band leans from the ground toward the
/// heading hue, so it reads apart from the neutral grey of a selected cell.
const TABLE_HEADER_TINT: f32 = 0.34;

/// Inline span roles under one base role, in [`InlineRole`] order.
macro_rules! inline_roles {
    ($($base:literal),*) => {
        [$([
            concat!($base, "/emphasis"),
            concat!($base, "/strong"),
            concat!($base, "/inline-code"),
            concat!($base, "/strike"),
            concat!($base, "/link"),
            concat!($base, "/highlight"),
            concat!($base, "/tag"),
        ]),*]
    };
}
/// Palette roles of each heading level, from `#` to `######`.
const HEADING_ROLES: [&str; 6] = [
    "markdown/h1",
    "markdown/h2",
    "markdown/h3",
    "markdown/h4",
    "markdown/h5",
    "markdown/h6",
];
/// Palette roles of the `#` markers of each heading level.
const HEADING_MARKER_ROLES: [&str; 6] = [
    "markdown/h1/marker",
    "markdown/h2/marker",
    "markdown/h3/marker",
    "markdown/h4/marker",
    "markdown/h5/marker",
    "markdown/h6/marker",
];
/// Palette roles of the underlines of the three underlined heading levels.
const HEADING_RULE_ROLES: [&str; 3] = ["markdown/h1/rule", "markdown/h2/rule", "markdown/h3/rule"];
/// Inline span roles of body text, then of each heading level, so a span in
/// a heading keeps the heading's colour and weight.
const INLINE_ROLES: [[&str; 7]; 7] = inline_roles!(
    "markdown",
    "markdown/h1",
    "markdown/h2",
    "markdown/h3",
    "markdown/h4",
    "markdown/h5",
    "markdown/h6"
);

/// Document reading order: semantic unit index, then readable byte offset.
type ReadingKey = (usize, usize);

/// Decorations are geometry, so changing this preset requires preparation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GlyphPreset {
    #[default]
    /// Unicode rails, bullets, rules, and clipping marks.
    Unicode,
    /// Portable ASCII decoration.
    Ascii,
}

impl GlyphPreset {
    /// Return `unicode` or `ascii`, whichever this preset draws.
    fn pick<T>(self, unicode: T, ascii: T) -> T {
        match self {
            Self::Unicode => unicode,
            Self::Ascii => ascii,
        }
    }
}

/// All preferences that influence line layout. Width includes the reserved
/// gutter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GeometryKey {
    /// Available canvas width, including the reserved scrollbar gutter.
    pub width: u32,
    /// Decoration preset used during preparation.
    pub glyphs: GlyphPreset,
    /// Blank rows between blocks, capped at three.
    pub spacing: u8,
    /// Preferred maximum prose width; cards use the body width.
    pub prose_width: u32,
    /// Whether the margin moves in, so the prose column sits centered.
    pub centered: bool,
    /// Cumulative eligible code-payload bytes admitted for automatic syntax.
    pub syntax_limit: usize,
    /// Block mosaics that the terminal draws, which big headings draw with.
    pub mosaic: Tier,
    /// Terminal cell `(width, height)` in pixels, used to match image boxes to
    /// the display's real cell aspect ratio. `None` assumes `2.0` (`8x16`).
    pub cell_pixels: Option<(u16, u16)>,
}
impl GeometryKey {
    /// Return the inset that holds the cursor's bar, and the columns after
    /// it, before the scrollbar's, without the centered margin. A width of
    /// three columns or less has no inset. A hostile viewport cannot cause
    /// an unbounded decoration allocation.
    fn edges(&self) -> (u32, u32) {
        let width = self.width.min(65535);
        let inset = if width > 3 { 2 } else { 0 };
        (inset, width.saturating_sub(inset + u32::from(width > 0)))
    }
    /// Return the narrowest width at which prose wraps at the prose width.
    pub(crate) fn full_width(&self) -> u32 {
        let wide = Self {
            width: 65535,
            ..*self
        };
        let (_, body) = wide.edges();
        wide.width - body + self.prose_width.clamp(1, 65535)
    }
    /// Return how far a centered document moves its margin in, so the prose
    /// column sits centered and every block starts at the margin. Outside
    /// centered mode the margin stays at the canvas edge.
    fn margin(&self) -> u32 {
        if !self.centered {
            return 0;
        }
        let (_, body) = self.edges();
        body.saturating_sub(self.prose_width.clamp(1, 65535)) / 2
    }
    /// Return the columns before every block, the centered margin and the
    /// inset, and the body after them, before the scrollbar's column.
    fn frame(&self) -> (u32, u32) {
        let (inset, body) = self.edges();
        let margin = self.margin();
        (inset + margin, body.saturating_sub(margin))
    }
    /// Return the columns that the prose of a block outside any list or
    /// quote wraps at: the body, up to the prose width.
    fn prose(&self) -> u32 {
        self.frame().1.min(self.prose_width.clamp(1, 65535))
    }
}
impl Default for GeometryKey {
    fn default() -> Self {
        Self {
            width: 80,
            glyphs: GlyphPreset::Unicode,
            spacing: 1,
            prose_width: 88,
            centered: false,
            syntax_limit: 256 * 1024,
            mosaic: Tier::Full,
            cell_pixels: None,
        }
    }
}

/// A run is already sanitized and fitted to its row. Ranges address readable
/// UTF-8 bytes.
#[derive(Clone, Debug)]
pub struct PreparedRun {
    /// Starting terminal cell within the document canvas.
    pub x: u32,
    /// Display cells occupied by the sanitized text.
    pub width: u32,
    /// Terminal-safe display text, already fitted to its row.
    pub text: String,
    /// Palette role resolved during painting.
    pub role: &'static str,
    /// Readable UTF-8 byte range; absent for generated decoration.
    pub reading: Option<Range<usize>>,
    /// Actionable object covering this run, if any.
    pub object: Option<u64>,
    /// Optional worker-prepared syntax role or fixed host style.
    syntax: Option<SpanStyle>,
    /// Optional inline image icon name associated with this run (such as a
    /// callout alert icon or task checkbox).
    icon: Option<&'static str>,
    /// Whether the text draws a picture of its reading range, as the glyphs
    /// of a big heading do, so no part of it reads as a part of the range.
    picture: bool,
}

impl PreparedRun {
    /// The reading bytes of the grapheme of `len` bytes at byte `byte` of the
    /// display text, or `None` for decoration. A picture, or a run whose
    /// sanitized text differs in length from its reading range, maps each
    /// grapheme to the whole range.
    pub(crate) fn reading_range(&self, byte: usize, len: usize) -> Option<Range<usize>> {
        let range = self.reading.as_ref()?;
        Some(if !self.picture && self.text.len() == range.len() {
            range.start + byte..range.start + byte + len
        } else {
            range.clone()
        })
    }
}

/// One document row. Decoration has no reading range and never enters copy.
#[derive(Clone, Debug)]
pub struct PreparedRow {
    /// Positioned display runs in increasing cell order.
    pub runs: Vec<PreparedRun>,
    /// Reading unit owning this row, including its decoration.
    pub unit_id: u64,
    /// Original source span of the owning block.
    pub source: Range<usize>,
    /// Ground palette role, painted across empty line ends.
    pub ground: &'static str,
    /// First cell the ground covers. Cells before it take the text ground,
    /// so quote rails stay outside a card.
    pub ground_x: u32,
    /// Whether document selection treats the unit as one whole payload.
    pub atomic: bool,
}

/// Reusable geometry and preview data for one semantic block.
#[derive(Clone, Debug)]
struct BlockLayout {
    /// Stable semantic block identity.
    id: u64,
    /// Hash of every semantic input affecting this layout.
    signature: u64,
    /// First document row occupied by this block.
    start: u32,
    /// Immutable display rows shared across compatible publications.
    rows: Arc<[PreparedRow]>,
    /// For each row, the end of the readable bytes that the rows up to it
    /// show, which finds the row of a byte by bisection.
    reading_ends: Arc<[usize]>,
    /// What the block paints over its rows: a table preview or an image.
    extra: Extra,
    /// Left document margin in terminal cells.
    inset: u32,
    /// Inspectable object represented by the card.
    object: Option<u64>,
    /// Verified source start of a contiguous readable projection.
    source_text_start: Option<usize>,
    /// The block's content rows, relative to its start: every row but a
    /// heading's blank row above it and the spacing rows below it.
    content: Range<u32>,
    /// Whether the layout limit cut the rows.
    cut: bool,
}

/// What a block paints over its prepared rows.
#[derive(Clone, Debug)]
enum Extra {
    /// Nothing: the rows are the block.
    None,
    /// A table preview.
    Table(TablePreview),
    /// An image.
    Image(ImagePlacement),
}

impl Extra {
    /// The table preview, if the block shows one.
    fn table(&self) -> Option<&TablePreview> {
        match self {
            Self::Table(preview) => Some(preview),
            Self::None | Self::Image(_) => None,
        }
    }

    /// The image placement, if the block shows one.
    fn image(&self) -> Option<&ImagePlacement> {
        match self {
            Self::Image(image) => Some(image),
            Self::None | Self::Table(_) => None,
        }
    }

    /// Start `rows` rows further down in the block.
    fn move_down(&mut self, rows: u32) {
        match self {
            Self::None => {}
            Self::Table(preview) => preview.start += rows,
            Self::Image(image) => image.start += rows,
        }
    }
}

/// A table block's preview over its rows.
#[derive(Clone, Debug)]
struct TablePreview {
    /// Shared full table geometry retained for preview and inspector.
    table: Arc<PreparedTable>,
    /// Preview fitted to the body width; absent when the columns cannot fit,
    /// so the preview clips the shared grid.
    flow: Option<Arc<FlowTable>>,
    /// First table row relative to the block label.
    start: u32,
    /// Visible header and body rows in the inline preview.
    height: u32,
    /// Where each cell lies in the unit's readable text.
    cells: Arc<[CellSpan]>,
}

impl TablePreview {
    /// The preview's rows, relative to the block's start.
    fn rows(&self) -> Range<u32> {
        self.start..self.start + self.height
    }
}

/// Preparation evidence, independent of paint work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PreparationStats {
    /// Blocks newly laid out by this preparation.
    pub prepared_blocks: usize,
    /// Blocks whose immutable layout was reused unchanged.
    pub reused_blocks: usize,
    /// Total indexed document rows.
    pub rows: usize,
    /// Code-payload bytes reserved within the document's syntax budget.
    pub syntax_bytes: usize,
}

/// Paint work is bounded by the supplied visible rectangle, never document
/// length.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PaintStats {
    /// Visible document rows visited.
    pub rows: usize,
    /// Prepared runs visited within those rows.
    pub runs: usize,
    /// Visible graphemes considered for painting.
    pub graphemes: usize,
    /// Shared table previews painted.
    pub tables: usize,
}

/// Reader-owned decoration applied without invalidating geometry.
#[derive(Clone, Debug, Default)]
pub struct PaintOverlays {
    /// Current document selection in readable UTF-8 coordinates.
    pub selection: Option<ReadingRange>,
    /// Retained matches in the rendered readable projection, in reading
    /// order.
    pub search: Vec<ReadingRange>,
    /// The index in `search` of the current match, if any.
    pub search_current: Option<usize>,
    /// Current object cursor, independent of document selection.
    pub active_object: Option<u64>,
    /// Document rows that the block cursor marks with a bar in the left
    /// margin, or with its ground where blocks have no margin.
    pub block_rows: Option<Range<u32>>,
    /// Images the host supplied, which image blocks paint.
    pub images: ImagePixels,
}

/// What the host supplied for an embed, by its destination.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum EmbedInfo {
    /// The supplied image's size in pixels.
    Size {
        /// Width in pixels.
        width: u32,
        /// Height in pixels.
        height: u32,
    },
    /// The embedded note or section, as readable paragraphs.
    Text(Arc<[String]>),
    /// The host could not supply it, and why.
    Failed(String),
}

/// What the host has supplied for a document: its embeds, by destination,
/// and the local link destinations that name nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Supplied {
    /// Supplied embeds, by destination.
    pub embeds: HashMap<String, EmbedInfo>,
    /// Local link destinations that name nothing.
    pub missing_links: HashSet<String>,
}

/// The key of a cached mosaic grid: destination, cells across and down, the
/// tier, and the ground under the image.
type GridKey = (String, u32, u32, Tier, [u8; 3]);

/// A mosaic grid drawn from an image, row by row.
type Grid = Arc<Vec<Cell<[u8; 3]>>>;

/// Downsample an oversized Kitty upload image to fit within `max_edge` per
/// axis, premultiplying alpha so transparent edges do not fringe.
fn cap_kitty_upload(image: &RgbaImage, max_edge: u32) -> (u32, u32, Arc<Vec<u8>>) {
    let (width, height) = (image.width(), image.height());
    if width <= max_edge && height <= max_edge {
        return (width, height, Arc::new(image.as_raw().to_vec()));
    }
    let has_alpha = image.pixels().any(|pixel| pixel[3] != 255);
    let scaled = if !has_alpha {
        DynamicImage::ImageRgba8(image.clone())
            .thumbnail(max_edge, max_edge)
            .into_rgba8()
    } else {
        let mut premul = image.clone();
        for pixel in premul.pixels_mut() {
            let alpha = u16::from(pixel[3]);
            for channel in &mut pixel.0[..3] {
                *channel = (u16::from(*channel) * alpha / 255) as u8;
            }
        }
        let mut reduced = DynamicImage::ImageRgba8(premul)
            .thumbnail(max_edge, max_edge)
            .into_rgba8();
        for pixel in reduced.pixels_mut() {
            let alpha = u16::from(pixel[3]);
            for channel in &mut pixel.0[..3] {
                if let Some(value) = (u16::from(*channel) * 255).checked_div(alpha) {
                    *channel = value.min(255) as u8;
                }
            }
        }
        reduced
    };
    (scaled.width(), scaled.height(), Arc::new(scaled.into_raw()))
}

/// Cached RGBA8 upload buffer capped to [`MAX_KITTY_EDGE`] per axis.
type KittyUpload = (u32, u32, Arc<Vec<u8>>);

/// One supplied image paired with per-size stable Kitty graphic IDs and
/// revision.
#[derive(Clone, Debug)]
struct StoredImage {
    /// Decoded RGBA8 image pixels.
    image: Arc<RgbaImage>,
    /// Stable 24-bit Kitty image IDs keyed by virtual placement `(cols, rows)`
    /// so the same image shown at different sizes never collides in `TermBuf`.
    placements: Rc<RefCell<HashMap<(u32, u32), GraphicId>>>,
    /// Monotonic revision bumped whenever this destination's pixels change.
    revision: u64,
    /// Lazily prepared `(width, height, rgba)` upload buffer capped at
    /// [`MAX_KITTY_EDGE`] per axis.
    upload: Rc<RefCell<Option<KittyUpload>>>,
}

/// Supplied images by destination, and the mosaic grids drawn from them.
#[derive(Clone, Debug, Default)]
pub struct ImagePixels {
    /// Supplied images, by destination.
    images: HashMap<String, StoredImage>,
    /// Mosaic grids drawn from them, shared by clones of these overlays.
    grids: Rc<RefCell<HashMap<GridKey, Grid>>>,
}

impl ImagePixels {
    /// Hold `image` for `destination`, dropping any grids drawn from an
    /// image it replaces.
    pub(crate) fn insert(&mut self, destination: String, image: Arc<RgbaImage>) {
        self.grids
            .borrow_mut()
            .retain(|key, _| key.0 != destination);
        let (placements, revision) = match self.images.get(&destination) {
            Some(existing) => (
                Rc::clone(&existing.placements),
                existing.revision.wrapping_add(1),
            ),
            None => (Rc::new(RefCell::new(HashMap::new())), 1),
        };
        self.images.insert(
            destination,
            StoredImage {
                image,
                placements,
                revision,
                upload: Rc::new(RefCell::new(None)),
            },
        );
    }

    /// Return the cells of `destination`'s image in a box of `size`, drawing
    /// them once.
    fn cells(&self, destination: &str, size: Size, tier: Tier, ground: [u8; 3]) -> Option<Grid> {
        let stored = self.images.get(destination)?;
        let key = (destination.to_owned(), size.w, size.h, tier, ground);
        let mut grids = self.grids.borrow_mut();
        if let Some(cells) = grids.get(&key) {
            return Some(cells.clone());
        }
        // Grids for sizes, tiers, or grounds no longer shown go first.
        if grids.len() >= IMAGE_GRID_LIMIT {
            grids.clear();
        }
        let cells = Arc::new(image_cells(&stored.image, size, ground, tier));
        grids.insert(key, cells.clone());
        Some(cells)
    }

    /// Build a Kitty virtual placement descriptor for `destination` sized to
    /// `size` terminal cells.
    fn graphic_placement(&self, destination: &str, size: Size) -> Option<GraphicPlacement> {
        let stored = self.images.get(destination)?;
        let cols = size.w.min(MAX_PLACEHOLDER_DIM);
        let rows = size.h.min(MAX_PLACEHOLDER_DIM);
        if stored.image.width() == 0 || stored.image.height() == 0 || cols == 0 || rows == 0 {
            return None;
        }
        let id = *stored
            .placements
            .borrow_mut()
            .entry((cols, rows))
            .or_insert_with(GraphicId::allocate);
        let mut cache = stored.upload.borrow_mut();
        let (width, height, rgba) = cache
            .get_or_insert_with(|| cap_kitty_upload(&stored.image, MAX_KITTY_EDGE))
            .clone();
        Some(GraphicPlacement {
            id,
            revision: stored.revision,
            rgba,
            width,
            height,
            cols,
            rows,
            src_x: 0,
            src_y: 0,
            src_width: width,
            src_height: height,
        })
    }
}

/// Where an image block draws its image.
#[derive(Clone, Debug)]
struct ImagePlacement {
    /// The image's destination, which keys its pixels.
    destination: String,
    /// First row of the image, relative to the block.
    start: u32,
    /// First column of the image.
    x: u32,
    /// Cells across and down.
    size: Size,
}

impl ImagePlacement {
    /// The image's rows, relative to the block's start.
    fn rows(&self) -> Range<u32> {
        self.start..self.start + self.size.h
    }
}

/// What one block's layout depends on beyond its block, unit, object, and
/// geometry.
#[derive(Clone, Copy)]
struct BlockInputs<'a> {
    /// Whether the block's code may take syntax colours.
    syntax_allowed: bool,
    /// Whether the block opens the document.
    leading: bool,
    /// What the host supplied for an image or embed block.
    embed: Option<&'a EmbedInfo>,
    /// Link objects whose destinations name nothing.
    missing: &'a HashSet<u64>,
}

/// Semantic address under a prepared document cell.
#[derive(Clone, Debug)]
pub struct Hit {
    /// Reading position at the whole grapheme under the pointer.
    pub reading: Option<ReadingPosition>,
    /// Actionable object under the pointer.
    pub object: Option<u64>,
    /// Owning source span; this is not an invented character map.
    pub source: Range<usize>,
}

/// Interpretation, geometry, and hit maps publish as one immutable value.
#[derive(Debug)]
pub struct PresentationSnapshot {
    /// Semantic interpretation retained with this geometry.
    pub document: Arc<DocumentSnapshot>,
    /// Preferences used to build every row and hit map.
    pub geometry: GeometryKey,
    /// Work performed while preparing this snapshot.
    pub stats: PreparationStats,
    /// The prepared-row bound omitted trailing display content.
    pub truncated: bool,
    /// Ordered block geometry with cumulative row starts.
    blocks: Vec<BlockLayout>,
    /// Reading unit identity to block index.
    unit_blocks: HashMap<u64, usize>,
    /// Total document rows including inter-block spacing.
    height: u32,
    /// Conservative layout cache allocation estimate, computed on the worker.
    estimated_bytes: usize,
}

impl PresentationSnapshot {
    /// Run this on the document worker, with what the host supplied: an
    /// image block reserves its image's rows, an embed shows its text, and a
    /// link that names nothing shows faint. A palette change does not
    /// invalidate it.
    pub fn prepare(
        document: Arc<DocumentSnapshot>,
        geometry: GeometryKey,
        previous: Option<&Self>,
        supplied: &Supplied,
    ) -> Self {
        let mut result = Self {
            document,
            geometry,
            stats: PreparationStats::default(),
            truncated: false,
            blocks: Vec::new(),
            unit_blocks: HashMap::new(),
            height: 0,
            estimated_bytes: 0,
        };
        let reusable = previous.filter(|old| {
            old.geometry == geometry && old.document.source.epoch == result.document.source.epoch
        });
        let old_blocks: HashMap<_, _> = reusable
            .into_iter()
            .flat_map(|old| old.blocks.iter().map(|b| (b.id, b)))
            .collect();
        let document = result.document.clone();
        // Link objects whose destinations the host found to name nothing.
        let missing: HashSet<u64> = document
            .objects
            .iter()
            .filter(|object| {
                matches!(&object.kind, ObjectKind::Link(link)
                    if supplied.missing_links.contains(&link.destination))
            })
            .map(|object| object.id)
            .collect();
        let objects: HashMap<_, _> = document.objects.iter().map(|o| (o.unit_id, o.id)).collect();
        for (index, block) in document.blocks.iter().enumerate() {
            let Some(unit) = document.unit(block.unit_id) else {
                continue;
            };
            let object = unit
                .atomic
                .then(|| objects.get(&unit.id).copied())
                .flatten();
            let syntax_allowed = if let BlockKind::Code(code) = &block.kind {
                if syntax_known(&code.info)
                    && geometry.syntax_limit > 0
                    && code.payload.len()
                        <= geometry
                            .syntax_limit
                            .saturating_sub(result.stats.syntax_bytes)
                {
                    result.stats.syntax_bytes += code.payload.len();
                    true
                } else {
                    false
                }
            } else {
                false
            };
            let inputs = BlockInputs {
                syntax_allowed,
                leading: result.blocks.is_empty(),
                embed: match &block.kind {
                    BlockKind::Image(image) | BlockKind::Embed(image) => {
                        supplied.embeds.get(&image.link.destination)
                    }
                    _ => None,
                },
                missing: &missing,
            };
            let signature = signature(block, unit, object, inputs);
            let remaining = MAX_PREPARED_ROWS.saturating_sub(result.height as usize);
            if remaining == 0 {
                result.truncated = true;
                break;
            }
            // Rows that the limit cut are reused only where it leaves them no
            // more room than before.
            let mut layout = if let Some(old) = old_blocks.get(&block.id).filter(|old| {
                old.signature == signature && (!old.cut || old.rows.len() >= remaining)
            }) {
                result.stats.reused_blocks += 1;
                BlockLayout::clone(old)
            } else {
                result.stats.prepared_blocks += 1;
                let mut layout = prepare_block(
                    block,
                    unit,
                    object,
                    geometry,
                    result.document.source.revision,
                    inputs,
                );
                // Reused blocks keep this: within an epoch, source only grows,
                // so an unchanged span and text verify identically.
                layout.source_text_start = source_text_start(&document, index, unit);
                layout
            };
            layout.signature = signature;
            layout.start = result.height;
            if layout.rows.len() > remaining {
                let mut rows = layout.rows[..remaining].to_vec();
                let last = rows.last_mut().expect("positive remaining row count");
                last.runs.clear();
                decoration(
                    last,
                    0,
                    "Layout limit; inspect source",
                    geometry.width.min(65535),
                    "markdown/status",
                    object,
                    geometry.glyphs,
                );
                layout.reading_ends = reading_ends(&rows);
                layout.rows = rows.into();
                // The table preview must not paint over the status row, nor
                // may an image: it shrinks into the rows above it.
                let rows = remaining as u32 - 1;
                match &mut layout.extra {
                    Extra::Table(preview) => {
                        preview.height = preview.height.min(rows.saturating_sub(preview.start));
                    }
                    Extra::Image(image) => {
                        image.size.h = image.size.h.min(rows.saturating_sub(image.start));
                        if image.size.h == 0 {
                            layout.extra = Extra::None;
                        }
                    }
                    Extra::None => {}
                }
                let rows = layout.rows.len() as u32;
                layout.content = layout.content.start.min(rows)..layout.content.end.min(rows);
                layout.cut = true;
            }
            result.truncated |= layout.cut || layout.rows.len() >= MAX_PREPARED_ROWS;
            let count = u32::try_from(layout.rows.len()).unwrap_or(u32::MAX);
            result.unit_blocks.insert(unit.id, result.blocks.len());
            result.height += count;
            result.blocks.push(layout);
        }
        result.stats.rows = result.height as usize;
        result.estimated_bytes = result.estimate_bytes();
        result
    }
    /// Conservative owned layout-cache bytes, excluding the semantic model and
    /// accepted source. Shared row and table allocations count once within this
    /// snapshot; counting two cached snapshots separately can overestimate
    /// them. This constant-time observation never scans source or prepared
    /// rows.
    pub fn derived_bytes(&self) -> usize {
        self.estimated_bytes
    }

    /// Account on the preparing worker, before this layout can be published.
    fn estimate_bytes(&self) -> usize {
        use std::mem::size_of;
        let mut bytes = size_of::<Self>().saturating_add(
            self.blocks
                .capacity()
                .saturating_mul(size_of::<BlockLayout>()),
        );
        // Twice usable capacity covers bucket slack, control bytes and
        // allocator alignment conservatively without relying on
        // HashMap's private layout.
        bytes = bytes.saturating_add(
            self.unit_blocks
                .capacity()
                .saturating_mul(2 * (size_of::<(u64, usize)>() + size_of::<usize>())),
        );
        let mut row_allocations = HashSet::new();
        let mut tables = HashSet::new();
        for block in &self.blocks {
            let row_key = Arc::as_ptr(&block.rows) as *const () as usize;
            if row_allocations.insert(row_key) {
                bytes = bytes
                    .saturating_add(2 * size_of::<usize>())
                    .saturating_add(block.rows.len().saturating_mul(size_of::<PreparedRow>()))
                    .saturating_add(2 * size_of::<usize>())
                    .saturating_add(size_of_val(&*block.reading_ends));
                for row in block.rows.iter() {
                    bytes = bytes.saturating_add(
                        row.runs.capacity().saturating_mul(size_of::<PreparedRun>()),
                    );
                    for run in &row.runs {
                        bytes = bytes.saturating_add(run.text.capacity());
                    }
                }
            }
            let Some(preview) = block.extra.table() else {
                continue;
            };
            if tables.insert(Arc::as_ptr(&preview.table) as usize) {
                bytes = bytes
                    .saturating_add(2 * size_of::<usize>())
                    .saturating_add(preview.table.derived_bytes());
            }
            if let Some(flow) = &preview.flow
                && tables.insert(Arc::as_ptr(flow) as usize)
            {
                bytes = bytes
                    .saturating_add(2 * size_of::<usize>())
                    .saturating_add(flow.derived_bytes());
            }
            if tables.insert(Arc::as_ptr(&preview.cells) as *const () as usize) {
                bytes = bytes
                    .saturating_add(2 * size_of::<usize>())
                    .saturating_add(preview.cells.len().saturating_mul(size_of::<CellSpan>()));
            }
        }
        bytes
    }
    /// Indexed canvas height, including block decoration and spacing.
    pub fn height(&self) -> u32 {
        self.height
    }
    /// Return the rows through the last block's content, without the spacing
    /// under it.
    pub(crate) fn content_height(&self) -> u32 {
        self.blocks
            .last()
            .map_or(0, |block| block.start + block.content.end)
    }
    /// Canvas width from the geometry key.
    pub fn width(&self) -> u32 {
        self.geometry.width
    }
    /// Return the cell after the last grapheme of the document, where a host
    /// marks the end of a stream, if that cell lies inside the body.
    ///
    /// The cell follows the last run of the last block's last row with runs.
    /// A table or an image ends no text, so a last block of either gives
    /// `None`. A receiving trailing table is literal source, so it has runs.
    pub fn end_caret(&self) -> Option<Point> {
        let block = self.blocks.last()?;
        if !matches!(block.extra, Extra::None) {
            return None;
        }
        let (index, run) = block
            .rows
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, row)| row.runs.last().map(|run| (index, run)))?;
        let x = run.x.saturating_add(run.width);
        // The last column is the reserved gutter, which no text reaches.
        (x < self.geometry.width.saturating_sub(1)).then(|| Point {
            x,
            y: block.start + index as u32,
        })
    }
    /// Share the identical dataset and geometry with the table inspector.
    pub fn prepared_table(&self, unit_id: u64) -> Option<Arc<PreparedTable>> {
        self.blocks
            .get(*self.unit_blocks.get(&unit_id)?)?
            .extra
            .table()
            .map(|preview| preview.table.clone())
    }
    /// Return the document rows of the content of the block of `unit_id`:
    /// every row but a heading's blank row above it and the spacing rows
    /// below it.
    pub(crate) fn content_rows(&self, unit_id: u64) -> Option<Range<u32>> {
        let block = self.blocks.get(*self.unit_blocks.get(&unit_id)?)?;
        Some(block.start + block.content.start..block.start + block.content.end)
    }
    /// Find the block containing a document row using its height index.
    fn block_at(&self, row: u32) -> Option<&BlockLayout> {
        let index = self
            .blocks
            .partition_point(|b| b.start <= row)
            .checked_sub(1)?;
        self.blocks
            .get(index)
            .filter(|b| row - b.start < b.rows.len() as u32)
    }
    /// Resolve one row through the block-height index.
    pub fn row(&self, index: u32) -> Option<&PreparedRow> {
        self.block_row(index).map(|(_, row)| row)
    }
    /// Resolve one row together with its owning block.
    fn block_row(&self, index: u32) -> Option<(&BlockLayout, &PreparedRow)> {
        let b = self.block_at(index)?;
        Some((b, b.rows.get((index - b.start) as usize)?))
    }
    /// Map a reading position to verified source bytes, falling back to its
    /// block's start.
    pub fn source_at_reading(&self, position: ReadingPosition) -> Option<usize> {
        let block = self.blocks.get(*self.unit_blocks.get(&position.unit_id)?)?;
        let source = &block.rows.first()?.source;
        Some(block.source_text_start.map_or(source.start, |start| {
            start.saturating_add(position.offset).min(source.end)
        }))
    }
    /// Map a row to its source byte when the block's readable text occurs
    /// whole in its source, so the map is exact. Return `None` otherwise.
    pub(crate) fn exact_source_at_row(&self, row: u32) -> Option<usize> {
        let (block, row) = self.block_row(row)?;
        let start = block.source_text_start?;
        let offset = row
            .runs
            .iter()
            .find_map(|run| run.reading.as_ref().map(|r| r.start))?;
        Some(start.saturating_add(offset).min(row.source.end))
    }
    /// Return the columns before every block: the centered margin and the
    /// inset that holds the cursor's bar, or none at a width of three columns
    /// or less.
    pub(crate) fn inset(&self) -> u32 {
        self.geometry.frame().0
    }
    /// Return the columns that the prose of a block outside any list or
    /// quote wraps at, from the inset.
    pub(crate) fn prose_width(&self) -> u32 {
        self.geometry.prose()
    }
    /// Return the columns of the body from the inset, before the scrollbar's
    /// column, which cards take.
    pub(crate) fn body_width(&self) -> u32 {
        self.geometry.frame().1
    }
    /// Return the column of the cursor's bar: the left edge of the centered
    /// margin.
    pub(crate) fn bar_column(&self) -> u32 {
        self.geometry.margin()
    }
    /// Map a row to verified source bytes, falling back to the block start.
    pub fn source_at_row(&self, row: u32) -> Option<usize> {
        let (block, row) = self.block_row(row)?;
        let offset = row
            .runs
            .iter()
            .find_map(|run| run.reading.as_ref().map(|r| r.start))
            .unwrap_or(0);
        Some(block.source_text_start.map_or(row.source.start, |start| {
            start.saturating_add(offset).min(row.source.end)
        }))
    }
    /// Find the source-containing block and its nearest mapped readable row.
    pub fn row_for_source(&self, source: usize) -> u32 {
        let Some(block) = self
            .blocks
            .iter()
            .find(|b| b.rows.first().is_some_and(|r| r.source.end > source))
            .or_else(|| self.blocks.last())
        else {
            return 0;
        };
        let Some(row) = block.rows.first() else {
            return block.start;
        };
        let offset = block
            .source_text_start
            .filter(|start| source >= *start)
            .map_or(0, |start| source - start);
        self.row_for_unit(row.unit_id, offset)
    }
    /// Restore a readable byte position after geometry changes.
    pub fn row_for_unit(&self, unit_id: u64, offset: usize) -> u32 {
        let Some(&index) = self.unit_blocks.get(&unit_id) else {
            return 0;
        };
        let b = &self.blocks[index];
        if let Some((preview, line)) = b.extra.table().zip(table_line(b, offset)) {
            return b.start + preview.start + line;
        }
        let mut row = b.reading_ends.partition_point(|end| *end <= offset);
        if row == b.rows.len() {
            row = b
                .rows
                .iter()
                .rposition(|r| r.runs.iter().any(|run| run.reading.is_some()))
                .unwrap_or(0);
        }
        b.start.saturating_add(row as u32)
    }
    /// Map a canvas cell to a whole readable grapheme or atomic card. The
    /// spacing rows between blocks, and a heading's blank row above it, hit
    /// nothing.
    pub fn hit(&self, point: Point) -> Option<Hit> {
        if point.x >= self.geometry.width {
            return None;
        }
        let (b, row) = self.block_row(point.y)?;
        if !b.content.contains(&(point.y - b.start)) {
            return None;
        }
        if row.atomic {
            return Some(Hit {
                reading: Some(ReadingPosition {
                    unit_id: row.unit_id,
                    offset: 0,
                }),
                object: b.object,
                source: row.source.clone(),
            });
        }
        let mut nearest = None;
        for run in &row.runs {
            let mut x = run.x;
            for (byte, g) in text::grapheme_indices(&run.text) {
                // Decoration has no reading bytes.
                let Some(bytes) = run.reading_range(byte, g.len()) else {
                    break;
                };
                let width = text::grapheme_width(g) as u32;
                if point.x < x.saturating_add(width.max(1)) {
                    return Some(Hit {
                        reading: Some(ReadingPosition {
                            unit_id: row.unit_id,
                            offset: bytes.start,
                        }),
                        object: run.object,
                        source: row.source.clone(),
                    });
                }
                // Past the last grapheme, a hit lands at the run's end.
                nearest = Some(Hit {
                    reading: Some(ReadingPosition {
                        unit_id: row.unit_id,
                        offset: bytes.end,
                    }),
                    object: run.object,
                    source: row.source.clone(),
                });
                x = x.saturating_add(width);
            }
        }
        nearest
    }
    /// Order a selection or match into a nonempty reading-key span.
    fn reading_span(&self, range: &ReadingRange) -> Option<Range<ReadingKey>> {
        let key = |p: &ReadingPosition| Some((self.unit_index(p.unit_id)?, p.offset));
        let (a, b) = (key(&range.start)?, key(&range.end)?);
        let span = if a <= b { a..b } else { b..a };
        (!span.is_empty()).then_some(span)
    }
    /// The reading-order index of a unit, if it belongs to this document.
    fn unit_index(&self, unit_id: u64) -> Option<usize> {
        self.document.unit_position(unit_id)
    }
    /// Paint the document rectangle `visible` with its top-left cell at the
    /// render point `destination`. A host that lays out many documents in one
    /// canvas places each one this way. This method never parses, wraps, or
    /// highlights source.
    pub fn paint_at(
        &self,
        render: &mut Render<'_>,
        visible: Rect,
        destination: Point,
        overlays: &PaintOverlays,
    ) -> Result<PaintStats> {
        render.with_origin(destination, |render| self.paint(render, visible, overlays))
    }

    /// Paint the visible document rectangle at viewport origin zero. This
    /// method never parses, wraps, or highlights source.
    pub fn paint(
        &self,
        render: &mut Render<'_>,
        visible: Rect,
        overlays: &PaintOverlays,
    ) -> Result<PaintStats> {
        let mut stats = PaintStats::default();
        // Normalize overlays once, then narrow them per row and grapheme by
        // bisection, so the work of a cell does not grow with the matches of
        // the document or of its unit.
        let selection = overlays
            .selection
            .as_ref()
            .and_then(|s| self.reading_span(s));
        let search = overlays
            .search
            .iter()
            .filter_map(|s| self.reading_span(s))
            .collect::<Vec<_>>();
        let current = overlays
            .search_current
            .and_then(|i| overlays.search.get(i))
            .and_then(|s| self.reading_span(s));
        let end = visible.bottom().min(self.height);
        let text_bg = render.resolve_style("markdown/text").bg;
        for y in visible.tl.y..end {
            let Some((block, row)) = self.block_row(y) else {
                continue;
            };
            stats.rows += 1;
            let index = self.unit_index(row.unit_id);
            let marks = |span: &Range<ReadingKey>, bytes: &Range<usize>| {
                index.is_some_and(|i| overlaps(span, i, bytes))
            };
            let row_selection = selection.as_ref().filter(|s| marks(s, &WHOLE_UNIT));
            let row_current = current.as_ref().filter(|s| marks(s, &WHOLE_UNIT));
            let row_search = index.map_or(&[][..], |i| matches_over(&search, i, &WHOLE_UNIT));
            // Selection takes an atomic card whole. A match marks it whole
            // only where it covers the whole unit, such as a table cell's;
            // a match in a code line marks just its own text.
            let length = self.document.unit(row.unit_id).map_or(0, |u| u.text.len());
            let covers = |span: &Range<ReadingKey>| {
                index.is_some_and(|i| span.start <= (i, 0) && span.end >= (i, length))
            };
            let whole_selected = row.atomic && row_selection.is_some();
            let whole_current = row.atomic && row_current.is_some_and(covers);
            let whole_search = row.atomic && row_search.iter().any(covers);
            let active = |object: Option<u64>| object.is_some() && object == overlays.active_object;
            // An active card takes the object ground across its full width,
            // blank code lines, table preview rows, and image rows included.
            let active_card = active(block.object)
                && (row.ground == "markdown/card"
                    || block
                        .extra
                        .table()
                        .is_some_and(|preview| preview.rows().contains(&(y - block.start)))
                    || block
                        .extra
                        .image()
                        .is_some_and(|image| image.rows().contains(&(y - block.start)))
                    || row.runs.iter().any(|run| run.object == block.object));
            // The block cursor marks its rows with a bar in the margin, or
            // with its ground where blocks have no margin.
            let marked = overlays
                .block_rows
                .as_ref()
                .is_some_and(|rows| rows.contains(&y));
            let barred = self.geometry.width.min(65535) > 3;
            let ground = if whole_selected {
                "markdown/selection"
            } else if whole_current {
                view_search::CURRENT
            } else if whole_search {
                view_search::MATCH
            } else if active_card {
                "markdown/object"
            } else if marked && !barred {
                "markdown/block"
            } else {
                row.ground
            };
            let ground_bg = render.resolve_style(ground).bg;
            let local_y = y - visible.tl.y;
            let span = self
                .geometry
                .width
                .saturating_sub(visible.tl.x)
                .min(visible.w);
            fill_ground(render, row, ground, visible.tl.x, local_y, span)?;
            for (at, run) in row.runs.iter().enumerate() {
                stats.runs += 1;
                let (grounded, ground_bg) = cell_ground(run.x, row, &ground_bg, &text_bg);
                let whole_selected = grounded && whole_selected;
                let whole_current = grounded && whole_current;
                let whole_search = grounded && whole_search;
                // A mark over any of an icon's text shows on the text. The icon
                // of a label beside its alert's rail stays, on the ground of
                // the mark, so the label keeps its column.
                let railed = at > 0 && run.reading.is_none() && row.runs[at - 1].role == run.role;
                let icon_marked = (whole_selected || whole_current || whole_search) && !railed
                    || run.reading.as_ref().is_some_and(|bytes| {
                        row_selection.is_some_and(|s| marks(s, bytes))
                            || index.is_some_and(|i| !matches_over(row_search, i, bytes).is_empty())
                    });
                if !icon_marked
                    && paint_icon_run(
                        render,
                        run,
                        visible,
                        y,
                        local_y,
                        ground,
                        self.geometry.width,
                    )?
                {
                    continue;
                }
                let mut x = run.x;
                for (byte, g) in text::grapheme_indices(&run.text) {
                    let width = text::grapheme_width(g) as u32;
                    let area = Rect::new(x, y, width.max(1), 1);
                    if !visible.contains_rect(area) {
                        x = x.saturating_add(width);
                        continue;
                    }
                    stats.graphemes += 1;
                    let bytes = run.reading_range(byte, g.len());
                    let covered =
                        |s: &Range<ReadingKey>| bytes.as_ref().is_some_and(|r| marks(s, r));
                    let selected = whole_selected || row_selection.is_some_and(covered);
                    let current = whole_current || row_current.is_some_and(covered);
                    let found = || {
                        let (i, bytes) = index.zip(bytes.as_ref())?;
                        matches_over(row_search, i, bytes).first()
                    };
                    let search = current || whole_search || found().is_some();
                    let object = active(run.object);
                    let role = if selected {
                        "markdown/selection"
                    } else if current {
                        view_search::CURRENT
                    } else if search {
                        view_search::MATCH
                    } else if object {
                        "markdown/object"
                    } else {
                        run.role
                    };
                    let mut style = render.resolve_style(role);
                    if !selected && !search {
                        if let Some(syntax) = &run.syntax {
                            let syntax = match syntax {
                                SpanStyle::Fixed(style) => render.apply_effects(style.clone()),
                                SpanStyle::Path(path) => render.resolve_style(path),
                            };
                            style.fg = syntax.fg;
                            style.attrs.bold |= syntax.attrs.bold;
                            style.attrs.italic |= syntax.attrs.italic;
                            style.attrs.underline |= syntax.attrs.underline;
                        }
                        // Inline code and highlights keep their own ground,
                        // in a heading too.
                        if !run.role.ends_with("/inline-code")
                            && !run.role.ends_with("/highlight")
                            && !object
                        {
                            style.bg = ground_bg.clone();
                        }
                    }
                    let local = Point {
                        x: x - visible.tl.x,
                        y: local_y,
                    };
                    let local_area = Rect::new(local.x, local.y, area.w, 1);
                    render.put_grapheme(style.resolve_at(local_area, local), local, g)?;
                    x = x.saturating_add(width);
                }
            }
            let margin_x = self.geometry.margin();
            let margin = Rect::new(margin_x, y, 1, 1);
            if marked && barred && visible.contains_rect(margin) {
                let (_, bg) = cell_ground(margin_x, row, &ground_bg, &text_bg);
                let at = Point {
                    x: margin_x - visible.tl.x,
                    y: local_y,
                };
                margin_bar(render, bg.clone(), at, self.geometry.glyphs)?;
            }
        }
        // A table that fits flows into the body width; one that does not
        // clips the same prepared grid as its inspector.
        let marks = Marks {
            selection: &selection,
            current: &current,
            search: &search,
            active_object: overlays.active_object,
        };
        let first = self
            .blocks
            .partition_point(|b| b.start.saturating_add(b.rows.len() as u32) <= visible.tl.y);
        for b in self.blocks[first..].iter().take_while(|b| b.start < end) {
            match &b.extra {
                Extra::Image(image) => {
                    let top = b.start + image.start;
                    let bg_role = self.image_background(b, &marks);
                    paint_image(render, top, image, visible, &overlays.images, bg_role)?;
                }
                Extra::Table(preview) => {
                    if self.paint_table(render, b, preview, visible, &marks)? {
                        stats.tables += 1;
                    }
                }
                Extra::None => {}
            }
        }
        Ok(stats)
    }

    /// Paint the table `preview` of `b` within `visible`, restyled whole as
    /// the overlays mark its unit. Returns whether any of it showed.
    fn paint_table(
        &self,
        render: &mut Render<'_>,
        b: &BlockLayout,
        preview: &TablePreview,
        visible: Rect,
        marks: &Marks<'_>,
    ) -> Result<bool> {
        let area = Rect::new(
            b.inset,
            b.start + preview.start,
            self.geometry.width.saturating_sub(b.inset + 1),
            preview.height,
        );
        let Some(clip) = area.intersect(visible) else {
            return Ok(false);
        };
        let overlay = self.table_overlay(b, preview, marks);
        let local_area = clip.translate(-i64::from(visible.tl.x), -i64::from(visible.tl.y));
        if let Some(flow) = &preview.flow {
            flow.paint(
                render,
                local_area,
                Point {
                    x: clip.tl.x - area.tl.x,
                    y: clip.tl.y - area.tl.y,
                },
                &overlay,
            )?;
        } else {
            preview.table.paint(
                render,
                local_area,
                TableWindow {
                    offset: Point {
                        x: clip.tl.x - area.tl.x,
                        y: clip.tl.y.saturating_sub(area.tl.y + 1),
                    },
                    header: clip.tl.y == area.tl.y,
                    row_numbers: false,
                },
                None,
                &TableSelection::default(),
                &overlay,
            )?;
        }
        Ok(true)
    }
    /// Resolve the ground role behind an image block: selection or active
    /// object focus when marked, otherwise standard document text ground.
    fn image_background(&self, b: &BlockLayout, marks: &Marks<'_>) -> &'static str {
        let Some(index) = b.rows.first().and_then(|row| self.unit_index(row.unit_id)) else {
            return "markdown/text";
        };
        let marked = |span: &Range<ReadingKey>| overlaps(span, index, &WHOLE_UNIT);
        if marks.selection.as_ref().is_some_and(marked) {
            return "markdown/selection";
        }
        if b.object.is_some() && b.object == marks.active_object {
            return "markdown/object";
        }
        "markdown/text"
    }

    /// What paints over the table preview of `b`: the selection or the
    /// object cursor as a ground across the whole table, and each search
    /// match over the text it found in its cell.
    fn table_overlay(
        &self,
        b: &BlockLayout,
        preview: &TablePreview,
        marks: &Marks<'_>,
    ) -> TableOverlay {
        let Some(index) = b.rows.first().and_then(|row| self.unit_index(row.unit_id)) else {
            return TableOverlay::default();
        };
        let marked = |span: &Range<ReadingKey>| overlaps(span, index, &WHOLE_UNIT);
        // A selection takes the table whole, as it copies.
        if marks.selection.as_ref().is_some_and(marked) {
            return TableOverlay::new(Some("markdown/selection"), Vec::new());
        }
        let ground =
            (b.object.is_some() && b.object == marks.active_object).then_some("markdown/object");
        TableOverlay::new(
            ground,
            cell_marks(&preview.cells, index, marks.search, marks.current.as_ref()),
        )
    }
    /// Return the search matches in the table of `unit_id` as marks over its
    /// cells, the current match apart, for a table inspector to show.
    pub(crate) fn table_search_marks(
        &self,
        unit_id: u64,
        overlays: &PaintOverlays,
    ) -> Vec<CellMark> {
        let (Some(preview), Some(index)) = (
            self.unit_blocks
                .get(&unit_id)
                .and_then(|&i| self.blocks[i].extra.table()),
            self.unit_index(unit_id),
        ) else {
            return Vec::new();
        };
        let search = overlays
            .search
            .iter()
            .filter_map(|s| self.reading_span(s))
            .collect::<Vec<_>>();
        let current = overlays
            .search_current
            .and_then(|i| overlays.search.get(i))
            .and_then(|s| self.reading_span(s));
        cell_marks(&preview.cells, index, &search, current.as_ref())
    }
}

/// Return a mark over each cell's share of the `search` spans that cover a
/// table with `cells`, the unit at reading index `index`. The `current` span
/// takes the current role, and the others the match role.
///
/// The spans and the cells both run in reading order, so each search finds
/// its first span and cell by bisection, and the work follows the matches in
/// the table rather than every match or every cell.
fn cell_marks(
    cells: &[CellSpan],
    index: usize,
    search: &[Range<ReadingKey>],
    current: Option<&Range<ReadingKey>>,
) -> Vec<CellMark> {
    let mut marks = Vec::new();
    for span in matches_over(search, index, &WHOLE_UNIT) {
        let role = if current == Some(span) {
            view_search::CURRENT
        } else {
            view_search::MATCH
        };
        // The span's bytes within this unit.
        let start = if span.start.0 == index {
            span.start.1
        } else {
            0
        };
        let end = if span.end.0 == index {
            span.end.1
        } else {
            usize::MAX
        };
        let cell = cells.partition_point(|cell| cell.text.end <= start);
        for cell in cells[cell..]
            .iter()
            .take_while(|cell| cell.text.start < end)
        {
            let (from, to) = (start.max(cell.text.start), end.min(cell.text.end));
            if from < to {
                marks.push(CellMark {
                    range: CellRange {
                        row: cell.row,
                        column: cell.column,
                        bytes: from - cell.text.start..to - cell.text.start,
                    },
                    role,
                });
            }
        }
    }
    marks
}

/// Return the line of the table preview of `b` that shows the cell holding
/// `offset` of the unit's readable text, or `None` for a block that is not a
/// table.
fn table_line(b: &BlockLayout, offset: usize) -> Option<u32> {
    let preview = b.extra.table()?;
    // A tab or newline between cells belongs to the cell before it.
    let cell = &preview.cells[preview
        .cells
        .partition_point(|cell| cell.text.start <= offset)
        .checked_sub(1)?];
    let table = &preview.table;
    let line = match (&preview.flow, cell.row) {
        (Some(flow), row) => flow.row_line(row)?,
        (None, None) => 0,
        (None, Some(row)) => table.header_lines() + table.cell_rect(row, cell.column)?.tl.y,
    };
    Some(line)
}

/// The overlays one paint marks with, as reading-key spans.
struct Marks<'a> {
    /// The document selection.
    selection: &'a Option<Range<ReadingKey>>,
    /// The current search match.
    current: &'a Option<Range<ReadingKey>>,
    /// Every search match.
    search: &'a [Range<ReadingKey>],
    /// The object cursor.
    active_object: Option<u64>,
}

/// Whether a reading-key span covers any of `bytes` in the unit at `index`.
fn overlaps(span: &Range<ReadingKey>, index: usize, bytes: &Range<usize>) -> bool {
    (index, bytes.end) > span.start && (index, bytes.start) < span.end
}

/// The spans of `search` that cover any of `bytes` in the unit at `index`.
/// Search matches run in reading order and lie apart, so a bisection finds
/// them.
fn matches_over<'a>(
    search: &'a [Range<ReadingKey>],
    index: usize,
    bytes: &Range<usize>,
) -> &'a [Range<ReadingKey>] {
    let first = search.partition_point(|span| span.end <= (index, bytes.start));
    let after = search[first..].partition_point(|span| span.start < (index, bytes.end));
    &search[first..first + after]
}

/// Hash semantic inputs used to decide immutable block reuse.
fn signature(block: &Block, unit: &ReadingUnit, object: Option<u64>, inputs: BlockInputs) -> u64 {
    let BlockInputs {
        syntax_allowed,
        leading,
        embed,
        missing,
    } = inputs;
    let mut hash = DefaultHasher::new();
    leading.hash(&mut hash);
    embed.hash(&mut hash);
    for span in &unit.spans {
        span.object
            .is_some_and(|object| missing.contains(&object))
            .hash(&mut hash);
    }
    block.source.hash(&mut hash);
    block.depth.hash(&mut hash);
    block.quote_depth.hash(&mut hash);
    block.quote_kind.hash(&mut hash);
    block.quote_join.hash(&mut hash);
    block.alerts.hash(&mut hash);
    block.list_marker.hash(&mut hash);
    block.provisional.hash(&mut hash);
    discriminant(&block.kind).hash(&mut hash);
    unit.text.hash(&mut hash);
    unit.soft_breaks.hash(&mut hash);
    unit.atomic.hash(&mut hash);
    object.hash(&mut hash);
    syntax_allowed.hash(&mut hash);
    unit.spans.len().hash(&mut hash);
    for span in &unit.spans {
        span.range.hash(&mut hash);
        discriminant(&span.role).hash(&mut hash);
        span.object.hash(&mut hash);
    }
    match &block.kind {
        BlockKind::Heading { level } => level.hash(&mut hash),
        BlockKind::Code(code) => {
            code.info.hash(&mut hash);
            code.receiving.hash(&mut hash);
        }
        BlockKind::Source { reason } => reason.hash(&mut hash),
        BlockKind::Table(table) => table.ignored_excess.hash(&mut hash),
        _ => {}
    }
    hash.finish()
}

/// Return the rows that draw `text` in the smallest big text face, wrapped
/// at spaces to `width`, or none when a glyph is wider than `width`.
/// Terminals with octants draw each line two rows high; others draw it in
/// half blocks, four rows high with descenders.
fn big_heading(text: &str, width: u32, mosaic: Tier) -> Option<Vec<String>> {
    let size = if mosaic == Tier::Full {
        BigSize::LineRows(2)
    } else {
        BigSize::Exact {
            face: BigFace::Compact,
            scale: 1,
        }
    };
    let rows = BigText::new(text)
        .with_size(size)
        .with_wrap(true)
        .with_tier(mosaic)
        .rows_in(Size::new(width, BIG_HEADING_ROWS));
    let fits = !rows.is_empty() && rows.iter().all(|row| text::width(row) <= width);
    fits.then_some(rows)
}

/// Find the whole readable text of `unit` in the source of the block at
/// `index`: from the start of the block's own text on, as its marker, such as
/// a fence with a language, can hold the same words, or else from the start of
/// the block, as the readable text of a task starts with its box.
fn source_text_start(
    document: &DocumentSnapshot,
    index: usize,
    unit: &ReadingUnit,
) -> Option<usize> {
    let source = document.source.text();
    let block = &document.blocks[index].source;
    let own = document
        .syntax(index)
        .and_then(|syntax| syntax.own.as_ref())
        .map(|own| own.start)
        .filter(|start| block.contains(start) && source.is_char_boundary(*start));
    let find = |start| Some(start + source.get(start..block.end)?.find(&unit.text)?);
    own.and_then(find).or_else(|| find(block.start))
}

/// Prepare bounded display rows and any shared table preview. A `leading`
/// block opens the document.
fn prepare_block(
    block: &Block,
    unit: &ReadingUnit,
    object: Option<u64>,
    geometry: GeometryKey,
    revision: u64,
    inputs: BlockInputs,
) -> BlockLayout {
    let BlockInputs {
        syntax_allowed,
        leading,
        embed: image_info,
        missing,
    } = inputs;
    let (inset, body) = geometry.frame();
    let margin = geometry.margin();
    let mut rows = Vec::new();
    let ground = if block.provisional {
        "markdown/provisional"
    } else {
        "markdown/text"
    };
    let make_row = || PreparedRow {
        runs: Vec::new(),
        unit_id: unit.id,
        source: block.source.clone(),
        ground,
        ground_x: margin,
        atomic: unit.atomic,
    };
    let mut extra = Extra::None;
    // A heading's blank row above it, which is not content.
    let mut lead = 0;
    let mut prefix = block_prefix(block, true, geometry.glyphs);
    // A card or a picture has no line of text for an alert's label, and a
    // label of more than half the line leaves too little of it to the text.
    // The label then takes rows of its own.
    let mut label_above = is_card(block, unit)
        || is_supplied(block, image_info)
        || prefix.width() > geometry.prose() / 2;
    if label_above {
        prefix = block_prefix(block, false, geometry.glyphs);
    }
    // Cards, tables, and rules in a quote sit inside its rails.
    let rails = quote_rails(block, block.quote_depth, geometry.glyphs);
    let card_inset = inset + rails.width().min(body);
    let card_body = body - (card_inset - inset);
    match &block.kind {
        BlockKind::Code(code) => prepare_code(
            &mut rows,
            make_row,
            code,
            object,
            syntax_allowed,
            TextLayout {
                inset: card_inset,
                budget: card_body,
                role: "markdown/card",
                glyphs: geometry.glyphs,
            },
        ),
        BlockKind::Table(data) => {
            let ignored_excess = data.ignored_excess;
            let cells = cell_spans(data).into();
            let columns = data
                .headers
                .iter()
                .enumerate()
                .map(|(i, cell)| {
                    let mut col =
                        TableColumn::new(cell.key.to_string(), TableCell::plain(cell.text.clone()));
                    col.alignment = match data.alignments.get(i) {
                        Some(Alignment::Center) => TableAlignment::Center,
                        Some(Alignment::Right) => TableAlignment::Right,
                        _ => TableAlignment::Left,
                    };
                    col
                })
                .collect();
            let data_rows = data
                .rows
                .iter()
                .map(|r| {
                    TableRow::new(
                        r.key.to_string(),
                        r.cells
                            .iter()
                            .map(|c| TableCell::plain(c.text.clone()))
                            .collect(),
                    )
                })
                .collect();
            if let Ok(data) =
                TableData::new(block.id.to_string(), revision, columns, data_rows).map(Arc::new)
            {
                let glyphs = geometry
                    .glyphs
                    .pick(TableGlyphs::UNICODE, TableGlyphs::ASCII);
                let options = TableLayoutOptions {
                    glyphs,
                    ..TableLayoutOptions::default()
                };
                // The preview flows every row into the body width; the
                // inspector keeps the full grid.
                let flow = FlowTable::prepare(
                    data.clone(),
                    FlowOptions {
                        width: card_body,
                        // The preview never cuts a value short: every value
                        // takes the lines it needs.
                        cell_lines: u32::MAX,
                        glyphs,
                        first_column: 0,
                    },
                )
                .ok()
                .map(Arc::new);
                if let Ok(prepared) = table::prepare(data, options) {
                    // The grid shows that it is a table; a label says only
                    // which columns the preview leaves out.
                    if let Some(label) = flow.as_ref().and_then(|flow| flow.label()) {
                        let mut row = make_row();
                        decoration(
                            &mut row,
                            card_inset,
                            &label,
                            card_body,
                            "markdown/card/label",
                            object,
                            geometry.glyphs,
                        );
                        rows.push(row);
                    }
                    let start = rows.len() as u32;
                    let body_rows = prepared.data().rows().len();
                    let height = flow
                        .as_ref()
                        .map_or(body_rows as u32 + 1, |flow| flow.height());
                    for _ in 0..height {
                        rows.push(make_row());
                    }
                    extra = Extra::Table(TablePreview {
                        table: Arc::new(prepared),
                        flow,
                        start,
                        height,
                        cells,
                    });
                    if ignored_excess {
                        let mut row = make_row();
                        decoration(
                            &mut row,
                            card_inset,
                            "Excess cells ignored",
                            card_body,
                            "markdown/card/label",
                            object,
                            geometry.glyphs,
                        );
                        rows.push(row);
                    }
                }
            }
        }
        BlockKind::Source { .. } if !unit.atomic => {
            wrap(
                &mut rows,
                make_row,
                &unit.text,
                &prefix,
                unit,
                TextLayout {
                    inset,
                    budget: body,
                    role: ground,
                    glyphs: geometry.glyphs,
                },
                &INLINE_ROLES[0],
            );
        }
        BlockKind::Source { reason } => {
            if !reason.is_empty() {
                let mut row = make_row();
                row.ground = "markdown/card";
                decoration(
                    &mut row,
                    card_inset,
                    reason,
                    card_body,
                    "markdown/card/label",
                    object,
                    geometry.glyphs,
                );
                rows.push(row);
            }
            for (offset, line) in card_lines(&unit.text) {
                let mut row = make_row();
                row.ground = "markdown/card";
                clipped(
                    &mut row,
                    line,
                    offset,
                    object,
                    None,
                    TextLayout {
                        inset: card_inset,
                        budget: card_body,
                        role: "markdown/card",
                        glyphs: geometry.glyphs,
                    },
                );
                rows.push(row);
            }
        }
        BlockKind::Image(image) => {
            extra = prepare_image(
                &mut rows,
                make_row,
                image,
                image_info,
                unit,
                &mut prefix,
                (inset, card_inset, body, &rails),
                geometry,
            )
            .map_or(Extra::None, Extra::Image);
        }
        BlockKind::Embed(embed) => prepare_embed(
            &mut rows,
            make_row,
            embed,
            object,
            image_info,
            unit,
            &mut prefix,
            (inset, card_inset, body, &rails),
            geometry,
        ),
        BlockKind::Rule => {
            let mut row = make_row();
            decoration(
                &mut row,
                card_inset,
                &rule(geometry.glyphs, card_body.min(24)),
                card_body,
                "markdown/rule",
                None,
                geometry.glyphs,
            );
            rows.push(row);
        }
        _ => {
            let heading = match &block.kind {
                BlockKind::Heading { level } => Some(*level),
                _ => None,
            };
            // Levels beyond six clamp; the parser never yields them.
            let level = heading.map(|level| usize::from(level.clamp(1, 6)));
            let role = level.map_or(ground, |level| HEADING_ROLES[level - 1]);
            // A heading outside lists and quotes takes an extra row above, so
            // it sits nearer the section it opens than the one it
            // closes.
            if level.is_some() && !leading && block.depth == 0 && block.quote_depth == 0 {
                rows.push(make_row());
                lead = 1;
            }
            if let BlockKind::Footnote { label } = &block.kind {
                prefix.push(format!("[{label}] "), "markdown/structure");
            }
            // The Markdown markers name the level; wrapped lines hang under
            // the text.
            if let Some(level) = level {
                prefix.push(
                    format!("{} ", "#".repeat(level)),
                    HEADING_MARKER_ROLES[level - 1],
                );
            }
            let prose = geometry.prose();
            let text_start = rows.len();
            // A first-level heading draws in big text, without markers,
            // wrapped over as many lines as it needs. Each row reads as the
            // whole heading, so a reading position, search match, or
            // selection in it marks the title.
            let big = (level == Some(1) && geometry.glyphs == GlyphPreset::Unicode)
                .then(|| {
                    big_heading(
                        &unit.text,
                        prose.saturating_sub(card_inset - inset),
                        geometry.mosaic,
                    )
                })
                .flatten();
            label_above |= big.is_some();
            if let Some(lines) = &big {
                for line in lines {
                    let mut row = make_row();
                    rail(&mut row, &rails, inset, body, geometry.glyphs);
                    row.runs.push(PreparedRun {
                        x: card_inset,
                        width: text::width(line),
                        text: line.clone(),
                        role: "markdown/h1",
                        reading: Some(0..unit.text.len()),
                        object: None,
                        syntax: None,
                        icon: None,
                        picture: true,
                    });
                    rows.push(row);
                }
            } else {
                wrap(
                    &mut rows,
                    make_row,
                    &unit.text,
                    &prefix,
                    unit,
                    TextLayout {
                        inset,
                        budget: prose,
                        role,
                        glyphs: geometry.glyphs,
                    },
                    &INLINE_ROLES[level.unwrap_or(0)],
                );
            }
            // The top three levels are underlined from the markers to the end
            // of the widest line: heavy under the first two, light under the
            // third. Big text needs none. ASCII uses Setext's `=` and `-`.
            let underline = match (level, geometry.glyphs) {
                (Some(1), _) if big.is_some() => None,
                (Some(1), GlyphPreset::Ascii) => Some(("=", 0)),
                (Some(1), _) => Some(("━", 0)),
                (Some(2), GlyphPreset::Ascii) => Some(("=", 1)),
                (Some(2), _) => Some(("━", 1)),
                (Some(3), GlyphPreset::Ascii) => Some(("-", 2)),
                (Some(3), _) => Some(("─", 2)),
                _ => None,
            };
            if let Some((glyph, index)) = underline {
                let end = rows[text_start..]
                    .iter()
                    .flat_map(|row| row.runs.iter())
                    .map(|run| run.x + text::width(run.text.trim_end()))
                    .max()
                    .unwrap_or(card_inset);
                let width = end.saturating_sub(card_inset);
                let rule_role = HEADING_RULE_ROLES[index];
                let mut row = make_row();
                decoration(
                    &mut row,
                    card_inset,
                    &glyph.repeat(width as usize),
                    card_body,
                    rule_role,
                    None,
                    geometry.glyphs,
                );
                rail(&mut row, &rails, inset, body, geometry.glyphs);
                rows.push(row);
            }
        }
    }
    // A link whose destination names nothing shows faint.
    if !missing.is_empty() {
        for run in rows.iter_mut().flat_map(|row| row.runs.iter_mut()) {
            if run.object.is_some_and(|object| missing.contains(&object))
                && run.role.ends_with("/link")
            {
                run.role = "markdown/missing-link";
            }
        }
    }
    let spacing = frame(&mut rows, make_row, block, unit, (inset, body), geometry);
    if label_above {
        let label = label_rows(make_row, block, (inset, body), geometry);
        extra.move_down(label.len() as u32);
        let at = lead as usize;
        rows.splice(at..at, label);
    }
    let content = lead..(rows.len() - spacing) as u32;
    BlockLayout {
        id: block.id,
        signature: 0,
        start: 0,
        reading_ends: reading_ends(&rows),
        rows: rows.into(),
        extra,
        inset: card_inset,
        object,
        source_text_start: None,
        content,
        cut: false,
    }
}

/// Return for each of `rows` the end of the readable bytes that the rows up
/// to it show.
fn reading_ends(rows: &[PreparedRow]) -> Arc<[usize]> {
    rows.iter()
        .scan(0, |end, row| {
            let ends = row.runs.iter().filter_map(|run| run.reading.as_ref());
            *end = ends.map(|range| range.end).fold(*end, usize::max);
            Some(*end)
        })
        .collect()
}

/// Prepare an image block: rows for its image once its size is known, and
/// its alt text and destination until then, with the reason when the host
/// could not supply it.
#[allow(
    clippy::too_many_arguments,
    reason = "a block's layout state, as its caller holds it"
)]
fn prepare_image(
    rows: &mut Vec<PreparedRow>,
    make_row: impl Fn() -> PreparedRow,
    image: &EmbedBlock,
    info: Option<&EmbedInfo>,
    unit: &ReadingUnit,
    prefix: &mut Prefix,
    (inset, card_inset, body, rails): (u32, u32, u32, &Prefix),
    geometry: GeometryKey,
) -> Option<ImagePlacement> {
    let budget = geometry.prose();
    let room = budget.saturating_sub(card_inset - inset);
    if let Some(EmbedInfo::Size { width, height }) = info {
        let size = image_box(
            Size::new(*width, *height),
            image,
            room,
            geometry.cell_pixels,
        );
        for _ in 0..size.h {
            let mut row = make_row();
            rail(&mut row, rails, inset, body, geometry.glyphs);
            rows.push(row);
        }
        return Some(ImagePlacement {
            destination: image.link.destination.clone(),
            start: 0,
            x: card_inset,
            size,
        });
    }
    let layout = TextLayout {
        inset,
        budget,
        role: "markdown/image",
        glyphs: geometry.glyphs,
    };
    prepare_unsupplied(rows, make_row, "Image: ", info, unit, prefix, layout);
    None
}

/// Prepare an image or embed the host has not supplied: its label and text,
/// with the reason when the host could not supply it.
fn prepare_unsupplied(
    rows: &mut Vec<PreparedRow>,
    make_row: impl Fn() -> PreparedRow,
    label: &'static str,
    info: Option<&EmbedInfo>,
    unit: &ReadingUnit,
    prefix: &mut Prefix,
    layout: TextLayout,
) {
    prefix.push(label, "markdown/structure");
    wrap(
        rows,
        &make_row,
        &unit.text,
        prefix,
        unit,
        layout,
        &INLINE_ROLES[0],
    );
    if let Some(EmbedInfo::Failed(reason)) = info {
        let mut row = make_row();
        let width = prefix.width();
        prefix
            .continuation()
            .draw(&mut row, layout.inset, width, layout.glyphs);
        decoration(
            &mut row,
            layout.inset + width,
            reason,
            layout.budget.saturating_sub(width),
            "markdown/card/label",
            None,
            layout.glyphs,
        );
        rows.push(row);
    }
}

/// Prepare a note embed: its title and the embedded paragraphs on a quiet
/// rail once the host supplies them, and its title until then, with the
/// reason when the host could not.
#[allow(
    clippy::too_many_arguments,
    reason = "a block's layout state, as its caller holds it"
)]
fn prepare_embed(
    rows: &mut Vec<PreparedRow>,
    make_row: impl Fn() -> PreparedRow,
    embed: &EmbedBlock,
    object: Option<u64>,
    info: Option<&EmbedInfo>,
    unit: &ReadingUnit,
    prefix: &mut Prefix,
    (inset, card_inset, body, rails): (u32, u32, u32, &Prefix),
    geometry: GeometryKey,
) {
    let budget = geometry.prose();
    let room = budget.saturating_sub(card_inset - inset);
    let Some(EmbedInfo::Text(paragraphs)) = info else {
        let layout = TextLayout {
            inset,
            budget,
            role: "markdown/image",
            glyphs: geometry.glyphs,
        };
        prepare_unsupplied(rows, make_row, "Embed: ", info, unit, prefix, layout);
        return;
    };
    let rail_glyph = geometry.glyphs.pick("│ ", "| ");
    let text_width = room.saturating_sub(2).max(1);
    let title = legible(&embed.link.label, text_width, geometry.glyphs);
    let mut lines = vec![(title, "markdown/embed/title")];
    for (index, paragraph) in paragraphs.iter().enumerate() {
        if index > 0 {
            lines.push((String::new(), "markdown/embed"));
        }
        lines.extend(
            wrap_legible(paragraph, text_width, text_width, geometry.glyphs)
                .into_iter()
                .map(|wrapped| (wrapped, "markdown/embed")),
        );
    }
    if lines.len() > EMBED_ROWS {
        lines.truncate(EMBED_ROWS);
        let more = geometry.glyphs.pick("…", "...");
        let more = legible(more, text_width, geometry.glyphs);
        lines.push((more, "markdown/embed"));
    }
    for (line, role) in lines {
        let mut row = make_row();
        rail(&mut row, rails, inset, body, geometry.glyphs);
        decoration(
            &mut row,
            card_inset,
            rail_glyph,
            room,
            "markdown/embed/rail",
            object,
            geometry.glyphs,
        );
        drawn(&mut row, card_inset + 2, line, role, object);
        rows.push(row);
    }
}

/// The cells an image of `pixels` takes: as large as `room` columns and
/// [`IMAGE_ROWS`] rows allow, within the size the source asks for, using
/// `cell_pixels` for the cell aspect ratio (defaulting to `2.0` for `8x16`),
/// and never above the image's own size.
fn image_box(pixels: Size, image: &EmbedBlock, room: u32, cell_pixels: Option<(u16, u16)>) -> Size {
    let (width, height) = (pixels.w.max(1), pixels.h.max(1));
    // A source can ask for no size, which still takes a cell.
    let cols = room
        .min(image.width.map_or(u32::MAX, |w| w.div_ceil(8)))
        .max(1);
    let rows = IMAGE_ROWS
        .min(image.height.map_or(u32::MAX, |h| h.div_ceil(16)))
        .max(1);
    let aspect = cell_pixels.map_or(2.0, |(w, h)| f32::from(h.max(1)) / f32::from(w.max(1)));
    let zoom = (cols as f32 / width as f32)
        .min(aspect * rows as f32 / height as f32)
        .min(1.0);
    Size::new(
        ((width as f32 * zoom).round() as u32).clamp(1, cols),
        ((height as f32 * zoom / aspect).ceil() as u32).clamp(1, rows),
    )
}

/// Paint the visible cells of an image block whose first row is `top`, over
/// `bg_role`. Until the host supplies the image, its rows stay blank.
fn paint_image(
    render: &mut Render<'_>,
    top: u32,
    image: &ImagePlacement,
    visible: Rect,
    pixels: &ImagePixels,
    bg_role: &str,
) -> Result<()> {
    let area = Rect::new(image.x, top, image.size.w, image.size.h);
    if render.graphics().kitty_placeholders {
        let Some(shown) = area.intersect(visible) else {
            return Ok(());
        };
        let Some(placement) = pixels.graphic_placement(&image.destination, image.size) else {
            return Ok(());
        };
        let dest_local = Rect::new(
            shown.tl.x - visible.tl.x,
            shown.tl.y - visible.tl.y,
            shown.w,
            shown.h,
        );
        let tile_origin = Point {
            x: shown.tl.x - area.tl.x,
            y: shown.tl.y - area.tl.y,
        };
        return render.put_image(bg_role, dest_local, tile_origin, placement);
    }
    let bounds = Rect::new(0, 0, visible.w, visible.h);
    let ground = render.resolve_style(bg_role).bg;
    let corner = Point {
        x: area.tl.x.saturating_sub(visible.tl.x),
        y: area.tl.y.saturating_sub(visible.tl.y),
    };
    let (r, g, b) = ground.resolve(bounds, corner).rgb();
    let tier = tier_for(render.glyphs());
    let Some(cells) = pixels.cells(&image.destination, image.size, tier, [r, g, b]) else {
        return Ok(());
    };
    for (index, cell) in cells.iter().enumerate() {
        let index = index as u32;
        let at = Point {
            x: area.tl.x + index % area.w,
            y: area.tl.y + index / area.w,
        };
        if !visible.contains_point(at) {
            continue;
        }
        let local = Point {
            x: at.x - visible.tl.x,
            y: at.y - visible.tl.y,
        };
        mosaic::put_cell(render, bounds, local, cell.fg, cell.bg, cell.ch)?;
    }
    Ok(())
}

/// Prepare a code card: a label, then every line of the payload. Long lines
/// are clipped at the card's edge, but no line is left out.
///
/// The label names the fence's language, a block still receiving lines, and
/// a fallback to plain text; the card shows the rest. A card with none of
/// these has no label row.
fn prepare_code(
    rows: &mut Vec<PreparedRow>,
    make_row: impl Fn() -> PreparedRow,
    code: &CodeBlock,
    object: Option<u64>,
    syntax_allowed: bool,
    layout: TextLayout,
) {
    let TextLayout {
        inset,
        budget,
        glyphs,
        ..
    } = layout;
    let separator = glyphs.pick(" · ", " | ");
    let parts: Vec<&str> = [
        (!code.info.is_empty()).then_some(code.info.as_str()),
        code.receiving.then_some("receiving"),
        (!syntax_allowed && syntax_known(&code.info)).then_some("plain: syntax limit"),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !parts.is_empty() {
        let mut row = make_row();
        row.ground = "markdown/card";
        decoration(
            &mut row,
            inset,
            &parts.join(separator),
            budget,
            "markdown/card/label",
            object,
            glyphs,
        );
        rows.push(row);
    }
    let syntax = if syntax_allowed {
        code_syntax(&code.info, &code.payload)
    } else {
        Vec::new()
    };
    for (line_index, (byte, line)) in card_lines(&code.payload).enumerate() {
        let mut row = make_row();
        row.ground = "markdown/card";
        clipped(
            &mut row,
            line,
            byte,
            object,
            syntax.get(line_index).map(Vec::as_slice),
            TextLayout {
                inset,
                budget,
                role: "markdown/card",
                glyphs,
            },
        );
        rows.push(row);
    }
}

/// Card lines without terminators, with their byte offsets. A text of more
/// lines than a layout holds gives one line past the limit, which marks the
/// layout as cut.
fn card_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let lines = text.split_inclusive('\n').take(MAX_PREPARED_ROWS + 1);
    lines.scan(0, |offset, raw| {
        let start = *offset;
        *offset += raw.len();
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        Some((start, line.strip_suffix('\r').unwrap_or(line)))
    })
}

/// The text before a block's lines: quote rails, nesting, an alert label, and
/// a list marker, each part with its style.
#[derive(Clone, Default)]
struct Prefix {
    /// Text and style of each part, left to right.
    parts: Vec<(String, &'static str)>,
    /// How many parts, from the first, are quote rails.
    rails: usize,
}

impl Prefix {
    /// Append `text` in `style`.
    fn push(&mut self, text: impl Into<String>, style: &'static str) {
        self.parts.push((text.into(), style));
    }

    /// Return the display width.
    fn width(&self) -> u32 {
        self.parts.iter().map(|(text, _)| drawn_width(text)).sum()
    }

    /// Return the prefix of a wrapped line: the rails stay, in their styles,
    /// and every other part becomes blank.
    fn continuation(&self) -> Self {
        let parts = self
            .parts
            .iter()
            .enumerate()
            .map(|(index, (text, style))| {
                let text = if index < self.rails {
                    text.clone()
                } else {
                    " ".repeat(drawn_width(text) as usize)
                };
                (text, *style)
            })
            .collect();
        Self {
            parts,
            rails: self.rails,
        }
    }

    /// Draw the prefix into `row` from column `x`, within `width` cells.
    fn draw(&self, row: &mut PreparedRow, x: u32, width: u32, glyphs: GlyphPreset) {
        let mut column = 0;
        for (text, style) in &self.parts {
            if column >= width {
                break;
            }
            decoration(row, x + column, text, width - column, style, None, glyphs);
            column = column.saturating_add(drawn_width(text));
        }
    }
}

/// Return the style of an alert's rail and label.
fn alert_style(tone: AlertTone) -> &'static str {
    match tone {
        AlertTone::Note => "markdown/alert/note",
        AlertTone::Tip => "markdown/alert/tip",
        AlertTone::Important => "markdown/alert/important",
        AlertTone::Warning => "markdown/alert/warning",
        AlertTone::Caution => "markdown/alert/caution",
    }
}

/// Return the outermost `depth` quote rails of `block`. An alert's rail
/// takes the colour of its tone.
fn quote_rails(block: &Block, depth: usize, glyphs: GlyphPreset) -> Prefix {
    let mut prefix = Prefix::default();
    let rail = glyphs.pick("│ ", "| ");
    for depth in 1..=depth.min(block.quote_depth).min(16) {
        let style = block
            .alerts
            .iter()
            .find(|alert| alert.depth == depth)
            .map_or("markdown/structure", |alert| alert_style(alert.tone));
        prefix.push(rail, style);
    }
    prefix.rails = prefix.parts.len();
    prefix
}

/// Return whether `block` draws as a card, a table, or a rule, whose rows
/// hold no line of its text.
fn is_card(block: &Block, unit: &ReadingUnit) -> bool {
    match block.kind {
        BlockKind::Code(_) | BlockKind::Table(_) | BlockKind::Rule => true,
        BlockKind::Source { .. } => unit.atomic,
        _ => false,
    }
}

/// Return whether `block` draws the image or the note that the host supplied
/// for it, and not its own text.
fn is_supplied(block: &Block, info: Option<&EmbedInfo>) -> bool {
    matches!(
        (&block.kind, info),
        (BlockKind::Image(_), Some(EmbedInfo::Size { .. }))
            | (BlockKind::Embed(_), Some(EmbedInfo::Text(_)))
    )
}

/// Give the rows of a card, table, rule, or empty block the rails of its
/// quotes, then add spacing. Spacing keeps the rails of the quotes the next
/// block shares, so a quote's bar runs unbroken. Return the number of
/// spacing rows.
fn frame(
    rows: &mut Vec<PreparedRow>,
    make_row: impl Fn() -> PreparedRow,
    block: &Block,
    unit: &ReadingUnit,
    (inset, body): (u32, u32),
    geometry: GeometryKey,
) -> usize {
    let glyphs = geometry.glyphs;
    let rails = quote_rails(block, block.quote_depth, glyphs);
    if rows.is_empty() {
        rows.push(make_row());
        rail(&mut rows[0], &rails, inset, body, glyphs);
    } else if is_card(block, unit) {
        for row in rows.iter_mut() {
            rail(row, &rails, inset, body, glyphs);
        }
    }
    let join = quote_rails(block, block.quote_join, glyphs);
    let spacing = usize::from(geometry.spacing.min(3));
    for _ in 0..spacing {
        let mut row = make_row();
        rail(&mut row, &join, inset, body, glyphs);
        rows.push(row);
    }
    spacing
}

/// Return whether column `x` of `row` lies on the row's ground, and the
/// ground there. Rails before a card's ground keep the text ground, and no
/// whole-unit mark covers them.
fn cell_ground<'a>(
    x: u32,
    row: &PreparedRow,
    ground: &'a Paint,
    text: &'a Paint,
) -> (bool, &'a Paint) {
    if x < row.ground_x {
        (false, text)
    } else {
        (true, ground)
    }
}

/// Paint the block cursor's bar in the left margin, at `local`.
fn margin_bar(render: &mut Render, bg: Paint, local: Point, glyphs: GlyphPreset) -> Result<()> {
    let mut bar = render.resolve_style("markdown/block/bar");
    bar.bg = bg;
    let glyph = glyphs.pick("▌", "|");
    let local_area = Rect::new(local.x, local.y, 1, 1);
    render.put_grapheme(bar.resolve_at(local_area, local), local, glyph)
}

/// Fill a row's ground across `span` visible cells. Cells before the row's
/// `ground_x` take the text ground.
fn fill_ground(
    render: &mut Render,
    row: &PreparedRow,
    ground: &str,
    scroll_x: u32,
    y: u32,
    span: u32,
) -> Result<()> {
    let split = row.ground_x.saturating_sub(scroll_x).min(span);
    if split > 0 {
        render.fill("markdown/text", Rect::new(0, y, split, 1), ' ')?;
    }
    render.fill(ground, Rect::new(split, y, span - split, 1), ' ')
}

/// Put `rails` at column `inset` of `row`, ahead of its runs. A card's
/// ground starts after them.
fn rail(row: &mut PreparedRow, rails: &Prefix, inset: u32, width: u32, glyphs: GlyphPreset) {
    if rails.parts.is_empty() {
        return;
    }
    let runs = take(&mut row.runs);
    rails.draw(row, inset, width, glyphs);
    row.ground_x = inset + rails.width().min(width);
    row.runs.extend(runs);
}

/// Paint an icon-backed Markdown run (task checkbox or callout alert heading)
/// when Kitty icons are active, returning `true` when the run was painted.
fn paint_icon_run(
    render: &mut Render,
    run: &PreparedRun,
    visible: Rect,
    y: u32,
    local_y: u32,
    ground: &str,
    canvas_width: u32,
) -> Result<bool> {
    let (true, Some(icon_name)) = (render.icons_active(), run.icon) else {
        return Ok(false);
    };
    if run.reading.is_some() && run.width >= 3 {
        let area = Rect::new(run.x, y, run.width, 1);
        if !visible.contains_rect(area) {
            return Ok(false);
        }
        let local = Point {
            x: run.x - visible.tl.x,
            y: local_y,
        };
        let fallback = if icon_name == "square-check" {
            "☑ "
        } else {
            "☐ "
        };
        let mut spans = SpanLine::new();
        spans.push(run.role, " ");
        spans.push_icon(run.role, Icon::new(icon_name), fallback);
        let tail = usize::try_from(run.width.saturating_sub(3)).unwrap_or(0);
        if tail > 0 {
            spans.push(run.role, " ".repeat(tail));
        }
        render.spans_over(Line::new(local.x, local.y, run.width), ground, &spans)?;
        return Ok(true);
    }
    if run.reading.is_none() {
        let total_w = run.width.saturating_add(2);
        let draw_w = total_w.min(canvas_width.saturating_sub(run.x));
        if run.x >= visible.tl.x && run.x < visible.right() && draw_w >= 2 {
            let local_x = run.x - visible.tl.x;
            let avail = visible.right().saturating_sub(run.x).min(draw_w);
            let mut spans = SpanLine::new();
            spans.push_icon(run.role, Icon::new(icon_name), "  ");
            spans.push(run.role, run.text.as_str());
            render.spans_over(Line::new(local_x, local_y, avail), ground, &spans)?;
            return Ok(true);
        }
    }
    Ok(false)
}

/// Return the Lucide icon name representing an alert `tone`.
fn alert_icon(tone: AlertTone) -> &'static str {
    match tone {
        AlertTone::Note => "info",
        AlertTone::Tip => "lightbulb",
        AlertTone::Important => "circle-alert",
        AlertTone::Warning => "triangle-alert",
        AlertTone::Caution => "flame",
    }
}

/// Return the label that an alert's first block shows, and its style, which
/// takes the colour of the alert's tone.
fn block_label(block: &Block) -> Option<(&str, &'static str)> {
    let style = block
        .alerts
        .last()
        .map_or("markdown/structure", |alert| alert_style(alert.tone));
    Some((block.quote_kind.as_deref()?, style))
}

/// Return the label of `block` in rows of its own, wrapped inside the rails
/// and nesting of the block, or no rows without a label.
fn label_rows(
    make_row: impl Fn() -> PreparedRow,
    block: &Block,
    (inset, body): (u32, u32),
    geometry: GeometryKey,
) -> Vec<PreparedRow> {
    let Some((label, style)) = block_label(block) else {
        return Vec::new();
    };
    let icon = block.alerts.last().map(|alert| alert_icon(alert.tone));
    let glyphs = geometry.glyphs;
    let nesting = block_nesting(block, glyphs);
    let indent = nesting.width().min(body);
    let width = geometry.prose().saturating_sub(indent);
    wrap_legible(label, width, body - indent, glyphs)
        .into_iter()
        .enumerate()
        .map(|(index, line)| {
            let mut row = make_row();
            let at = inset + indent;
            drawn(&mut row, at, line, style, None);
            if index == 0
                && let Some(icon_name) = icon
                && let Some(run) = row.runs.last_mut()
            {
                run.icon = Some(icon_name);
            }
            // The rails go in last, as runs of their own: a rail of the
            // label's style would join its run, and the icon stands before the
            // whole run.
            rail(&mut row, &nesting, inset, body, glyphs);
            row
        })
        .collect()
}

/// Return the quote rails of `block` and the indent of its lists. An alert's
/// rail takes the colour of its tone.
fn block_nesting(block: &Block, glyphs: GlyphPreset) -> Prefix {
    let mut prefix = quote_rails(block, block.quote_depth, glyphs);
    let list_depth = block.depth.saturating_sub(block.quote_depth);
    let indent = if block.list_marker.is_some() {
        list_depth.saturating_sub(1)
    } else {
        list_depth
    };
    prefix.push(" ".repeat(indent.min(16) * 2), "markdown/structure");
    prefix
}

/// Return the nesting of `block`, its label if `labelled`, and its list
/// marker.
fn block_prefix(block: &Block, labelled: bool, glyphs: GlyphPreset) -> Prefix {
    let mut prefix = block_nesting(block, glyphs);
    if let Some((label, style)) = block_label(block).filter(|_| labelled) {
        prefix.push(label, style);
        prefix.push(" ", "markdown/structure");
    }
    if let Some(marker) = &block.list_marker {
        let marker = match marker.as_str() {
            "-" | "+" | "*" | "•" | "◦" | "▪" => {
                let list_depth = block.depth.saturating_sub(block.quote_depth);
                glyphs.pick(bullet(list_depth), "-")
            }
            _ => marker,
        };
        prefix.push(format!("{marker} "), "markdown/structure");
    }
    prefix
}

/// Build a bounded horizontal rule in the requested glyph preset.
fn rule(glyphs: GlyphPreset, width: u32) -> String {
    glyphs.pick("━", "-").repeat(width as usize)
}

/// Replace terminal controls and expand tabs at their display column.
fn safe(grapheme: &str, glyphs: GlyphPreset, column: u32) -> String {
    if grapheme == "\t" {
        return " ".repeat(text::tab_width(column as usize, 4));
    }
    if grapheme
        .chars()
        .any(|c| c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
    {
        return glyphs.pick("�", "?").into();
    }
    if text::grapheme_width(grapheme) == 0 {
        return glyphs.pick("◌", "?").to_owned() + grapheme;
    }
    grapheme.to_owned()
}

/// Return what [`decoration`] draws of `value` in `room` cells. Only [`drawn`]
/// adds the result to a row: `decoration` would mark its zero-width characters
/// again.
fn legible(value: &str, room: u32, glyphs: GlyphPreset) -> String {
    let mut shown = String::new();
    let mut column = 0;
    for g in text::graphemes(value) {
        let safe = safe(g, glyphs, column);
        column += text::width(&safe);
        if column > room {
            break;
        }
        shown.push_str(&safe);
    }
    shown
}

/// Wrap `value` as [`text::wrap`] does, and return what each line draws in
/// `room` cells, with its tabs at their columns in that line. `text::wrap`
/// measures a tab as one cell and some controls as none, so a line can draw
/// wider than `width`. Where that passes `room`, the line of `value` wraps by
/// what it draws, but only if every line then fits. Tabs and controls always
/// do. A character wider than `width` does not, nor does any text without
/// room, and no wrap can show either.
fn wrap_legible(value: &str, width: u32, room: u32, glyphs: GlyphPreset) -> Vec<String> {
    let mut lines = Vec::new();
    for line in value.lines() {
        let wrapped = text::wrap(line, width);
        // Blanks past the end of a line are no loss.
        let clips = |line: &String| drawn_width(line.trim_end_matches([' ', '\t'])) > room;
        if wrapped.iter().any(clips) {
            let whole = wrap_drawn(line, width.max(1), glyphs);
            if whole.iter().all(|line| text::width(line) <= room) {
                lines.extend(whole);
                continue;
            }
        }
        lines.extend(wrapped.iter().map(|line| legible(line, room, glyphs)));
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// Wrap `line` to `width` cells of what it draws, and return its [`legible`]
/// lines. The text before a tab stays in its line, so the tab keeps its column:
/// the text after it goes on there, or breaks at the tab or later.
fn wrap_drawn(line: &str, width: u32, glyphs: GlyphPreset) -> Vec<String> {
    let mut lines = Vec::new();
    let mut last = String::new();
    let mut column = 0;
    for (index, piece) in line.split('\t').enumerate() {
        if index > 0 {
            let tab = text::tab_width(column as usize, 4);
            last.push_str(&" ".repeat(tab));
            column += tab as u32;
        }
        let piece = legible(piece, u32::MAX, glyphs);
        let shown = piece.trim_end_matches(' ');
        let blanks = &piece[shown.len()..];
        if shown.is_empty() || column + text::width(shown) <= width {
            last.push_str(&piece);
            column += text::width(&piece);
            continue;
        }
        // One word of the same cells holds the place of the text before the
        // tab, which ends in a blank of the tab.
        let held = if column > 0 {
            "x".repeat((column - 1).min(width) as usize) + " "
        } else {
            String::new()
        };
        let mut wrapped = text::wrap(&format!("{held}{piece}"), width);
        if let Some(rest) = wrapped[0].get(held.len()..) {
            last.push_str(rest);
            wrapped.remove(0);
        } else {
            // Nothing fits after the tab, so the line breaks there.
            wrapped = text::wrap(piece.trim_start_matches(' '), width);
        }
        for next in wrapped {
            lines.push(last.trim_end_matches(' ').to_owned());
            last = next;
        }
        last.push_str(blanks);
        column = text::width(&last);
    }
    lines.push(last.trim_end_matches(' ').to_owned());
    lines
}

/// Return the cells that [`decoration`] draws `value` in. Each glyph preset
/// draws a character in as many.
fn drawn_width(value: &str) -> u32 {
    text::width(&legible(value, u32::MAX, GlyphPreset::Unicode))
}

/// Append a run, merging adjacent compatible ranges when exact.
fn add(
    row: &mut PreparedRow,
    x: u32,
    value: String,
    range: Option<Range<usize>>,
    role: &'static str,
    object: Option<u64>,
    syntax: Option<SpanStyle>,
) {
    let width = text::width(&value);
    if let Some(last) = row.runs.last_mut()
        && last.syntax == syntax
        && last.icon.is_none()
        && last.role == role
        && last.object == object
        && last.x + last.width == x
        && match (&last.reading, &range) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                a.end == b.start && last.text.len() == a.len() && value.len() == b.len()
            }
            _ => false,
        }
    {
        last.text.push_str(&value);
        last.width += width;
        if let (Some(reading), Some(range)) = (&mut last.reading, range) {
            reading.end = range.end;
        }
        return;
    }
    row.runs.push(PreparedRun {
        x,
        width,
        text: value,
        role,
        reading: range,
        object,
        syntax,
        icon: None,
        picture: false,
    });
}

/// Add fitted generated text without readable copy coordinates.
fn decoration(
    row: &mut PreparedRow,
    x: u32,
    value: &str,
    budget: u32,
    role: &'static str,
    object: Option<u64>,
    glyphs: GlyphPreset,
) {
    let mut col = 0;
    for g in text::graphemes(value) {
        let safe = safe(g, glyphs, col);
        let w = text::width(&safe);
        if col + w > budget {
            break;
        }
        add(row, x + col, safe, None, role, object, None);
        col += w;
    }
}

/// Add [`legible`] text, which is cut to its room, as [`decoration`] adds raw
/// text.
fn drawn(row: &mut PreparedRow, x: u32, value: String, role: &'static str, object: Option<u64>) {
    if !value.is_empty() {
        add(row, x, value, None, role, object, None);
    }
}

/// Cell geometry and palette role shared by prose and literal line preparation.
#[derive(Clone, Copy)]
struct TextLayout {
    /// Leftmost document column.
    inset: u32,
    /// Available cells after the left margin.
    budget: u32,
    /// Palette role for ordinary text.
    role: &'static str,
    /// Portable or Unicode decoration preset.
    glyphs: GlyphPreset,
}

/// Wrap prose by words while retaining grapheme and reading coordinates.
fn wrap(
    rows: &mut Vec<PreparedRow>,
    make_row: impl Fn() -> PreparedRow,
    value: &str,
    prefix: &Prefix,
    unit: &ReadingUnit,
    layout: TextLayout,
    inline: &[&'static str; 7],
) {
    let TextLayout {
        inset,
        budget,
        role,
        glyphs,
    } = layout;
    let prefix_width = prefix.width().min(budget.saturating_sub(1));
    let available = budget.saturating_sub(prefix_width);
    let mut row = make_row();
    prefix.draw(&mut row, inset, prefix_width, glyphs);
    let mut column: u32 = 0;
    let continuation = prefix.continuation();
    let mut word_start = true;
    let mut spans = unit.spans.iter().enumerate().collect::<Vec<_>>();
    spans.sort_by_key(|(_, span)| span.range.start);
    let mut next_span = 0;
    let mut active = Vec::new();
    for (offset, g) in text::grapheme_indices(value) {
        if rows.len() >= MAX_PREPARED_ROWS - 1 {
            row = make_row();
            decoration(
                &mut row,
                inset,
                "Layout limit; inspect source",
                budget,
                "markdown/status",
                None,
                glyphs,
            );
            break;
        }
        let soft_break = unit.soft_breaks.binary_search(&offset).is_ok();
        if (g == "\n" || g == "\r\n") && !soft_break {
            rows.push(row);
            row = make_row();
            continuation.draw(&mut row, inset, prefix_width, glyphs);
            column = 0;
            word_start = true;
            continue;
        }
        let g = if soft_break { " " } else { g };
        let whitespace = g.chars().all(char::is_whitespace);
        if word_start && !whitespace && column > 0 {
            let token = value[offset..]
                .split(char::is_whitespace)
                .next()
                .unwrap_or("");
            let word_width = text::width(token);
            if word_width <= available && column.saturating_add(word_width) > available {
                rows.push(row);
                row = make_row();
                continuation.draw(&mut row, inset, prefix_width, glyphs);
                column = 0;
            }
        }
        word_start = whitespace;
        let safe_value = safe(g, glyphs, column);
        let width = text::width(&safe_value);
        if column > 0 && column.saturating_add(width) > available {
            rows.push(row);
            row = make_row();
            continuation.draw(&mut row, inset, prefix_width, glyphs);
            column = 0;
            if whitespace {
                continue;
            }
        }
        // Consume even a grapheme that cannot fit. A narrow viewport never
        // loops.
        if width > available {
            if available > 0 {
                add(
                    &mut row,
                    inset + prefix_width,
                    glyphs.pick("�", "?").into(),
                    Some(offset..offset + g.len()),
                    role,
                    None,
                    None,
                );
                column = 1;
            }
            continue;
        }
        while let Some(&(index, span)) = spans.get(next_span) {
            if span.range.start > offset {
                break;
            }
            active.push((index, span));
            next_span += 1;
        }
        active.retain(|(_, span)| span.range.end > offset);
        let span = active
            .iter()
            .max_by_key(|(index, _)| *index)
            .map(|(_, span)| *span);
        let object = active.iter().find_map(|(_, span)| span.object);
        let run_role = span.map_or(role, |s| match s.role {
            InlineRole::Emphasis => inline[0],
            InlineRole::Strong => inline[1],
            InlineRole::Code => inline[2],
            InlineRole::Strike => inline[3],
            InlineRole::Link => inline[4],
            InlineRole::Highlight => inline[5],
            InlineRole::Tag => inline[6],
            InlineRole::TaskDone => "markdown/alert/tip",
            InlineRole::TaskOpen => "markdown/structure",
        });
        let task_icon = span.and_then(|s| match s.role {
            InlineRole::TaskDone => Some("square-check"),
            InlineRole::TaskOpen => Some("square"),
            _ => None,
        });
        add(
            &mut row,
            inset + prefix_width + column,
            safe_value,
            Some(offset..offset + g.len()),
            run_role,
            object,
            None,
        );
        if let Some(icon_name) = task_icon
            && let Some(run) = row.runs.last_mut()
            && let Some(span) = span
            && run
                .reading
                .as_ref()
                .is_some_and(|r| r.end == span.range.end)
        {
            run.icon = Some(icon_name);
        }
        column += width;
    }
    rows.push(row);
}

/// Fixed syntax styles indexed by preview line and character range.
type SyntaxLines = Vec<Vec<(Range<usize>, SpanStyle)>>;

/// Fit one literal line with an explicit clipping indicator.
fn clipped(
    row: &mut PreparedRow,
    value: &str,
    offset: usize,
    object: Option<u64>,
    syntax: Option<&[(Range<usize>, SpanStyle)]>,
    layout: TextLayout,
) {
    let TextLayout {
        inset,
        budget,
        role,
        glyphs,
    } = layout;
    let total = text::graphemes(value).fold(0u32, |column, g| {
        column.saturating_add(text::width(&safe(g, glyphs, column)))
    });
    let clipped = total > budget;
    let limit = budget.saturating_sub(u32::from(clipped));
    let mut column = 0;
    let mut chars = 0;
    for (byte, g) in text::grapheme_indices(value) {
        let safe = safe(g, glyphs, column);
        let width = text::width(&safe);
        if column + width > limit {
            break;
        }
        let style = syntax
            .and_then(|spans| spans.iter().find(|(r, _)| r.contains(&chars)))
            .map(|(_, s)| s.clone());
        add(
            row,
            inset + column,
            safe,
            Some(offset + byte..offset + byte + g.len()),
            role,
            object,
            style,
        );
        column += width;
        chars += g.chars().count();
    }
    if clipped && budget > 0 {
        decoration(
            row,
            inset + budget - 1,
            glyphs.pick("…", ">"),
            1,
            "markdown/card/label",
            object,
            glyphs,
        );
    }
}

#[cfg(feature = "syntax")]
/// Prepare palette role spans for every line of a code card.
fn code_syntax(info: &str, payload: &str) -> SyntaxLines {
    use canopy_widgets::highlight::{Highlighter, SyntectHighlighter};
    // The fence's grammar resolves as the code inspector's does.
    let Some(grammar) = Grammar::for_fence(info) else {
        return Vec::new();
    };
    let highlighter = SyntectHighlighter::new("").with_palette_roles();
    highlighter.set_grammar(grammar);
    highlighter.prepare(payload);
    payload
        .lines()
        .enumerate()
        .map(|(i, line)| {
            highlighter
                .highlight_line(i, line)
                .into_iter()
                .map(|span| (span.range, span.style))
                .collect()
        })
        .collect()
}
#[cfg(not(feature = "syntax"))]
/// Prepare palette role spans for every line of a code card.
fn code_syntax(_info: &str, _payload: &str) -> SyntaxLines {
    Vec::new()
}

#[cfg(feature = "syntax")]
/// Whether the fence resolves to a bundled syntax grammar.
fn syntax_known(info: &str) -> bool {
    Grammar::for_fence(info).is_some()
}
#[cfg(not(feature = "syntax"))]
/// Whether the fence resolves to a bundled syntax grammar.
fn syntax_known(_info: &str) -> bool {
    false
}

/// The style rules of the Markdown roles, which `register_styles` installs
/// beside the syntax and table rules.
pub(crate) fn style_rules(palette: &Palette, rules: StyleRules<'_>) {
    let mut rules = heading_rules(palette, rules);
    rules = rules
        .fg("markdown", palette.fg)
        .bg("markdown", palette.bg)
        .attr("markdown/strong", Attr::Bold)
        .bg("markdown/highlight", highlight_ground(palette))
        .fg("markdown/tag", tag_colour(palette))
        .attr("markdown/emphasis", Attr::Italic)
        .attr("markdown/strike", Attr::CrossedOut)
        .fg("markdown/link", palette.accent)
        .attr("markdown/link", Attr::Underline)
        .fg("markdown/structure", palette.faint_fg)
        // An alert's rail and label take its tone's colour, as GitHub
        // colours its alert boxes.
        .style(
            "markdown/alert/note",
            PartialStyle::new().fg(palette.blue).attr(Attr::Bold),
        )
        .style(
            "markdown/alert/tip",
            PartialStyle::new().fg(palette.green).attr(Attr::Bold),
        )
        .style(
            "markdown/alert/important",
            PartialStyle::new().fg(palette.violet).attr(Attr::Bold),
        )
        .style(
            "markdown/alert/warning",
            PartialStyle::new().fg(palette.yellow).attr(Attr::Bold),
        )
        .style(
            "markdown/alert/caution",
            PartialStyle::new().fg(palette.red).attr(Attr::Bold),
        )
        .fg("markdown/rule", palette.frame)
        .fg("markdown/provisional", palette.muted_fg)
        // Cards lift a step past the panel ground, toward the text, so code
        // stands off the page in every palette.
        .bg(
            "markdown/card",
            palette.panel_bg.mix(palette.fg, CARD_LIFT, Mix::Oklab),
        )
        .fg("markdown/card/label", palette.faint_fg)
        .bg("markdown/inline-code", palette.panel_bg)
        .bg("markdown/selection", palette.selection_bg)
        .fg("markdown/selection", palette.fg)
        .bg(
            "markdown/object",
            palette.bg.mix(palette.accent, OBJECT_TINT, Mix::Rgb),
        )
        .fg("markdown/object", palette.fg)
        .fg("markdown/block/bar", palette.accent)
        .fg("markdown/block/editing", palette.green)
        .bg(
            "markdown/block",
            palette.bg.mix(palette.accent, BLOCK_TINT, Mix::Rgb),
        )
        .fg("markdown/status", palette.muted_fg)
        .fg("markdown/image", palette.muted_fg)
        .fg("markdown/embed", palette.muted_fg)
        .style(
            "markdown/embed/title",
            PartialStyle::new().fg(palette.muted_fg).attr(Attr::Bold),
        )
        .fg("markdown/embed/rail", palette.faint_fg)
        .style(
            "markdown/missing-link",
            PartialStyle::new()
                .fg(palette.accent.mix(palette.bg, MISSING_QUIET, Mix::Oklab))
                .attr(Attr::Underline),
        );
    rules.apply();
}

/// The ground of `==highlighted==` text: the palette's yellow, a little over
/// the page, as a highlighter marks it.
fn highlight_ground(palette: &Palette) -> Color {
    palette.bg.mix(palette.yellow, HIGHLIGHT_TINT, Mix::Oklab)
}

/// The colour of a `#tag`: the palette's cyan, quietened toward the page.
fn tag_colour(palette: &Palette) -> Color {
    palette.cyan.mix(palette.bg, TAG_QUIET, Mix::Oklab)
}

/// Every heading takes one hue, a muted purple apart from the blue of links
/// and the tones of alerts. On each palette it moves just far enough in
/// lightness to read on the ground. The big first level and the second take
/// the full hue; each level from the third mixes it a step further toward
/// the ground. Markers and underlines are quieter than their heading's text.
fn heading_rules<'a>(palette: &Palette, mut rules: StyleRules<'a>) -> StyleRules<'a> {
    let hue = HEADING_HUE.with_contrast(&[palette.bg], HEADING_CONTRAST);
    let tint = |t: f32| hue.mix(palette.bg, t, Mix::Oklab);
    for (level, (role, inline)) in HEADING_ROLES.iter().zip(&INLINE_ROLES[1..]).enumerate() {
        let depth = HEADING_STEP * level.saturating_sub(1) as f32;
        let base = || PartialStyle::new().fg(tint(depth)).attr(Attr::Bold);
        // Markers and underlines are structure, so they drop the weight.
        let quiet = || {
            PartialStyle::new()
                .fg(tint(depth + HEADING_QUIET))
                .attrs(AttrSet::default())
        };
        let [emphasis, strong, code, strike, link, highlight, tag] = inline;
        rules = rules
            .style(role, base())
            .style(HEADING_MARKER_ROLES[level], quiet())
            .style(emphasis, base().attr(Attr::Italic))
            .style(strong, base())
            .style(code, base().bg(palette.panel_bg))
            .style(strike, base().attr(Attr::CrossedOut))
            .style(link, base().fg(palette.accent).attr(Attr::Underline))
            .style(highlight, base().bg(highlight_ground(palette)))
            .style(tag, base());
        if let Some(rule) = HEADING_RULE_ROLES.get(level) {
            rules = rules.style(rule, quiet());
        }
    }
    // An inspected table's header reads as a heading: the heading hue on a
    // band tinted toward it.
    let band = palette.bg.mix(HEADING_HUE, TABLE_HEADER_TINT, Mix::Oklab);
    rules.style(
        "markdown_inspector/table/header",
        PartialStyle::new()
            .fg(HEADING_HUE.with_contrast(&[band], HEADING_CONTRAST))
            .bg(band)
            .attr(Attr::Bold),
    )
}

#[cfg(test)]
mod tests;
