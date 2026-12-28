//! A [`Screenshot`] draws a [`ScreenCapture`] in a monospace font, one cell
//! to each grid square. Box drawing, block elements, braille, and triangles
//! are drawn from geometry, as terminals draw them, so that lines join across
//! cells and shapes fill their cells exactly.

/// Sparse rules drawn above text and images.
mod borders;
/// Replay a frame using the measured terminal profile.
mod capture;
/// Box drawing, block elements, braille, and triangles, drawn from geometry.
mod glyphs;

use std::{
    collections::{BTreeSet, HashMap},
    io::Cursor,
    mem,
    result::Result as StdResult,
};

use canopy::{
    error::{Error, Result},
    render::{CaptureGraphic, PLACEHOLDER_CHAR, ScreenCapture, diacritic_to_index},
    text,
};
pub use capture::RenderCapture;
use fontdue::{Font, FontSettings, Metrics};
use image::{ImageFormat, RgbImage};

/// The faces of the font of screenshots, JetBrains Mono, under the SIL Open
/// Font License: regular, bold, italic, and bold italic.
const FACES: [&[u8]; 4] = [
    include_bytes!("../../assets/fonts/JetBrainsMonoNL-Regular.ttf"),
    include_bytes!("../../assets/fonts/JetBrainsMonoNL-Bold.ttf"),
    include_bytes!("../../assets/fonts/JetBrainsMonoNL-Italic.ttf"),
    include_bytes!("../../assets/fonts/JetBrainsMonoNL-BoldItalic.ttf"),
];

/// How far dim text fades toward its background.
const DIM: f32 = 0.5;

/// The most pixels of one image, which bounds the memory of a capture of
/// any size: 64 MP takes 192 MB of RGB.
const MAX_PIXELS: u64 = 64 * 1024 * 1024;

/// How a screenshot draws a frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenshotOptions {
    /// Font size in pixels, before the scale.
    pub font_size: f32,
    /// Image pixels for each pixel of the font size. A scale of 2 suits a
    /// high density display.
    pub scale: f32,
}

impl Default for ScreenshotOptions {
    fn default() -> Self {
        Self {
            font_size: 14.0,
            scale: 2.0,
        }
    }
}

/// One drawn frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Png {
    /// The PNG file.
    pub data: Vec<u8>,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Characters that the font lacks, which show as boxes.
    pub missing: Vec<char>,
}

/// Draws frames as PNG images, in JetBrains Mono.
///
/// Bold and italic text take the faces of their own. A character that the
/// font lacks shows as a box.
pub struct Screenshot {
    /// Terminal palette, or the existing screenshot defaults.
    receiver: capture::Receiver,
    /// The faces of the font, in the order of [`FACES`].
    faces: Vec<Font>,
    /// Font size in image pixels.
    px: f32,
    /// Cell width in pixels.
    cell_w: u32,
    /// Cell height in pixels.
    cell_h: u32,
    /// Distance from the top of a cell to the baseline, in pixels.
    baseline: i32,
    /// Width of a light line, in pixels.
    stroke: u32,
    /// Rasterized glyphs, by character and face.
    glyphs: HashMap<(char, usize), Glyph>,
    /// Characters that the font lacks, in the frame that is drawing.
    missing: BTreeSet<char>,
}

/// One rasterized glyph.
struct Glyph {
    /// Placement metrics.
    metrics: Metrics,
    /// Coverage, row by row.
    coverage: Vec<u8>,
}

impl Screenshot {
    /// Create a screenshot renderer.
    pub fn new(options: ScreenshotOptions) -> Result<Self> {
        let faces = FACES
            .iter()
            .map(|face| Font::from_bytes(*face, FontSettings::default()))
            .collect::<StdResult<Vec<_>, _>>()
            .map_err(|error| Error::Invalid(format!("screenshot font: {error}")))?;
        let font = &faces[0];
        let px = options.font_size * options.scale;
        if !px.is_finite() || px < 4.0 {
            return Err(Error::Invalid(format!(
                "screenshot font size {px} is too small"
            )));
        }
        let lines = font
            .horizontal_line_metrics(px)
            .ok_or_else(|| Error::Invalid("screenshot font has no line metrics".into()))?;
        let height = lines.ascent - lines.descent;
        let cell_h = (height + lines.line_gap).ceil();
        let baseline = ((cell_h - height) / 2.0 + lines.ascent).round();
        let cell_w = font.metrics('M', px).advance_width.round();
        Ok(Self {
            receiver: capture::Receiver::default(),
            faces,
            px,
            cell_w: cell_w as u32,
            cell_h: cell_h as u32,
            baseline: baseline as i32,
            stroke: (px / 14.0).round().max(1.0) as u32,
            glyphs: HashMap::new(),
            missing: BTreeSet::new(),
        })
    }

    /// Fit the font to the measured cell, leaving the pitch unchanged.
    /// Gallery screenshots retain their font-derived pitch.
    fn fit(&mut self, [width, height]: [u16; 2]) -> Result<()> {
        let font = &self.faces[0];
        let metrics = font
            .horizontal_line_metrics(1.0)
            .ok_or_else(|| Error::Invalid("missing line metrics".into()))?;
        let fit_width = f32::from(width) / font.metrics('M', 1.0).advance_width;
        let fit_height = f32::from(height) / (metrics.ascent - metrics.descent + metrics.line_gap);
        self.px = fit_width.min(fit_height);
        self.cell_w = u32::from(width);
        self.cell_h = u32::from(height);
        let line_height = (metrics.ascent - metrics.descent) * self.px;
        let baseline = (f32::from(height) - line_height) / 2.0 + metrics.ascent * self.px;
        self.baseline = (baseline.round() as i32).clamp(0, i32::from(height) - 1);
        self.stroke = (self.px / 14.0).round().max(1.0) as u32;
        self.glyphs.clear();
        Ok(())
    }

