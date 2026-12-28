//! Pure-Rust PDF page rendering via `hayro`.
//!
//! Opens regular PDF files within [`PDF_VIEW_LIMIT`], keeps a bounded LRU of
//! parsed documents so page turns do not re-parse xref tables or fonts, and
//! rasterizes pages onto opaque white paper.

use std::{
    collections::VecDeque,
    fs::{self, File},
    io::Read,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::SystemTime,
};

use hayro::{
    PixmapSettings, RenderCache, RenderSettings,
    hayro_interpret::InterpreterSettings,
    hayro_syntax::{LoadPdfError, Pdf},
    vello_cpu::color::palette::css::WHITE,
};
use image::RgbaImage;

use crate::{CancelToken, PreviewError};

/// File extensions treated as PDF documents.
pub const PDF_EXTENSIONS: &[&str] = &["pdf"];

/// Largest PDF file read for visual preview, in bytes (64 MiB).
pub const PDF_VIEW_LIMIT: u64 = 64 * 1024 * 1024;

/// Default longest edge of a rendered PDF page, in pixels.
pub const DEFAULT_PDF_MAX_EDGE: u32 = 1600;

/// Hard ceiling on rendered PDF page edge, in pixels.
pub const MAX_PDF_EDGE: u32 = 2048;

/// Maximum parsed PDF documents kept open in memory by [`PdfRenderer`].
const OPEN_DOC_LIMIT: usize = 4;

/// Maximum total source PDF bytes held across open documents in
/// [`PdfRenderer`].
const OPEN_DOC_BYTES_LIMIT: usize = 96 * 1024 * 1024;

/// A single rasterized PDF page.
#[derive(Clone, Debug)]
pub struct PdfPage {
    /// Zero-based page index that was rendered.
    pub page: usize,
    /// Total number of pages in the document.
    pub page_count: usize,
    /// Rendered pixels, RGBA8 on opaque white paper.
    pub image: RgbaImage,
    /// Page dimensions in PDF points (`width`, `height`).
    pub page_size_pt: (f32, f32),
}

/// File freshness stamp for invalidating open PDF documents when a file edits.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl FileStamp {
    fn from_metadata(metadata: &fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            identity: (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            ),
        }
    }
}

/// A parsed PDF document kept ready for fast page-by-page rasterization.
pub struct PdfDocument {
    pdf: Pdf,
    source_bytes: usize,
}

impl PdfDocument {
    /// Open and parse the PDF at `path`, enforcing [`PDF_VIEW_LIMIT`] and
    /// verifying that the path points to a regular file.
    pub fn open(path: &Path) -> Result<Self, PreviewError> {
        let metadata = fs::metadata(path)?;
        if !metadata.is_file() {
            return Err(PreviewError::NotRegularFile);
        }
        if metadata.len() > PDF_VIEW_LIMIT {
            return Err(PreviewError::TooLarge {
                limit_bytes: PDF_VIEW_LIMIT,
            });
        }
        let mut bytes = Vec::new();
        File::open(path)?
            .take(PDF_VIEW_LIMIT + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > PDF_VIEW_LIMIT {
            return Err(PreviewError::TooLarge {
                limit_bytes: PDF_VIEW_LIMIT,
            });
        }
        Self::from_bytes(bytes)
    }

    /// Parse a PDF from an owned byte buffer.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, PreviewError> {
        let source_bytes = bytes.len();
        let parsed = catch_unwind(AssertUnwindSafe(|| Pdf::new(Arc::new(bytes))))
            .map_err(|_| PreviewError::Decode("PDF parser panicked".into()))?;
        let pdf = parsed.map_err(|error| match error {
            LoadPdfError::Decryption(_) => PreviewError::Encrypted,
            LoadPdfError::Invalid => PreviewError::Decode("invalid or unsupported PDF".into()),
        })?;
        Ok(Self { pdf, source_bytes })
    }

    /// Return the number of pages in the document.
    #[must_use]
    pub fn page_count(&self) -> usize {
        self.pdf.pages().len()
    }

