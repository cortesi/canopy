//! Adapt the document renderers and video player to Canopy file previews.

use std::{path::Path, sync::Arc};

use canopy_fileselect::{
    AnimatedFrame, AnimatedImage, MediaFrame, MediaOpenSpec, MediaPlayback, MediaPlayer,
    MediaStatus, PagedFrame, PreviewCancel, PreviewHandler, PreviewKind, PreviewMeta,
    PreviewOutput, PreviewParams, PreviewRegistry, StripFrame, StripFrames,
};

use crate::{
    AnimationFrames, CancelToken, DOCX_EXTENSIONS, EPUB_EXTENSIONS, FfmpegVideo, FfmpegVideoPlayer,
    GridViewport, MediaSession, PDF_EXTENSIONS, PdfRenderer, PlaybackSpec, VIDEO_EXTENSIONS,
    VideoExtractor, VideoPlayerFactory, VideoUpdate, decode_animation_progressive, extract_docx,
    extract_epub_progressive, is_animated_image, is_previewable_docx, is_previewable_epub,
    is_previewable_video,
};

/// Build the document and video preview registry for the given executables.
/// Pass `"ffmpeg"` and `"ffprobe"` to find both programs on `PATH`.
#[must_use]
pub fn registry(ffmpeg: &str, ffprobe: &str) -> PreviewRegistry {
    registry_with_args(
        Some(vec![ffmpeg.to_owned()]),
        Some(vec![ffprobe.to_owned()]),
    )
}

/// Build the registry with optional command lines. Each vector starts with the
/// executable and can include fixed arguments. Use `None` for the default on
/// `PATH`.
#[must_use]
pub fn registry_with_args(
    ffmpeg: Option<Vec<String>>,
    ffprobe: Option<Vec<String>>,
) -> PreviewRegistry {
    with_media(
        Arc::new(FfmpegVideo::new(ffmpeg.clone(), ffprobe.clone())),
        Arc::new(FfmpegVideoPlayer::new(ffmpeg, ffprobe)),
    )
}

/// Build the same registry with scripted video extraction and playback.
#[cfg(any(test, feature = "testing"))]
#[must_use]
pub fn scripted_registry() -> PreviewRegistry {
    use crate::testing::{ScriptedPlayer, ScriptedVideo};
    with_media(
        Arc::new(ScriptedVideo::default()),
        Arc::new(ScriptedPlayer::default()),
    )
}

/// Install the handlers for both real and scripted video backends.
fn with_media(
    video: Arc<dyn VideoExtractor>,
    player: Arc<dyn VideoPlayerFactory>,
) -> PreviewRegistry {
    PreviewRegistry::new()
        .with_handler(AnimatedImageHandler::gif())
        .with_handler(AnimatedImageHandler::webp())
        .with_handler(PdfPreviewHandler::new())
        .with_handler(VideoPreviewHandler::new(video))
        .with_handler(DocxPreviewHandler)
        .with_handler(EpubPreviewHandler)
        .with_media_player(Arc::new(PlayerAdapter { factory: player }))
}

/// Cancel the renderer when the browser cancels its preview request.
fn bridge_cancel(cancel: &PreviewCancel) -> CancelToken {
    let token = CancelToken::new();
    let forwarded = token.clone();
    cancel.on_cancel(move || forwarded.cancel());
    token
}

/// Share decoded animation frames with the browser without copying pixels.
fn to_animated_image(anim: AnimationFrames) -> AnimatedImage {
    let frames = anim
        .frames
        .into_iter()
        .map(|frame| AnimatedFrame {
            image: frame.image,
            delay: frame.delay,
        })
        .collect();
    AnimatedImage {
        width: anim.width,
        height: anim.height,
        frames,
        complete: anim.complete,
    }
}

/// Pure-Rust animated GIF / animated WebP preview handler. Single-frame files
/// are declined in [`Self::matches`] so they stay on the static image viewer.
struct AnimatedImageHandler {
    /// Badge for this animation format.
    label: &'static str,
    /// Extensions to probe for more than one frame.
    exts: &'static [&'static str],
}

impl AnimatedImageHandler {
    /// Register the GIF decoder.
    const fn gif() -> Self {
        Self {
            label: "gif",
            exts: &["gif"],
        }
    }

