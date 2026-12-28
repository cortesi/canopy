//! Pure-Rust animated GIF and animated WebP decoder with strict memory
//! bounds and progressive frame emission.

use std::{
    fs::{self, File},
    io::BufReader,
    path::Path,
    sync::Arc,
    time::Duration,
};

use image::{
    AnimationDecoder as _, Frames, ImageDecoder, Limits, RgbaImage,
    codecs::{gif::GifDecoder, webp::WebPDecoder},
    imageops::{FilterType, resize},
};

use crate::{CancelToken, PreviewError, has_extension, is_regular_within};

/// File extensions that may contain multi-frame raster animations.
pub const ANIMATION_EXTENSIONS: &[&str] = &["gif", "webp"];

/// Largest animated GIF/WebP file opened for preview (32 MiB).
pub const ANIMATION_VIEW_LIMIT: u64 = 32 * 1024 * 1024;

/// Default maximum pixel edge for decoded animation frames.
pub const DEFAULT_ANIMATION_MAX_EDGE: u32 = 800;

/// Largest canvas decoded, in pixels: the limit of a still image. The header
/// alone sets the canvas, so a file of a few bytes can ask for gigabytes.
const ANIMATION_MAX_PIXELS: u64 = 32 * 1024 * 1024;

/// Maximum decoded RGBA8 bytes retained across all frames of one animation (48
/// MiB).
const ANIMATION_RAM_LIMIT: usize = 48 * 1024 * 1024;

/// Maximum decoded frames retained for one animation.
const MAX_ANIMATION_FRAMES: usize = 512;

/// Minimum normalized frame delay (standard browser threshold).
const MIN_DELAY_MS: u32 = 20;

/// Fallback delay when a GIF encodes `0ms` or `< 20ms` frame timing.
const DEFAULT_DELAY_MS: u32 = 100;

/// Maximum normalized frame delay (10 seconds).
const MAX_DELAY_MS: u32 = 10_000;

/// One decoded animation frame and its presentation delay.
#[derive(Clone, Debug)]
pub struct AnimationFrame {
    /// Decoded RGBA8 pixel buffer (shared so progressive snapshots stay O(1)).
    pub image: Arc<RgbaImage>,
    /// Normalized delay before advancing to the next frame.
    pub delay: Duration,
}

/// Decoded multi-frame animation ready for playback.
#[derive(Clone, Debug)]
pub struct AnimationFrames {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Decoded frames in playback order.
    pub frames: Vec<AnimationFrame>,
    /// True once all frames fit within [`ANIMATION_RAM_LIMIT`] and decoded.
    pub complete: bool,
}

impl AnimationFrames {
    /// Total decoded RGBA8 bytes held across all frames.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.frames
            .iter()
            .map(|frame| frame.image.as_raw().len())
            .sum()
    }
}

/// Return whether `path` has a `.gif` or `.webp` extension (case-insensitive).
#[must_use]
pub fn has_animation_extension(path: &Path) -> bool {
    has_extension(path, ANIMATION_EXTENSIONS)
}

/// Return whether `path` is a multi-frame animated GIF or WebP within
/// [`ANIMATION_VIEW_LIMIT`]. Single-frame GIF/WebP images return `false` so
/// they stay on the static image fast path.
#[must_use]
pub fn is_animated_image(path: &Path) -> bool {
    if !has_animation_extension(path) || !is_regular_within(path, Some(ANIMATION_VIEW_LIMIT)) {
        return false;
    }
    let ext = path
        .extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase());
    let Ok(file) = File::open(path) else {
        return false;
    };
    let reader = BufReader::new(file);
    match ext.as_deref() {
        Some("webp") => WebPDecoder::new(reader)
            .is_ok_and(|decoder| decoder.has_animation() && check_canvas(&decoder).is_ok()),
        Some("gif") => {
            let Ok(mut frames) = gif_frames(reader) else {
                return false;
            };
            frames.next().is_some_and(|first| {
                first.is_ok() && frames.next().is_some_and(|second| second.is_ok())
            })
        }
        _ => false,
    }
}

/// Decode an animated GIF or WebP at `path` into bounded RGBA8 frames.
pub fn decode_animation(
    path: &Path,
    max_edge: u32,
    cancel: &CancelToken,
) -> Result<AnimationFrames, PreviewError> {
    decode_animation_progressive(path, max_edge, cancel, &mut |_| {})
}