    /// Rasterize zero-based `page` onto opaque white paper so its longest edge
    /// fits within `max_edge` pixels (clamped to [`MAX_PDF_EDGE`]).
    pub fn render_page(&self, page: usize, max_edge: u32) -> Result<PdfPage, PreviewError> {
        let pages = self.pdf.pages();
        let page_count = pages.len();
        if page_count == 0 {
            return Err(PreviewError::Decode("PDF has no pages".into()));
        }
        let index = page.min(page_count - 1);
        let pdf_page = &pages[index];
        let (width_pt, height_pt) = pdf_page.render_dimensions();
        if width_pt <= 0.0 || height_pt <= 0.0 || !width_pt.is_finite() || !height_pt.is_finite() {
            return Err(PreviewError::Decode(
                "PDF page has invalid dimensions".into(),
            ));
        }
        let bound = max_edge.clamp(64, MAX_PDF_EDGE);
        let max_pt = width_pt.max(height_pt);
        #[expect(
            clippy::cast_precision_loss,
            reason = "page bounds are at most MAX_PDF_EDGE (2048)"
        )]
        let scale = (bound as f32 / max_pt).min(8.0);
        // The short side of a very thin page keeps a pixel. The half more makes
        // up for rounding, since the renderer cuts a size to whole pixels.
        let side_scale = |points: f32| {
            if points * scale < 1.0 {
                1.5 / points
            } else {
                scale
            }
        };

        let rendered = catch_unwind(AssertUnwindSafe(|| {
            let cache = RenderCache::new();
            let interpreter_settings = InterpreterSettings::default();
            let render_settings = RenderSettings::default();
            let pixmap_settings = PixmapSettings {
                x_scale: side_scale(width_pt),
                y_scale: side_scale(height_pt),
                bg_color: WHITE,
            };
            hayro::render(
                pdf_page,
                &cache,
                &interpreter_settings,
                &render_settings,
                &pixmap_settings,
            )
        }))
        .map_err(|_| PreviewError::Decode("PDF renderer panicked".into()))?;

        let width = u32::from(rendered.width());
        let height = u32::from(rendered.height());
        if width == 0 || height == 0 {
            return Err(PreviewError::Decode("PDF page rendered empty".into()));
        }
        let rgba = unpremultiply(rendered.data_as_u8_slice());
        let image = RgbaImage::from_raw(width, height, rgba)
            .ok_or_else(|| PreviewError::Decode("rendered pixel buffer size mismatch".into()))?;
        Ok(PdfPage {
            page: index,
            page_count,
            image,
            page_size_pt: (width_pt, height_pt),
        })
    }
}

/// Convert premultiplied RGBA8 bytes to straight RGBA8.
///
/// Since pages render over opaque white, alpha is almost always 255 and takes
/// the fast copy path; any partial alpha pixel is safely demultiplied.
fn unpremultiply(premul: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(premul.len());
    for pixel in premul.as_chunks::<4>().0 {
        let a = pixel[3];
        if a == 255 || a == 0 {
            out.extend_from_slice(pixel);
        } else {
            let alpha = u16::from(a);
            for &channel in &pixel[..3] {
                let demul = ((u16::from(channel) * 255) / alpha).min(255) as u8;
                out.push(demul);
            }
            out.push(a);
        }
    }
    out
}

/// Cached open PDF entry.
struct OpenEntry {
    path: PathBuf,
    stamp: FileStamp,
    doc: Arc<PdfDocument>,
}

/// Thread-safe PDF renderer that keeps a bounded LRU of recently opened
/// documents so paging through a PDF avoids re-parsing on every page turn.
#[derive(Default)]
pub struct PdfRenderer {
    open: Mutex<OpenDocs>,
}

#[derive(Default)]
struct OpenDocs {
    entries: VecDeque<OpenEntry>,
    bytes: usize,
}

impl OpenDocs {
    fn get(&mut self, path: &Path, stamp: &FileStamp) -> Option<Arc<PdfDocument>> {
        let pos = self
            .entries
            .iter()
            .position(|entry| entry.path == path && entry.stamp == *stamp)?;
        let entry = self.entries.remove(pos)?;
        let doc = Arc::clone(&entry.doc);
        self.entries.push_back(entry);
        Some(doc)
    }

    fn insert(&mut self, path: PathBuf, stamp: FileStamp, doc: Arc<PdfDocument>) {
        // Drop any older entry for the same path.
        if let Some(pos) = self.entries.iter().position(|entry| entry.path == path)
            && let Some(old) = self.entries.remove(pos)
        {
            self.bytes = self.bytes.saturating_sub(old.doc.source_bytes);
        }
        self.bytes += doc.source_bytes;
        self.entries.push_back(OpenEntry { path, stamp, doc });
        while (self.entries.len() > OPEN_DOC_LIMIT || self.bytes > OPEN_DOC_BYTES_LIMIT)
            && self.entries.len() > 1
            && let Some(old) = self.entries.pop_front()
        {
            self.bytes = self.bytes.saturating_sub(old.doc.source_bytes);
        }
    }
}