    /// Register the WebP decoder.
    const fn webp() -> Self {
        Self {
            label: "webp",
            exts: &["webp"],
        }
    }
}

impl PreviewHandler for AnimatedImageHandler {
    fn meta(&self) -> PreviewMeta {
        PreviewMeta {
            kind: PreviewKind::Animated,
            label: self.label,
            has_raw: false,
            prefetch_in_listing: true,
        }
    }

    fn extensions(&self) -> &'static [&'static str] {
        self.exts
    }

    fn matches(&self, path: &Path) -> bool {
        is_animated_image(path)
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
        path: &Path,
        params: PreviewParams,
        cancel: &PreviewCancel,
        emit: &mut dyn FnMut(PreviewOutput),
    ) -> Result<PreviewOutput, String> {
        let token = bridge_cancel(cancel);
        let anim = decode_animation_progressive(path, params.max_edge, &token, &mut |partial| {
            emit(PreviewOutput::Animated(to_animated_image(partial)));
        })
        .map_err(|error| error.to_string())?;
        Ok(PreviewOutput::Animated(to_animated_image(anim)))
    }
}

/// Adapter bridging [`VideoPlayerFactory`] into
/// [`canopy_fileselect::MediaPlayer`].
struct PlayerAdapter {
    /// Open a separate session for each active player.
    factory: Arc<dyn VideoPlayerFactory>,
}

impl MediaPlayer for PlayerAdapter {
    fn open(
        &self,
        path: &Path,
        spec: MediaOpenSpec,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Box<dyn MediaPlayback>, String> {
        let session = self
            .factory
            .open(
                path,
                PlaybackSpec {
                    audio: spec.audio,
                    start_secs: spec.start_secs,
                    max_width: spec.max_width,
                    max_height: spec.max_height,
                    max_fps: spec.max_fps,
                    enable_audio: true,
                },
                wake,
            )
            .map_err(|error| error.to_string())?;
        Ok(Box::new(PlaybackAdapter { session }))
    }
}

/// Delegate playback controls to the active session.
struct PlaybackAdapter {
    /// Own the decoder and audio output until playback stops.
    session: Box<dyn MediaSession>,
}

impl MediaPlayback for PlaybackAdapter {
    fn take_frame(&mut self) -> Option<MediaFrame> {
        let frame = self.session.take_frame()?;
        Some(MediaFrame {
            image: frame.image,
            pts_secs: frame.pts_secs,
        })
    }

    fn status(&self) -> MediaStatus {
        let s = self.session.status();
        MediaStatus {
            playing: s.playing,
            position_secs: s.position_secs,
            duration_secs: s.duration_secs,
            muted: s.muted,
            volume: s.volume,
            has_audio: s.has_audio,
            ended: s.ended,
            error: s.error,
        }
    }

    fn toggle_pause(&mut self) {
        self.session.toggle_pause();
    }

    fn set_paused(&mut self, paused: bool) {
        self.session.set_paused(paused);
    }

    fn seek(&mut self, target_secs: f64) {
        self.session.seek(target_secs);
    }

    fn seek_by(&mut self, delta_secs: f64) {
        self.session.seek_by(delta_secs);
    }

    fn step_frame(&mut self, delta: i32) {
        self.session.step_frame(delta);
    }

    fn toggle_mute(&mut self) {
        self.session.toggle_mute();
    }

    fn set_volume(&mut self, volume: f32) {
        self.session.set_volume(volume);
    }

    fn stop(&mut self) {
        self.session.stop();
    }
}

/// Pure-Rust PDF handler backed by [`PdfRenderer`].
struct PdfPreviewHandler {
    /// Cache parsed documents across page requests.
    renderer: PdfRenderer,
}

impl PdfPreviewHandler {
    /// Start with an empty document cache.
    fn new() -> Self {
        Self {
            renderer: PdfRenderer::new(),
        }
    }
}

impl PreviewHandler for PdfPreviewHandler {
    fn meta(&self) -> PreviewMeta {
        PreviewMeta {
            kind: PreviewKind::Paged,
            label: "pdf",
            has_raw: true,
            prefetch_in_listing: true,
        }
    }