    /// Return the pixel dimensions `(width, height)` of one rendered cell.
    pub fn cell_pixels(&self) -> (u16, u16) {
        (
            u16::try_from(self.cell_w).unwrap_or(u16::MAX),
            u16::try_from(self.cell_h).unwrap_or(u16::MAX),
        )
    }

    /// Draw a capture as a PNG image. A capture whose image would exceed
    /// 64 megapixels fails.
    pub fn png(&mut self, capture: &ScreenCapture) -> Result<Png> {
        let image = self.image(capture)?;
        let (width, height) = image.dimensions();
        let mut data = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut data), ImageFormat::Png)
            .map_err(|error| Error::Invalid(format!("encode screenshot: {error}")))?;
        Ok(Png {
            data,
            width,
            height,
            missing: mem::take(&mut self.missing).into_iter().collect(),
        })
    }

    /// Render once for both compressed and raw output.
    fn image(&mut self, capture: &ScreenCapture) -> Result<RgbImage> {
        let canvas = self.draw(capture)?;
        RgbImage::from_raw(canvas.width, canvas.height, canvas.pixels)
            .ok_or_else(|| Error::Internal("screenshot canvas size".into()))
    }

    /// Draw a capture on a canvas: every ground first, so that no glyph that
    /// overhangs its cell loses its edge to the next ground.
    fn draw(&mut self, capture: &ScreenCapture) -> Result<Canvas> {
        self.missing.clear();
        let width = capture.width.checked_mul(self.cell_w);
        let height = capture.height.checked_mul(self.cell_h);
        let (width, height) = width
            .zip(height)
            .filter(|(width, height)| u64::from(*width) * u64::from(*height) <= MAX_PIXELS)
            .ok_or_else(|| {
                Error::Invalid(format!(
                    "a screenshot of {}x{} cells exceeds {MAX_PIXELS} pixels",
                    capture.width, capture.height
                ))
            })?;
        let mut canvas = Canvas::new(width, height);
        let cells = self.cells(capture)?;
        for cell in &cells {
            canvas.fill(cell.rect, cell.bg);
        }
        let decoded: HashMap<u32, (&CaptureGraphic, Vec<u8>)> = capture
            .graphics
            .iter()
            .filter_map(|graphic| Some((graphic.id, (graphic, graphic.decode_rgba()?))))
            .collect();
        for cell in &cells {
            let first = cell.grapheme.chars().next().unwrap_or(' ');
            if first == PLACEHOLDER_CHAR {
                self.draw_placeholder(&mut canvas, cell, &decoded);
            } else {
                self.draw_cell(&mut canvas, cell);
            }
        }
        borders::draw(
            &mut canvas,
            capture,
            self.cell_w,
            self.cell_h,
            &self.receiver.palette,
        )?;
        Ok(canvas)
    }

    /// Return the cells of a capture, with their pixel rectangles.
    fn cells<'a>(&self, capture: &'a ScreenCapture) -> Result<Vec<CellDraw<'a>>> {
        let mut cells = Vec::new();
        for (row, runs) in capture.rows.iter().enumerate() {
            let mut column = 0u32;
            for run in runs {
                let style = capture.styles.get(run.style).ok_or_else(|| {
                    Error::Invalid(format!("capture run names missing style {}", run.style))
                })?;
                let attrs = style.attrs;
                // The run places its graphemes within its own cells, and the
                // next run starts after them, whatever the text measures.
                let start = column;
                let end = start.saturating_add(run.cells).min(capture.width);
                for grapheme in text::graphemes(&run.text) {
                    let width = text::grapheme_width(grapheme).max(1) as u32;
                    if column >= end {
                        break;
                    }
                    let index = row * capture.width as usize + column as usize;
                    let (fg, bg) = self.receiver.text(index, style.fg, style.bg);
                    let fg = if attrs.dim && !grapheme.starts_with(PLACEHOLDER_CHAR) {
                        mix(fg, bg, DIM)
                    } else {
                        fg
                    };
                    cells.push(CellDraw {
                        grapheme,
                        rect: Rect {
                            x: (column * self.cell_w) as i32,
                            y: row as i32 * self.cell_h as i32,
                            w: width.min(end - column) * self.cell_w,
                            h: self.cell_h,
                        },
                        fg,
                        bg,
                        bold: attrs.bold,
                        italic: attrs.italic,
                        underline: attrs.underline,
                        overline: attrs.overline,
                        crossedout: attrs.crossedout,
                    });
                    column += width;
                }
                column = start.saturating_add(run.cells);
            }
        }
        Ok(cells)
    }

    /// Composite one Kitty `U+10EEEE` placeholder cell from `graphics` onto
    /// `canvas`, preserving aspect ratio centered inside the virtual placement
    /// box (matching Kitty, Ghostty, and `itty`).
    fn draw_placeholder(
        &self,
        canvas: &mut Canvas,
        cell: &CellDraw<'_>,
        graphics: &HashMap<u32, (&CaptureGraphic, Vec<u8>)>,
    ) {
        let [red, green, blue] = cell.fg;
        let id = (u32::from(red) << 16) | (u32::from(green) << 8) | u32::from(blue);
        let Some((graphic, rgba)) = graphics.get(&id) else {
            return;
        };
        if graphic.cols == 0 || graphic.rows == 0 || graphic.width == 0 || graphic.height == 0 {
            return;
        }
        let mut chars = cell.grapheme.chars();
        let _sentinel = chars.next();
        let tile_row = chars.next().and_then(diacritic_to_index).unwrap_or(0);
        let tile_col = chars.next().and_then(diacritic_to_index).unwrap_or(0);
        if tile_row >= graphic.rows || tile_col >= graphic.cols {
            return;
        }

        let src_x = graphic.src_x.min(graphic.width.saturating_sub(1));
        let src_y = graphic.src_y.min(graphic.height.saturating_sub(1));
        let max_src_w = graphic.width.saturating_sub(src_x).max(1);
        let max_src_h = graphic.height.saturating_sub(src_y).max(1);
        let src_w = if graphic.src_width == 0 {
            max_src_w
        } else {
            graphic.src_width.min(max_src_w)
        };
        let src_h = if graphic.src_height == 0 {
            max_src_h
        } else {
            graphic.src_height.min(max_src_h)
        };

        let origin_x = cell.rect.x as f32 - (tile_col * self.cell_w) as f32;
        let origin_y = cell.rect.y as f32 - (tile_row * self.cell_h) as f32;
        let box_w = (graphic.cols * self.cell_w) as f32;
        let box_h = (graphic.rows * self.cell_h) as f32;
        let scale = (box_w / src_w as f32).min(box_h / src_h as f32);
        let draw_w = src_w as f32 * scale;
        let draw_h = src_h as f32 * scale;
        let draw_x = origin_x + (box_w - draw_w) * 0.5;
        let draw_y = origin_y + (box_h - draw_h) * 0.5;

        for py in cell.rect.y..cell.rect.bottom() {
            let fy = (py as f32 + 0.5 - draw_y) / draw_h;
            if !(0.0..1.0).contains(&fy) {
                continue;
            }
            let sy = src_y as f32 + fy * src_h as f32 - 0.5;
            for px in cell.rect.x..cell.rect.right() {
                let fx = (px as f32 + 0.5 - draw_x) / draw_w;
                if !(0.0..1.0).contains(&fx) {
                    continue;
                }
                let sx = src_x as f32 + fx * src_w as f32 - 0.5;
                let [r, g, b, a] =
                    sample_rgba_bilinear(rgba, graphic.width, graphic.height, sx, sy);
                canvas.blend(px, py, [r, g, b], a);
            }
        }
    }

    /// Draw the glyph and the lines of one cell over its ground.
    fn draw_cell(&mut self, canvas: &mut Canvas, cell: &CellDraw<'_>) {
        let rect = cell.rect;
        let first = cell.grapheme.chars().next().unwrap_or(' ');
        if first != ' ' && !glyphs::draw(canvas, first, rect, cell.fg, self.stroke) {
            for ch in cell.grapheme.chars().filter(|ch| !is_invisible(*ch)) {
                self.draw_char(canvas, ch, cell);
            }
        }
        let stroke = self.stroke;
        let line = |canvas: &mut Canvas, y: i32| {
            canvas.fill(
                Rect {
                    x: rect.x,
                    y,
                    w: rect.w,
                    h: stroke,
                },
                cell.fg,
            );
        };
        if cell.underline {
            line(canvas, rect.y + self.baseline + stroke as i32);
        }
        if cell.crossedout {
            line(canvas, rect.y + self.baseline - self.cell_h as i32 * 3 / 10);
        }
        if cell.overline {
            line(canvas, rect.y);
        }
    }

    /// Draw one character of the font at the origin of a cell.
    fn draw_char(&mut self, canvas: &mut Canvas, ch: char, cell: &CellDraw<'_>) {
        let styled = usize::from(cell.bold) + 2 * usize::from(cell.italic);
        // A character that a styled face lacks takes the regular face.
        let Some(face) = [styled, 0]
            .into_iter()
            .find(|face| self.faces[*face].lookup_glyph_index(ch) != 0)
        else {
            self.missing.insert(ch);
            glyphs::tofu(canvas, cell.rect, cell.fg, self.stroke);
            return;
        };
        let px = self.px;
        let font = &self.faces[face];
        let glyph = self.glyphs.entry((ch, face)).or_insert_with(|| {
            let (metrics, coverage) = font.rasterize(ch, px);
            Glyph { metrics, coverage }
        });
        let metrics = glyph.metrics;
        let left = cell.rect.x + metrics.xmin;
        let top = cell.rect.y + self.baseline - metrics.ymin - metrics.height as i32;
        for (row, coverage) in glyph.coverage.chunks(metrics.width.max(1)).enumerate() {
            for (column, alpha) in coverage.iter().enumerate() {
                canvas.blend(left + column as i32, top + row as i32, cell.fg, *alpha);
            }
        }
    }
}