impl PdfRenderer {
    /// Create a new PDF renderer with an empty open-document cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Return whether `path` is a previewable PDF file (matching extension,
    /// regular file, within [`PDF_VIEW_LIMIT`]).
    #[must_use]
    pub fn is_previewable(path: &Path) -> bool {
        has_pdf_extension(path) && crate::is_regular_within(path, Some(PDF_VIEW_LIMIT))
    }

    /// Render zero-based `page` of `path` within `max_edge` pixels, reusing
    /// the parsed document when the file's metadata stamp has not changed.
    pub fn render_page(
        &self,
        path: &Path,
        page: usize,
        max_edge: u32,
        cancel: &CancelToken,
    ) -> Result<PdfPage, PreviewError> {
        if cancel.is_cancelled() {
            return Err(PreviewError::Cancelled);
        }
        let metadata = fs::metadata(path)?;
        if !metadata.is_file() {
            return Err(PreviewError::NotRegularFile);
        }
        if metadata.len() > PDF_VIEW_LIMIT {
            return Err(PreviewError::TooLarge {
                limit_bytes: PDF_VIEW_LIMIT,
            });
        }
        let stamp = FileStamp::from_metadata(&metadata);
        let doc = {
            let mut guard = self.open.lock().unwrap_or_else(PoisonError::into_inner);
            guard.get(path, &stamp)
        };
        let doc = if let Some(doc) = doc {
            doc
        } else {
            let opened = Arc::new(PdfDocument::open(path)?);
            let mut guard = self.open.lock().unwrap_or_else(PoisonError::into_inner);
            guard.insert(path.to_path_buf(), stamp, Arc::clone(&opened));
            opened
        };
        if cancel.is_cancelled() {
            return Err(PreviewError::Cancelled);
        }
        doc.render_page(page, max_edge)
    }
}

/// Return whether `path` has a `.pdf` extension (case-insensitive).
#[must_use]
pub fn has_pdf_extension(path: &Path) -> bool {
    crate::has_extension(path, PDF_EXTENSIONS)
}