    fn extensions(&self) -> &'static [&'static str] {
        PDF_EXTENSIONS
    }

    fn matches(&self, path: &Path) -> bool {
        PdfRenderer::is_previewable(path)
    }

    fn load(
        &self,
        path: &Path,
        params: PreviewParams,
        cancel: &PreviewCancel,
    ) -> Result<PreviewOutput, String> {
        let token = bridge_cancel(cancel);
        let page = self
            .renderer
            .render_page(path, params.page, params.max_edge, &token)
            .map_err(|error| error.to_string())?;
        Ok(PreviewOutput::Paged(PagedFrame {
            page: page.page,
            page_count: page.page_count,
            image: page.image,
        }))
    }
}

/// Video contact-sheet handler backed by any [`VideoExtractor`].
struct VideoPreviewHandler {
    /// Generate thumbnails and metadata for each contact sheet.
    extractor: Arc<dyn VideoExtractor>,
}

impl VideoPreviewHandler {
    /// Select the video backend for contact sheets.
    fn new(extractor: Arc<dyn VideoExtractor>) -> Self {
        Self { extractor }
    }
}

impl PreviewHandler for VideoPreviewHandler {
    fn meta(&self) -> PreviewMeta {
        PreviewMeta {
            kind: PreviewKind::Strip,
            label: "video",
            has_raw: true,
            prefetch_in_listing: false,
        }
    }

    fn extensions(&self) -> &'static [&'static str] {
        VIDEO_EXTENSIONS
    }

    fn matches(&self, path: &Path) -> bool {
        is_previewable_video(path)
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
        path: &Path,
        params: PreviewParams,
        cancel: &PreviewCancel,
        emit: &mut dyn FnMut(PreviewOutput),
    ) -> Result<PreviewOutput, String> {
        let token = bridge_cancel(cancel);
        let viewport = (params.view_cols > 0 && params.view_rows > 0).then(|| GridViewport {
            cols: params.view_cols,
            rows: params.view_rows,
            cell_aspect: f32::from(params.cell_aspect_x100.max(50)) / 100.0,
        });
        let mut current: Option<StripFrames> = None;
        let strip = self
            .extractor
            .extract_progressive(
                path,
                params.strip_frames,
                params.max_edge,
                viewport,
                &token,
                &mut |update| match update {
                    VideoUpdate::Probed {
                        info,
                        preferred_cols,
                        slots,
                    } => {
                        let frames = slots
                            .into_iter()
                            .map(|(timestamp_secs, caption)| StripFrame {
                                timestamp_secs,
                                caption,
                                image: None,
                            })
                            .collect();
                        let strip = StripFrames {
                            header: info.format_header(),
                            compact_status: info.format_compact(),
                            aspect_ratio: info.aspect_ratio(),
                            preferred_cols,
                            frames,
                        };
                        current = Some(strip.clone());
                        emit(PreviewOutput::Strip(strip));
                    }
                    VideoUpdate::Frame { index, frame } => {
                        if let Some(strip) = current.as_mut()
                            && let Some(slot) = strip.frames.get_mut(index)
                        {
                            slot.timestamp_secs = frame.timestamp_secs;
                            slot.caption = frame.caption;
                            slot.image = Some(Arc::new(frame.image));
                            emit(PreviewOutput::Strip(strip.clone()));
                        }
                    }
                },
            )
            .map_err(|error| error.to_string())?;
        let header = strip.info.format_header();
        let compact_status = strip.info.format_compact();
        let aspect_ratio = strip.info.aspect_ratio();
        let preferred_cols = strip.preferred_cols;
        let frames = strip
            .frames
            .into_iter()
            .map(|frame| StripFrame {
                timestamp_secs: frame.timestamp_secs,
                caption: frame.caption,
                image: Some(Arc::new(frame.image)),
            })
            .collect();
        Ok(PreviewOutput::Strip(StripFrames {
            header,
            compact_status,
            aspect_ratio,
            preferred_cols,
            frames,
        }))
    }
}

/// Pure-Rust DOCX handler backed by [`extract_docx`].
struct DocxPreviewHandler;