/// Decode an animated GIF or WebP progressively, emitting frame 0 immediately
/// and periodic batches as further frames decode so playback starts without
/// waiting for long animations to finish decoding.
pub fn decode_animation_progressive(
    path: &Path,
    max_edge: u32,
    cancel: &CancelToken,
    on_progress: &mut dyn FnMut(AnimationFrames),
) -> Result<AnimationFrames, PreviewError> {
    if cancel.is_cancelled() {
        return Err(PreviewError::Cancelled);
    }
    let metadata = fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(PreviewError::NotRegularFile);
    }
    if metadata.len() > ANIMATION_VIEW_LIMIT {
        return Err(PreviewError::TooLarge {
            limit_bytes: ANIMATION_VIEW_LIMIT,
        });
    }
    let ext = path
        .extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase());
    let file = File::open(path)?;
    let reader = BufReader::new(file);
    let max_edge = max_edge.clamp(64, 1600);

    match ext.as_deref() {
        Some("gif") => collect_frames(gif_frames(reader)?, max_edge, cancel, on_progress),
        Some("webp") => {
            let decoder = WebPDecoder::new(reader)
                .map_err(|error| PreviewError::Decode(format!("invalid WebP: {error}")))?;
            check_canvas(&decoder)?;
            collect_frames(decoder.into_frames(), max_edge, cancel, on_progress)
        }
        _ => Err(PreviewError::Decode("unsupported animation format".into())),
    }
}

/// Refuse a canvas past [`ANIMATION_MAX_PIXELS`] before a frame allocates it.
fn check_canvas(decoder: &impl ImageDecoder) -> Result<(), PreviewError> {
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > ANIMATION_MAX_PIXELS {
        return Err(PreviewError::Decode(format!(
            "animation limited to {ANIMATION_MAX_PIXELS} pixels"
        )));
    }
    Ok(())
}

/// Open the frames of a GIF within the pixel limit.
fn gif_frames(reader: BufReader<File>) -> Result<Frames<'static>, PreviewError> {
    let invalid = |error| PreviewError::Decode(format!("invalid GIF: {error}"));
    let mut decoder = GifDecoder::new(reader).map_err(invalid)?;
    check_canvas(&decoder)?;
    // A frame has a size of its own, which can pass the canvas. The decoder
    // holds the canvas, the frame, and the two composed.
    let mut limits = Limits::no_limits();
    limits.max_alloc = Some(3 * 4 * ANIMATION_MAX_PIXELS);
    decoder.set_limits(limits).map_err(invalid)?;
    Ok(decoder.into_frames())
}

fn collect_frames(
    frames_iter: Frames<'_>,
    max_edge: u32,
    cancel: &CancelToken,
    on_progress: &mut dyn FnMut(AnimationFrames),
) -> Result<AnimationFrames, PreviewError> {
    let mut frames = Vec::new();
    let mut total_bytes = 0usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut complete = true;

    for raw_frame in frames_iter {
        if cancel.is_cancelled() {
            return Err(PreviewError::Cancelled);
        }
        let raw_frame = match raw_frame {
            Ok(frame) => frame,
            Err(error) => {
                if frames.is_empty() {
                    return Err(PreviewError::Decode(format!("animation frame: {error}")));
                }
                break;
            }
        };
        let delay = normalize_delay(raw_frame.delay());
        let rgba = downscale_if_needed(raw_frame.into_buffer(), max_edge);
        let frame_bytes = rgba.as_raw().len();
        if !frames.is_empty()
            && (total_bytes.saturating_add(frame_bytes) > ANIMATION_RAM_LIMIT
                || frames.len() >= MAX_ANIMATION_FRAMES)
        {
            complete = false;
            break;
        }
        if frames.is_empty() {
            width = rgba.width();
            height = rgba.height();
        }
        total_bytes = total_bytes.saturating_add(frame_bytes);
        frames.push(AnimationFrame {
            image: Arc::new(rgba),
            delay,
        });

        let count = frames.len();
        if count == 1 || count == 4 || count.is_multiple_of(12) {
            on_progress(AnimationFrames {
                width,
                height,
                frames: frames.clone(),
                complete: false,
            });
        }
    }

    if frames.is_empty() {
        return Err(PreviewError::Decode("animation contains no frames".into()));
    }

    Ok(AnimationFrames {
        width,
        height,
        frames,
        complete,
    })
}

fn downscale_if_needed(image: RgbaImage, max_edge: u32) -> RgbaImage {
    let (w, h) = image.dimensions();
    let longest = w.max(h);
    if longest <= max_edge || longest == 0 {
        return image;
    }
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "frame dimensions are bounded positive integers"
    )]
    let (new_w, new_h) = {
        let scale = max_edge as f32 / longest as f32;
        (
            ((w as f32 * scale).round() as u32).max(1),
            ((h as f32 * scale).round() as u32).max(1),
        )
    };
    resize(&image, new_w, new_h, FilterType::Triangle)
}

fn normalize_delay(delay: image::Delay) -> Duration {
    let (num, den) = delay.numer_denom_ms();
    let ms = num.checked_div(den).unwrap_or(DEFAULT_DELAY_MS);
    let clamped = if ms < MIN_DELAY_MS {
        DEFAULT_DELAY_MS
    } else {
        ms.min(MAX_DELAY_MS)
    };
    Duration::from_millis(u64::from(clamped))
}