/// Return whether a character draws nothing of its own, such as a variation
/// selector or a joiner.
fn is_invisible(ch: char) -> bool {
    matches!(ch, '\u{200B}'..='\u{200F}' | '\u{FE00}'..='\u{FE0F}' | '\u{2060}')
}

/// Mix `from` toward `to` by `amount`, 0.0 to 1.0.
fn mix(from: [u8; 3], to: [u8; 3], amount: f32) -> [u8; 3] {
    let channel =
        |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * amount).round() as u8;
    [
        channel(from[0], to[0]),
        channel(from[1], to[1]),
        channel(from[2], to[2]),
    ]
}

/// One cell to draw.
struct CellDraw<'a> {
    /// The grapheme.
    grapheme: &'a str,
    /// Pixel rectangle, two cells wide for a wide grapheme.
    rect: Rect,
    /// Foreground color, after dimming.
    fg: [u8; 3],
    /// Background color.
    bg: [u8; 3],
    /// Bold text.
    bold: bool,
    /// Italic text.
    italic: bool,
    /// Underlined text.
    underline: bool,
    /// Overlined text.
    overline: bool,
    /// Crossed out text.
    crossedout: bool,
}

/// A pixel rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rect {
    /// Left edge.
    x: i32,
    /// Top edge.
    y: i32,
    /// Width.
    w: u32,
    /// Height.
    h: u32,
}

