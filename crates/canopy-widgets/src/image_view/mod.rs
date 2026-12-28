//! Image viewer widget with zoom and pan controls.

use std::{fmt, mem, path::Path, sync::Arc};

use canopy::{
    Context, Register, ScriptEnum, Setup, ViewContext, Widget, derive_commands,
    error::{Error, Result},
    geom::{Point, Rect, Size},
    layout::{CanvasContext, Layout, RevealAlign, ScrollDirection, ScrollOp, View},
    render::{GraphicId, GraphicPlacement, MAX_PLACEHOLDER_DIM, Render},
};
use canopy_mosaic::{
    Cell, RasterView, SymbolSet, Tier,
    raster::{Image, LinearRaster, Placement, composite, resample},
    rgb_into,
};
use image::{DynamicImage, ImageDecoder, RgbaImage};
use resvg::usvg::Tree;

use crate::mosaic::{self, cycle, tier_for};

mod svg;

pub use svg::is_svg_path;

/// Direction for zoom commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ScriptEnum)]
pub enum ZoomDirection {
    /// Zoom in.
    In,
    /// Zoom out.
    Out,
}

/// Minimum zoom factor.
const MIN_ZOOM: f32 = 0.1;
/// Maximum zoom factor.
const MAX_ZOOM: f32 = 16.0;
/// Zoom multiplier applied per step.
const ZOOM_STEP: f32 = 1.25;
/// Pan step in terminal columns.
const PAN_STEP_COLUMNS: i64 = 1;
/// Pan step in terminal rows.
const PAN_STEP_ROWS: i64 = 1;
/// Maximum source pixel count for thumbnail previews.
const DECODE_MAX_PIXELS: u64 = 32 * 1024 * 1024;
/// Decoder allocation budget for thumbnail previews, excluding conversion.
const DECODE_BUDGET_BYTES: u64 = 128 * 1024 * 1024;
/// Largest retained thumbnail edge, regardless of caller-provided bounds.
const PREVIEW_MAX_EDGE: u32 = 1024;
/// Largest edge of a drawing read at full resolution, which has no pixels of
/// its own.
const DRAWING_MAX_EDGE: u32 = 4096;
/// Maximum edge uploaded over Kitty graphics so full-resolution DSLR images
/// stay well within typical terminal image storage quotas (<= 16 MiB RGBA8).
const MAX_KITTY_EDGE: u32 = 2048;
/// Matrix pixels across and down a cell.
const MATRIX: usize = 8;

/// Report a failure to read or decode an image.
fn image_error(err: impl fmt::Display) -> Error {
    Error::Invalid(format!("image error: {err}"))
}

/// Rasterize a drawing at its own size, within 4096 pixels an edge.
fn full_drawing(tree: &Tree) -> Result<RgbaImage> {
    svg::rasterize(tree, Size::new(DRAWING_MAX_EDGE, DRAWING_MAX_EDGE), false)
}

/// Decode the image at `path` as a preview that fits `bounds` pixels, under
/// the limits of [`DecodedImage::read`] and 1024 pixels an edge, as
/// [`DecodedImage::scale`] does: a small drawing keeps its own size.
/// Callers should also bound the encoded file size.
pub fn read_preview(path: &Path, bounds: Size) -> Result<RgbaImage> {
    let bounds = preview_bounds(bounds)?;
    let preview = DecodedImage::read(path)?.scale(bounds)?;
    Ok(Arc::unwrap_or_clone(preview.image))
}

/// Return `bounds` with each edge capped at the largest preview edge, or an
/// error for an empty bound.
fn preview_bounds(bounds: Size) -> Result<Size> {
    if bounds.w == 0 || bounds.h == 0 {
        return Err(Error::Invalid(
            "image preview bounds must be nonzero".into(),
        ));
    }
    Ok(Size::new(
        bounds.w.min(PREVIEW_MAX_EDGE),
        bounds.h.min(PREVIEW_MAX_EDGE),
    ))
}

/// An image decoded under limits, before it is scaled for a preview or taken
/// at full size.
///
/// Reading and scaling are separate stages, so a worker that prepares
/// images can give up on a stale request between them. The decode itself
/// cannot stop part way.
pub struct DecodedImage {
    /// The decoded source.
    source: Source,
}

/// What a decoded image holds.
enum Source {
    /// Pixels, in their source format.
    Raster(DynamicImage),
    /// An SVG drawing, which rasterizes at the size that a preview asks for.
    Vector(Box<Tree>),
}

impl DecodedImage {
    /// Decode the image at `path` under limits: at most 32 *
    /// 1024 * 1024 source pixels and a 128 MiB decoder budget. A file named
    /// `.svg` parses as a drawing: a source of at most 16 MiB, which renders
    /// text with the system fonts, reads no file that it links to, and
    /// draws the images it embeds within the same pixel limit, all together.
    /// Callers should also bound the encoded file size.
    pub fn read(path: &Path) -> Result<Self> {
        if svg::is_svg_path(path) {
            return Ok(Self {
                source: Source::Vector(Box::new(svg::read(path)?)),
            });
        }
        let mut reader = image::ImageReader::open(path).map_err(image_error)?;
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(DECODE_BUDGET_BYTES);
        reader.limits(limits.clone());
        let mut decoder = reader.into_decoder().map_err(image_error)?;
        let (width, height) = decoder.dimensions();
        if u64::from(width) * u64::from(height) > DECODE_MAX_PIXELS {
            return Err(Error::Invalid(format!(
                "image limited to {DECODE_MAX_PIXELS} pixels"
            )));
        }
        // ImageReader::decode reserves the output buffer before passing the
        // remaining budget to the decoder. Keep that accounting after
        // inspecting dimensions, so conversion and sampling cannot expand an
        // unchecked image.
        limits.reserve(decoder.total_bytes()).map_err(image_error)?;
        decoder.set_limits(limits).map_err(image_error)?;
        let image = DynamicImage::from_decoder(decoder).map_err(image_error)?;
        Ok(Self {
            source: Source::Raster(image),
        })
    }

    /// Scale the image to fit `bounds` pixels, preserving its aspect ratio,
    /// with each edge capped at 1024 pixels. Small images keep their pixels,
    /// and a small drawing keeps its own size. Zero bounds are invalid.
    pub fn scale(self, bounds: Size) -> Result<ImagePreview> {
        self.preview(bounds, false)
    }

    /// Scale the image as [`Self::scale`] does, except that a small drawing
    /// grows to fit `bounds`, so it stays sharp in a view that zooms it.
    pub fn fit(self, bounds: Size) -> Result<ImagePreview> {
        self.preview(bounds, true)
    }

    /// Return the image at full size, for a view that zooms it. A drawing
    /// keeps its own size, within 4096 pixels an edge.
    pub fn full(self) -> Result<ImagePreview> {
        let image = match self.source {
            Source::Raster(image) => image.into_rgba8(),
            Source::Vector(tree) => full_drawing(&tree)?,
        };
        Ok(ImagePreview {
            image: Arc::new(image),
        })
    }

    /// Scale the image to fit `bounds`, growing a drawing when `grow` is set.
    fn preview(self, bounds: Size, grow: bool) -> Result<ImagePreview> {
        let bounds = preview_bounds(bounds)?;
        let image = match self.source {
            Source::Raster(image) => thumbnail(image, bounds),
            Source::Vector(tree) => svg::rasterize(&tree, bounds, grow)?,
        };
        Ok(ImagePreview {
            image: Arc::new(image),
        })
    }
}

/// An image prepared for an image view, scaled or at full size, which
/// [`ImageView::set_preview`] shows. Clones share the pixels, so a cache of
/// previews and the view that shows one hold a single copy.
#[derive(Clone)]
pub struct ImagePreview {
    /// The scaled pixels, RGBA8 with unassociated alpha.
    image: Arc<RgbaImage>,
}

impl fmt::Debug for ImagePreview {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImagePreview")
            .field("size", &self.size())
            .finish()
    }
}

impl ImagePreview {
    /// Return the size of the preview in pixels.
    pub fn size(&self) -> Size {
        Size::new(self.image.width(), self.image.height())
    }

    /// Return the bytes that the pixels hold.
    pub fn byte_len(&self) -> usize {
        self.image.as_raw().len()
    }
}

/// Downsample with premultiplied colors, so a transparent pixel's color does
/// not bleed into its neighbours, and keep the alpha.
fn thumbnail(image: DynamicImage, bounds: Size) -> RgbaImage {
    if image.width() <= bounds.w && image.height() <= bounds.h {
        return image.into_rgba8();
    }
    if !image.has_alpha() {
        return image.thumbnail(bounds.w, bounds.h).into_rgba8();
    }
    let mut rgba = image.into_rgba8();
    for pixel in rgba.pixels_mut() {
        let alpha = u16::from(pixel[3]);
        for channel in &mut pixel.0[..3] {
            *channel = (u16::from(*channel) * alpha / 255) as u8;
        }
    }
    let mut reduced = DynamicImage::ImageRgba8(rgba)
        .thumbnail(bounds.w, bounds.h)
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
}

/// Match `image` to a box of `size` cells in `tier`, fitted and centred, over
/// a `ground` that shows through its transparent pixels and around it. Cells
/// come row by row, as the image view draws them.
pub fn image_cells(
    image: &RgbaImage,
    size: Size,
    ground: [u8; 3],
    tier: Tier,
) -> Vec<Cell<[u8; 3]>> {
    let (cols, rows) = (size.w as usize, size.h as usize);
    let (width, height) = (image.width(), image.height());
    let mut cells = Vec::new();
    if cols == 0 || rows == 0 || width == 0 || height == 0 {
        return cells;
    }
    // A cell is one display subpixel wide and two tall, as in the view.
    let zoom = (size.w as f32 / width as f32).min(2.0 * size.h as f32 / height as f32);
    let offset = (
        (size.w as f32 - width as f32 * zoom) / 2.0,
        (2.0 * size.h as f32 - height as f32 * zoom) / 2.0,
    );
    let placement = Placement {
        origin: [-offset.0 / zoom, -offset.1 / zoom],
        step: [1.0 / (8.0 * zoom), 1.0 / (4.0 * zoom)],
    };
    let scratch = (&mut LinearRaster::new(), &mut Vec::new());
    let grounds = vec![ground; cols * rows];
    match_cells(
        image,
        placement,
        (cols, rows),
        &grounds,
        tier,
        scratch,
        &mut cells,
    );
    cells
}