/// Build a valid multi-frame animated GIF in memory for tests.
#[cfg(any(test, feature = "testing"))]
#[must_use]
pub fn synthetic_test_gif(colors: &[[u8; 4]], delay_ms: u16) -> Vec<u8> {
    use image::{Delay, Frame, codecs::gif::GifEncoder};

    let mut out = Vec::new();
    {
        let mut encoder = GifEncoder::new(&mut out);
        let _ = encoder.set_repeat(image::codecs::gif::Repeat::Infinite);
        for &rgba in colors {
            let img = RgbaImage::from_pixel(24, 24, image::Rgba(rgba));
            let frame = Frame::from_parts(
                img,
                0,
                0,
                Delay::from_numer_denom_ms(u32::from(delay_ms), 1),
            );
            let _ = encoder.encode_frame(frame);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use image::{ExtendedColorType, codecs::webp::WebPEncoder};
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn detects_and_decodes_animated_gif_progressively() -> anyhow::Result<()> {
        let dir = tempdir()?;
        let anim_path = dir.path().join("spin.gif");
        let static_path = dir.path().join("still.gif");

        fs::write(
            &anim_path,
            synthetic_test_gif(
                &[
                    [220, 40, 40, 255],
                    [40, 200, 60, 255],
                    [50, 80, 230, 255],
                    [230, 200, 40, 255],
                ],
                80,
            ),
        )?;
        fs::write(
            &static_path,
            synthetic_test_gif(&[[100, 100, 100, 255]], 80),
        )?;

        assert!(is_animated_image(&anim_path));
        assert!(!is_animated_image(&static_path));

        let mut progress_counts = Vec::new();
        let decoded = decode_animation_progressive(
            &anim_path,
            DEFAULT_ANIMATION_MAX_EDGE,
            &CancelToken::new(),
            &mut |partial| progress_counts.push(partial.frames.len()),
        )?;

        assert_eq!(decoded.frames.len(), 4);
        assert!(decoded.complete);
        assert_eq!(progress_counts.first().copied(), Some(1));
        assert!(decoded.frames[0].delay >= Duration::from_millis(20));
        Ok(())
    }

    /// Write a GIF of two 1 by 1 frames on a canvas of `side` pixels an edge.
    fn sparse_gif(side: u16) -> Vec<u8> {
        let mut gif = synthetic_test_gif(&[[0, 0, 0, 255], [255, 255, 255, 255]], 80);
        gif[6..8].copy_from_slice(&side.to_le_bytes());
        gif[8..10].copy_from_slice(&side.to_le_bytes());
        gif
    }

    /// Write an animated WebP of two 1 by 1 frames on a canvas of `side`
    /// pixels an edge.
    fn sparse_webp(side: u32) -> anyhow::Result<Vec<u8>> {
        let chunk = |name: &[u8; 4], body: &[u8]| -> anyhow::Result<Vec<u8>> {
            let mut chunk = name.to_vec();
            chunk.extend(u32::try_from(body.len())?.to_le_bytes());
            chunk.extend(body);
            Ok(chunk)
        };
        let mut still = Vec::new();
        WebPEncoder::new_lossless(&mut still).encode(&[1; 4], 1, 1, ExtendedColorType::Rgba8)?;
        let edge = &(side - 1).to_le_bytes()[..3];
        let frame = [&[0; 12][..], &[80, 0, 0, 0], &still[12..]].concat();
        let body = [
            b"WEBP".to_vec(),
            chunk(b"VP8X", &[&[2, 0, 0, 0], edge, edge].concat())?,
            chunk(b"ANIM", &[0; 6])?,
            chunk(b"ANMF", &frame)?,
            chunk(b"ANMF", &frame)?,
        ];
        chunk(b"RIFF", &body.concat())
    }

    #[test]
    fn a_canvas_past_the_pixel_limit_is_refused_before_it_is_allocated() -> anyhow::Result<()> {
        let dir = tempdir()?;
        for (name, small, large) in [
            ("sparse.gif", sparse_gif(32), sparse_gif(8192)),
            ("sparse.webp", sparse_webp(32)?, sparse_webp(32_768)?),
        ] {
            let path = dir.path().join(name);
            let decode = || decode_animation(&path, 800, &CancelToken::new());
            fs::write(&path, small)?;
            assert!(is_animated_image(&path), "{name}");
            assert_eq!(decode()?.frames.len(), 2, "{name}");

            fs::write(&path, large)?;
            assert!(!is_animated_image(&path), "{name}");
            let error = decode().unwrap_err().to_string();
            assert!(error.contains("pixels"), "{name}: {error}");
        }
        Ok(())
    }

    #[test]
    fn normalizes_zero_and_huge_delays() {
        assert_eq!(
            normalize_delay(image::Delay::from_numer_denom_ms(0, 1)),
            Duration::from_millis(100)
        );
        assert_eq!(
            normalize_delay(image::Delay::from_numer_denom_ms(10, 1)),
            Duration::from_millis(100)
        );
        assert_eq!(
            normalize_delay(image::Delay::from_numer_denom_ms(50_000, 1)),
            Duration::from_millis(10_000)
        );
    }
}
