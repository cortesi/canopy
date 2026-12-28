//! General preview interfaces and path-to-handler mapping.
//!
//! Adding preview support for a new document format requires implementing
//! [`PreviewHandler`] and registering it in a [`PreviewRegistry`]. The browser
//! maps selected paths through the registry to one of its general visual panes
//! ([`PreviewKind::Image`], [`PreviewKind::Paged`], or [`PreviewKind::Strip`]),
//! and handles asynchronous loading, cancellation, in-memory caching, footer
//! badges, `pretty`/`raw` view switching, history, live reload, and pinning
//! uniformly across all registered formats.

use std::{
    collections::HashMap,
    fmt,
    path::Path,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use canopy_widgets::{ImagePreview, image::RgbaImage};

/// Visual presentation surface that renders a preview handler's output.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PreviewKind {
    /// A single raster image (photos, vector drawings, font specimens).
    Image,
    /// A multi-frame raster animation (animated GIF, animated WebP).
    Animated,
    /// A multi-page visual document (PDF, CBZ comics, multi-page TIFF).
    Paged,
    /// A multi-frame visual grid with metadata header and frame captions
    /// (videos, animated media).
    Strip,
    /// A structured document extracted into Markdown and rendered in the
    /// Markdown reader (EPUB, DOCX, RTF, HTML, etc.).
    Markdown,
}

/// Static descriptor of a registered preview handler.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PreviewMeta {
    /// Visual pane kind used to display this format.
    pub kind: PreviewKind,
    /// Short lowercase badge label shown in the footer (for example `"pdf"` or
    /// `"video"`).
    pub label: &'static str,
    /// Whether [`crate::View::Raw`] also applies to files handled by this
    /// previewer (so `v r` can inspect the raw text or binary summary).
    pub has_raw: bool,
    /// Whether resting on an adjacent entry in a listing may speculatively
    /// prefetch this format in the background.
    pub prefetch_in_listing: bool,
}

/// Parameters passed to [`PreviewHandler::load`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PreviewParams {
    /// Zero-based page index for [`PreviewKind::Paged`] previews.
    pub page: usize,
    /// Target maximum pixel edge for rendered pages or thumbnails.
    pub max_edge: u32,
    /// Number of frames requested for [`PreviewKind::Strip`] previews (`0` =
    /// auto balanced rectangle).
    pub strip_frames: usize,
    /// Quantized view pane width in columns (for auto balanced grids).
    pub view_cols: u32,
    /// Quantized view pane height in rows (for auto balanced grids).
    pub view_rows: u32,
    /// Terminal cell height-to-width ratio scaled by 100 (for example `200`).
    pub cell_aspect_x100: u16,
}

impl PreviewParams {
    /// Default maximum pixel edge for single-image previews.
    pub const IMAGE_MAX_EDGE: u32 = 1024;
    /// Default maximum pixel edge for decoded animation frames.
    pub const ANIMATED_MAX_EDGE: u32 = 800;
    /// Default maximum pixel edge for rendered paged documents (PDF, comics).
    pub const PAGED_MAX_EDGE: u32 = 1600;
    /// Default maximum pixel edge for contact-sheet thumbnail frames (video).
    pub const STRIP_MAX_EDGE: u32 = 960;

    /// Build canonical [`PreviewParams`] for `kind` with the supplied page
    /// index and contact-sheet frame count (`0` = auto).
    #[must_use]
    pub const fn for_kind(kind: PreviewKind, page: usize, strip_frames: usize) -> Self {
        let (page, max_edge) = match kind {
            PreviewKind::Image => (0, Self::IMAGE_MAX_EDGE),
            PreviewKind::Animated => (0, Self::ANIMATED_MAX_EDGE),
            PreviewKind::Paged => (page, Self::PAGED_MAX_EDGE),
            PreviewKind::Strip => (0, Self::STRIP_MAX_EDGE),
            PreviewKind::Markdown => (0, 0),
        };
        Self {
            page,
            max_edge,
            strip_frames,
            view_cols: 0,
            view_rows: 0,
            cell_aspect_x100: 200,
        }
    }

    /// Attach quantized viewport geometry so auto contact sheets pick a
    /// balanced `cols × rows` rectangle while hitting the preview cache across
    /// minor terminal resizes.
    #[must_use]
    pub fn with_viewport(mut self, cols: u32, rows: u32, cell_aspect: f32) -> Self {
        self.view_cols = quantize(cols, 8);
        self.view_rows = quantize(rows, 4);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "cell_aspect is clamped to a small positive range"
        )]
        {
            self.cell_aspect_x100 = (cell_aspect.clamp(0.5, 4.0) * 100.0).round() as u16;
        }
        self
    }
}

/// Round `value` to the nearest multiple of `step` (minimum `step` when
/// non-zero).
const fn quantize(value: u32, step: u32) -> u32 {
    if value == 0 || step <= 1 {
        return value;
    }
    let rounded = ((value + step / 2) / step) * step;
    if rounded == 0 { step } else { rounded }
}

impl Default for PreviewParams {
    fn default() -> Self {
        Self::for_kind(PreviewKind::Paged, 0, 0)
    }
}

/// A single rendered page returned by a [`PreviewKind::Paged`] handler.
#[derive(Clone)]
pub struct PagedFrame {
    /// Zero-based page index that was rendered (clamped to valid range).
    pub page: usize,
    /// Total number of pages in the document.
    pub page_count: usize,
    /// Rendered RGBA8 pixels for the page.
    pub image: RgbaImage,
}

impl fmt::Debug for PagedFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PagedFrame")
            .field("page", &self.page)
            .field("page_count", &self.page_count)
            .field("size", &(self.image.width(), self.image.height()))
            .finish()
    }
}

impl PagedFrame {
    /// Return the approximate decoded pixel storage size in bytes.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.image.as_raw().len()
    }
}

/// One frame of an animated GIF or animated WebP image.
#[derive(Clone)]
pub struct AnimatedFrame {
    /// Decoded RGBA8 pixels shared across progressive updates.
    pub image: Arc<RgbaImage>,
    /// Delay before advancing to the next frame.
    pub delay: Duration,
}

impl fmt::Debug for AnimatedFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnimatedFrame")
            .field("size", &(self.image.width(), self.image.height()))
            .field("delay", &self.delay)
            .finish()
    }
}

/// Multi-frame animated raster image returned by a [`PreviewKind::Animated`]
/// handler.
#[derive(Clone, Debug)]
pub struct AnimatedImage {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Decoded frames in playback order.
    pub frames: Vec<AnimatedFrame>,
    /// Whether all frames fit within the memory budget.
    pub complete: bool,
}

impl AnimatedImage {
    /// Total decoded RGBA8 bytes retained across all frames.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.frames
            .iter()
            .map(|frame| frame.image.as_raw().len())
            .sum()
    }
}

/// One captioned thumbnail frame inside a [`StripFrames`] contact sheet.
#[derive(Clone)]
pub struct StripFrame {
    /// Timestamp in seconds represented by this frame (`0.0` if non-temporal).
    pub timestamp_secs: f64,
    /// Short caption rendered below the frame (such as a video timestamp).
    pub caption: String,
    /// Decoded RGBA8 thumbnail pixels shared via `Arc` so progressive strip
    /// updates avoid cloning earlier frames, or `None` while this slot is
    /// still decoding.
    pub image: Option<Arc<RgbaImage>>,
}

impl fmt::Debug for StripFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StripFrame")
            .field("timestamp_secs", &self.timestamp_secs)
            .field("caption", &self.caption)
            .field(
                "size",
                &self.image.as_ref().map(|img| (img.width(), img.height())),
            )
            .finish()
    }
}

/// A multi-frame visual preview returned by a [`PreviewKind::Strip`] handler.
#[derive(Clone, Debug)]
pub struct StripFrames {
    /// Single-line metadata header shown above the grid (for example video
    /// resolution, duration, and codecs). May be empty.
    pub header: String,
    /// Compact status string shown in the footer (for example `"04:12 ·
    /// 1080p"`).
    pub compact_status: String,
    /// Optional known display aspect ratio (`width / height`) so placeholder
    /// tiles match the final grid geometry before frame 0 arrives.
    pub aspect_ratio: Option<f32>,
    /// Preferred balanced column count planned for the viewport, if auto-sized.
    pub preferred_cols: Option<u32>,
    /// Frames in display order (slots with `image: None` render as
    /// placeholders while progressive extraction runs).
    pub frames: Vec<StripFrame>,
}

impl StripFrames {
    /// Return the total decoded pixel storage size across all loaded frames in
    /// bytes.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.frames
            .iter()
            .filter_map(|frame| frame.image.as_ref())
            .map(|image| image.as_raw().len())
            .sum()
    }
}