/// Match `image`, sampled at `placement`, to a grid of `cols` by `rows`
/// cells in `tier` over one ground each, through reusable scratch rasters.
/// Cells come row by row.
fn match_cells(
    image: &RgbaImage,
    placement: Placement,
    (cols, rows): (usize, usize),
    grounds: &[[u8; 3]],
    tier: Tier,
    (linear, opaque): (&mut LinearRaster, &mut Vec<[u8; 3]>),
    cells: &mut Vec<Cell<[u8; 3]>>,
) {
    let (width, height) = (image.width() as usize, image.height() as usize);
    let Ok(source) = Image::new(image.as_raw(), width, height) else {
        return;
    };
    resample(&source, placement, cols * MATRIX, rows * MATRIX, linear);
    composite(linear, grounds, opaque);
    let stride = cols * MATRIX;
    if let Ok(raster) = RasterView::new(opaque, stride, rows * MATRIX, stride) {
        rgb_into(&raster, SymbolSet::tier(tier), cells);
    }
}

/// What a cached mosaic depends on, besides the ground of each cell.
#[derive(Debug, Clone, Copy, PartialEq)]
struct MosaicKey {
    /// The visible view, in canvas coordinates.
    view: Rect,
    /// Zoom in display subpixels per image pixel.
    zoom: f32,
    /// Display subpixel offset that centers the image.
    offset: (f32, f32),
    /// Display subpixels down a cell: its height-to-width ratio.
    aspect: f32,
    /// The mosaic tier.
    tier: Tier,
}

/// The cells of the last render, and what they depend on.
struct Mosaic {
    /// What the cells depend on, besides their grounds.
    key: MosaicKey,
    /// The ground color under each cell, row by row, without effects.
    grounds: Vec<[u8; 3]>,
    /// The matched cells, row by row.
    cells: Vec<Cell<[u8; 3]>>,
}

/// How an image view sizes its image.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Zoom {
    /// Fit the whole image to the view, whatever its size.
    Fit,
    /// Hold a zoom factor in display subpixels per image pixel. A display
    /// subpixel is a square, one column wide.
    Manual(f32),
}

/// Pre-matched block mosaic cells prepared on a worker thread so live media
/// playback paints on non-Kitty terminals without blocking the UI thread.
#[derive(Clone, Debug)]
pub struct MatchedMosaic {
    /// Target viewport cell size `(cols, rows)` used when matching.
    pub size: Size,
    /// Uniform background ground RGB color assumed while matching.
    pub ground: [u8; 3],
    /// Mosaic glyph tier used while matching.
    pub tier: Tier,
    /// Matched mosaic cells in row-major order (`size.w * size.h`).
    pub cells: Vec<mosaic::Cell<[u8; 3]>>,
}

/// Widget that renders an image into terminal cells.
///
/// Each cell is an 8×8 matrix of the image, matched to the block mosaic
/// symbol and the two colors that reproduce it best. The tier of symbols
/// comes from the terminal's glyphs, unless the view has a tier of its own.
pub struct ImageView {
    /// The image, RGBA8 with unassociated alpha, shared with the preview it
    /// came from.
    image: Arc<RgbaImage>,
    /// Whether the view fits the image or holds a zoom.
    zoom: Zoom,
    /// Where the last step moves the view, until layout applies the canvas
    /// of its zoom.
    target: Point,
    /// Whether the view takes focus, which its zoom and pan keys need.
    focusable: bool,
    /// The view's own mosaic tier, or none to follow the terminal's native
    /// graphics or glyphs.
    tier: Option<Tier>,
    /// Terminal cell height-to-width ratio observed during rendering.
    cell_aspect: f32,
    /// Unique 24-bit Kitty image ID owned by this widget instance.
    graphic_id: GraphicId,
    /// Monotonic revision bumped whenever the pixel buffer is replaced.
    graphic_revision: u64,
    /// Cached Kitty upload payload `(width, height, rgba)`, capped at
    /// [`MAX_KITTY_EDGE`] per axis.
    graphic_upload: Option<(u32, u32, Arc<Vec<u8>>)>,
    /// The cells of the last render.
    mosaic: Option<Mosaic>,
    /// Optional worker-computed mosaic for the current frame, used on
    /// non-Kitty terminals when `Zoom::Fit` and uniform background match.
    prematched_mosaic: Option<MatchedMosaic>,
    /// Scratch raster in linear light, kept between renders.
    linear: LinearRaster,
    /// Scratch opaque raster, kept between renders.
    opaque: Vec<[u8; 3]>,
    /// Scratch ground colors of the render under way, kept between renders.
    grounds: Vec<[u8; 3]>,
    /// Matches since the view was made, which tests count.
    matches: usize,
}

#[derive_commands]
impl ImageView {
    /// Convert the cached image width to a float.
    fn image_width_f32(&self) -> f32 {
        self.image.width() as f32
    }

    /// Convert the cached image height to a float.
    fn image_height_f32(&self) -> f32 {
        self.image.height() as f32
    }

    /// Convert the view width to display subpixels.
    fn view_subpixel_width(view_size: Size) -> f32 {
        view_size.w as f32
    }

    /// Convert the view height to display subpixels for a cell aspect ratio.
    fn view_subpixel_height(view_size: Size, aspect: f32) -> f32 {
        view_size.h as f32 * aspect
    }

    /// Compute a zoom value that fits the entire image inside the view.
    fn fit_zoom_for(&self, view_size: Size, aspect: f32) -> f32 {
        let image_width = self.image_width_f32();
        let image_height = self.image_height_f32();
        if image_width == 0.0 || image_height == 0.0 || view_size.w == 0 || view_size.h == 0 {
            return 1.0;
        }

        let view_width = Self::view_subpixel_width(view_size);
        let view_height = Self::view_subpixel_height(view_size, aspect);
        let zoom_width = view_width / image_width;
        let zoom_height = view_height / image_height;

        zoom_width.min(zoom_height).clamp(0.0, MAX_ZOOM)
    }

    /// Determine the zoom value to use for the provided view and cell aspect.
    fn effective_zoom_for(&self, view_size: Size, aspect: f32) -> f32 {
        match self.zoom {
            Zoom::Fit => self.fit_zoom_for(view_size, aspect),
            Zoom::Manual(zoom) => zoom,
        }
    }

    /// Leave fit for a held zoom, starting from the zoom that fits `view`,
    /// and return the held zoom. Every manual operation starts here.
    fn take_manual(&mut self, view: Size) -> f32 {
        let zoom = self.effective_zoom_for(view, self.cell_aspect);
        self.zoom = Zoom::Manual(zoom);
        zoom
    }

    /// Return the canvas of the image in a view of `view` cells for a given
    /// cell height-to-width ratio: the cells of the image at its zoom, and at
    /// least the view.
    fn canvas_size_for(&self, view: Size, aspect: f32) -> Size {
        let zoom = self.effective_zoom_for(view, aspect);
        let width = (self.image_width_f32() * zoom).ceil() as u32;
        let height = ((self.image_height_f32() * zoom) / aspect).ceil() as u32;
        Size::new(width.max(view.w), height.max(view.h))
    }

    /// Return where the view stands, or where an earlier step moves it while
    /// layout has not applied the canvas of that step.
    fn position(&self, view: &View) -> Point {
        if view.canvas == self.canvas_size_for(view.content_size(), self.cell_aspect) {
            view.scroll
        } else {
            self.target
        }
    }

    /// Move the view to `target`, or as near as the canvas of the zoom
    /// allows. A scroll clamps to the canvas of the last layout, so the view
    /// moves after layout when the zoom changed the canvas.
    fn move_to(&mut self, ctx: &mut dyn Context, target: Point) {
        let view = ctx.view();
        let size = view.content_size();
        let canvas = self.canvas_size_for(size, self.cell_aspect);
        self.target = Point {
            x: target.x.min(canvas.w - size.w),
            y: target.y.min(canvas.h - size.h),
        };
        if view.canvas == canvas {
            ctx.scroll(ScrollOp::To(self.target));
        } else {
            let area = Rect::new(self.target.x, self.target.y, size.w, size.h);
            ctx.reveal_area(area, RevealAlign::Nearest);
        }
    }

    /// Zoom around the center of the current view.
    fn zoom_by(&mut self, view_size: Size, scroll: Point, factor: f32) -> Point {
        let aspect = self.cell_aspect;
        let zoom_before = self.take_manual(view_size);
        let view_width = Self::view_subpixel_width(view_size);
        let view_height = Self::view_subpixel_height(view_size, aspect);
        if view_width == 0.0 || view_height == 0.0 {
            return scroll;
        }

        let (offset_x, offset_y) = self.center_offset_for(view_size, zoom_before, aspect);
        let center_sub_x = scroll.x as f32 - offset_x + view_width / 2.0;
        let center_sub_y = scroll.y as f32 * aspect - offset_y + view_height / 2.0;
        let center_image_x = center_sub_x / zoom_before;
        let center_image_y = center_sub_y / zoom_before;

        let min_zoom = MIN_ZOOM.min(self.fit_zoom_for(view_size, aspect));
        let zoom = (zoom_before * factor).clamp(min_zoom, MAX_ZOOM);
        self.zoom = Zoom::Manual(zoom);
        let (new_offset_x, new_offset_y) = self.center_offset_for(view_size, zoom, aspect);
        let new_center_sub_x = center_image_x * zoom;
        let new_center_sub_y = center_image_y * zoom;
        let new_scroll_x = new_center_sub_x + new_offset_x - view_width / 2.0;
        let new_scroll_y = (new_center_sub_y + new_offset_y - view_height / 2.0) / aspect;
        Point {
            x: new_scroll_x.max(0.0).round() as u32,
            y: new_scroll_y.max(0.0).round() as u32,
        }
    }

    /// Compute the display subpixel offset to center the image in the view.
    fn center_offset_for(&self, view_size: Size, zoom: f32, aspect: f32) -> (f32, f32) {
        let view_width = Self::view_subpixel_width(view_size);
        let view_height = Self::view_subpixel_height(view_size, aspect);
        let image_width = self.image_width_f32() * zoom;
        let image_height = self.image_height_f32() * zoom;

        let offset_x = (view_width - image_width).max(0.0) / 2.0;
        let offset_y = (view_height - image_height).max(0.0) / 2.0;

        (offset_x, offset_y)
    }

    /// Compute a zoom value that fits the entire image inside the view using
    /// the current cell aspect ratio.
    #[cfg(test)]
    fn fit_zoom(&self, view_size: Size) -> f32 {
        self.fit_zoom_for(view_size, self.cell_aspect)
    }