/// Build a valid, minimal multi-page PDF document in memory for tests, drawing
/// a distinct solid color rectangle on each page.
#[cfg(any(test, feature = "testing"))]
#[must_use]
pub fn synthetic_test_pdf(page_colors: &[(f32, f32, f32)]) -> Vec<u8> {
    use std::fmt::Write as _;

    let count = page_colors.len().max(1);
    let mut out = String::from("%PDF-1.4\n");
    let mut offsets: Vec<usize> = Vec::new();

    let push_obj = |out: &mut String, offsets: &mut Vec<usize>, id: usize, body: &str| {
        offsets.push(out.len());
        let _ = writeln!(out, "{id} 0 obj\n{body}\nendobj");
    };

    // Object 1: Catalog
    push_obj(
        &mut out,
        &mut offsets,
        1,
        "<< /Type /Catalog /Pages 2 0 R >>",
    );

    // Object 2: Pages
    let kids: Vec<String> = (0..count).map(|i| format!("{} 0 R", 3 + i * 2)).collect();
    push_obj(
        &mut out,
        &mut offsets,
        2,
        &format!(
            "<< /Type /Pages /Kids [{}] /Count {count} >>",
            kids.join(" ")
        ),
    );

    // Objects 3..: each page (3 + 2i) and its content stream (4 + 2i)
    for (i, &(r, g, b)) in page_colors.iter().enumerate() {
        let page_id = 3 + i * 2;
        let stream_id = page_id + 1;
        push_obj(
            &mut out,
            &mut offsets,
            page_id,
            &format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Contents {stream_id} 0 R >>"
            ),
        );
        let content = format!("{r:.3} {g:.3} {b:.3} rg 20 20 160 260 re f\n");
        push_obj(
            &mut out,
            &mut offsets,
            stream_id,
            &format!(
                "<< /Length {} >>\nstream\n{content}endstream",
                content.len()
            ),
        );
    }

    let xref_offset = out.len();
    let total = offsets.len() + 1;
    let _ = writeln!(out, "xref\n0 {total}\n0000000000 65535 f ");
    for offset in &offsets {
        let _ = writeln!(out, "{offset:010} 00000 n ");
    }
    let _ = write!(
        out,
        "trailer\n<< /Size {total} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n"
    );
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn renders_multi_page_pdf_onto_opaque_white() -> anyhow::Result<()> {
        let bytes = synthetic_test_pdf(&[(1.0, 0.0, 0.0), (0.0, 0.0, 1.0)]);
        let dir = tempdir()?;
        let path = dir.path().join("sample.pdf");
        fs::write(&path, &bytes)?;

        let renderer = PdfRenderer::new();
        let cancel = CancelToken::new();

        let p0 = renderer.render_page(&path, 0, 300, &cancel)?;
        assert_eq!(p0.page, 0);
        assert_eq!(p0.page_count, 2);
        assert_eq!(p0.image.height(), 300);
        assert_eq!(p0.image.width(), 200);
        // Corner pixel is white paper background.
        let corner = p0.image.get_pixel(2, 2);
        assert_eq!(corner.0, [255, 255, 255, 255]);
        // Center pixel is the red rectangle.
        let center = p0.image.get_pixel(100, 150);
        assert!(center[0] > 230 && center[1] < 30 && center[2] < 30 && center[3] == 255);

        let p1 = renderer.render_page(&path, 1, 300, &cancel)?;
        assert_eq!(p1.page, 1);
        let center1 = p1.image.get_pixel(100, 150);
        assert!(center1[2] > 230 && center1[0] < 30 && center1[3] == 255);

        // Clamps out-of-range page index to the last page.
        let clamped = renderer.render_page(&path, 99, 300, &cancel)?;
        assert_eq!(clamped.page, 1);
        Ok(())
    }

    /// Return a document of one page with the media box `media_box`, in an
    /// object of the usual length, so that the offsets of the file still hold.
    fn page_of(media_box: &str) -> anyhow::Result<PdfDocument> {
        let usual = "/Parent 2 0 R /MediaBox [0 0 200 300]";
        let other = format!("{:<1$}", format!("/MediaBox {media_box}"), usual.len());
        let bytes = synthetic_test_pdf(&[(1.0, 0.0, 0.0)]);
        let bytes = String::from_utf8(bytes)?.replace(usual, &other);
        Ok(PdfDocument::from_bytes(bytes.into_bytes())?)
    }

    #[test]
    fn a_very_large_page_renders_within_the_edge_bound() -> anyhow::Result<()> {
        let page = page_of("[0 0 20000 30000]")?.render_page(0, 300)?;
        assert_eq!(page.page_size_pt, (20000.0, 30000.0));
        let (width, height) = page.image.dimensions();
        assert!(
            (190..=200).contains(&width) && (290..=300).contains(&height),
            "{width}x{height}"
        );
        Ok(())
    }

    #[test]
    fn a_very_thin_page_keeps_a_pixel_on_its_short_side() -> anyhow::Result<()> {
        for (media_box, size) in [("[0 0 20000 14]", (300, 1)), ("[0 0 14 20000]", (1, 300))] {
            let page = page_of(media_box)?.render_page(0, 300)?;
            assert_eq!(page.image.dimensions(), size, "{media_box}");
        }
        Ok(())
    }

    #[test]
    fn invalid_pdf_returns_decode_error_without_panicking() -> anyhow::Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("broken.pdf");
        fs::write(&path, b"not a pdf at all")?;
        let renderer = PdfRenderer::new();
        let err = renderer
            .render_page(&path, 0, 300, &CancelToken::new())
            .unwrap_err();
        assert!(matches!(err, PreviewError::Decode(_)), "{err:?}");
        Ok(())
    }

    #[test]
    fn cancelled_token_aborts_before_rendering() -> anyhow::Result<()> {
        let bytes = synthetic_test_pdf(&[(0.2, 0.4, 0.6)]);
        let dir = tempdir()?;
        let path = dir.path().join("doc.pdf");
        fs::write(&path, &bytes)?;
        let cancel = CancelToken::new();
        cancel.cancel();
        let err = PdfRenderer::new()
            .render_page(&path, 0, 300, &cancel)
            .unwrap_err();
        assert!(matches!(err, PreviewError::Cancelled));
        Ok(())
    }

    #[test]
    fn file_edit_invalidates_cached_open_document() -> anyhow::Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("live.pdf");
        fs::write(&path, synthetic_test_pdf(&[(1.0, 0.0, 0.0)]))?;
        let renderer = PdfRenderer::new();
        let cancel = CancelToken::new();
        assert_eq!(renderer.render_page(&path, 0, 200, &cancel)?.page_count, 1);

        // Overwrite with a 3-page PDF.
        fs::write(
            &path,
            synthetic_test_pdf(&[(0.0, 1.0, 0.0), (0.0, 0.0, 1.0), (1.0, 1.0, 0.0)]),
        )?;
        assert_eq!(renderer.render_page(&path, 0, 200, &cancel)?.page_count, 3);
        Ok(())
    }
}