/// Output produced by a [`PreviewHandler`] on the background worker thread.
#[derive(Clone, Debug)]
pub enum PreviewOutput {
    /// A single prepared image preview.
    Image(ImagePreview),
    /// A multi-frame animated raster image (GIF/WebP).
    Animated(AnimatedImage),
    /// A single rendered page of a multi-page document.
    Paged(PagedFrame),
    /// A multi-frame contact sheet with metadata.
    Strip(StripFrames),
    /// Extracted Markdown rendered read-only in the Markdown reader.
    Markdown(String),
}

impl PreviewOutput {
    /// Return the [`PreviewKind`] corresponding to this output variant.
    #[must_use]
    pub const fn kind(&self) -> PreviewKind {
        match self {
            Self::Image(_) => PreviewKind::Image,
            Self::Animated(_) => PreviewKind::Animated,
            Self::Paged(_) => PreviewKind::Paged,
            Self::Strip(_) => PreviewKind::Strip,
            Self::Markdown(_) => PreviewKind::Markdown,
        }
    }

    /// Return the decoded pixel storage size in bytes for cache accounting.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        match self {
            Self::Image(preview) => preview.byte_len(),
            Self::Animated(anim) => anim.byte_len(),
            Self::Paged(page) => page.byte_len(),
            Self::Strip(strip) => strip.byte_len(),
            Self::Markdown(text) => text.len(),
        }
    }
}

/// One live video frame returned by a [`MediaPlayback`] session.
#[derive(Clone, Debug)]
pub struct MediaFrame {
    /// Decoded RGBA8 pixels sized for the active viewport.
    pub image: Arc<RgbaImage>,
    /// Presentation timestamp in seconds from the start of the clip.
    pub pts_secs: f64,
}

/// Snapshot of a live [`MediaPlayback`] session for transport UI and status.
#[derive(Clone, Debug, PartialEq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "transport snapshot mirrors independent boolean playback flags"
)]
pub struct MediaStatus {
    /// True while playing (false when paused or ended).
    pub playing: bool,
    /// Current playback position in seconds.
    pub position_secs: f64,
    /// Total duration in seconds, if known.
    pub duration_secs: Option<f64>,
    /// True when audio is muted.
    pub muted: bool,
    /// True when an audio output stream is active.
    pub has_audio: bool,
    /// Output volume in `0.0..=1.0`.
    pub volume: f32,
    /// True once playback reached the end of the clip.
    pub ended: bool,
    /// Optional playback error message.
    pub error: Option<String>,
}

/// Audio settings to apply before the first sample of a video plays.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlaybackAudio {
    /// Keep the volume setting while suppressing sound.
    pub muted: bool,
    /// Output volume in 0.0..=1.0.
    pub volume: f32,
}

impl Default for PlaybackAudio {
    fn default() -> Self {
        Self {
            muted: false,
            volume: 1.0,
        }
    }
}

impl MediaStatus {
    /// Retain the audio settings even when the clip has no audio track.
    pub(crate) fn audio(&self) -> PlaybackAudio {
        PlaybackAudio {
            muted: self.muted,
            volume: self.volume,
        }
    }
}

/// Parameters for opening a streaming [`MediaPlayback`] session.
#[derive(Clone, Copy, Debug)]
pub struct MediaOpenSpec {
    /// Apply these settings before playback starts.
    pub audio: PlaybackAudio,
    /// Starting timestamp in seconds.
    pub start_secs: f64,
    /// Maximum frame width in pixels.
    pub max_width: u32,
    /// Maximum frame height in pixels.
    pub max_height: u32,
    /// Maximum target frames per second.
    pub max_fps: u32,
}

/// Control surface for a live streaming video playback session.
pub trait MediaPlayback: Send {
    /// Take the newest decoded frame if available.
    fn take_frame(&mut self) -> Option<MediaFrame>;
    /// Return the current playback status snapshot.
    fn status(&self) -> MediaStatus;
    /// Toggle play / pause.
    fn toggle_pause(&mut self);
    /// Explicitly pause or resume.
    fn set_paused(&mut self, paused: bool);
    /// Seek to an absolute timestamp in seconds.
    fn seek(&mut self, target_secs: f64);
    /// Seek relatively by `delta_secs`.
    fn seek_by(&mut self, delta_secs: f64);
    /// Step backward/forward by `delta` frames while paused.
    fn step_frame(&mut self, delta: i32);
    /// Toggle audio mute.
    fn toggle_mute(&mut self);
    /// Set output volume (`0.0..=1.0`).
    fn set_volume(&mut self, volume: f32);
    /// Stop playback and release subprocesses / audio handles.
    fn stop(&mut self);
}

/// Open streaming video in a preview pane. The `canopy-media` registry
/// supplies an `FFmpeg` player or a scripted player for tests.
pub trait MediaPlayer: Send + Sync {
    /// Open a streaming playback session for `path`, calling `wake` whenever a
    /// new frame or status change is ready.
    fn open(
        &self,
        path: &Path,
        spec: MediaOpenSpec,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Box<dyn MediaPlayback>, String>;
}

/// Cooperative cancellation token passed to [`PreviewHandler::load`].
///
/// Handlers may poll [`Self::is_cancelled`] between stages and register cleanup
/// callbacks (such as killing a child process) with [`Self::on_cancel`].
#[derive(Clone, Default)]
pub struct PreviewCancel {
    inner: Arc<CancelInner>,
}

#[derive(Default)]
struct CancelInner {
    cancelled: AtomicBool,
    hooks: Mutex<Vec<Box<dyn FnOnce() + Send>>>,
}

impl PreviewCancel {
    /// Create an active cancellation token.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Return whether cancellation has been requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::Acquire)
    }

    /// Cancel the request and execute every registered callback once.
    pub fn cancel(&self) {
        if self.inner.cancelled.swap(true, Ordering::AcqRel) {
            return;
        }
        let hooks = {
            let mut guard = self
                .inner
                .hooks
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        for hook in hooks {
            hook();
        }
    }

    /// Register a callback invoked when cancelled, or immediately if already
    /// cancelled.
    pub fn on_cancel(&self, hook: impl FnOnce() + Send + 'static) {
        let mut guard = self
            .inner
            .hooks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.inner.cancelled.load(Ordering::Acquire) {
            drop(guard);
            hook();
            return;
        }
        guard.push(Box::new(hook));
    }
}

impl fmt::Debug for PreviewCancel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreviewCancel")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

/// A pluggable document preview handler.
///
/// Implementations run [`Self::load`] on the browser's background preview
/// worker thread (or a pin's worker thread) and must keep filesystem reads
/// bounded and responsive to [`PreviewCancel`].
pub trait PreviewHandler: Send + Sync {
    /// Static metadata describing this handler's visual pane, footer label,
    /// and view policy.
    fn meta(&self) -> PreviewMeta;

    /// Lowercase file extensions (without leading dot) handled by this
    /// previewer for O(1) registry dispatch. Return an empty slice to act as a
    /// fallback matcher checked when no extension matches.
    fn extensions(&self) -> &'static [&'static str];

    /// Fast applicability check for `path` (for example verifying a regular
    /// file and any file-size ceiling). Runs on the UI thread before dispatch,
    /// so it must do at most a single `stat` and never read file contents.
    fn matches(&self, path: &Path) -> bool;

    /// Prepare the preview for `path` under `params` on a worker thread.
    fn load(
        &self,
        path: &Path,
        params: PreviewParams,
        cancel: &PreviewCancel,
    ) -> Result<PreviewOutput, String>;

    /// Optionally emit intermediate [`PreviewOutput`] snapshots via `emit`
    /// while preparing the final result (for example showing video metadata
    /// and early thumbnails while later frames decode).
    ///
    /// The default implementation delegates directly to [`Self::load`].
    fn load_progressive(
        &self,
        path: &Path,
        params: PreviewParams,
        cancel: &PreviewCancel,
        emit: &mut dyn FnMut(PreviewOutput),
    ) -> Result<PreviewOutput, String> {
        let _ = emit;
        self.load(path, params, cancel)
    }
}

/// A preview handler resolved for a specific path.
#[derive(Clone)]
pub struct ResolvedPreview {
    /// Handler identifier within its [`PreviewRegistry`].
    pub(crate) id: usize,
    /// Handler metadata.
    pub meta: PreviewMeta,
    /// The matched handler implementation.
    pub handler: Arc<dyn PreviewHandler>,
}

/// Registry mapping file paths to registered [`PreviewHandler`]s.
///
/// Extension-indexed handlers resolve in O(1) by lowercased extension, falling
/// back to any extensionless matchers in registration order. Clones share the
/// same backing storage.
#[derive(Clone, Default)]
pub struct PreviewRegistry {
    inner: Arc<RegistryInner>,
}