    /// Determine the zoom value for the provided view using the current cell
    /// aspect ratio.
    #[cfg(test)]
    fn effective_zoom(&self, view_size: Size) -> f32 {
        self.effective_zoom_for(view_size, self.cell_aspect)
    }

    /// Return whether this view holds only the sentinel 1x1 transparent pixel
    /// used by [`Self::empty`] and [`Self::clear`].
    fn is_empty_sentinel(&self) -> bool {
        self.image.width() == 1
            && self.image.height() == 1
            && self.image.as_raw().as_slice() == [0, 0, 0, 0]
    }

    /// Return or build the RGBA8 upload buffer for Kitty graphics, capping
    /// oversized full-resolution images to [`MAX_KITTY_EDGE`] on the longest
    /// edge so they stay within terminal storage quotas.
    fn kitty_upload(&mut self) -> (u32, u32, Arc<Vec<u8>>) {
        if let Some((width, height, ref rgba)) = self.graphic_upload {
            return (width, height, Arc::clone(rgba));
        }
        let (img_w, img_h) = (self.image.width(), self.image.height());
        let upload = if img_w > MAX_KITTY_EDGE || img_h > MAX_KITTY_EDGE {
            let scaled = thumbnail(
                DynamicImage::ImageRgba8((*self.image).clone()),
                Size::new(MAX_KITTY_EDGE, MAX_KITTY_EDGE),
            );
            (scaled.width(), scaled.height(), Arc::new(scaled.into_raw()))
        } else {
            (img_w, img_h, Arc::new(self.image.as_raw().to_vec()))
        };
        self.graphic_upload = Some((upload.0, upload.1, Arc::clone(&upload.2)));
        upload
    }

    /// Render the image natively using Kitty Unicode placeholders (`U=1`).
    ///
    /// Fit mode delegates aspect-preserving centering directly to the terminal
    /// across the visible view box; manual zoom and pan compute a source crop
    /// rectangle so pan/zoom never re-uploads pixel data.
    fn render_kitty(
        &mut self,
        render: &mut Render,
        view: Rect,
        origin: Point,
        offset: (f32, f32),
        zoom: f32,
        aspect: f32,
    ) -> Result<()> {
        let full_bounds = Rect::new(origin.x, origin.y, view.w, view.h);
        if self.is_empty_sentinel() || zoom <= 0.0 || !zoom.is_finite() {
            return render.fill("background", full_bounds, ' ');
        }

        let img_w = self.image.width();
        let img_h = self.image.height();
        if img_w == 0 || img_h == 0 {
            return render.fill("background", full_bounds, ' ');
        }

        let (up_w, up_h, rgba) = self.kitty_upload();

        if matches!(self.zoom, Zoom::Fit) {
            let cols = view.w.min(MAX_PLACEHOLDER_DIM);
            let rows = view.h.min(MAX_PLACEHOLDER_DIM);
            if cols < view.w || rows < view.h {
                render.fill("background", full_bounds, ' ')?;
            }
            let dest = Rect::new(origin.x, origin.y, cols, rows);
            return render.put_image(
                "background",
                dest,
                Point::ZERO,
                GraphicPlacement {
                    id: self.graphic_id,
                    revision: self.graphic_revision,
                    rgba,
                    width: up_w,
                    height: up_h,
                    cols,
                    rows,
                    src_x: 0,
                    src_y: 0,
                    src_width: up_w,
                    src_height: up_h,
                },
            );
        }

        let (cell_x0, cols, src_x, src_width) =
            kitty_axis_crop(view.w, view.tl.x, offset.0, img_w, up_w, zoom, 1.0);
        let (cell_y0, rows, src_y, src_height) =
            kitty_axis_crop(view.h, view.tl.y, offset.1, img_h, up_h, zoom, aspect);
        if cols == 0 || rows == 0 {
            return render.fill("background", full_bounds, ' ');
        }
        if cell_x0 > 0 || cell_y0 > 0 || cols < view.w || rows < view.h {
            render.fill("background", full_bounds, ' ')?;
        }

        let dest = Rect::new(origin.x + cell_x0, origin.y + cell_y0, cols, rows);
        render.put_image(
            "background",
            dest,
            Point::ZERO,
            GraphicPlacement {
                id: self.graphic_id,
                revision: self.graphic_revision,
                rgba,
                width: up_w,
                height: up_h,
                cols,
                rows,
                src_x,
                src_y,
                src_width,
                src_height,
            },
        )
    }

    /// Match the visible cells, unless the last render matched the same key
    /// over the grounds in `self.grounds`. A render that matches nothing
    /// allocates nothing.
    fn refresh_mosaic(&mut self, key: MosaicKey) {
        if let Some(mosaic) = &self.mosaic
            && mosaic.key == key
            && mosaic.grounds == self.grounds
        {
            return;
        }
        let (mut cells, spare) = self
            .mosaic
            .take()
            .map(|mosaic| (mosaic.cells, mosaic.grounds))
            .unwrap_or_default();
        let (cols, rows) = (key.view.w as usize, key.view.h as usize);
        let (offset_x, offset_y) = key.offset;
        // A cell is one subpixel wide and `aspect` subpixels tall, and a
        // matrix pixel is an eighth of it each way.
        let placement = Placement {
            origin: [
                (key.view.tl.x as f32 - offset_x) / key.zoom,
                (key.view.tl.y as f32 * key.aspect - offset_y) / key.zoom,
            ],
            step: [1.0 / (8.0 * key.zoom), key.aspect / (8.0 * key.zoom)],
        };
        cells.clear();
        match_cells(
            &self.image,
            placement,
            (cols, rows),
            &self.grounds,
            key.tier,
            (&mut self.linear, &mut self.opaque),
            &mut cells,
        );
        self.matches += 1;
        // The grounds of this render move into the mosaic, and the buffer of
        // the last one becomes the scratch of the next.
        let grounds = mem::replace(&mut self.grounds, spare);
        self.mosaic = Some(Mosaic {
            key,
            grounds,
            cells,
        });
    }

    /// Render the image into the provided view rectangle. Each cell lays
    /// the image over the ground of the `background` style, without
    /// effects, so a transparent image shows the ground of whatever holds
    /// it. The effect stack then acts on both colors of each cell alike.
    fn render_cells(
        &mut self,
        render: &mut Render,
        view: Rect,
        origin: Point,
        offset: (f32, f32),
        zoom: f32,
        aspect: f32,
    ) -> Result<()> {
        if zoom <= 0.0 || !zoom.is_finite() {
            return Ok(());
        }
        let bounds = Rect::new(origin.x, origin.y, view.w, view.h);
        let point = |col: u32, row: u32| Point {
            x: origin.x + col,
            y: origin.y + row,
        };
        let ground = render.resolve_base_style("background");
        self.grounds.clear();
        for row in 0..view.h {
            for col in 0..view.w {
                let (r, g, b) = ground.resolve_at(bounds, point(col, row)).bg.rgb();
                self.grounds.push([r, g, b]);
            }
        }
        let tier = self.tier.unwrap_or_else(|| tier_for(render.glyphs()));
        if matches!(self.zoom, Zoom::Fit)
            && view.tl == Point::ZERO
            && let Some(prematched) = &self.prematched_mosaic
            && prematched.size == Size::new(view.w, view.h)
            && prematched.tier == tier
            && prematched.cells.len() == (view.w as usize).saturating_mul(view.h as usize)
            && self.grounds.iter().all(|g| *g == prematched.ground)
        {
            for (index, cell) in prematched.cells.iter().enumerate() {
                let at = point(index as u32 % view.w, index as u32 / view.w);
                mosaic::put_cell(render, bounds, at, cell.fg, cell.bg, cell.ch)?;
            }
            return Ok(());
        }
        let key = MosaicKey {
            view,
            zoom,
            offset,
            aspect,
            tier,
        };
        self.refresh_mosaic(key);
        let Some(mosaic) = &self.mosaic else {
            return Ok(());
        };
        for (index, cell) in mosaic.cells.iter().enumerate() {
            let at = point(index as u32 % view.w, index as u32 / view.w);
            mosaic::put_cell(render, bounds, at, cell.fg, cell.bg, cell.ch)?;
        }
        Ok(())
    }

    /// Create a new image view widget.
    pub fn new(image: &RgbaImage) -> Self {
        Self::shared(Arc::new(image.clone()))
    }

    /// Create an image view of pixels that a preview may share.
    fn shared(image: Arc<RgbaImage>) -> Self {
        Self {
            image,
            zoom: Zoom::Fit,
            target: Point::ZERO,
            focusable: true,
            tier: None,
            cell_aspect: 2.0,
            graphic_id: GraphicId::allocate(),
            graphic_revision: 1,
            graphic_upload: None,
            mosaic: None,
            prematched_mosaic: None,
            linear: LinearRaster::new(),
            opaque: Vec::new(),
            grounds: Vec::new(),
            matches: 0,
        }
    }

    /// Set whether the view takes focus, which its zoom and pan keys need.
    /// A decorative image, such as a logo, stays out of keyboard traversal.
    #[must_use]
    pub fn with_focusable(mut self, focusable: bool) -> Self {
        self.focusable = focusable;
        self
    }

    /// Draw with the symbols of `tier`, whatever glyphs the terminal has.
    #[must_use]
    pub fn with_tier(mut self, tier: Tier) -> Self {
        self.tier = Some(tier);
        self
    }

    /// Draw with the symbols of `tier`, or with none, the symbols that the
    /// terminal's glyphs allow.
    pub fn set_tier(&mut self, tier: Option<Tier>) {
        self.tier = tier;
    }

    /// The view's own mosaic tier, if it has one.
    pub fn tier(&self) -> Option<Tier> {
        self.tier
    }

    /// Create a new image view widget from a file path, decoded at full size
    /// under the limits of [`DecodedImage::read`].
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self> {
        Ok(Self::shared(
            DecodedImage::read(path.as_ref())?.full()?.image,
        ))
    }

    /// Return the size of the image in pixels.
    pub fn image_size(&self) -> Size {
        Size::new(self.image.width(), self.image.height())
    }

