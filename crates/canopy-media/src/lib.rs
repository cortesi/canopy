//! Document previews and media playback for Canopy file selectors.
//!
//! Use [`registry()`] to install PDF, DOCX, EPUB, animated GIF and WebP
//! previews, video contact sheets, and video playback with audio.

mod animation;
mod archive;
mod audio_out;
mod cancel;
mod docx;
mod epub;
mod pdf;
mod player;
mod registry;
mod video;

use std::{fmt, fs, io, path::Path};

pub use animation::{
    ANIMATION_EXTENSIONS, ANIMATION_VIEW_LIMIT, AnimationFrame, AnimationFrames,
    DEFAULT_ANIMATION_MAX_EDGE, decode_animation, decode_animation_progressive,
    has_animation_extension, is_animated_image,
};
pub use archive::DOCUMENT_ARCHIVE_LIMIT;
pub use cancel::CancelToken;
pub use docx::{
    DOCX_EXTENSIONS, DocxDocument, extract_docx, has_docx_extension, is_previewable_docx,
};
pub use epub::{
    EPUB_EXTENSIONS, EpubDocument, extract_epub, extract_epub_progressive, has_epub_extension,
    is_previewable_epub,
};
pub use image::RgbaImage;
pub use pdf::{
    DEFAULT_PDF_MAX_EDGE, MAX_PDF_EDGE, PDF_EXTENSIONS, PDF_VIEW_LIMIT, PdfDocument, PdfPage,
    PdfRenderer, has_pdf_extension,
};
pub use player::{
    FfmpegVideoPlayer, MediaSession, PlaybackFrame, PlaybackSpec, PlaybackStatus,
    VideoPlayerFactory,
};
pub use registry::{registry, registry_with_args};
pub use video::{
    BalancedGrid, DEFAULT_VIDEO_FRAMES, DEFAULT_VIDEO_MAX_EDGE, FfmpegVideo, GridViewport,
    VIDEO_EXTENSIONS, VideoExtractor, VideoFrame, VideoInfo, VideoStrip, VideoUpdate,
    choose_balanced_grid, equidistant_timestamps, format_timestamp, has_video_extension,
    is_previewable_video,
};

/// Deterministic test doubles and synthetic document builders for consumers'
/// tests.
#[cfg(any(test, feature = "testing"))]
pub mod testing {
    pub use crate::{
        animation::synthetic_test_gif, docx::synthetic_test_docx, epub::synthetic_test_epub,
        pdf::synthetic_test_pdf, player::ScriptedPlayer, registry::scripted_registry as registry,
        video::ScriptedVideo,
    };
}

/// Return whether `path`'s extension matches any lowercase entry in
/// `extensions` (case-insensitive).
pub(crate) fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension().is_some_and(|ext| {
        extensions.contains(&ext.to_string_lossy().to_ascii_lowercase().as_str())
    })
}

/// Return whether `path` is a regular file within an optional byte ceiling.
pub(crate) fn is_regular_within(path: &Path, limit: Option<u64>) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && limit.is_none_or(|max| meta.len() <= max))
}

/// Errors reported while preparing a document preview.
#[derive(Debug)]
pub enum PreviewError {
    /// Underlying filesystem or process I/O error.
    Io(io::Error),
    /// The path does not point to a regular file.
    NotRegularFile,
    /// The file exceeds the renderer's size bound.
    TooLarge {
        /// Maximum permitted size in bytes.
        limit_bytes: u64,
    },
    /// The document is encrypted or password-protected.
    Encrypted,
    /// A required external tool (such as `ffmpeg` or `ffprobe`) was not found.
    ToolMissing(&'static str),
    /// The external tool did not finish within its deadline.
    Timeout(&'static str),
    /// The preview request was cancelled before completion.
    Cancelled,
    /// Parsing or decoding failed.
    Decode(String),
}

impl fmt::Display for PreviewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::NotRegularFile => f.write_str("not a regular file"),
            Self::TooLarge { limit_bytes } => {
                write!(
                    f,
                    "file exceeds {} MiB preview limit",
                    limit_bytes / (1024 * 1024)
                )
            }
            Self::Encrypted => f.write_str("document is password-protected"),
            Self::ToolMissing(tool) => {
                write!(f, "{tool} is not installed (required for this preview)")
            }
            Self::Timeout(tool) => write!(f, "{tool} timed out"),
            Self::Cancelled => f.write_str("preview cancelled"),
            Self::Decode(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for PreviewError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for PreviewError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}