#[derive(Default)]
struct RegistryInner {
    handlers: Vec<Arc<dyn PreviewHandler>>,
    by_ext: HashMap<String, Vec<usize>>,
    fallbacks: Vec<usize>,
    media_player: Option<Arc<dyn MediaPlayer>>,
}

impl PreviewRegistry {
    /// Create an empty preview registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register `handler`, returning the updated registry for builder-style
    /// chaining.
    #[must_use]
    pub fn with_handler(mut self, handler: impl PreviewHandler + 'static) -> Self {
        self.register(Arc::new(handler));
        self
    }

    /// Attach a [`MediaPlayer`] used for live in-pane video playback.
    #[must_use]
    pub fn with_media_player(mut self, player: Arc<dyn MediaPlayer>) -> Self {
        Arc::make_mut(&mut self.inner).media_player = Some(player);
        self
    }

    /// Return the registered [`MediaPlayer`], if any.
    #[must_use]
    pub fn media_player(&self) -> Option<Arc<dyn MediaPlayer>> {
        self.inner.media_player.clone()
    }

    /// Register a shared [`PreviewHandler`] into this registry.
    pub fn register(&mut self, handler: Arc<dyn PreviewHandler>) {
        let inner = Arc::make_mut(&mut self.inner);
        let id = inner.handlers.len();
        let exts = handler.extensions();
        if exts.is_empty() {
            inner.fallbacks.push(id);
        } else {
            for ext in exts {
                inner
                    .by_ext
                    .entry(ext.to_ascii_lowercase())
                    .or_default()
                    .push(id);
            }
        }
        inner.handlers.push(handler);
    }

    /// Return whether no handlers are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.handlers.is_empty()
    }

    /// Resolve the first matching handler for `path`.
    #[must_use]
    pub fn resolve(&self, path: &Path) -> Option<ResolvedPreview> {
        if let Some(ext) = path.extension() {
            let lower = ext.to_string_lossy().to_ascii_lowercase();
            if let Some(indices) = self.inner.by_ext.get(&lower) {
                for &id in indices {
                    let handler = &self.inner.handlers[id];
                    if handler.matches(path) {
                        return Some(ResolvedPreview {
                            id,
                            meta: handler.meta(),
                            handler: Arc::clone(handler),
                        });
                    }
                }
            }
        }
        for &id in &self.inner.fallbacks {
            let handler = &self.inner.handlers[id];
            if handler.matches(path) {
                return Some(ResolvedPreview {
                    id,
                    meta: handler.meta(),
                    handler: Arc::clone(handler),
                });
            }
        }
        None
    }
}

impl Clone for RegistryInner {
    fn clone(&self) -> Self {
        Self {
            handlers: self.handlers.clone(),
            by_ext: self.by_ext.clone(),
            fallbacks: self.fallbacks.clone(),
            media_player: self.media_player.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    struct DummyHandler {
        exts: &'static [&'static str],
        label: &'static str,
        accepts: bool,
    }

    impl PreviewHandler for DummyHandler {
        fn meta(&self) -> PreviewMeta {
            PreviewMeta {
                kind: PreviewKind::Paged,
                label: self.label,
                has_raw: true,
                prefetch_in_listing: true,
            }
        }

        fn extensions(&self) -> &'static [&'static str] {
            self.exts
        }

        fn matches(&self, _path: &Path) -> bool {
            self.accepts
        }

        fn load(
            &self,
            _path: &Path,
            params: PreviewParams,
            _cancel: &PreviewCancel,
        ) -> Result<PreviewOutput, String> {
            Ok(PreviewOutput::Paged(PagedFrame {
                page: params.page,
                page_count: 1,
                image: RgbaImage::new(2, 2),
            }))
        }
    }

    #[test]
    fn registry_maps_extensions_case_insensitively_and_honors_matches() {
        let registry = PreviewRegistry::new()
            .with_handler(DummyHandler {
                exts: &["pdf"],
                label: "rejected",
                accepts: false,
            })
            .with_handler(DummyHandler {
                exts: &["pdf"],
                label: "pdf",
                accepts: true,
            });
        let resolved = registry
            .resolve(&PathBuf::from("/tmp/REPORT.PDF"))
            .expect("second matching handler resolves");
        assert_eq!(resolved.meta.label, "pdf");
        assert!(registry.resolve(&PathBuf::from("/tmp/notes.txt")).is_none());
    }

    /// Mount a read-only file below a host that holds the keys.
    fn embed(
        viewer: crate::FileSelect,
    ) -> anyhow::Result<(
        canopy::testing::harness::Harness,
        canopy::TypedId<crate::FileSelect>,
    )> {
        let mut harness = canopy::testing::harness::Harness::builder(
            canopy_widgets::Container::stack().with_focusable(true),
        )
        .register::<crate::FileSelect>()
        .script("markdown-defaults", "markdown.default_bindings()")
        .size(96, 20)
        .build()?;
        let child = harness.canopy.with_root_context(|ctx| {
            ctx.set_focus(ctx.node_id())?;
            ctx.add_child(ctx.node_id(), viewer)
        })?;
        harness.render()?;
        Ok((harness, child))
    }