    /// Create a new image view widget from encoded image bytes, such as a
    /// PNG that an application embeds. The format comes from the bytes, and
    /// markup in no raster format parses as an SVG drawing, at its own size.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if image::guess_format(bytes).is_err() && bytes.trim_ascii_start().starts_with(b"<") {
            return Ok(Self::shared(Arc::new(full_drawing(&svg::parse(bytes)?)?)));
        }
        let image = image::load_from_memory(bytes).map_err(image_error)?;
        Ok(Self::shared(Arc::new(image.into_rgba8())))
    }

    /// Create an image view with nothing to show yet.
    ///
    /// The view holds a single transparent pixel until [`Self::set_image`] or
    /// [`Self::set_path`] gives it real content. Callers that mount a viewer
    /// before they have an image should keep it hidden until then.
    #[must_use]
    pub fn empty() -> Self {
        Self::new(&RgbaImage::new(1, 1))
    }

    /// Show a different image, returning the view to its auto-fitted state.
    /// The view keeps its focus setting and its tier.
    pub fn set_image(&mut self, image: &RgbaImage) {
        self.replace(Arc::new(image.clone()));
    }

    /// Show `image` by shared reference, returning the view to its auto-fitted
    /// state without cloning its pixel buffer.
    pub fn set_shared_image(&mut self, image: Arc<RgbaImage>) {
        self.replace(image);
    }

    /// Update the displayed animation or video frame in place without resetting
    /// zoom or pan when dimensions match. Optional `prematched` mosaic cells
    /// bypass UI-thread mosaic matching on non-Kitty terminals when viewport,
    /// background, and glyph tier match.
    pub fn set_frame(&mut self, image: Arc<RgbaImage>, prematched: Option<MatchedMosaic>) {
        let same_size =
            self.image.width() == image.width() && self.image.height() == image.height();
        if !same_size {
            self.replace(image);
            self.prematched_mosaic = prematched;
            return;
        }
        self.image = image;
        self.graphic_revision = self.graphic_revision.wrapping_add(1);
        self.graphic_upload = None;
        self.mosaic = None;
        self.prematched_mosaic = prematched;
    }

    /// Show `preview`, returning the view to its auto-fitted state. The view
    /// shares the preview's pixels rather than copying them, and keeps its
    /// focus setting and its tier.
    pub fn set_preview(&mut self, preview: ImagePreview) {
        self.replace(preview.image);
    }

    /// Show nothing: a single transparent pixel, as [`Self::empty`] does.
    /// The view keeps its focus setting and its tier.
    pub fn clear(&mut self) {
        self.replace(Arc::new(RgbaImage::new(1, 1)));
    }

    /// Show `image` from an auto-fitted state, keeping the focus setting,
    /// tier, and Kitty graphic ID (bumping its revision for in-place upload).
    fn replace(&mut self, image: Arc<RgbaImage>) {
        let (focusable, tier, cell_aspect, graphic_id, graphic_revision) = (
            self.focusable,
            self.tier,
            self.cell_aspect,
            self.graphic_id,
            self.graphic_revision.wrapping_add(1),
        );
        *self = Self::shared(image);
        self.focusable = focusable;
        self.tier = tier;
        self.cell_aspect = cell_aspect;
        self.graphic_id = graphic_id;
        self.graphic_revision = graphic_revision;
    }

    /// Show the image at `path`, returning the view to its auto-fitted state.
    /// The decode runs under the limits of [`DecodedImage::read`]. A caller
    /// on the UI thread should decode on a worker with [`DecodedImage::full`]
    /// and show the result with [`Self::set_preview`].
    ///
    /// The view keeps its current image when the file cannot be read.
    pub fn set_path(&mut self, path: impl AsRef<Path>) -> Result<()> {
        self.set_preview(DecodedImage::read(path.as_ref())?.full()?);
        Ok(())
    }

    /// Zoom around the view center. A view with no cells, such as a hidden
    /// one, keeps its zoom.
    /// @param dir The zoom direction.
    #[command]
    pub fn zoom(&mut self, ctx: &mut dyn Context, dir: ZoomDirection) -> Result<()> {
        let view = ctx.view();
        let size = view.content_size();
        if size.w == 0 || size.h == 0 {
            return Ok(());
        }
        let factor = match dir {
            ZoomDirection::In => ZOOM_STEP,
            ZoomDirection::Out => 1.0 / ZOOM_STEP,
        };
        let from = self.position(&view);
        let target = self.zoom_by(size, from, factor);
        self.move_to(ctx, target);
        Ok(())
    }

    /// Fit the entire image to the view and clear its pan offset.
    #[command]
    pub fn fit(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.zoom = Zoom::Fit;
        self.target = Point::ZERO;
        ctx.scroll(ScrollOp::To(self.target));
        Ok(())
    }

    /// Pan by one step in the specified direction. A view with no cells, such
    /// as a hidden one, stays where it is.
    /// @param dir The pan direction.
    #[command]
    pub fn pan(&mut self, ctx: &mut dyn Context, dir: ScrollDirection) -> Result<()> {
        let view = ctx.view();
        let size = view.content_size();
        if size.w == 0 || size.h == 0 {
            return Ok(());
        }
        let from = self.position(&view);
        self.take_manual(size);
        let (x, y) = match dir {
            ScrollDirection::Left => (-PAN_STEP_COLUMNS, 0),
            ScrollDirection::Right => (PAN_STEP_COLUMNS, 0),
            ScrollDirection::Up => (0, -PAN_STEP_ROWS),
            ScrollDirection::Down => (0, PAN_STEP_ROWS),
        };
        self.move_to(ctx, from.translate(x, y));
        Ok(())
    }

    /// Step the view's own mosaic tier: from the terminal's glyphs, through
    /// each tier from half blocks to the full tier, and back, so that the
    /// tiers can be compared.
    #[command]
    pub fn cycle_tier(&mut self, _ctx: &mut dyn Context) -> Result<()> {
        self.tier = cycle(self.tier);
        Ok(())
    }
}

/// Compute one axis of a Kitty `U=1` placement: `(cell_start, cell_count,
/// src_origin, src_extent)`.
///
/// When the zoomed image overflows the viewport along this axis, `src_extent`
/// depends only on `(cell_count, zoom, cell_sub)` rather than independent
/// `ceil(end) - floor(start)` rounding. That keeps crop dimensions strictly
/// constant across every pan step so terminals never wobble the aspect-fitted
/// zoom scale or drop edge columns while scrolling.
fn kitty_axis_crop(
    view_cells: u32,
    scroll_cells: u32,
    offset_sub: f32,
    img_px: u32,
    up_px: u32,
    zoom: f32,
    cell_sub: f32,
) -> (u32, u32, u32, u32) {
    let view_sub = view_cells as f32 * cell_sub;
    let img_sub = img_px as f32 * zoom;
    if img_sub >= view_sub {
        let cells = view_cells.min(MAX_PLACEHOLDER_DIM);
        let scale = up_px as f32 / img_px as f32;
        let crop_px = ((cells as f32 * cell_sub / zoom) * scale)
            .round()
            .clamp(1.0, up_px as f32) as u32;
        let max_src = up_px - crop_px;
        let scroll_sub = scroll_cells as f32 * cell_sub;
        let src_origin = ((scroll_sub / zoom) * scale)
            .round()
            .clamp(0.0, max_src as f32) as u32;
        (0, cells, src_origin, crop_px)
    } else {
        let cell_start = (offset_sub / cell_sub).floor().max(0.0) as u32;
        let cell_end = ((offset_sub + img_sub) / cell_sub)
            .ceil()
            .clamp(0.0, view_cells as f32) as u32;
        let cells = cell_end.saturating_sub(cell_start).min(MAX_PLACEHOLDER_DIM);
        (cell_start, cells, 0, up_px)
    }
}

impl Widget for ImageView {
    /// Fill the available space in the terminal view.
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn canvas(&self, view: Size, ctx: &CanvasContext) -> Size {
        self.canvas_size_for(view, ctx.graphics().cell_aspect())
    }

    /// Render the current image view into the terminal buffer.
    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let view = ctx.view();
        let view_rect = view.view_rect();
        if view_rect.w == 0 || view_rect.h == 0 {
            return Ok(());
        }

        let graphics = render.graphics();
        let aspect = graphics.cell_aspect();
        self.cell_aspect = aspect;
        let view_size = view.content_size();
        let zoom = self.effective_zoom_for(view_size, aspect);
        let offset = self.center_offset_for(view_size, zoom, aspect);

        if graphics.kitty_placeholders && self.tier.is_none() {
            self.render_kitty(
                render,
                view_rect,
                view.content_origin(),
                offset,
                zoom,
                aspect,
            )
        } else {
            self.render_cells(
                render,
                view_rect,
                view.content_origin(),
                offset,
                zoom,
                aspect,
            )
        }
    }

    /// Accept focus so key bindings apply to this widget, unless the view
    /// is decorative.
    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        self.focusable
    }
}