impl Rect {
    /// Return the right edge, exclusive.
    fn right(self) -> i32 {
        self.x + self.w as i32
    }

    /// Return the bottom edge, exclusive.
    fn bottom(self) -> i32 {
        self.y + self.h as i32
    }

    /// Return the rectangle between two corners, empty when they cross.
    fn between(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        Self {
            x: x0,
            y: y0,
            w: (x1 - x0).max(0) as u32,
            h: (y1 - y0).max(0) as u32,
        }
    }
}

/// An RGB image under construction.
struct Canvas {
    /// Width in pixels.
    width: u32,
    /// Height in pixels.
    height: u32,
    /// Pixels, row by row, three bytes each.
    pixels: Vec<u8>,
}

impl Canvas {
    /// Create a black canvas.
    fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![0; width as usize * height as usize * 3],
        }
    }

    /// Return the byte offset of a pixel, or `None` outside the canvas.
    fn offset(&self, x: i32, y: i32) -> Option<usize> {
        let (x, y) = (u32::try_from(x).ok()?, u32::try_from(y).ok()?);
        (x < self.width && y < self.height)
            .then(|| (y as usize * self.width as usize + x as usize) * 3)
    }

    /// Fill a rectangle with a color.
    fn fill(&mut self, rect: Rect, color: [u8; 3]) {
        for y in rect.y..rect.bottom() {
            for x in rect.x..rect.right() {
                if let Some(at) = self.offset(x, y) {
                    self.pixels[at..at + 3].copy_from_slice(&color);
                }
            }
        }
    }

    /// Blend a color over one pixel with coverage `alpha`, 0 to 255.
    fn blend(&mut self, x: i32, y: i32, color: [u8; 3], alpha: u8) {
        if alpha == 0 {
            return;
        }
        let Some(at) = self.offset(x, y) else {
            return;
        };
        let alpha = u16::from(alpha);
        for (channel, target) in self.pixels[at..at + 3].iter_mut().enumerate() {
            let mixed =
                (u16::from(color[channel]) * alpha + u16::from(*target) * (255 - alpha) + 127)
                    / 255;
            *target = mixed as u8;
        }
    }

    /// Blend a color over one pixel with coverage from 0.0 to 1.0.
    fn blend_f(&mut self, x: i32, y: i32, color: [u8; 3], coverage: f32) {
        self.blend(
            x,
            y,
            color,
            (coverage.clamp(0.0, 1.0) * 255.0).round() as u8,
        );
    }
}

/// Bilinearly sample an unassociated-alpha RGBA8 buffer in premultiplied space
/// so transparent borders never halo when scaled.
fn sample_rgba_bilinear(rgba: &[u8], width: u32, height: u32, sx: f32, sy: f32) -> [u8; 4] {
    let max_x = width.saturating_sub(1) as i32;
    let max_y = height.saturating_sub(1) as i32;
    let sx = sx.clamp(0.0, max_x as f32);
    let sy = sy.clamp(0.0, max_y as f32);
    let x0 = sx.floor() as i32;
    let y0 = sy.floor() as i32;
    let x1 = (x0 + 1).clamp(0, max_x);
    let y1 = (y0 + 1).clamp(0, max_y);
    let tx = (sx - x0 as f32).clamp(0.0, 1.0);
    let ty = (sy - y0 as f32).clamp(0.0, 1.0);

    let fetch = |cx: i32, cy: i32| -> [f32; 4] {
        let idx = (cy as usize * width as usize + cx as usize) * 4;
        let alpha = f32::from(rgba[idx + 3]) / 255.0;
        [
            f32::from(rgba[idx]) * alpha,
            f32::from(rgba[idx + 1]) * alpha,
            f32::from(rgba[idx + 2]) * alpha,
            alpha,
        ]
    };

    let p00 = fetch(x0, y0);
    let p10 = fetch(x1, y0);
    let p01 = fetch(x0, y1);
    let p11 = fetch(x1, y1);
    let w00 = (1.0 - tx) * (1.0 - ty);
    let w10 = tx * (1.0 - ty);
    let w01 = (1.0 - tx) * ty;
    let w11 = tx * ty;

    let alpha = p00[3] * w00 + p10[3] * w10 + p01[3] * w01 + p11[3] * w11;
    if alpha <= 1e-4 {
        return [0, 0, 0, 0];
    }
    let red =
        ((p00[0] * w00 + p10[0] * w10 + p01[0] * w01 + p11[0] * w11) / alpha).clamp(0.0, 255.0);
    let green =
        ((p00[1] * w00 + p10[1] * w10 + p01[1] * w01 + p11[1] * w11) / alpha).clamp(0.0, 255.0);
    let blue =
        ((p00[2] * w00 + p10[2] * w10 + p01[2] * w01 + p11[2] * w11) / alpha).clamp(0.0, 255.0);
    [
        red.round() as u8,
        green.round() as u8,
        blue.round() as u8,
        (alpha * 255.0).clamp(0.0, 255.0).round() as u8,
    ]
}

#[cfg(test)]
mod tests {
    use canopy::{
        geom::{Line, Size},
        render::{BorderRun, CapturedJunction, TermBuf},
        style::{AttrSet, Color, ResolvedStyle},
    };
    use itty_protocol::{Color as Ink, Outside, Style};