    #[test]
    fn embedded_text_uses_every_row_and_keeps_the_host_selection() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let file = root.path().join("visible.txt");
        let rows = (0..60).map(|i| format!("row {i:02}")).collect::<Vec<_>>();
        std::fs::write(&file, rows.join("\n"))?;
        let other = root.path().join("secret.txt");
        std::fs::write(&other, "another file")?;
        assert!(crate::FileSelect::preview_file(root.path(), PreviewRegistry::new()).is_err());
        let viewer = crate::FileSelect::preview_file(&file, PreviewRegistry::new())?;
        let (mut harness, child) = embed(viewer)?;
        let lines = harness.tbuf().lines();
        assert_eq!(lines[0].trim_end(), "row 00");
        assert_eq!(lines[19].trim_end(), "row 19");
        crate::test_support::mouse_at(
            &mut harness,
            canopy::input::mouse::Action::ScrollDown,
            5,
            5,
        )?;
        harness.canopy.with_root_context(|ctx| {
            assert_eq!(ctx.focused_node(), Some(ctx.node_id()));
            ctx.with_widget_mut(child, |v: &mut crate::FileSelect, ctx| {
                assert!(v.view_offset(ctx) > 0);
                assert!(v.directory.entries.is_empty() && v.parent.entries.is_empty());
                assert!(v.view_watch.is_none());
                v.open_parent(ctx)?;
                assert!(v.go_to(ctx, root.path(), Some("secret.txt")).is_err());
                assert!(v.warp_to_path(ctx, other).is_err());
                assert!(v.set_find_grep(ctx, "another".into()).is_err());
                assert!(v.set_flat(ctx, true).is_err());
                assert!(v.refresh(ctx).is_err());
                assert_eq!(v.selected_path().as_ref(), Some(&file));
                v.copy_path(ctx)?;
                v.scroll_view(ctx, 1)
            })
        })?;
        assert_eq!(
            crate::test_support::last_copy(&harness).as_deref(),
            Some("visible.txt")
        );
        harness.click_text("row 10")?;
        harness.canopy.with_root_context(|ctx| {
            ctx.with_widget_mut(child, |v: &mut crate::FileSelect, ctx| {
                assert!(v.view_focused(ctx));
                v.search_view(ctx, "row".into())?;
                assert!(v.cancel_view(ctx)?);
                assert!(!v.cancel_view(ctx)?);
                Ok(())
            })
        })?;
        Ok(())
    }

    #[test]
    fn embedded_markdown_restores_the_viewport_before_layout() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let file = root.path().join("guide.md");
        let rows = (0..80)
            .map(|i| format!("Paragraph {i}."))
            .collect::<Vec<_>>();
        std::fs::write(&file, rows.join("\n\n"))?;
        let viewer = || crate::FileSelect::preview_file(&file, PreviewRegistry::new());
        let (mut harness, child) = embed(viewer()?)?;
        harness.wait_for_text(Duration::from_secs(5), "Paragraph 0.");
        harness.canopy.with_root_context(|ctx| {
            ctx.with_widget_mut(child, |v: &mut crate::FileSelect, ctx| {
                v.scroll_view(ctx, 40)
            })
        })?;
        harness.render()?;
        assert!(!harness.screen().contains("Paragraph 0."));
        let before = harness.screen();
        harness.canopy.with_root_context(|ctx| {
            let position = ctx
                .with_widget(child, |v: &crate::FileSelect| v.view_position(ctx))?
                .expect("visible Markdown");
            ctx.remove_subtree(child)?;
            let next = ctx.add_child(ctx.node_id(), viewer()?)?;
            ctx.with_widget_mut(next, |v: &mut crate::FileSelect, ctx| {
                v.restore_view_position(ctx, position)
            })
        })?;
        harness.render()?;
        harness.wait_until(Duration::from_secs(5), |h| Ok(h.screen() == before))?;
        Ok(())
    }

    #[test]
    fn embedded_markdown_does_not_serve_local_resources() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let file = root.path().join("attached.md");
        std::fs::write(
            &file,
            "# Attachment\n\n[local](secret.txt#details)\n\n![[secret.txt]]",
        )?;
        std::fs::write(root.path().join("secret.txt"), "hidden contents")?;
        let (mut harness, child) = embed(crate::FileSelect::preview_file(
            &file,
            PreviewRegistry::new(),
        )?)?;
        harness.wait_for_text(Duration::from_secs(5), "local");
        assert!(!harness.screen().contains("hidden contents"));
        harness.canopy.with_root_context(|ctx| {
            assert_eq!(ctx.focused_node(), Some(ctx.node_id()));
            ctx.with_widget_mut(child, |v: &mut crate::FileSelect, ctx| {
                assert!(v.embed_loader.is_none());
                assert_eq!(v.view(), "pretty");
                v.focus_view(ctx)
            })
        })?;
        harness.script("canopy.send_key('Tab'); canopy.send_key('Enter')")?;
        harness.wait_until(Duration::from_secs(5), |h| {
            Ok(h.with_widget(child, |v: &mut crate::FileSelect| v.preview_link.is_some()))
        })?;
        harness.canopy.with_root_context(|ctx| {
            ctx.with_widget_mut(child, |v: &mut crate::FileSelect, ctx| {
                assert_eq!(v.take_preview_link().as_deref(), Some("secret.txt#details"));
                assert_eq!(v.take_preview_link(), None);
                assert!(v.embed_loader.is_none());
                assert_eq!(v.selected_path().as_ref(), Some(&file));
                v.pick_view(ctx, Some("raw".into()))?;
                assert!(v.view_focused(ctx));
                Ok(())
            })
        })?;
        harness.render()?;
        assert!(harness.screen().contains("# Attachment"));
        Ok(())
    }

    /// Record the focus and page the host observed when its child woke it.
    #[derive(Default)]
    struct PreviewHost {
        viewer: Option<canopy::TypedId<crate::FileSelect>>,
        child_focused: bool,
        page: Option<usize>,
    }

    impl canopy::Widget for PreviewHost {
        fn layout(&self) -> canopy::layout::Layout {
            canopy::layout::Layout::fill().padding(canopy::layout::Edges::new(2, 0, 5, 48))
        }

        fn accept_focus(&self, _: &dyn canopy::ViewContext) -> bool {
            true
        }

        fn poll(
            &mut self,
            ctx: &mut dyn canopy::Context,
        ) -> canopy::error::Result<Option<Duration>> {
            if let Some(child) = self.viewer {
                self.child_focused = ctx.is_on_focus_path(child);
                self.page =
                    ctx.with_widget_mut(child, |v: &mut crate::FileSelect, ctx| v.view_page(ctx))?;
            }
            Ok(None)
        }
    }

    #[test]
    fn embedded_pdf_click_wakes_the_host_and_takes_page_keys() -> anyhow::Result<()> {
        use canopy::{
            geom::PointI32,
            input::{Event, key, mouse},
            runtime::{PollLifetime, TurnInput},
            testing::harness::Harness,
        };

        let root = tempfile::tempdir()?;
        let file = root.path().join("attached.pdf");
        std::fs::write(&file, [5])?;
        let previews = PreviewRegistry::new().with_handler(FakePagedHandler);
        let mut viewer = crate::FileSelect::preview_file(&file, previews)?;
        let bindings = r#"
            markdown.default_bindings()
            file_select.default_bindings()
            canopy.keymap({
                { key = "]", description = "Host binding", action = command.file_select.step_page(2) },
            })
            "#;
        let mut harness = Harness::builder(PreviewHost::default())
            .register::<crate::FileSelect>()
            .script("defaults", bindings)
            .size(96, 20)
            .build()?;
        let child = harness.canopy.with_root_context(|ctx| {
            ctx.set_focus(ctx.node_id())?;
            viewer.set_host_wake(Some(ctx.wake_handle(PollLifetime::Node)?));
            ctx.add_child(ctx.node_id(), viewer)
        })?;
        harness.with_root_widget(|host: &mut PreviewHost| host.viewer = Some(child));
        harness.wait_until(Duration::from_secs(5), |h| {
            Ok(h.with_root_widget(|host: &mut PreviewHost| host.page == Some(1)))
        })?;
        harness.canopy.with_root_context(|ctx| {
            ctx.with_widget_mut(child, |v: &mut crate::FileSelect, ctx| v.focus_view(ctx))
        })?;
        harness.wait_until(Duration::from_secs(5), |h| {
            Ok(h.with_root_widget(|host: &mut PreviewHost| host.child_focused))
        })?;
        harness
            .canopy
            .with_root_context(|ctx| ctx.set_focus(ctx.node_id()))?;
        harness.wait_until(Duration::from_secs(5), |h| {
            Ok(!h.with_root_widget(|host: &mut PreviewHost| host.child_focused))
        })?;
        let click = [mouse::Action::Down, mouse::Action::Up].map(|action| {
            Event::Mouse(mouse::MouseEvent {
                offset: None,
                action,
                button: mouse::Button::Left,
                modifiers: key::Empty,
                location: PointI32 { x: 72, y: 9 },
            })
        });
        harness.canopy.turn(TurnInput::Events(click.into()))?;
        harness.canopy.with_root_context(|ctx| {
            assert!(ctx.is_on_focus_path(child));
            Ok(())
        })?;
        harness.wait_until(Duration::from_secs(5), |h| {
            Ok(h.with_root_widget(|host: &mut PreviewHost| host.child_focused))
        })?;
        // The previous page is in the cache. It has no new decoder reply to
        // wake the host that displays the page number.
        for (key, page) in [(']', 2), ('[', 1), (']', 2)] {
            harness.key(key)?;
            harness.wait_until(Duration::from_secs(5), |h| {
                Ok(h.with_root_widget(|host: &mut PreviewHost| host.page == Some(page)))
            })?;
        }
        Ok(())
    }

    #[test]
    fn embedded_async_pages_keep_host_focus_and_support_the_switcher() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let file = root.path().join("attached.pdf");
        std::fs::write(&file, [5])?;
        let previews = PreviewRegistry::new().with_handler(FakePagedHandler);
        let (mut harness, child) = embed(crate::FileSelect::preview_file(&file, previews)?)?;
        harness.wait_until(std::time::Duration::from_secs(5), |h| {
            h.canopy.with_root_context(|ctx| {
                assert_eq!(ctx.focused_node(), Some(ctx.node_id()));
                ctx.with_widget(child, |v: &crate::FileSelect| Ok(v.view_ready()))
            })
        })?;
        harness.canopy.with_root_context(|ctx| {
            ctx.with_widget_mut(child, |v: &mut crate::FileSelect, ctx| {
                assert_eq!(v.view_page_count(ctx)?, Some(5));
                v.focus_view(ctx)?;
                assert!(v.view_focused(ctx));
                v.step_page(ctx, 1)
            })
        })?;
        harness.wait_until(std::time::Duration::from_secs(5), |h| {
            h.canopy.with_root_context(|ctx| {
                ctx.with_widget(child, |v: &crate::FileSelect| Ok(v.view_ready()))
            })
        })?;
        harness.canopy.with_root_context(|ctx| {
            ctx.with_widget_mut(child, |v: &mut crate::FileSelect, ctx| {
                assert_eq!(v.view_page(ctx)?, Some(2));
                v.view_switcher(ctx)?;
                assert!(v.switcher_session.token(ctx).is_some());
                Ok(())
            })
        })?;
        Ok(())
    }

    /// Test playback without opening an audio device.
    struct Player(Arc<AtomicBool>);

    /// A playback session that records its initial position, pause, and stop.
    struct Session {
        stopped: Arc<AtomicBool>,
        status: MediaStatus,
    }

    impl MediaPlayer for Player {
        fn open(
            &self,
            _: &Path,
            spec: MediaOpenSpec,
            _: Arc<dyn Fn() + Send + Sync>,
        ) -> Result<Box<dyn MediaPlayback>, String> {
            self.0.store(false, Ordering::Release);
            Ok(Box::new(Session {
                stopped: Arc::clone(&self.0),
                status: MediaStatus {
                    playing: true,
                    position_secs: spec.start_secs,
                    duration_secs: None,
                    muted: spec.audio.muted,
                    has_audio: false,
                    volume: spec.audio.volume,
                    ended: false,
                    error: None,
                },
            }))
        }
    }

    impl MediaPlayback for Session {
        fn take_frame(&mut self) -> Option<MediaFrame> {
            None
        }
        fn status(&self) -> MediaStatus {
            self.status.clone()
        }
        fn toggle_pause(&mut self) {
            self.status.playing = !self.status.playing;
        }
        fn set_paused(&mut self, paused: bool) {
            self.status.playing = !paused;
        }
        fn seek(&mut self, target: f64) {
            self.status.position_secs = target;
        }
        fn seek_by(&mut self, delta: f64) {
            self.status.position_secs += delta;
        }
        fn step_frame(&mut self, _: i32) {}
        fn toggle_mute(&mut self) {
            self.status.muted = !self.status.muted;
        }
        fn set_volume(&mut self, volume: f32) {
            self.status.volume = volume;
        }
        fn stop(&mut self) {
            self.stopped.store(true, Ordering::Release);
        }
    }

    #[test]
    fn embedded_video_hands_audio_to_the_next_player_at_open() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let open = |name: &str| {
            let path = root.path().join(name);
            std::fs::write(&path, b"video")?;
            let registry = PreviewRegistry::new()
                .with_handler(FakeStripHandler)
                .with_media_player(Arc::new(Player(Arc::new(AtomicBool::new(true)))));
            embed(crate::FileSelect::preview_file(&path, registry)?)
        };
        let (mut first, child) = open("one.mp4")?;
        let audio = first.canopy.with_root_context(|ctx| {
            ctx.with_widget_mut(child, |v: &mut crate::FileSelect, ctx| {
                assert_eq!(v.playback_audio(ctx), None);
                v.start_playback(ctx)?;
                v.toggle_mute(ctx)?;
                v.set_volume(ctx, 0.25)?;
                Ok(v.playback_audio(ctx).expect("active silent clip"))
            })
        })?;
        assert_eq!(
            audio,
            PlaybackAudio {
                muted: true,
                volume: 0.25
            }
        );
        drop(first);
        let (mut next, child) = open("two.mp4")?;
        next.canopy.with_root_context(|ctx| {
            ctx.with_widget_mut(child, |v: &mut crate::FileSelect, ctx| {
                v.start_playback_with_audio(ctx, audio)?;
                assert!(v.view_playing(ctx));
                assert_eq!(v.playback_audio(ctx), Some(audio));
                Ok(())
            })
        })?;
        Ok(())
    }

    #[test]
    fn embedded_video_keeps_host_focus_and_stops_on_removal() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let file = root.path().join("clip.mp4");
        std::fs::write(&file, b"video")?;
        let stopped = Arc::new(AtomicBool::new(true));
        let previews = PreviewRegistry::new()
            .with_handler(FakeStripHandler)
            .with_media_player(Arc::new(Player(Arc::clone(&stopped))));
        let viewer = crate::FileSelect::preview_file(&file, previews)?
            .with_video_frames(crate::VideoFrames::Four);
        let (mut harness, child) = embed(viewer)?;
        harness.wait_until(Duration::from_secs(5), |h| {
            h.canopy.with_root_context(|ctx| {
                ctx.with_widget(child, |v: &crate::FileSelect| Ok(v.view_ready()))
            })
        })?;
        assert!(stopped.load(Ordering::Acquire));
        harness.canopy.with_root_context(|ctx| {
            let host = ctx.node_id();
            assert_eq!(ctx.focused_node(), Some(host));
            ctx.with_widget_mut(child, |v: &mut crate::FileSelect, ctx| {
                assert_eq!(v.view_frame_count(ctx), Some(4));
                v.start_playback(ctx)?;
                assert_eq!(ctx.focused_node(), Some(host));
                assert_eq!(v.view_playback_position(ctx), Some(0.0));
                v.focus_view(ctx)?;
                assert!(v.view_playing(ctx));
                let player = ctx.focused_node();
                v.pause_active_media(ctx)?;
                assert!(!v.view_playing(ctx));
                v.stop_playback(ctx)?;
                assert!(stopped.load(Ordering::Acquire));
                assert_ne!(ctx.focused_node(), player);
                assert!(v.view_focused(ctx));
                v.interact(ctx)?;
                v.start_playback(ctx)?;
                assert_eq!(ctx.focused_node(), player);
                assert_eq!(v.view_playback_position(ctx), Some(10.0));
                v.set_video_frames(ctx, crate::VideoFrames::Six)
            })
        })?;
        harness.wait_until(Duration::from_secs(5), |h| {
            h.canopy.with_root_context(|ctx| {
                ctx.with_widget(child, |v: &crate::FileSelect| {
                    Ok(v.view_ready() && v.view_frame_count(ctx) == Some(6))
                })
            })
        })?;
        harness.canopy.with_root_context(|ctx| {
            ctx.with_widget(child, |v: &crate::FileSelect| {
                assert!(v.view_playing(ctx));
                assert_eq!(v.view_playback_position(ctx), Some(10.0));
                Ok(())
            })?;
            assert!(!stopped.load(Ordering::Acquire));
            ctx.remove_subtree(child)
        })?;
        assert!(stopped.load(Ordering::Acquire));
        Ok(())
    }

    /// Three videos and a text file in a browser that plays them, with the
    /// clock that times its wheel.
    fn video_browser() -> anyhow::Result<(
        tempfile::TempDir,
        Arc<canopy::testing::ManualClock>,
        canopy::testing::harness::Harness,
    )> {
        let root = tempfile::tempdir()?;
        for name in ["a.mp4", "b.mp4", "c.mp4", "d.txt"] {
            std::fs::write(root.path().join(name), "content")?;
        }
        let registry = PreviewRegistry::new()
            .with_handler(FakeStripHandler)
            .with_media_player(Arc::new(Player(Arc::new(AtomicBool::new(true)))));
        let browser = crate::FileSelect::new(root.path())?.with_previews(registry);
        let clock = Arc::new(canopy::testing::ManualClock::new());
        let mut harness = canopy::testing::harness::Harness::builder(browser)
            .register::<crate::FileSelect>()
            .size(120, 30)
            .clock(Arc::clone(&clock))
            .build()?;
        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
            b.select_named(ctx, "a.mp4".into())
        })?;
        crate::test_support::wait_for_view(&mut harness)?;
        Ok((root, clock, harness))
    }

    /// Return the selected name, whether a player is open, whether it plays,
    /// and whether the view has the keys.
    fn video_state(
        harness: &mut canopy::testing::harness::Harness,
    ) -> anyhow::Result<(String, bool, bool, bool)> {
        Ok(
            harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
                Ok((
                    b.selected_name(),
                    b.view_playback_position(ctx).is_some(),
                    b.view_playing(ctx),
                    b.view_focused(ctx),
                ))
            })?,
        )
    }

    #[test]
    fn a_step_plays_the_next_video_only_while_this_one_plays() -> anyhow::Result<()> {
        for focused in [false, true] {
            let (_root, _clock, mut harness) = video_browser()?;
            let step = |harness: &mut canopy::testing::harness::Harness| {
                harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
                    b.select_by(ctx, 1)
                })?;
                crate::test_support::wait_for_view(harness)
            };
            harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
                b.start_playback(ctx)?;
                if focused {
                    Ok(())
                } else {
                    b.focus_listing(ctx)
                }
            })?;
            step(&mut harness)?;
            assert_eq!(
                video_state(&mut harness)?,
                ("b.mp4".into(), true, true, focused)
            );
            harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
                b.toggle_playback(ctx)
            })?;
            step(&mut harness)?;
            assert_eq!(
                video_state(&mut harness)?,
                ("c.mp4".into(), false, false, focused),
                "a paused video gives way to the contact sheet"
            );
        }
        Ok(())
    }

    #[test]
    fn a_flick_steps_once_for_each_motion_of_the_wheel() -> anyhow::Result<()> {
        let (_root, clock, mut harness) = video_browser()?;
        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.start_playback(ctx))?;
        let flick = |harness: &mut canopy::testing::harness::Harness, delta| {
            for _ in 0..12 {
                harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
                    b.flick_by(ctx, delta)
                })?;
                clock.advance(Duration::from_millis(16))?;
            }
            clock.advance(Duration::from_millis(300))?;
            crate::test_support::wait_for_view(harness)
        };
        let playing = |name: &str| (name.to_owned(), true, true, true);
        flick(&mut harness, 1)?;
        assert_eq!(video_state(&mut harness)?, playing("b.mp4"));
        flick(&mut harness, -1)?;
        assert_eq!(video_state(&mut harness)?, playing("a.mp4"));
        // At the end of the listing the video plays on.
        flick(&mut harness, -1)?;
        assert_eq!(video_state(&mut harness)?, playing("a.mp4"));
        for _ in 0..3 {
            flick(&mut harness, 1)?;
        }
        let (name, open, ..) = video_state(&mut harness)?;
        assert_eq!((name.as_str(), open), ("d.txt", false));
        Ok(())
    }

    #[test]
    fn a_press_on_the_contact_sheet_plays_and_the_next_pauses() -> anyhow::Result<()> {
        use canopy::input::mouse;

        use crate::test_support::mouse_at;

        let (_root, _clock, mut harness) = video_browser()?;
        assert_eq!(
            video_state(&mut harness)?,
            ("a.mp4".into(), false, false, false)
        );
        let strip = harness.find_nodes("**/filmstrip")?[0];
        let area = harness
            .canopy
            .with_root_view(|view| view.view_of(strip).expect("a contact sheet").content);
        let (x, y) = (
            area.tl.x + i32::try_from(area.w / 2)?,
            area.tl.y + i32::try_from(area.h / 2)?,
        );
        for plays in [true, false, true] {
            mouse_at(&mut harness, mouse::Action::Down, x, y)?;
            mouse_at(&mut harness, mouse::Action::Up, x, y)?;
            harness.render()?;
            assert_eq!(
                video_state(&mut harness)?,
                ("a.mp4".into(), true, plays, true)
            );
        }
        Ok(())
    }

    struct FakePagedHandler;

    impl PreviewHandler for FakePagedHandler {
        fn meta(&self) -> PreviewMeta {
            PreviewMeta {
                kind: PreviewKind::Paged,
                label: "pdf",
                has_raw: true,
                prefetch_in_listing: true,
            }
        }

        fn extensions(&self) -> &'static [&'static str] {
            &["pdf"]
        }

        fn matches(&self, path: &Path) -> bool {
            std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
        }

        fn load(
            &self,
            path: &Path,
            params: PreviewParams,
            _cancel: &PreviewCancel,
        ) -> Result<PreviewOutput, String> {
            // Read the first byte to let tests vary page count dynamically on
            // edit.
            let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
            let page_count = usize::from(bytes.first().copied().unwrap_or(3)).clamp(1, 10);
            let page = params.page.min(page_count - 1);
            let colors: [[u8; 4]; 3] = [[220, 40, 40, 255], [40, 200, 60, 255], [40, 80, 220, 255]];
            let image =
                RgbaImage::from_pixel(40, 60, canopy_widgets::image::Rgba(colors[page % 3]));
            Ok(PreviewOutput::Paged(PagedFrame {
                page,
                page_count,
                image,
            }))
        }
    }

    struct FakeStripHandler;

    impl PreviewHandler for FakeStripHandler {
        fn meta(&self) -> PreviewMeta {
            PreviewMeta {
                kind: PreviewKind::Strip,
                label: "video",
                has_raw: true,
                prefetch_in_listing: false,
            }
        }

        fn extensions(&self) -> &'static [&'static str] {
            &["mpg", "mp4"]
        }

        fn matches(&self, path: &Path) -> bool {
            std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
        }

        fn load(
            &self,
            _path: &Path,
            params: PreviewParams,
            _cancel: &PreviewCancel,
        ) -> Result<PreviewOutput, String> {
            let count = if params.strip_frames == 0 {
                6
            } else {
                params.strip_frames.clamp(1, 16)
            };
            let frames = (0..count)
                .map(|i| StripFrame {
                    timestamp_secs: f64::from(u32::try_from((i + 1) * 10).unwrap_or(0)),
                    caption: format!("00:{:02}", (i + 1) * 10),
                    image: Some(Arc::new(RgbaImage::from_pixel(
                        64,
                        36,
                        canopy_widgets::image::Rgba([200, 120, 40, 255]),
                    ))),
                })
                .collect();
            Ok(PreviewOutput::Strip(StripFrames {
                header: "1280×720 · 01:40 · h264 / aac · 30 fps".into(),
                compact_status: "01:40 · 720p".into(),
                aspect_ratio: Some(1280.0 / 720.0),
                preferred_cols: (count == 6).then_some(3),
                frames,
            }))
        }
    }

    fn preview_browser(
        dir: &Path,
        width: u32,
        height: u32,
    ) -> anyhow::Result<canopy::testing::harness::Harness> {
        let registry = PreviewRegistry::new()
            .with_handler(FakePagedHandler)
            .with_handler(FakeStripHandler);
        let browser = crate::FileSelect::new(dir)?.with_previews(registry);
        let harness = canopy::testing::harness::Harness::builder(browser)
            .register::<crate::FileSelect>()
            .size(width, height)
            .build()?;
        Ok(harness)
    }

    #[test]
    fn paged_preview_pages_zooms_copies_restores_history_and_switches_raw() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let pdf = root.path().join("report.pdf");
        std::fs::write(&pdf, [3_u8, 0, 1, 2])?;
        std::fs::write(root.path().join("notes.txt"), "hello\n")?;

        let mut harness = preview_browser(root.path(), 100, 24)?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut crate::FileSelect, context| {
            browser.select_named(context, "report.pdf".into())
        })?;
        crate::test_support::wait_for_view(&mut harness)?;
        harness.render()?;

        let footer = crate::test_support::footer(&harness);
        assert!(footer.contains("pdf"), "{footer:?}");
        assert!(footer.contains("page 1 / 3"), "{footer:?}");
        assert_eq!(
            harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.view_page(ctx))?,
            Some(1)
        );
        assert_eq!(
            harness
                .with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.view_page_count(ctx))?,
            Some(3)
        );

        // Turn pages forward and backward, jump to end and start.
        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
            b.focus_view(ctx)?;
            b.page_view(ctx, 1)
        })?;
        crate::test_support::wait_for_view(&mut harness)?;
        assert_eq!(
            harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.view_page(ctx))?,
            Some(2)
        );

        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.view_bottom(ctx))?;
        crate::test_support::wait_for_view(&mut harness)?;
        assert_eq!(
            harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.view_page(ctx))?,
            Some(3)
        );

        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.go_to_page(ctx, 2))?;
        crate::test_support::wait_for_view(&mut harness)?;
        assert_eq!(
            harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.view_page(ctx))?,
            Some(2)
        );

        // Copy current page as an image (`y t`).
        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.copy_item(ctx))?;
        assert_eq!(
            crate::test_support::last_copy(&harness).as_deref(),
            Some("image:40x60"),
            "copying a PDF page puts its RGBA image on the clipboard"
        );

        // History remembers the page across navigating to another file and
        // back.
        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
            b.exit_view(ctx)?;
            b.select_named(ctx, "notes.txt".into())?;
            b.focus_view(ctx)?;
            // First back returns to the listing on notes.txt; second returns to
            // report.pdf.
            b.back(ctx)?;
            b.back(ctx)
        })?;
        assert_eq!(
            harness.with_root_widget(|b: &mut crate::FileSelect| b.selected_name()),
            "report.pdf"
        );
        harness.wait_until(std::time::Duration::from_secs(5), |harness| {
            harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
                Ok(b.view_ready() && b.view_page(ctx)? == Some(2))
            })
        })?;

        // Switching to `raw` shows binary inspection, then back to `pretty`.
        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
            b.pick_view(ctx, Some("raw".into()))
        })?;
        harness.render()?;
        assert_eq!(
            harness.with_root_widget(|b: &mut crate::FileSelect| b.view_pane),
            crate::view_pane::ViewPane::Text
        );
        harness
            .with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.pick_view(ctx, None))?;
        crate::test_support::wait_for_view(&mut harness)?;
        assert_eq!(
            harness.with_root_widget(|b: &mut crate::FileSelect| b.view_pane),
            crate::view_pane::ViewPane::Paged
        );

        // Editing the file on disk reloads and clamps the page count.
        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.go_to_page(ctx, 3))?;
        crate::test_support::wait_for_view(&mut harness)?;
        std::fs::write(&pdf, [2_u8, 9, 9])?;
        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.reload_view(ctx))?;
        crate::test_support::wait_for_view(&mut harness)?;
        assert_eq!(
            harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.view_page(ctx))?,
            Some(2)
        );
        assert_eq!(
            harness
                .with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.view_page_count(ctx))?,
            Some(2)
        );
        Ok(())
    }

    #[test]
    fn strip_preview_renders_grid_inspects_and_updates_on_video_frames_option() -> anyhow::Result<()>
    {
        let root = tempfile::tempdir()?;
        std::fs::write(root.path().join("clip.mpg"), b"video bytes")?;

        let store = canopy_options::Store::<crate::FileSelectOptions>::default();
        let registry = PreviewRegistry::new().with_handler(FakeStripHandler);
        let browser = crate::FileSelect::new(root.path())?
            .with_previews(registry)
            .with_options(store.handle())?;
        let mut harness = canopy::testing::harness::Harness::builder(browser)
            .register::<crate::FileSelect>()
            .size(110, 32)
            .build()?;
        crate::test_support::wait_for_view(&mut harness)?;
        harness.render()?;

        let screen = harness.tbuf().lines().join("\n");
        assert!(screen.contains("1280×720"), "{screen}");
        assert!(screen.contains("00:10"), "{screen}");
        assert!(screen.contains("00:50"), "{screen}");
        let footer = crate::test_support::footer(&harness);
        assert!(footer.contains("video"), "{footer:?}");
        assert!(footer.contains("01:40 · 720p"), "{footer:?}");

        // Interact enters single-frame inspect mode; step moves frames; cancel
        // exits.
        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
            b.focus_view(ctx)?;
            b.interact(ctx)
        })?;
        harness.render()?;
        assert!(
            crate::test_support::footer(&harness).contains("frame 1 / 6"),
            "{:?}",
            crate::test_support::footer(&harness)
        );
        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.step_page(ctx, 1))?;
        harness.render()?;
        assert!(
            crate::test_support::footer(&harness).contains("frame 2 / 6"),
            "{:?}",
            crate::test_support::footer(&harness)
        );
        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.copy_item(ctx))?;
        assert_eq!(
            crate::test_support::last_copy(&harness).as_deref(),
            Some("image:64x36"),
            "copying an inspected video frame puts its RGBA image on the clipboard"
        );
        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.cancel(ctx))?;
        harness.render()?;
        assert!(crate::test_support::footer(&harness).contains("01:40 · 720p"));

        // Changing `view.video_frames` reloads with the requested count.
        let handle = store.handle();
        harness.canopy.with_root_context(|ctx| {
            handle.update(ctx, |options| {
                options.view.video_frames = crate::VideoFrames::Four;
            })
        })?;
        crate::test_support::wait_for_view(&mut harness)?;
        let count = harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
            ctx.with_widget(b.nodes()?.strip, |pane: &crate::FilmstripPane| {
                Ok(pane.frame_count())
            })
        })?;
        assert_eq!(count, 4);
        Ok(())
    }

    struct GatedProgressiveHandler {
        gate: Mutex<std::sync::mpsc::Receiver<()>>,
        started: Option<std::sync::mpsc::Sender<(PreviewParams, PreviewCancel)>>,
    }

    impl PreviewHandler for GatedProgressiveHandler {
        fn meta(&self) -> PreviewMeta {
            PreviewMeta {
                kind: PreviewKind::Strip,
                label: "video",
                has_raw: true,
                prefetch_in_listing: false,
            }
        }

        fn extensions(&self) -> &'static [&'static str] {
            &["mpg"]
        }

        fn matches(&self, path: &Path) -> bool {
            std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
        }

        fn load(
            &self,
            path: &Path,
            params: PreviewParams,
            cancel: &PreviewCancel,
        ) -> Result<PreviewOutput, String> {
            self.load_progressive(path, params, cancel, &mut |_| {})
        }

        fn load_progressive(
            &self,
            _path: &Path,
            params: PreviewParams,
            cancel: &PreviewCancel,
            emit: &mut dyn FnMut(PreviewOutput),
        ) -> Result<PreviewOutput, String> {
            if let Some(started) = &self.started {
                let _ = started.send((params, cancel.clone()));
            }
            let mut strip = StripFrames {
                header: "1920×1080 · 30:00 · h264".into(),
                compact_status: "30:00 · 1080p".into(),
                aspect_ratio: Some(16.0 / 9.0),
                preferred_cols: Some(3),
                frames: vec![
                    StripFrame {
                        timestamp_secs: 300.0,
                        caption: "05:00".into(),
                        image: None,
                    },
                    StripFrame {
                        timestamp_secs: 900.0,
                        caption: "15:00".into(),
                        image: None,
                    },
                    StripFrame {
                        timestamp_secs: 1500.0,
                        caption: "25:00".into(),
                        image: None,
                    },
                ],
            };
            // Stage 0: probed metadata + placeholders.
            emit(PreviewOutput::Strip(strip.clone()));
            for idx in 0..3 {
                let _ = self
                    .gate
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .recv();
                if cancel.is_cancelled() {
                    return Err("cancelled".into());
                }
                strip.frames[idx].image = Some(Arc::new(RgbaImage::from_pixel(
                    64,
                    36,
                    canopy_widgets::image::Rgba([220, 80, 40, 255]),
                )));
                emit(PreviewOutput::Strip(strip.clone()));
            }
            Ok(PreviewOutput::Strip(strip))
        }
    }

    #[test]
    fn embedded_grid_uses_its_viewport_and_cancels_on_removal() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let file = root.path().join("clip.mpg");
        std::fs::write(&file, "clip")?;
        let (release, gate) = std::sync::mpsc::channel();
        let (started, loading) = std::sync::mpsc::channel();
        let previews = PreviewRegistry::new().with_handler(GatedProgressiveHandler {
            gate: Mutex::new(gate),
            started: Some(started),
        });
        let (mut harness, child) = embed(crate::FileSelect::preview_file(&file, previews)?)?;
        harness.wait_for_text(Duration::from_secs(5), "05:00");
        let (params, cancel) = loading.try_recv()?;
        assert_eq!((params.view_cols, params.view_rows), (96, 20));
        assert!(!cancel.is_cancelled());
        harness.canopy.with_root_context(|ctx| {
            assert_eq!(ctx.focused_node(), Some(ctx.node_id()));
            ctx.remove_subtree(child)
        })?;
        assert!(cancel.is_cancelled());
        drop(release);
        Ok(())
    }

    #[test]
    fn strip_preview_renders_progressively_before_all_frames_finish() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        std::fs::write(root.path().join("long.mpg"), b"long video")?;
        let (tx, rx) = std::sync::mpsc::channel();
        let registry = PreviewRegistry::new().with_handler(GatedProgressiveHandler {
            gate: Mutex::new(rx),
            started: None,
        });
        let browser = crate::FileSelect::new(root.path())?.with_previews(registry);
        let mut harness = canopy::testing::harness::Harness::builder(browser)
            .register::<crate::FileSelect>()
            .size(110, 32)
            .build()?;

        let counts = |harness: &mut canopy::testing::harness::Harness|
         -> canopy::error::Result<(usize, usize)> {
            harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
                ctx.with_widget(b.nodes()?.strip, |pane: &crate::FilmstripPane| {
                    Ok((pane.frame_count(), pane.loaded_frame_count()))
                })
            })
        };

        // Stage 0: metadata and all 3 placeholder slots appear while loading.
        harness.wait_until(std::time::Duration::from_secs(5), |h| {
            Ok(counts(h)? == (3, 0))
        })?;
        assert!(!harness.with_root_widget(|b: &mut crate::FileSelect| b.view_ready()));
        harness.render()?;
        let screen = harness.tbuf().lines().join("\n");
        assert!(screen.contains("1920×1080 · 30:00"), "{screen}");
        assert!(
            screen.contains("05:00") && screen.contains("25:00"),
            "{screen}"
        );
        assert!(crate::test_support::footer(&harness).contains("loading"));

        // Release frame 0: appears live while frames 1 & 2 are still pending.
        tx.send(())?;
        harness.wait_until(std::time::Duration::from_secs(5), |h| {
            Ok(counts(h)? == (3, 1))
        })?;
        assert!(!harness.with_root_widget(|b: &mut crate::FileSelect| b.view_ready()));

        // User can inspect frame 0 while frame 1 arrives without being kicked
        // out.
        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
            b.focus_view(ctx)?;
            b.interact(ctx)
        })?;
        tx.send(())?;
        harness.wait_until(std::time::Duration::from_secs(5), |h| {
            Ok(counts(h)? == (3, 2))
        })?;
        let still_inspecting =
            harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
                ctx.with_widget(b.nodes()?.strip, |pane: &crate::FilmstripPane| {
                    Ok(pane.inspecting())
                })
            })?;
        assert!(
            still_inspecting,
            "progressive arrival preserves inspect mode"
        );

        // Release final frame: all 3 loaded and view_ready becomes true.
        tx.send(())?;
        crate::test_support::wait_for_view(&mut harness)?;
        assert_eq!(counts(&mut harness)?, (3, 3));
        Ok(())
    }

    struct GatedMarkdownHandler {
        gate: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl PreviewHandler for GatedMarkdownHandler {
        fn meta(&self) -> PreviewMeta {
            PreviewMeta {
                kind: PreviewKind::Markdown,
                label: "epub",
                has_raw: true,
                prefetch_in_listing: false,
            }
        }

        fn extensions(&self) -> &'static [&'static str] {
            &["epub"]
        }

        fn matches(&self, path: &Path) -> bool {
            std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
        }

        fn load(
            &self,
            path: &Path,
            params: PreviewParams,
            cancel: &PreviewCancel,
        ) -> Result<PreviewOutput, String> {
            self.load_progressive(path, params, cancel, &mut |_| {})
        }

        fn load_progressive(
            &self,
            _path: &Path,
            _params: PreviewParams,
            cancel: &PreviewCancel,
            emit: &mut dyn FnMut(PreviewOutput),
        ) -> Result<PreviewOutput, String> {
            let part1 = "# Atlas\n\n## Chapter One\n\nFirst passage.\n".to_owned();
            emit(PreviewOutput::Markdown(part1.clone()));
            let _ = self
                .gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .recv();
            if cancel.is_cancelled() {
                return Err("cancelled".into());
            }
            let full = format!("{part1}\n---\n\n## Chapter Two\n\nSecond passage.\n");
            Ok(PreviewOutput::Markdown(full))
        }
    }

    #[test]
    fn markdown_preview_streams_progressively_stays_readonly_and_switches_with_native_md()
    -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        std::fs::write(root.path().join("a-book.epub"), b"PK\x03\x04stub")?;
        std::fs::write(
            root.path().join("b-note.md"),
            "# Native Note\n\nEditable.\n",
        )?;
        let (tx, rx) = std::sync::mpsc::channel();
        let registry = PreviewRegistry::new().with_handler(GatedMarkdownHandler {
            gate: Mutex::new(rx),
        });
        let browser = crate::FileSelect::new(root.path())?.with_previews(registry);
        let mut harness = canopy::testing::harness::Harness::builder(browser)
            .register::<crate::FileSelect>()
            .size(110, 32)
            .build()?;

        // Progressive partial arrives before final completion.
        harness.wait_until(std::time::Duration::from_secs(5), |h| {
            h.render()?;
            Ok(h.tbuf().lines().join("\n").contains("First passage."))
        })?;
        assert!(!harness.with_root_widget(|b: &mut crate::FileSelect| b.view_ready()));
        assert!(crate::test_support::footer(&harness).contains("epub"));

        // Finish streaming: chapter two appears and view becomes ready.
        tx.send(())?;
        crate::test_support::wait_for_view(&mut harness)?;
        harness.wait_until(std::time::Duration::from_secs(5), |h| {
            h.render()?;
            Ok(h.tbuf().lines().join("\n").contains("Second passage."))
        })?;
        assert_eq!(
            harness.with_root_widget(|b: &mut crate::FileSelect| b.view_content()),
            crate::ViewContent::PreviewMarkdown
        );
        // Read-only preview never exposes an editable Markdown block.
        let marked = harness
            .with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.marked_block(ctx))?;
        assert!(marked.is_none(), "previewed Markdown is read-only");

        // Switching to a native .md file and back to the cached .epub restores
        // the preview cleanly.
        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
            b.select_named(ctx, "b-note.md".into())
        })?;
        harness.wait_until(std::time::Duration::from_secs(5), |h| {
            h.render()?;
            Ok(h.tbuf().lines().join("\n").contains("Editable."))
        })?;
        assert_eq!(
            harness.with_root_widget(|b: &mut crate::FileSelect| b.view_content()),
            crate::ViewContent::Markdown
        );

        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
            b.select_named(ctx, "a-book.epub".into())
        })?;
        crate::test_support::wait_for_view(&mut harness)?;
        harness.wait_until(std::time::Duration::from_secs(5), |h| {
            h.render()?;
            Ok(h.tbuf().lines().join("\n").contains("Second passage."))
        })?;
        assert_eq!(
            harness.with_root_widget(|b: &mut crate::FileSelect| b.view_content()),
            crate::ViewContent::PreviewMarkdown
        );
        Ok(())
    }

    struct LiveFileMarkdownHandler;

    impl PreviewHandler for LiveFileMarkdownHandler {
        fn meta(&self) -> PreviewMeta {
            PreviewMeta {
                kind: PreviewKind::Markdown,
                label: "docx",
                has_raw: true,
                prefetch_in_listing: false,
            }
        }

        fn extensions(&self) -> &'static [&'static str] {
            &["docx"]
        }

        fn matches(&self, path: &Path) -> bool {
            std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
        }

        fn load(
            &self,
            path: &Path,
            _params: PreviewParams,
            _cancel: &PreviewCancel,
        ) -> Result<PreviewOutput, String> {
            std::fs::read_to_string(path)
                .map(PreviewOutput::Markdown)
                .map_err(|error| error.to_string())
        }
    }

    #[test]
    fn markdown_preview_reload_preserves_scroll_position() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let doc_path = root.path().join("long.docx");
        let mut body = String::new();
        for i in 1..=80 {
            let _ =
                std::fmt::Write::write_fmt(&mut body, format_args!("Line {i:02} marker-text\n\n"));
        }
        std::fs::write(&doc_path, &body)?;
        let registry = PreviewRegistry::new().with_handler(LiveFileMarkdownHandler);
        let browser = crate::FileSelect::new(root.path())?.with_previews(registry);
        let mut harness = canopy::testing::harness::Harness::builder(browser)
            .register::<crate::FileSelect>()
            .size(100, 20)
            .build()?;

        crate::test_support::wait_for_view(&mut harness)?;
        harness.wait_until(std::time::Duration::from_secs(5), |h| {
            h.render()?;
            Ok(h.tbuf().lines().join("\n").contains("Line 01 marker-text"))
        })?;

        // Scroll well down into the document.
        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
            b.focus_view(ctx)?;
            b.page_view(ctx, 2)
        })?;
        harness.render()?;
        let before = harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
            Ok(b.active_view_offset(ctx))
        })?;
        assert!(before > 0, "expected scrolled preview offset, got {before}");

        // Edit the file on disk and reload in place: scroll position is kept.
        let updated = format!("{body}Tail marker-end\n");
        std::fs::write(&doc_path, updated)?;
        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.reload_view(ctx))?;
        crate::test_support::wait_for_view(&mut harness)?;
        harness.wait_until(std::time::Duration::from_secs(5), |h| {
            h.render()?;
            let ready = h
                .with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
                    ctx.with_widget(b.nodes()?.markdown, |reader: &canopy_markdown::Markdown| {
                        Ok(reader.ready())
                    })
                })
                .unwrap_or(false);
            Ok(ready)
        })?;
        let after = harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
            Ok(b.active_view_offset(ctx))
        })?;
        assert!(
            after > 0,
            "async Markdown preview reload should preserve scroll position (before={before}, after={after})"
        );
        Ok(())
    }

    #[test]
    fn moving_between_paged_documents_starts_at_first_page() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        std::fs::write(root.path().join("a.pdf"), b"pdf-a")?;
        std::fs::write(root.path().join("b.pdf"), b"pdf-b")?;
        let registry = PreviewRegistry::new().with_handler(FakePagedHandler);
        let browser = crate::FileSelect::new(root.path())?.with_previews(registry);
        let mut harness = canopy::testing::harness::Harness::builder(browser)
            .register::<crate::FileSelect>()
            .size(80, 24)
            .build()?;

        crate::test_support::wait_for_view(&mut harness)?;
        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
            b.step_page(ctx, 2)?;
            Ok(())
        })?;
        crate::test_support::wait_for_view(&mut harness)?;
        let page_a =
            harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.view_page(ctx))?;
        assert_eq!(page_a, Some(3));

        // Selecting b.pdf must open at page 1, not page 3 from a.pdf.
        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| {
            b.select_named(ctx, "b.pdf".into())
        })?;
        crate::test_support::wait_for_view(&mut harness)?;
        let page_b =
            harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.view_page(ctx))?;
        assert_eq!(page_b, Some(1));

        // Reloading b.pdf in place still preserves its current page.
        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.step_page(ctx, 1))?;
        crate::test_support::wait_for_view(&mut harness)?;
        harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.reload_view(ctx))?;
        crate::test_support::wait_for_view(&mut harness)?;
        let page_b_reloaded =
            harness.with_root_widget_context(|b: &mut crate::FileSelect, ctx| b.view_page(ctx))?;
        assert_eq!(page_b_reloaded, Some(2));
        Ok(())
    }
}