impl Register for ImageView {
    /// Register commands for the image viewer widget.
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, io::Cursor, sync::Arc};

    use base64::{Engine, engine::general_purpose::STANDARD};
    use canopy::{
        Canopy, CanopyBuilder,
        layout::LayoutOverride,
        render::{Glyphs, GraphicsCapabilities, TermBuf},
        style::{
            AttrSet, Color, GradientSpec, GradientStop, Paint, Style,
            effects::{self, Effect, StyleEffect},
        },
        testing::harness::Harness,
    };
    use image::Rgba;

    use super::*;

    fn make_view(width: u32, height: u32) -> Size {
        Size::new(width, height)
    }

    /// The alpha-weighted mean color and the mean alpha of a region.
    fn average(image: &RgbaImage, x0: u32, y0: u32, x1: u32, y1: u32) -> ([u8; 3], f32) {
        let mut sums = [0u64; 4];
        for y in y0..y1 {
            for x in x0..x1 {
                let pixel = image.get_pixel(x, y);
                let alpha = u64::from(pixel[3]);
                for ch in 0..3 {
                    sums[ch] += u64::from(pixel[ch]) * alpha;
                }
                sums[3] += alpha;
            }
        }
        let area = u64::from((x1 - x0) * (y1 - y0));
        let color = if sums[3] == 0 {
            [0; 3]
        } else {
            [0, 1, 2].map(|ch| (sums[ch] / sums[3]) as u8)
        };
        (color, sums[3] as f32 / (area * 255) as f32)
    }

    /// One pixel laid over a ground, as the view composites it.
    fn over(pixel: [u8; 4], ground: [u8; 3]) -> Color {
        let image = Image::new(&pixel, 1, 1).expect("image");
        let mut linear = LinearRaster::new();
        let placement = Placement {
            origin: [0.0, 0.0],
            step: [1.0 / 8.0, 1.0 / 8.0],
        };
        resample(&image, placement, 8, 8, &mut linear);
        let mut out = Vec::new();
        composite(&linear, &[ground], &mut out);
        let [r, g, b] = out[0];
        Color::Rgb { r, g, b }
    }

    /// An application whose root holds an image view, on a ground, with
    /// `effects` under their keys.
    fn app(view: ImageView, ground: Color, effects: Vec<(&'static str, Effect)>) -> Result<Canopy> {
        let mut canopy = CanopyBuilder::new().build()?;
        canopy.style_mut().rules().bg("background", ground).apply();
        canopy.with_root_context(|ctx| {
            ctx.set_layout_override(ctx.node_id(), LayoutOverride::fill())?;
            let _ = ctx.add_child(ctx.node_id(), view)?;
            for (key, effect) in effects {
                ctx.set_effect(ctx.node_id(), key, Some(effect))?;
            }
            Ok(())
        })?;
        Ok(canopy)
    }

    #[test]
    fn preview_paths_bound_tables_without_changing_full_resolution_loading() -> Result<()> {
        let directory = tempfile::tempdir().unwrap();
        let source = RgbaImage::from_pixel(512, 256, image::Rgba([80, 160, 40, 255]));
        for extension in ["png", "jpg", "gif", "webp"] {
            let path = directory.path().join(format!("image.{extension}"));
            if extension == "jpg" {
                DynamicImage::ImageRgba8(source.clone())
                    .into_rgb8()
                    .save(&path)
                    .unwrap();
            } else {
                source.save(&path).unwrap();
            }
            let mut view = ImageView::empty();
            view.set_preview(fitted(&path, Size::new(64, 64))?);
            assert_eq!(view.image_size(), Size::new(64, 32), "{extension}");
            let ([r, g, b], alpha) = average(&view.image, 0, 0, 64, 32);
            assert!((alpha - 1.0).abs() < 0.01, "{extension}: opaque");
            assert!(
                r.abs_diff(80) <= 2 && g.abs_diff(160) <= 2 && b.abs_diff(40) <= 2,
                "{extension}: {r}, {g}, {b}"
            );
            view.set_path(&path)?;
            assert_eq!(view.image_size(), Size::new(512, 256));
            let full = ImageView::from_path(&path)?;
            assert_eq!(full.image_size(), Size::new(512, 256));
        }
        Ok(())
    }

    /// Decode the image at `path`, and fit it to `bounds`, as a host that
    /// stages a preview does.
    fn fitted(path: &Path, bounds: Size) -> Result<ImagePreview> {
        DecodedImage::read(path)?.fit(bounds)
    }

    /// A drawing of `width` by `height` user units: a green left half on a
    /// transparent ground.
    fn drawing(width: u32, height: u32) -> String {
        let half = width / 2;
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}">
                <rect width="{half}" height="{height}" fill="#50a028"/>
            </svg>"##
        )
    }

    /// Check that the left half of `image` is green and the right half clear.
    fn assert_drawn(image: &RgbaImage) {
        let (width, height) = image.dimensions();
        let (color, alpha) = average(image, 0, 0, width / 2, height);
        assert!((alpha - 1.0).abs() < 0.01, "left half opaque: {alpha}");
        let green = [0x50, 0xa0, 0x28];
        assert!(
            color
                .iter()
                .zip(green)
                .all(|(have, want)| have.abs_diff(want) <= 2),
            "{color:?}"
        );
        let (_, alpha) = average(image, width / 2 + 1, 0, width, height);
        assert!(alpha < 0.01, "right half clear: {alpha}");
    }

    #[test]
    fn drawings_keep_their_size_in_a_preview_and_grow_to_fill_a_view() -> Result<()> {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("small.SVG");
        fs::write(&path, drawing(40, 20)).unwrap();
        let kept = DecodedImage::read(&path)?.scale(Size::new(64, 64))?;
        assert_eq!(kept.size(), Size::new(40, 20));
        assert_drawn(&kept.image);
        let filled = DecodedImage::read(&path)?.fit(Size::new(64, 64))?;
        assert_eq!(filled.size(), Size::new(64, 32));
        assert_drawn(&filled.image);
        assert_eq!(
            read_preview(&path, Size::new(64, 64))?.dimensions(),
            (40, 20)
        );

        let mut view = ImageView::empty();
        view.set_preview(fitted(&path, Size::new(64, 64))?);
        assert_eq!(view.image_size(), Size::new(64, 32));
        view.set_path(&path)?;
        assert_eq!(view.image_size(), Size::new(40, 20));
        assert_drawn(&view.image);

        let large = directory.path().join("large.svg");
        fs::write(&large, drawing(20_000, 10_000)).unwrap();
        let shrunk = DecodedImage::read(&large)?.scale(Size::new(4096, 4096))?;
        assert_eq!(shrunk.size(), Size::new(1024, 512), "edges stay capped");
        let full = ImageView::from_path(&large)?;
        assert_eq!(full.image_size(), Size::new(4096, 2048));
        Ok(())
    }

    #[test]
    fn drawings_load_from_bytes_and_embedded_images_but_not_linked_files() -> Result<()> {
        let view = ImageView::from_bytes(drawing(40, 20).as_bytes())?;
        assert_eq!(view.image_size(), Size::new(40, 20));
        assert_drawn(&view.image);

        let directory = tempfile::tempdir().unwrap();
        let red = RgbaImage::from_pixel(4, 4, Rgba([255, 0, 0, 255]));
        red.save(directory.path().join("red.png")).unwrap();
        let mut png = Vec::new();
        red.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let encoded = STANDARD.encode(&png);
        let path = directory.path().join("images.svg");
        fs::write(
            &path,
            format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="4">
                    <image width="4" height="4" href="data:image/png;base64,{encoded}"/>
                    <image x="4" width="4" height="4" href="red.png"/>
                </svg>"#
            ),
        )
        .unwrap();
        let image = read_preview(&path, Size::new(8, 8))?;
        let ([r, _, _], alpha) = average(&image, 0, 0, 4, 4);
        assert!(r > 250 && alpha > 0.99, "the embedded image draws");
        let (_, alpha) = average(&image, 4, 0, 8, 4);
        assert!(alpha < 0.01, "the linked file is never read");

        let broken = directory.path().join("broken.svg");
        fs::write(&broken, "<svg").unwrap();
        let error = DecodedImage::read(&broken)
            .err()
            .expect("a broken drawing fails");
        assert!(error.to_string().contains("svg error"), "{error}");
        let error = ImageView::from_bytes(b"<svg")
            .err()
            .expect("broken markup fails");
        assert!(error.to_string().contains("svg error"), "{error}");
        Ok(())
    }

    #[test]
    fn drawings_stay_within_their_source_and_pixel_limits() -> Result<()> {
        let directory = tempfile::tempdir().unwrap();
        // Each use of an embedded image counts: eight of 2048 * 2048 pixels
        // fill the budget, and the ninth does not draw.
        let red = RgbaImage::from_pixel(2048, 2048, Rgba([255, 0, 0, 255]));
        let mut png = Vec::new();
        red.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let uses: String = (0..9)
            .map(|i| format!(r##"<use href="#red" x="{}"/>"##, i * 4))
            .collect();
        let path = directory.path().join("uses.svg");
        fs::write(
            &path,
            format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="36" height="4">
                    <defs><image id="red" width="4" height="4"
                        href="data:image/png;base64,{}"/></defs>
                    {uses}
                </svg>"#,
                STANDARD.encode(&png)
            ),
        )
        .unwrap();
        let image = read_preview(&path, Size::new(36, 4))?;
        let (_, alpha) = average(&image, 28, 0, 32, 4);
        assert!(alpha > 0.99, "the eighth use draws");
        let (_, alpha) = average(&image, 32, 0, 36, 4);
        assert!(alpha < 0.01, "the ninth use is over the budget");

        // Gzipped data, which could expand without bound, does not parse.
        let gzipped = [0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00];
        assert!(ImageView::from_bytes(&gzipped).is_err());
        let compressed = directory.path().join("compressed.svg");
        fs::write(&compressed, gzipped).unwrap();
        assert!(DecodedImage::read(&compressed).is_err());

        let large = directory.path().join("large.svg");
        let mut source = drawing(4, 4).into_bytes();
        source.resize(16 * 1024 * 1024 + 1, b' ');
        fs::write(&large, source).unwrap();
        let error = DecodedImage::read(&large)
            .err()
            .expect("a large source fails");
        assert!(error.to_string().contains("limited"), "{error}");
        Ok(())
    }

    /// Return the CRC-32 of `bytes`, as a PNG chunk records it.
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for byte in bytes {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    #[test]
    fn a_full_size_decode_keeps_the_pixel_limit() {
        let directory = tempfile::tempdir().unwrap();
        let mut png = Vec::new();
        RgbaImage::new(1, 1)
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        // The header claims 8192 * 8192 pixels, over the limit, so the
        // decode stops before it reads any pixel.
        png[16..20].copy_from_slice(&8192u32.to_be_bytes());
        png[20..24].copy_from_slice(&8192u32.to_be_bytes());
        let crc = crc32(&png[12..29]);
        png[29..33].copy_from_slice(&crc.to_be_bytes());
        let path = directory.path().join("huge.png");
        fs::write(&path, &png).unwrap();
        for error in [
            ImageView::from_path(&path).err(),
            ImageView::empty().set_path(&path).err(),
        ] {
            let error = error.expect("a huge image fails");
            assert!(error.to_string().contains("limited"), "{error}");
        }

        let small = directory.path().join("small.png");
        RgbaImage::from_pixel(3, 2, Rgba([1, 2, 3, 255]))
            .save(&small)
            .unwrap();
        let full = DecodedImage::read(&small).unwrap().full().unwrap();
        assert_eq!(full.size(), Size::new(3, 2));
        assert_eq!(
            ImageView::from_path(&small).unwrap().image_size(),
            Size::new(3, 2)
        );
    }

    #[test]
    fn thumbnails_preserve_small_images_and_keep_alpha_while_averaging() {
        let source = RgbaImage::from_fn(4, 2, |x, _| match x {
            0 => image::Rgba([255, 0, 0, 255]),
            1 => image::Rgba([0, 0, 255, 0]),
            _ => image::Rgba([200, 100, 40, 128]),
        });
        let unchanged = thumbnail(DynamicImage::ImageRgba8(source.clone()), Size::new(8, 8));
        assert_eq!(
            unchanged, source,
            "small images must not be resized or recomposited"
        );
        let reduced = thumbnail(DynamicImage::ImageRgba8(source.clone()), Size::new(2, 1));
        assert_eq!(reduced.dimensions(), (2, 1));
        assert_eq!(
            reduced.get_pixel(0, 0)[2],
            0,
            "transparent blue must not bleed into red"
        );
        for x in 0..2 {
            let (expected, expected_alpha) = average(&source, x * 2, 0, x * 2 + 2, 2);
            let (actual, actual_alpha) = average(&reduced, x, 0, x + 1, 1);
            for ch in 0..3 {
                assert!(actual[ch].abs_diff(expected[ch]) <= 2);
            }
            assert!((actual_alpha - expected_alpha).abs() < 0.01);
        }
    }

    #[test]
    fn preview_bounds_preserve_portrait_and_thin_image_aspect_ratios() {
        for (width, height, expected) in [(32, 96, (8, 24)), (4096, 1, (24, 1)), (1, 4096, (1, 24))]
        {
            let source = DynamicImage::ImageRgba8(RgbaImage::new(width, height));
            assert_eq!(thumbnail(source, Size::new(24, 24)).dimensions(), expected);
        }
    }

    #[test]
    fn a_preview_that_fails_to_stage_leaves_the_image_and_zoom() -> Result<()> {
        let directory = tempfile::tempdir().unwrap();
        let valid = directory.path().join("valid.png");
        RgbaImage::new(4, 2).save(&valid).unwrap();
        let invalid = directory.path().join("invalid.png");
        fs::write(&invalid, b"not an image").unwrap();
        let mut view = ImageView::new(&RgbaImage::from_pixel(3, 2, image::Rgba([255, 0, 0, 255])));
        view.zoom = Zoom::Manual(3.0);
        for (path, bounds) in [
            (invalid, Size::new(16, 16)),
            (directory.path().join("missing.png"), Size::new(16, 16)),
            (valid.clone(), Size::new(0, 16)),
            (valid.clone(), Size::new(16, 0)),
        ] {
            assert!(fitted(&path, bounds).is_err());
            assert_eq!(view.image_size(), Size::new(3, 2));
            assert_eq!(view.image.get_pixel(0, 0), &image::Rgba([255, 0, 0, 255]));
            assert_eq!(view.zoom, Zoom::Manual(3.0));
        }
        view.set_preview(fitted(&valid, Size::new(16, 16))?);
        assert_eq!(view.zoom, Zoom::Fit);
        Ok(())
    }

    #[test]
    fn a_staged_preview_shares_its_pixels_with_the_view() -> Result<()> {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("image.png");
        RgbaImage::from_pixel(512, 256, image::Rgba([80, 160, 40, 255]))
            .save(&path)
            .unwrap();
        let preview = DecodedImage::read(&path)?.scale(Size::new(64, 64))?;
        assert_eq!(preview.size(), Size::new(64, 32));
        assert_eq!(preview.byte_len(), 64 * 32 * 4);
        assert_eq!(
            *preview.image,
            read_preview(&path, Size::new(64, 64))?,
            "the stages make what read_preview makes"
        );
        assert!(DecodedImage::read(&path)?.scale(Size::new(0, 8)).is_err());

        let mut view = ImageView::empty()
            .with_focusable(false)
            .with_tier(Tier::Halves);
        view.zoom = Zoom::Manual(2.0);
        view.set_preview(preview.clone());
        assert!(Arc::ptr_eq(&view.image, &preview.image), "no copy");
        assert_eq!(view.zoom, Zoom::Fit, "a new preview fits again");
        assert_eq!(view.image_size(), Size::new(64, 32));
        view.clear();
        assert_eq!(view.image_size(), Size::new(1, 1));
        assert_eq!((view.focusable, view.tier), (false, Some(Tier::Halves)));
        Ok(())
    }

    #[test]
    fn preview_rejects_source_pixels_above_budget_before_building_tables() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("large.png");
        // A valid, compressed grayscale image exceeds the decoded pixel
        // budget while remaining well within the file-size budget in fh.
        image::GrayImage::new(8192, 4097).save(&path).unwrap();
        assert!(fs::metadata(&path).unwrap().len() < 16 * 1024 * 1024);
        let error = fitted(&path, Size::new(256, 256)).unwrap_err();
        assert!(error.to_string().contains("image limited to"));
    }

    #[test]
    fn oversized_preview_bounds_still_cap_the_retained_thumbnail() -> Result<()> {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("image.png");
        image::GrayImage::new(2048, 1024).save(&path).unwrap();
        let mut view = ImageView::empty();
        view.set_preview(fitted(&path, Size::new(u32::MAX, u32::MAX))?);
        assert_eq!(view.image_size(), Size::new(1024, 512));
        assert_eq!(view.image.as_raw().len(), 1024 * 512 * 4);
        Ok(())
    }

    /// A 2×2 image: an opaque and a half-covered pixel over two opaque ones.
    fn effect_image() -> RgbaImage {
        RgbaImage::from_fn(2, 2, |x, y| {
            if y == 0 {
                Rgba([200, 100, 40, if x == 0 { 255 } else { 128 }])
            } else {
                Rgba([40, 80, 120, 255])
            }
        })
    }

    fn render_effect_image(effects: Vec<(&'static str, Effect)>) -> Result<TermBuf> {
        // A black ground under the half-covered pixel.
        let canopy = app(ImageView::new(&effect_image()), Color::Black, effects)?;
        let mut harness = Harness::from_canopy(canopy, Size::new(2, 1))?;
        harness.render()?;
        Ok(harness.buf().clone())
    }

    #[test]
    fn effects_act_on_both_colors_of_each_cell_after_compositing() -> Result<()> {
        let plain = render_effect_image(vec![])?;
        let dimmed = render_effect_image(vec![
            ("test.dim", effects::brightness(0.5)),
            ("test.bold", effects::bold()),
        ])?;
        let dim = |color: Color| {
            effects::brightness(0.5)
                .apply(Style {
                    fg: color.into(),
                    bg: color.into(),
                    attrs: AttrSet::default(),
                })
                .resolve_at(Rect::new(0, 0, 1, 1), Point::default())
                .fg
        };
        let bottom = Color::Rgb {
            r: 40,
            g: 80,
            b: 120,
        };
        let tops = [
            Color::Rgb {
                r: 200,
                g: 100,
                b: 40,
            },
            over([200, 100, 40, 128], [0, 0, 0]),
        ];
        for (x, top) in tops.into_iter().enumerate() {
            let point = Point { x: x as u32, y: 0 };
            let plain_cell = plain.get(point).expect("plain pixel cell");
            let dimmed_cell = dimmed.get(point).expect("dimmed pixel cell");
            assert_eq!(plain_cell.ch, '▀');
            assert_eq!((plain_cell.style.fg, plain_cell.style.bg), (top, bottom));
            assert_eq!(plain_cell.style.attrs, AttrSet::default());
            assert_eq!(dimmed_cell.ch, '▀');
            assert_eq!(
                (dimmed_cell.style.fg, dimmed_cell.style.bg),
                (dim(top), dim(bottom))
            );
            assert!(dimmed_cell.style.attrs.bold);
        }
        Ok(())
    }

    #[derive(Debug)]
    struct PixelGradient;

    impl StyleEffect for PixelGradient {
        fn apply(&self, mut style: Style) -> Style {
            style.fg = Paint::gradient(GradientSpec::with_stops(
                0.0,
                vec![GradientStop::new(0.0, Color::Blue)],
            ));
            style
        }
    }

    #[test]
    fn an_effect_that_replaces_the_foreground_recolors_the_whole_image() -> Result<()> {
        let buf = render_effect_image(vec![("test.gradient", Arc::new(PixelGradient))])?;
        for x in 0..2 {
            let cell = buf.get(Point { x, y: 0 }).expect("pixel cell");
            assert_eq!((cell.style.fg, cell.style.bg), (Color::Blue, Color::Blue));
        }
        Ok(())
    }

    #[test]
    fn fit_zoom_scales_down_below_min_zoom() {
        let image = RgbaImage::new(2000, 1000);
        let view = ImageView::new(&image);
        let zoom = view.fit_zoom(make_view(100, 25));
        assert!(zoom < MIN_ZOOM);
        assert!((zoom - 0.05).abs() < 0.0001);
    }

    #[test]
    fn fit_zoom_scales_up_when_view_is_larger() {
        let image = RgbaImage::new(20, 10);
        let view = ImageView::new(&image);
        let zoom = view.fit_zoom(make_view(100, 25));
        assert!((zoom - 5.0).abs() < 0.0001);
    }

    #[test]
    fn zoom_out_clamps_to_fit_zoom_when_needed() {
        let image = RgbaImage::new(2000, 1000);
        let mut view = ImageView::new(&image);
        let view_size = make_view(100, 25);
        let _ = view.zoom_by(view_size, Point::default(), 0.01);
        let fit_zoom = view.fit_zoom(view_size);
        assert!((view.effective_zoom(view_size) - fit_zoom).abs() < 0.0001);
    }

    #[test]
    fn regression_a_pan_after_a_new_image_keeps_the_fitted_zoom() -> Result<()> {
        let canopy = app(
            ImageView::new(&RgbaImage::new(40, 40)),
            Color::Black,
            vec![],
        )?;
        let mut harness = Harness::from_canopy(canopy, Size::new(20, 10))?;
        harness.render()?;
        harness.with_unique::<ImageView, _>(|view, ctx| {
            let size = ctx.view().content_size();
            assert!((view.effective_zoom(size) - 0.5).abs() < 0.0001);
            // No render runs between the new image and the pan.
            view.set_image(&RgbaImage::new(80, 80));
            view.pan(ctx, ScrollDirection::Down)?;
            let zoom = view.effective_zoom(size);
            assert!(
                (zoom - 0.25).abs() < 0.0001,
                "the pan holds the new image's fitted zoom, not {zoom}"
            );
            Ok(())
        })?;
        Ok(())
    }

    /// A harness of a 40 by 40 image in a view of 20 by 10 cells, which it
    /// fills at a zoom of one half.
    fn square() -> Result<Harness> {
        let image = ImageView::new(&RgbaImage::new(40, 40));
        let mut harness =
            Harness::from_canopy(app(image, Color::Black, vec![])?, Size::new(20, 10))?;
        harness.render()?;
        Ok(harness)
    }

    /// The scroll of the image view in `harness`.
    fn scroll(harness: &mut Harness) -> Result<Point> {
        harness.with_unique::<ImageView, _>(|_, ctx| Ok(ctx.view().scroll))
    }

    #[test]
    fn a_zoom_in_keeps_the_center_of_the_view() -> Result<()> {
        let mut harness = square()?;
        harness.with_unique::<ImageView, _>(|view, ctx| view.zoom(ctx, ZoomDirection::In))?;
        harness.render()?;
        // The image is now 25 by 12.5 cells, so its center is 2.5 columns
        // and 1.25 rows past the center of the view.
        assert_eq!(scroll(&mut harness)?, Point { x: 3, y: 1 });
        harness.with_unique::<ImageView, _>(|view, ctx| view.zoom(ctx, ZoomDirection::Out))?;
        harness.render()?;
        assert_eq!(scroll(&mut harness)?, Point::ZERO, "the image fits again");
        Ok(())
    }

    #[test]
    fn steps_before_a_frame_land_where_steps_with_frames_do() -> Result<()> {
        type Step = fn(&mut ImageView, &mut dyn Context) -> Result<()>;
        let zoom_in: Step = |view, ctx| view.zoom(ctx, ZoomDirection::In);
        let right: Step = |view, ctx| view.pan(ctx, ScrollDirection::Right);
        let down: Step = |view, ctx| view.pan(ctx, ScrollDirection::Down);
        let fit: Step = |view, ctx| view.fit(ctx);
        for (steps, end) in [
            (
                vec![zoom_in, zoom_in, right, down, down],
                Point { x: 7, y: 5 },
            ),
            (vec![zoom_in, zoom_in, fit, zoom_in], Point { x: 3, y: 1 }),
        ] {
            for frames in [true, false] {
                let mut harness = square()?;
                for step in &steps {
                    harness.with_unique::<ImageView, _>(step)?;
                    if frames {
                        harness.render()?;
                    }
                }
                harness.render()?;
                assert_eq!(scroll(&mut harness)?, end, "frames between: {frames}");
            }
        }
        Ok(())
    }

    #[test]
    fn a_hidden_view_keeps_its_fit() -> Result<()> {
        let mut harness = square()?;
        harness
            .with_unique::<ImageView, _>(|_, ctx| ctx.set_hidden(ctx.node_id(), true).map(drop))?;
        harness.render()?;
        harness.with_unique::<ImageView, _>(|view, ctx| {
            view.zoom(ctx, ZoomDirection::In)?;
            view.pan(ctx, ScrollDirection::Down)?;
            assert_eq!(view.zoom, Zoom::Fit, "no view to zoom around or to pan");
            Ok(())
        })
    }

    #[test]
    fn an_image_decodes_from_bytes_with_its_alpha() -> Result<()> {
        let source = RgbaImage::from_fn(2, 1, |x, _| Rgba([10, 20, 30, [0, 255][x as usize]]));
        let mut png = Vec::new();
        DynamicImage::ImageRgba8(source.clone())
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let view = ImageView::from_bytes(&png)?;
        assert_eq!(view.image_size(), Size::new(2, 1));
        assert_eq!(view.image.get_pixel(0, 0)[3], 0);
        assert_eq!(view.image.get_pixel(1, 0), source.get_pixel(1, 0));
        assert!(ImageView::from_bytes(b"not an image").is_err());
        Ok(())
    }

    #[test]
    fn the_view_around_the_image_shows_the_ground() -> Result<()> {
        // A 4×4 image fits 4 columns by 2 rows, centered in 8 by 2.
        let image = RgbaImage::from_pixel(4, 4, Rgba([255, 0, 0, 255]));
        let ground = Color::Rgb { r: 0, g: 0, b: 200 };
        let mut harness = Harness::from_canopy(
            app(ImageView::new(&image), ground, vec![])?,
            Size::new(8, 2),
        )?;
        harness.render()?;
        let cell = |x| harness.buf().get(Point { x, y: 0 }).expect("cell").style;
        assert_eq!((cell(0).fg, cell(0).bg), (ground, ground));
        assert_eq!(cell(3).bg, Color::Rgb { r: 255, g: 0, b: 0 });
        Ok(())
    }

    #[test]
    fn a_mosaic_shows_the_whole_image_in_cells_of_any_shape() -> Result<()> {
        let image = RgbaImage::from_pixel(40, 40, Rgba([255, 0, 0, 255]));
        let red = Color::Rgb { r: 255, g: 0, b: 0 };
        // A square image in 40 by 20 cells of these pixel sizes, and the rows
        // that it fills.
        for (cell, rows) in [((10, 20), 0..20), ((10, 25), 2..18), ((10, 16), 0..20)] {
            let mut canopy = app(ImageView::new(&image), Color::Black, vec![])?;
            canopy.set_graphics(GraphicsCapabilities {
                kitty_placeholders: false,
                cell_pixels: Some(cell),
            });
            let mut harness = Harness::from_canopy(canopy, Size::new(40, 20))?;
            harness.render()?;
            let drawn: Vec<u32> = (0..20)
                .filter(|&y| {
                    let cell = harness.buf().get(Point { x: 20, y }).expect("cell");
                    cell.style.bg == red
                })
                .collect();
            assert_eq!(drawn, rows.collect::<Vec<_>>(), "cells of {cell:?}");
        }
        Ok(())
    }

    #[test]
    fn a_zoomed_mosaic_ends_where_its_canvas_does() -> Result<()> {
        let image = RgbaImage::from_fn(40, 40, |_, y| {
            if y < 36 {
                Rgba([255, 0, 0, 255])
            } else {
                Rgba([0, 255, 0, 255])
            }
        });
        let mut canopy = app(ImageView::new(&image), Color::Black, vec![])?;
        canopy.set_graphics(GraphicsCapabilities {
            kitty_placeholders: false,
            cell_pixels: Some((10, 25)),
        });
        let mut harness = Harness::from_canopy(canopy, Size::new(20, 8))?;
        harness.render()?;
        harness.with_unique::<ImageView, _>(|view, ctx| {
            for _ in 0..4 {
                view.zoom(ctx, ZoomDirection::In)?;
            }
            for _ in 0..12 {
                view.pan(ctx, ScrollDirection::Down)?;
            }
            Ok(())
        })?;
        harness.render()?;
        assert_eq!(scroll(&mut harness)?.y, 12, "the last row of the canvas");
        // The image ends inside the last row, so the row above it is whole.
        let cell = harness.buf().get(Point { x: 10, y: 6 }).expect("cell");
        assert_eq!(cell.style.bg, Color::Rgb { r: 0, g: 255, b: 0 });
        Ok(())
    }

    #[test]
    fn transparent_pixels_show_the_ground_of_the_view() -> Result<()> {
        // A clear pixel, a half-covered one, and an opaque one.
        let image =
            RgbaImage::from_fn(3, 2, |x, _| Rgba([200, 100, 40, [0, 128, 255][x as usize]]));
        let ground = Color::Rgb { r: 0, g: 0, b: 200 };
        let mut harness = Harness::from_canopy(
            app(ImageView::new(&image), ground, vec![])?,
            Size::new(3, 1),
        )?;
        harness.render()?;
        let cell = |x| harness.buf().get(Point { x, y: 0 }).expect("cell").style;
        assert_eq!((cell(0).fg, cell(0).bg), (ground, ground));
        assert_eq!(cell(1).bg, over([200, 100, 40, 128], [0, 0, 200]));
        assert_eq!(
            cell(2).bg,
            Color::Rgb {
                r: 200,
                g: 100,
                b: 40
            }
        );
        Ok(())
    }

    /// A diagonal edge: dark below the line from the top-left corner to the
    /// bottom-right one.
    fn diagonal() -> RgbaImage {
        RgbaImage::from_fn(64, 64, |x, y| {
            if y > x {
                Rgba([20, 20, 20, 255])
            } else {
                Rgba([230, 230, 230, 255])
            }
        })
    }

    /// The characters a view of `diagonal` draws in a tier.
    fn drawn(tier: Option<Tier>, glyphs: Glyphs) -> Result<Vec<char>> {
        let mut view = ImageView::new(&diagonal());
        view.set_tier(tier);
        let mut canopy = app(view, Color::Black, vec![])?;
        canopy.set_glyphs(glyphs);
        let mut harness = Harness::from_canopy(canopy, Size::new(16, 8))?;
        harness.render()?;
        let buf = harness.buf();
        Ok((0..8)
            .flat_map(|y| (0..16).map(move |x| Point { x, y }))
            .filter_map(|point| buf.get(point).map(|cell| cell.ch))
            .collect())
    }

    #[test]
    fn each_tier_draws_with_its_own_symbols() -> Result<()> {
        let halves = drawn(Some(Tier::Halves), Glyphs::Blocks)?;
        assert!(
            halves.iter().all(|ch| matches!(ch, ' ' | '▀')),
            "{halves:?}"
        );
        let blocks = drawn(None, Glyphs::Blocks)?;
        assert!(
            blocks
                .iter()
                .all(|ch| ('\u{2580}'..='\u{259F}').contains(ch) || *ch == ' '),
            "{blocks:?}"
        );
        let full = drawn(None, Glyphs::Full)?;
        assert!(
            full.iter().any(|ch| u32::from(*ch) >= 0x1CD00),
            "a diagonal edge takes the mosaics of the full tier: {full:?}"
        );
        Ok(())
    }

    /// The number of matches the view in a harness has run.
    fn matches(harness: &mut Harness) -> usize {
        harness
            .with_unique::<ImageView, _>(|view, _| Ok(view.matches))
            .expect("image view")
    }

    #[test]
    fn a_render_with_nothing_changed_matches_nothing() -> Result<()> {
        let canopy = app(ImageView::new(&diagonal()), Color::Black, vec![])?;
        let mut harness = Harness::from_canopy(canopy, Size::new(16, 8))?;
        harness.render()?;
        assert_eq!(matches(&mut harness), 1);
        harness.render()?;
        assert_eq!(matches(&mut harness), 1);
        // A dim acts after the cache, so it matches nothing either.
        harness.canopy.with_root_context(|ctx| {
            ctx.set_effect(ctx.node_id(), "test.dim", Some(effects::brightness(0.5)))
        })?;
        harness.render()?;
        assert_eq!(matches(&mut harness), 1);
        // A new ground lays the image over it, so the view matches again.
        harness
            .canopy
            .style_mut()
            .rules()
            .bg("background", Color::Rgb { r: 0, g: 90, b: 0 })
            .apply();
        harness.render()?;
        assert_eq!(matches(&mut harness), 2);
        Ok(())
    }

    #[test]
    fn kitty_graphics_mode_renders_placeholders_zooms_without_reupload_and_preserves_id_under_effects()
    -> Result<()> {
        use canopy::render::PLACEHOLDER_CHAR;

        let img = RgbaImage::from_pixel(64, 64, Rgba([220, 40, 80, 255]));
        let mut canopy = app(
            ImageView::new(&img),
            Color::Black,
            vec![("dim", effects::brightness(0.5))],
        )?;
        canopy.set_graphics(GraphicsCapabilities {
            kitty_placeholders: true,
            cell_pixels: Some((8, 16)),
        });
        let mut harness = Harness::from_canopy(canopy, Size::new(16, 8))?;
        harness.render()?;

        // In Kitty mode, no block mosaic matching runs, one GraphicPlacement
        // is registered, and placeholder cells carry the exact un-dimmed ID.
        assert_eq!(matches(&mut harness), 0);
        let placements = harness.buf().graphics().to_vec();
        assert_eq!(placements.len(), 1);
        let initial = &placements[0];
        assert_eq!((initial.width, initial.height), (64, 64));
        assert_eq!((initial.cols, initial.rows), (16, 8));
        assert_eq!(
            (
                initial.src_x,
                initial.src_y,
                initial.src_width,
                initial.src_height
            ),
            (0, 0, 64, 64)
        );
        let cell = harness.buf().get(Point::ZERO).expect("top-left cell");
        assert_eq!(cell.ch, PLACEHOLDER_CHAR);
        assert_eq!(
            cell.style.fg,
            initial.id.rgb(),
            "style effects must never alter placeholder foreground image ID"
        );

        // Zoom in and pan: GraphicId and revision stay identical (zero pixel
        // re-upload), while the source crop narrows and shifts.
        harness.with_unique::<ImageView, _>(|view, ctx| {
            view.zoom(ctx, ZoomDirection::In)?;
            view.zoom(ctx, ZoomDirection::In)?;
            view.zoom(ctx, ZoomDirection::In)?;
            view.pan(ctx, ScrollDirection::Right)
        })?;
        harness.render()?;
        let zoomed = harness.buf().graphics()[0].clone();
        assert_eq!(zoomed.id, initial.id);
        assert_eq!(zoomed.revision, initial.revision);
        assert!(
            zoomed.src_width < 64 && zoomed.src_height < 64,
            "zoomed crop should narrow: {zoomed:?}"
        );

        // Replacing the image keeps the same GraphicId and bumps revision.
        let replacement = RgbaImage::from_pixel(32, 32, Rgba([10, 200, 20, 255]));
        harness.with_unique::<ImageView, _>(|view, _| {
            view.set_image(&replacement);
            Ok(())
        })?;
        harness.render()?;
        let replaced = harness.buf().graphics()[0].clone();
        assert_eq!(replaced.id, initial.id);
        assert!(replaced.revision > initial.revision);
        assert_eq!((replaced.width, replaced.height), (32, 32));

        // Explicit mosaic tier overrides native Kitty rendering so users can
        // compare renderers.
        harness.with_unique::<ImageView, _>(|view, _| {
            view.set_tier(Some(Tier::Halves));
            Ok(())
        })?;
        harness.render()?;
        assert!(harness.buf().graphics().is_empty());
        assert_eq!(matches(&mut harness), 1);

        // Empty sentinel image registers zero placements in Kitty mode.
        harness.with_unique::<ImageView, _>(|view, _| {
            view.set_tier(None);
            view.clear();
            Ok(())
        })?;
        harness.render()?;
        assert!(harness.buf().graphics().is_empty());
        Ok(())
    }

    #[test]
    fn kitty_panning_keeps_crop_dimensions_and_grid_constant_across_all_steps() -> Result<()> {
        // Test both landscape (overflowing X while fitting Y, and overflowing
        // both axes at high zoom where 1 col < 1 src px) and portrait images
        // with a realistic non-2.0 Retina cell aspect ratio (18x38).
        for (img_w, img_h, zooms) in [
            (1024u32, 682u32, &[1usize, 5, 13][..]),
            (400u32, 600u32, &[2usize, 8][..]),
        ] {
            for &zoom_steps in zooms {
                let img = RgbaImage::from_pixel(img_w, img_h, Rgba([120, 180, 220, 255]));
                let mut canopy = app(ImageView::new(&img), Color::Black, vec![])?;
                canopy.set_graphics(GraphicsCapabilities {
                    kitty_placeholders: true,
                    cell_pixels: Some((18, 38)),
                });
                let mut harness = Harness::from_canopy(canopy, Size::new(40, 20))?;
                harness.render()?;

                harness.with_unique::<ImageView, _>(|view, ctx| {
                    for _ in 0..zoom_steps {
                        view.zoom(ctx, ZoomDirection::In)?;
                    }
                    Ok(())
                })?;
                harness.render()?;

                let baseline = harness.buf().graphics()[0].clone();
                let mut prev_x = baseline.src_x;
                for step in 0..30 {
                    harness.with_unique::<ImageView, _>(|view, ctx| {
                        view.pan(ctx, ScrollDirection::Right)
                    })?;
                    harness.render()?;
                    let current = &harness.buf().graphics()[0];
                    assert_eq!(
                        (
                            current.id,
                            current.revision,
                            current.cols,
                            current.rows,
                            current.src_width,
                            current.src_height,
                            current.src_y,
                        ),
                        (
                            baseline.id,
                            baseline.revision,
                            baseline.cols,
                            baseline.rows,
                            baseline.src_width,
                            baseline.src_height,
                            baseline.src_y,
                        ),
                        "horizontal pan step {step} wobbled crop/grid for {img_w}x{img_h} @ {zoom_steps}x"
                    );
                    assert!(
                        current.src_x >= prev_x,
                        "src_x must be monotonic right: prev={prev_x}, cur={}",
                        current.src_x
                    );
                    assert!(current.src_x + current.src_width <= current.width);
                    prev_x = current.src_x;
                }

                // Pan vertically and confirm crop dimensions stay invariant.
                let v_baseline = harness.buf().graphics()[0].clone();
                let mut prev_y = v_baseline.src_y;
                for step in 0..15 {
                    harness.with_unique::<ImageView, _>(|view, ctx| {
                        view.pan(ctx, ScrollDirection::Down)
                    })?;
                    harness.render()?;
                    let current = &harness.buf().graphics()[0];
                    assert_eq!(
                        (
                            current.id,
                            current.revision,
                            current.cols,
                            current.rows,
                            current.src_width,
                            current.src_height,
                            current.src_x,
                        ),
                        (
                            v_baseline.id,
                            v_baseline.revision,
                            v_baseline.cols,
                            v_baseline.rows,
                            v_baseline.src_width,
                            v_baseline.src_height,
                            v_baseline.src_x,
                        ),
                        "vertical pan step {step} wobbled crop/grid for {img_w}x{img_h} @ {zoom_steps}x"
                    );
                    assert!(
                        current.src_y >= prev_y,
                        "src_y must be monotonic down: prev={prev_y}, cur={}",
                        current.src_y
                    );
                    assert!(current.src_y + current.src_height <= current.height);
                    prev_y = current.src_y;
                }
            }
        }
        Ok(())
    }

    #[test]
    fn kitty_mouse_wheel_pans_horizontally_and_vertically_without_wobble() -> Result<()> {
        use canopy::{
            geom::PointI32,
            input::{
                key::Mods,
                mouse::{Action, Button, MouseEvent},
            },
        };

        let img = RgbaImage::from_pixel(1024, 682, Rgba([90, 140, 210, 255]));
        let mut canopy = app(ImageView::new(&img), Color::Black, vec![])?;
        canopy.set_graphics(GraphicsCapabilities {
            kitty_placeholders: true,
            cell_pixels: Some((18, 38)),
        });
        let mut harness = Harness::from_canopy(canopy, Size::new(40, 20))?;
        harness.render()?;

        harness.with_unique::<ImageView, _>(|view, ctx| {
            for _ in 0..4 {
                view.zoom(ctx, ZoomDirection::In)?;
            }
            Ok(())
        })?;
        harness.render()?;

        let wheel = |action: Action| MouseEvent {
            offset: None,
            action,
            button: Button::None,
            modifiers: Mods::default(),
            location: PointI32 { x: 10, y: 5 },
        };

        let baseline = harness.buf().graphics()[0].clone();
        assert!(baseline.src_width < baseline.width);
        assert!(baseline.src_height < baseline.height);

        // Horizontal wheel right advances src_x without changing crop size or
        // re-uploading pixels; horizontal wheel left returns to baseline.
        harness.mouse(wheel(Action::ScrollRight))?;
        harness.render()?;
        let right = harness.buf().graphics()[0].clone();
        assert_eq!(
            (
                right.id,
                right.revision,
                right.cols,
                right.rows,
                right.src_width,
                right.src_height,
                right.src_y,
            ),
            (
                baseline.id,
                baseline.revision,
                baseline.cols,
                baseline.rows,
                baseline.src_width,
                baseline.src_height,
                baseline.src_y,
            )
        );
        assert!(
            right.src_x > baseline.src_x,
            "ScrollRight must advance src_x: before={}, after={}",
            baseline.src_x,
            right.src_x
        );

        harness.mouse(wheel(Action::ScrollLeft))?;
        harness.render()?;
        let back = harness.buf().graphics()[0].clone();
        assert_eq!(back.src_x, baseline.src_x);

        // Vertical wheel down/up shift src_y with constant crop dimensions.
        harness.mouse(wheel(Action::ScrollDown))?;
        harness.render()?;
        let down = harness.buf().graphics()[0].clone();
        assert_eq!(
            (
                down.id,
                down.revision,
                down.cols,
                down.rows,
                down.src_width,
                down.src_height,
                down.src_x,
            ),
            (
                baseline.id,
                baseline.revision,
                baseline.cols,
                baseline.rows,
                baseline.src_width,
                baseline.src_height,
                baseline.src_x,
            )
        );
        assert!(
            down.src_y > baseline.src_y,
            "ScrollDown must advance src_y: before={}, after={}",
            baseline.src_y,
            down.src_y
        );

        harness.mouse(wheel(Action::ScrollUp))?;
        harness.render()?;
        assert_eq!(harness.buf().graphics()[0].src_y, baseline.src_y);
        Ok(())
    }
}