    use super::*;

    /// PSNR in dB between two pixel lists.
    fn psnr(a: &[[u8; 3]], b: &[[u8; 3]]) -> f64 {
        let error: f64 = a
            .iter()
            .zip(b)
            .map(|(p, q)| {
                (0..3)
                    .map(|ch| (f64::from(p[ch]) - f64::from(q[ch])).powi(2))
                    .sum::<f64>()
            })
            .sum();
        let mse = error / (a.len() * 3) as f64;
        10.0 * (255.0f64 * 255.0 / mse.max(1e-9)).log10()
    }

    /// Resample opaque RGB pixels to `cols × 8` by `rows × 8` matrix pixels.
    fn to_matrix(
        rgb: &[u8],
        width: usize,
        height: usize,
        cols: usize,
        rows: usize,
    ) -> Vec<[u8; 3]> {
        use canopy_mosaic::raster::{Image, LinearRaster, Placement, composite, resample};
        let rgba: Vec<u8> = rgb
            .chunks(3)
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect();
        let image = Image::new(&rgba, width, height).expect("image");
        let placement = Placement {
            origin: [0.0, 0.0],
            step: [
                width as f32 / (cols * 8) as f32,
                height as f32 / (rows * 8) as f32,
            ],
        };
        let mut linear = LinearRaster::new();
        resample(&image, placement, cols * 8, rows * 8, &mut linear);
        let mut out = Vec::new();
        composite(&linear, &vec![[0, 0, 0]; cols * rows], &mut out);
        out
    }