impl PreviewHandler for DocxPreviewHandler {
    fn meta(&self) -> PreviewMeta {
        PreviewMeta {
            kind: PreviewKind::Markdown,
            label: "docx",
            has_raw: true,
            prefetch_in_listing: true,
        }
    }

    fn extensions(&self) -> &'static [&'static str] {
        DOCX_EXTENSIONS
    }

    fn matches(&self, path: &Path) -> bool {
        is_previewable_docx(path)
    }

    fn load(
        &self,
        path: &Path,
        _params: PreviewParams,
        cancel: &PreviewCancel,
    ) -> Result<PreviewOutput, String> {
        let token = bridge_cancel(cancel);
        extract_docx(path, &token)
            .map(|doc| PreviewOutput::Markdown(doc.markdown))
            .map_err(|error| error.to_string())
    }
}

/// Pure-Rust EPUB handler backed by [`extract_epub_progressive`].
struct EpubPreviewHandler;

impl PreviewHandler for EpubPreviewHandler {
    fn meta(&self) -> PreviewMeta {
        PreviewMeta {
            kind: PreviewKind::Markdown,
            label: "epub",
            has_raw: true,
            prefetch_in_listing: true,
        }
    }

    fn extensions(&self) -> &'static [&'static str] {
        EPUB_EXTENSIONS
    }

    fn matches(&self, path: &Path) -> bool {
        is_previewable_epub(path)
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
        path: &Path,
        _params: PreviewParams,
        cancel: &PreviewCancel,
        emit: &mut dyn FnMut(PreviewOutput),
    ) -> Result<PreviewOutput, String> {
        let token = bridge_cancel(cancel);
        extract_epub_progressive(path, &token, &mut |partial| {
            emit(PreviewOutput::Markdown(partial));
        })
        .map(|doc| PreviewOutput::Markdown(doc.markdown))
        .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{PreviewCancel, PreviewKind, bridge_cancel, registry};
    use crate::testing::{self, synthetic_test_gif};

    #[test]
    fn player_adapter_passes_initial_audio_to_the_decoder() {
        use std::{path::Path, sync::Arc};

        use canopy_fileselect::{MediaOpenSpec, PlaybackAudio};

        let spec = MediaOpenSpec {
            audio: PlaybackAudio {
                muted: true,
                volume: 0.25,
            },
            start_secs: 0.0,
            max_width: 640,
            max_height: 360,
            max_fps: 30,
        };
        let player = testing::registry().media_player().expect("scripted player");
        let session = player
            .open(Path::new("clip.mp4"), spec, Arc::new(|| {}))
            .expect("open");
        let status = session.status();
        assert!(status.muted);
        assert!((status.volume - 0.25).abs() < f32::EPSILON);
    }

    #[test]
    fn real_and_scripted_registries_route_the_same_files() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let animated = dir.path().join("loop.GIF");
        let still = dir.path().join("still.gif");
        let colors = [[0, 0, 0, 255], [255, 255, 255, 255]];
        fs::write(&animated, synthetic_test_gif(&colors, 100))?;
        fs::write(&still, synthetic_test_gif(&colors[..1], 100))?;
        for previews in [registry("ffmpeg", "ffprobe"), testing::registry()] {
            assert!(previews.media_player().is_some());
            assert!(previews.resolve(&still).is_none());
            assert_eq!(
                previews.resolve(&animated).unwrap().meta.kind,
                PreviewKind::Animated
            );
            for (name, kind) in [
                ("report.pdf", PreviewKind::Paged),
                ("book.epub", PreviewKind::Markdown),
                ("draft.docx", PreviewKind::Markdown),
                ("clip.mp4", PreviewKind::Strip),
            ] {
                let path = dir.path().join(name);
                fs::write(&path, [])?;
                assert_eq!(previews.resolve(&path).unwrap().meta.kind, kind, "{name}");
            }
        }
        Ok(())
    }

    #[test]
    fn cancelling_a_preview_stops_current_and_late_renderers() {
        let request = PreviewCancel::new();
        let current = bridge_cancel(&request);
        assert!(!current.is_cancelled());
        request.cancel();
        assert!(current.is_cancelled());
        assert!(bridge_cancel(&request).is_cancelled());
    }
}