    #[test]
    fn the_real_display_agrees_with_the_model_and_keeps_the_gain() -> Result<()> {
        use std::path::Path;

        use canopy::geom::Rect as Area;
        use canopy_mosaic::{RasterView, SymbolSet, Tier, geometry::Shape, rgb_into};
        let (cols, rows) = (48usize, 16usize);
        let photo =
            image::open(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.assets/shyness.jpg"))
                .expect("photo")
                .into_rgb8();
        let source = to_matrix(
            photo.as_raw(),
            photo.width() as usize,
            photo.height() as usize,
            cols,
            rows,
        );
        let mut shot = Screenshot::new(ScreenshotOptions::default())?;
        let mut scores = Vec::new();
        for tier in [Tier::Halves, Tier::Blocks, Tier::Full] {
            let view = RasterView::new(&source, cols * 8, rows * 8, cols * 8).expect("raster");
            let mut cells = Vec::new();
            rgb_into(&view, SymbolSet::tier(tier), &mut cells);
            // The ideal display: each matrix pixel shows the pen of its part.
            let mut ideal = vec![[0u8; 3]; source.len()];
            let style = ResolvedStyle::new(Color::Black, Color::Black, AttrSet::default());
            let mut buf = TermBuf::new(Size::new(cols as u32, rows as u32), ' ', style)?;
            for (index, cell) in cells.iter().enumerate() {
                let (x, y) = (index % cols, index / cols);
                let mask = Shape::of(cell.ch).expect("shape").mask();
                for i in 0..64 {
                    let pen = if mask.get(i % 8, i / 8) {
                        cell.fg
                    } else {
                        cell.bg
                    };
                    ideal[(y * 8 + i / 8) * cols * 8 + x * 8 + i % 8] = pen;
                }
                let color = |[r, g, b]: [u8; 3]| Color::Rgb { r, g, b };
                let style = ResolvedStyle::new(color(cell.fg), color(cell.bg), AttrSet::default());
                buf.fill(&style, Area::new(x as u32, y as u32, 1, 1), cell.ch)?;
            }
            let canvas = shot.draw(&buf.capture())?;
            assert!(shot.missing.is_empty(), "every mosaic draws from geometry");
            let shown = to_matrix(
                &canvas.pixels,
                canvas.width as usize,
                canvas.height as usize,
                cols,
                rows,
            );
            let agreement = psnr(&shown, &ideal);
            let quality = psnr(&shown, &source);
            assert!(
                agreement > 30.0,
                "{tier:?}: the real display departs from the model: {agreement:.2} dB"
            );
            scores.push(quality);
        }
        assert!(
            scores[1] > scores[0] && scores[2] > scores[1] && scores[2] > scores[0] + 1.0,
            "the real display keeps the gain of each tier: {scores:?}"
        );
        Ok(())
    }

    /// Returns the pixel at `(x, y)` of a canvas.
    fn pixel(canvas: &Canvas, x: i32, y: i32) -> [u8; 3] {
        let at = canvas.offset(x, y).expect("inside");
        [
            canvas.pixels[at],
            canvas.pixels[at + 1],
            canvas.pixels[at + 2],
        ]
    }

    /// A single rule cell with a transparent backdrop.
    pub(super) fn rule(arms: u16) -> BorderRun {
        BorderRun {
            x: 0,
            y: 0,
            vertical: false,
            len: 1,
            junction: CapturedJunction {
                span: None,
                stem_width: None,
                arms,
                width: 30,
                color: Ink::Rgb(128, 160, 192),
                style: Style::Solid,
                radius: 0,
                gap: None,
                left: None,
                right: None,
                top: None,
                bottom: None,
                x: 128,
                y: 197,
                nw: None,
                ne: None,
                se: None,
                sw: None,
            },
        }
    }

    #[test]
    fn a_line_meets_a_junction_without_an_exterior_stem() -> Result<()> {
        let style = ResolvedStyle::new(Color::White, Color::Black, AttrSet::default());
        let mut capture = TermBuf::new(Size::new(2, 1), ' ', style)?.capture();
        let exterior = Some(Outside::Rgb(16, 24, 32));
        let mut edge = rule(768);
        edge.junction.nw = exterior;
        edge.junction.ne = exterior;
        edge.junction.color = Ink::Rgb(60, 60, 60);
        let mut divider = rule(2816);
        divider.x = 1;
        divider.junction.nw = exterior;
        divider.junction.ne = exterior;
        divider.junction.left = Some(edge.junction.color);
        divider.junction.se = Some(Outside::Rgb(32, 42, 52));
        divider.junction.sw = Some(Outside::Rgb(24, 36, 48));
        capture.borders = vec![edge, divider];
        let mut shot = Screenshot::new(ScreenshotOptions::default())?;
        [shot.cell_w, shot.cell_h] = [17, 37];
        let canvas = shot.draw(&capture)?;
        for x in 0..34 {
            for y in 0..37 {
                let expected = if y < 27 {
                    [16, 24, 32]
                } else if y < 29 && x < 24 {
                    [60, 60, 60]
                } else if y < 29 || (24..26).contains(&x) {
                    [128, 160, 192]
                } else if x < 17 {
                    [0, 0, 0]
                } else if x < 24 {
                    [24, 36, 48]
                } else {
                    [32, 42, 52]
                };
                assert_eq!(pixel(&canvas, x, y), expected, "{x},{y}");
            }
        }
        Ok(())
    }

    #[test]
    fn the_png_matches_the_junction_style_reference_cases() -> Result<()> {
        let style = ResolvedStyle::new(Color::White, Color::Black, AttrSet::default());
        let mut capture = TermBuf::new(Size::new(1, 1), ' ', style)?.capture();
        let mut shot = Screenshot::new(ScreenshotOptions::default())?;
        [shot.cell_w, shot.cell_h] = [17, 37];
        // Addendum E, section 4. The channel and holes show either the
        // upper panel or the lower gap depending on the row.
        let mut line = rule(768);
        line.junction.y = 59;
        line.junction.width = 24;
        line.junction.color = Ink::Rgb(128, 128, 128);
        line.junction.nw = Some(Outside::Rgb(27, 27, 27));
        line.junction.ne = line.junction.nw;
        line.junction.gap = Some(Outside::Rgb(5, 5, 5));
        for pattern in [Style::Solid, Style::Dashed, Style::Dotted, Style::Double] {
            line.junction.style = pattern;
            capture.borders = vec![line];
            let png = shot.png(&capture)?;
            let actual = image::load_from_memory(&png.data).expect("PNG").into_rgb8();
            assert_eq!([png.width, png.height], [17, 37]);
            for x in 0..17 {
                let on = match pattern {
                    Style::Solid | Style::Double => true,
                    Style::Dashed => matches!(x, 2..=5 | 10..=14),
                    Style::Dotted => matches!(x, 3..=4 | 11..=12),
                };
                let double = pattern == Style::Double;
                for y in 0..37 {
                    let expected = match y {
                        8 if on => 128,
                        0..=8 => 27,
                        9 if on && !double => 128,
                        10 if double => 128,
                        9..=11 => 5,
                        12..=13 if double => 5,
                        _ => 0,
                    };
                    assert_eq!(
                        actual.get_pixel(x, y).0,
                        [expected; 3],
                        "{pattern:?} {x},{y}"
                    );
                }
            }
        }
        let mut bend = rule(2560);
        bend.junction.width = 24;
        bend.junction.y = 128;
        bend.junction.style = Style::Double;
        bend.junction.se = Some(Outside::Rgb(27, 27, 27));
        capture.borders = vec![bend];
        let canvas = shot.draw(&capture)?;
        for (x, y) in [(7, 17), (8, 17), (9, 17), (7, 18), (7, 19), (9, 19)] {
            assert_eq!(pixel(&canvas, x, y), [128, 160, 192]);
        }
        assert_eq!(pixel(&canvas, 8, 18), [27; 3]);
        Ok(())
    }

    #[test]
    fn borders_cross_text_and_turn_at_a_joint() -> Result<()> {
        let style = ResolvedStyle::new(Color::White, Color::Black, AttrSet::default());
        let mut buffer = TermBuf::new(Size::new(3, 2), ' ', style)?;
        buffer.text(&style, Line::new(1, 0, 1), "█")?;
        let mut capture = buffer.capture();
        let mut shot = Screenshot::new(ScreenshotOptions::default())?;
        [shot.cell_w, shot.cell_h] = [17, 37];
        let mut turn = rule(2560);
        turn.junction.x = 0;
        turn.junction.y = 0;
        let mut top = rule(768);
        top.x = 1;
        top.len = 2;
        top.junction.y = 0;
        let mut left = rule(3072);
        left.y = 1;
        left.junction.x = 0;
        capture.borders = vec![turn, top, left];
        let canvas = shot.draw(&capture)?;
        for x in 0..51 {
            assert_eq!(pixel(&canvas, x, 0), [128, 160, 192]);
        }
        for y in 0..74 {
            assert_eq!(pixel(&canvas, 0, y), [128, 160, 192]);
        }
        assert_eq!(pixel(&canvas, 17, 2), [255; 3]);
        Ok(())
    }

    #[test]
    fn capture_border_expansion_is_bounded_by_the_grid() -> Result<()> {
        let style = ResolvedStyle::new(Color::White, Color::Black, AttrSet::default());
        let mut capture = TermBuf::new(Size::new(1, 1), ' ', style)?.capture();
        let run = rule(2816);
        let mut rounded = run;
        rounded.junction.radius = 8;
        let mut patterned = run;
        patterned.junction.style = Style::Double;
        let mut disconnected = run;
        disconnected.junction.nw = Some(Outside::Default);
        let mut thick = run;
        thick.junction.width = 129;
        let mut shot = Screenshot::new(ScreenshotOptions::default())?;
        for invalid in [
            vec![BorderRun {
                len: u32::MAX,
                ..run
            }],
            vec![BorderRun {
                y: u32::MAX,
                vertical: true,
                ..run
            }],
            vec![rule(0)],
            vec![rule(0xfff)],
            vec![rounded],
            vec![patterned],
            vec![disconnected],
            vec![thick],
            vec![run, run],
            vec![run, rule(768)],
        ] {
            capture.borders = invalid;
            assert!(shot.draw(&capture).is_err());
        }
        Ok(())
    }

    #[test]
    fn a_frame_draws_its_grounds_glyphs_and_lines() {
        let ground = ResolvedStyle::new(Color::White, Color::Black, AttrSet::default());
        let red = ResolvedStyle::new(
            Color::Rgb { r: 255, g: 0, b: 0 },
            Color::Rgb { r: 0, g: 0, b: 255 },
            AttrSet::default(),
        );
        let mut buf = TermBuf::new(Size::new(4, 2), ' ', ground).expect("buffer");
        buf.text(&red, Line::new(0, 0, 2), "M─").expect("text");
        buf.text(&ground, Line::new(0, 1, 4), "│█\u{1F9A9}")
            .expect("text");
        let mut shot = Screenshot::new(ScreenshotOptions::default()).expect("screenshot");
        let canvas = shot.draw(&buf.capture()).expect("draw");
        let (w, h) = (shot.cell_w as i32, shot.cell_h as i32);
        assert_eq!((canvas.width, canvas.height), (4 * w as u32, 2 * h as u32));
        // The ground of a cell holds at its corner, and its glyph covers its
        // middle.
        assert_eq!(pixel(&canvas, 0, 0), [0, 0, 255]);
        let middle = pixel(&canvas, w / 2, h / 2);
        assert_ne!(middle, [0, 0, 255], "the glyph covers the middle");
        // A horizontal line runs from edge to edge through the middle row.
        assert_eq!(pixel(&canvas, w, h / 2), [255, 0, 0]);
        assert_eq!(pixel(&canvas, 2 * w - 1, h / 2), [255, 0, 0]);
        assert_eq!(pixel(&canvas, w + w / 2, 0), [0, 0, 255]);
        // A vertical line runs from top to bottom, and a full block fills
        // its cell.
        assert_eq!(pixel(&canvas, w / 2, h), [255, 255, 255]);
        assert_eq!(pixel(&canvas, w / 2, 2 * h - 1), [255, 255, 255]);
        assert_eq!(pixel(&canvas, w, h), [255, 255, 255]);
        assert_eq!(pixel(&canvas, 2 * w - 1, 2 * h - 1), [255, 255, 255]);
        // The font lacks the emoji, which shows as a box.
        let png = shot.png(&buf.capture()).expect("png");
        assert!(png.data.starts_with(b"\x89PNG"));
        assert_eq!((png.width, png.height), (canvas.width, canvas.height));
        assert_eq!(png.missing, ['\u{1F9A9}']);
    }

    #[test]
    fn a_capture_too_large_to_draw_fails() {
        let ground = ResolvedStyle::new(Color::White, Color::Black, AttrSet::default());
        let mut capture = TermBuf::new(Size::new(1, 1), ' ', ground)
            .expect("buffer")
            .capture();
        capture.width = u32::MAX;
        let mut shot = Screenshot::new(ScreenshotOptions::default()).expect("screenshot");
        assert!(shot.png(&capture).is_err());
        capture.width = 20_000;
        capture.height = 20_000;
        assert!(shot.png(&capture).is_err());
    }

    #[test]
    fn a_run_holds_its_graphemes_to_its_cells() {
        let ground = ResolvedStyle::new(Color::White, Color::Black, AttrSet::default());
        let mut buf = TermBuf::new(Size::new(4, 1), ' ', ground).expect("buffer");
        buf.text(&ground, Line::new(0, 0, 4), "abcd").expect("text");
        let mut capture = buf.capture();
        // Text that measures wider than the run's cells stays inside them,
        // and the next run starts where the cells say.
        capture.rows[0][0].text = "abcd".to_owned();
        capture.rows[0][0].cells = 2;
        let mut second = capture.rows[0][0].clone();
        second.text = "xy".to_owned();
        capture.rows[0].push(second);
        let shot = Screenshot::new(ScreenshotOptions::default()).expect("screenshot");
        let cells = shot.cells(&capture).expect("cells");
        let placed: Vec<_> = cells
            .iter()
            .map(|cell| (cell.grapheme, cell.rect.x / shot.cell_w as i32))
            .collect();
        assert_eq!(placed, [("a", 0), ("b", 1), ("x", 2), ("y", 3)]);
    }

    #[test]
    fn horizontal_text_overlay_leaves_two_clean_pixels_between_ink_and_rule() -> Result<()> {
        let style = ResolvedStyle::new(Color::White, Color::Black, AttrSet::default());
        let mut capture = TermBuf::new(Size::new(1, 1), '█', style)?.capture();
        let mut shot = Screenshot::new(ScreenshotOptions::default())?;
        [shot.cell_w, shot.cell_h] = [17, 37];
        let original = shot.draw(&capture)?;
        for top in [true, false] {
            let mut edge = rule(768);
            let panel = Some(Outside::Rgb(26, 26, 26));
            let j = &mut edge.junction;
            j.width = 24;
            j.y = if top { 197 } else { 59 };
            [j.nw, j.ne, j.se, j.sw] = if top {
                [None, None, panel, panel]
            } else {
                [panel, panel, None, None]
            };
            j.gap = Some(Outside::Rgb(5, 5, 5));
            capture.borders = vec![edge];
            let canvas = shot.draw(&capture)?;
            for row in 0..37 {
                let y = if top { row } else { 36 - row };
                for x in 0..17 {
                    let expected = match row {
                        0..25 => pixel(&original, x, y),
                        25..27 => [5; 3],
                        27..29 => [128, 160, 192],
                        _ => [26; 3],
                    };
                    assert_eq!(pixel(&canvas, x, y), expected, "at {x},{y}");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn overlay_fills_cover_live_tiles_only_inside_the_rounded_frame() -> Result<()> {
        use std::sync::Arc;

        use canopy::render::{CaptureGraphic, GraphicId, GraphicPlacement};

        let style = ResolvedStyle::new(
            Color::Rgb { r: 0, g: 0, b: 42 },
            Color::Black,
            AttrSet::default(),
        );
        let mut capture = TermBuf::new(Size::new(2, 1), ' ', style)?.capture();
        capture.rows[0][0].text =
            format!("{PLACEHOLDER_CHAR}\u{0305}\u{0305}{PLACEHOLDER_CHAR}\u{0305}\u{030D}");
        let mut shot = Screenshot::new(ScreenshotOptions::default())?;
        [shot.cell_w, shot.cell_h] = [16, 36];

        // Addendum D's elbow and straight edge with one primary color
        // per region to expose any bleeding through the inner curve.
        let panel = Some(Outside::Rgb(0, 0, 255));
        let mut corner = rule(2560);
        corner.junction.radius = 96;
        corner.junction.color = Ink::Rgb(255, 0, 0);
        corner.junction.width = 32;
        corner.junction.x = 110;
        corner.junction.y = 196;
        corner.junction.se = panel;
        let mut edge = BorderRun { x: 1, ..corner };
        edge.junction.arms = 768;
        edge.junction.radius = 0;
        edge.junction.sw = panel;
        capture.borders = vec![corner, edge];
        // The outer test pixel takes 41 of 64 samples from the live image.
        for (green, exposed) in [(255, 163), (128, 82)] {
            capture.graphics = vec![CaptureGraphic::from_placement(&GraphicPlacement {
                id: GraphicId::new(42).unwrap(),
                revision: 1,
                rgba: Arc::new([0, green, 0, 255].repeat(8 * 9)),
                width: 8,
                height: 9,
                cols: 2,
                rows: 1,
                src_x: 0,
                src_y: 0,
                src_width: 0,
                src_height: 0,
            })];
            let canvas = shot.draw(&capture)?;
            assert_eq!(pixel(&canvas, 7, 28), [92, exposed, 0]);
            assert_eq!(pixel(&canvas, 9, 29), [112, 0, 143]);
            for y in 0..36 {
                let expected = match y {
                    0..26 => [0, green, 0],
                    26..28 => [255, 0, 0],
                    _ => [0, 0, 255],
                };
                assert_eq!(pixel(&canvas, 16, y), expected);
            }
            capture.borders.pop();
            let uncovered = shot.draw(&capture)?;
            assert_eq!(pixel(&uncovered, 16, 35), [0, green, 0]);
            capture.borders.push(edge);
        }
        Ok(())
    }

    #[test]
    fn kitty_placeholder_graphics_composite_over_cell_backgrounds() {
        use std::sync::Arc;

        use canopy::render::{CaptureGraphic, GraphicId, GraphicPlacement, PLACEHOLDER_CHAR};

        let id = GraphicId::new(42).expect("nonzero id");
        let fg = Color::Rgb { r: 0, g: 0, b: 42 };
        let bg = Color::Rgb { r: 0, g: 0, b: 255 };
        let style = ResolvedStyle::new(fg, bg, AttrSet::default());
        let mut capture = TermBuf::new(Size::new(2, 1), ' ', style)
            .expect("buffer")
            .capture();
        // Kitty row/col diacritics for indices 0 and 1.
        capture.rows[0][0].text =
            format!("{PLACEHOLDER_CHAR}\u{0305}\u{0305}{PLACEHOLDER_CHAR}\u{0305}\u{030D}");
        // 2x1 graphic: left pixel opaque red, right pixel fully transparent.
        let placement = GraphicPlacement {
            id,
            revision: 1,
            rgba: Arc::new(vec![255, 0, 0, 255, 0, 255, 0, 0]),
            width: 2,
            height: 1,
            cols: 2,
            rows: 1,
            src_x: 0,
            src_y: 0,
            src_width: 0,
            src_height: 0,
        };
        capture
            .graphics
            .push(CaptureGraphic::from_placement(&placement));

        let mut shot = Screenshot::new(ScreenshotOptions::default()).expect("screenshot");
        let canvas = shot.draw(&capture).expect("draw");
        assert!(shot.missing.is_empty(), "placeholders are not missing");
        let (w, h) = (shot.cell_w as i32, shot.cell_h as i32);
        assert_eq!(pixel(&canvas, w / 4, h / 2), [255, 0, 0]);
        assert_eq!(pixel(&canvas, w + (3 * w) / 4, h / 2), [0, 0, 255]);

        // The foreground still addresses the image under the palette rule.
        let mut line = rule(3072);
        line.junction.x = 0;
        line.junction.color = Ink::Palette(10);
        capture.borders.push(line);
        let over = shot.draw(&capture).expect("over the image");
        assert_eq!(pixel(&over, 0, h / 2), [0, 255, 0]);
        assert_eq!(pixel(&over, w / 4, h / 2), [255, 0, 0]);
    }
}
