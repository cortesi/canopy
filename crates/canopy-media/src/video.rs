//! Video frame extraction via `ffmpeg` and `ffprobe`, plus a deterministic
//! scripted backend for tests.

use std::{
    fs,
    io::{self, Read},
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, Mutex, PoisonError},
    thread,
    time::{Duration, Instant},
};

use image::RgbaImage;
use serde::Deserialize;

use crate::{CancelToken, PreviewError};

/// File extensions treated as video files.
pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "mkv", "webm", "mov", "avi", "mpg", "mpeg", "m2v", "ts", "m2ts", "mts", "flv",
    "wmv", "ogv", "3gp",
];

/// Default number of equidistant frames extracted when explicit framing is
/// requested without a viewport size.
pub const DEFAULT_VIDEO_FRAMES: usize = 6;

/// Default longest edge of each extracted thumbnail frame, in pixels.
pub const DEFAULT_VIDEO_MAX_EDGE: u32 = 640;

/// Balanced `cols × rows` contact-sheet dimensions chosen to fill a viewport
/// rectangle evenly with no orphan row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BalancedGrid {
    /// Number of columns (`1..=4`).
    pub cols: u32,
    /// Number of rows (`1..=4`).
    pub rows: u32,
}

impl BalancedGrid {
    /// Total number of frame slots (`cols * rows`).
    #[must_use]
    pub const fn total(self) -> usize {
        (self.cols as usize).saturating_mul(self.rows as usize)
    }
}

/// Optional viewport geometry passed to [`VideoExtractor`] so `"auto"` mode
/// picks a balanced `cols × rows` grid for the video's probed aspect ratio.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridViewport {
    /// View pane content width in terminal columns.
    pub cols: u32,
    /// View pane content height in terminal rows.
    pub rows: u32,
    /// Terminal cell height-to-width ratio (typically `2.0`).
    pub cell_aspect: f32,
}

/// Choose a complete, balanced `cols × rows` grid that fills `(view_cols,
/// view_rows)` evenly for frames of display aspect ratio `frame_aspect`
/// (`width / height`) without orphan slots.
#[must_use]
pub fn choose_balanced_grid(
    view_cols: u32,
    view_rows: u32,
    frame_aspect: f32,
    cell_aspect: f32,
    has_header: bool,
) -> BalancedGrid {
    const MARGIN_X: u32 = 1;
    const COL_GAP: u32 = 2;
    const ROW_GAP: u32 = 1;
    const MIN_SLOT_COLS: u32 = 18;
    const MIN_TILE_W: u32 = 10;
    const MIN_TILE_H: u32 = 5;
    const MAX_AUTO_TILE_H: u32 = 12;

    let header_rows = if !has_header || view_rows < 6 {
        0
    } else if view_rows < 14 {
        1
    } else {
        2
    };
    let inner_w = view_cols.saturating_sub(MARGIN_X * 2).max(1);
    let avail_h = view_rows.saturating_sub(header_rows);
    if avail_h < MIN_TILE_H + 1 {
        return BalancedGrid { cols: 1, rows: 1 };
    }
    let aspect = if frame_aspect.is_finite() && frame_aspect > 0.1 {
        frame_aspect
    } else {
        16.0 / 9.0
    };
    let cell_aspect = if cell_aspect.is_finite() && cell_aspect > 0.1 {
        cell_aspect
    } else {
        2.0
    };

    let mut best: Option<(f64, BalancedGrid)> = None;
    for cols in 1..=4u32 {
        let gaps_x = COL_GAP.saturating_mul(cols - 1);
        if cols > 1 && inner_w < cols.saturating_mul(MIN_SLOT_COLS).saturating_add(gaps_x) {
            continue;
        }
        let max_tile_w = inner_w.saturating_sub(gaps_x) / cols;
        if max_tile_w < MIN_TILE_W {
            continue;
        }
        for rows in 1..=4u32 {
            let total = cols.saturating_mul(rows);
            if total > 12 {
                continue;
            }
            let fixed_y = rows.saturating_add(ROW_GAP.saturating_mul(rows - 1));
            if avail_h < fixed_y.saturating_add(rows.saturating_mul(MIN_TILE_H)) {
                continue;
            }
            let max_tile_h = (avail_h.saturating_sub(fixed_y)) / rows;
            #[expect(
                clippy::cast_precision_loss,
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "terminal cell dimensions are small positive integers"
            )]
            let ideal_h = ((max_tile_w as f32) / (aspect * cell_aspect))
                .round()
                .max(1.0) as u32;
            let tile_h = ideal_h.min(max_tile_h).min(MAX_AUTO_TILE_H);
            if tile_h < MIN_TILE_H {
                continue;
            }
            #[expect(
                clippy::cast_precision_loss,
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "terminal cell dimensions are small positive integers"
            )]
            let tile_w = ((tile_h as f32) * aspect * cell_aspect)
                .round()
                .clamp(1.0, max_tile_w as f32) as u32;
            if tile_w < MIN_TILE_W {
                continue;
            }
            let covered = f64::from(total) * f64::from(tile_w) * f64::from(tile_h);
            let canvas = (f64::from(inner_w) * f64::from(avail_h)).max(1.0);
            let weight = match total {
                1 => 0.50,
                2..=3 => 0.85,
                4 => 1.00,
                6 | 8 | 9 => 1.08,
                _ => 1.02,
            };
            let score = (covered / canvas) * weight;
            let grid = BalancedGrid { cols, rows };
            if best
                .as_ref()
                .is_none_or(|(best_score, _)| score > *best_score)
            {
                best = Some((score, grid));
            }
        }
    }

    best.map_or(
        BalancedGrid {
            cols: 1,
            rows: if avail_h >= 12 { 2 } else { 1 },
        },
        |(_, grid)| grid,
    )
}

/// Timeout for one `ffprobe` metadata probe.
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Timeout for extracting one individual thumbnail frame.
const FRAME_TIMEOUT: Duration = Duration::from_secs(5);

/// Overall wall-clock budget across all frames of one video extraction.
const TOTAL_EXTRACT_TIMEOUT: Duration = Duration::from_secs(20);

/// Maximum bytes read from `ffprobe` stdout.
const PROBE_STDOUT_LIMIT: usize = 256 * 1024;

/// Maximum bytes read per frame from `ffmpeg` stdout (8 MiB).
const FRAME_STDOUT_LIMIT: usize = 8 * 1024 * 1024;

/// Stream metadata probed from a video file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VideoInfo {
    /// Total duration in seconds, if known.
    pub duration_secs: Option<f64>,
    /// Video frame width in pixels.
    pub width: Option<u32>,
    /// Video frame height in pixels.
    pub height: Option<u32>,
    /// Video codec short name (for example `"h264"`).
    pub video_codec: Option<String>,
    /// Audio codec short name (for example `"aac"`).
    pub audio_codec: Option<String>,
    /// Average frames per second.
    pub fps: Option<f64>,
    /// Overall bitrate in bits per second.
    pub bit_rate: Option<u64>,
}

impl VideoInfo {
    /// Format a compact single-line metadata header for the video preview pane.
    #[must_use]
    pub fn format_header(&self) -> String {
        let mut parts = Vec::new();
        if let (Some(w), Some(h)) = (self.width, self.height) {
            parts.push(format!("{w}×{h}"));
        }
        if let Some(duration) = self.duration_secs {
            parts.push(format_timestamp(duration));
        }
        match (&self.video_codec, &self.audio_codec) {
            (Some(v), Some(a)) => parts.push(format!("{v} / {a}")),
            (Some(v), None) => parts.push(v.clone()),
            (None, Some(a)) => parts.push(a.clone()),
            (None, None) => {}
        }
        if let Some(fps) = self.fps
            && fps > 0.0
            && fps.is_finite()
        {
            if (fps - fps.round()).abs() < 0.005 {
                parts.push(format!("{:.0} fps", fps.round()));
            } else {
                parts.push(format!("{fps:.2} fps"));
            }
        }
        if let Some(bps) = self.bit_rate
            && bps > 0
        {
            #[expect(
                clippy::cast_precision_loss,
                reason = "bitrate display needs one decimal"
            )]
            let mbps = bps as f64 / 1_000_000.0;
            if mbps >= 1.0 {
                parts.push(format!("{mbps:.1} Mb/s"));
            } else {
                parts.push(format!("{} kb/s", bps / 1000));
            }
        }
        parts.join(" · ")
    }

    /// Return the probed display aspect ratio (`width / height`), if known.
    #[must_use]
    pub fn aspect_ratio(&self) -> Option<f32> {
        let (w, h) = (self.width?, self.height?);
        if w == 0 || h == 0 {
            return None;
        }
        #[expect(clippy::cast_precision_loss, reason = "video dimensions fit f32")]
        let ratio = w as f32 / h as f32;
        (ratio.is_finite() && ratio > 0.1).then_some(ratio)
    }

    /// Format a short footer status string (for example `"04:12 · 1080p"`).
    #[must_use]
    pub fn format_compact(&self) -> String {
        let mut parts = Vec::new();
        if let Some(duration) = self.duration_secs {
            parts.push(format_timestamp(duration));
        }
        if let Some(h) = self.height {
            parts.push(format!("{h}p"));
        }
        parts.join(" · ")
    }
}

/// One extracted video frame and its timestamp.
#[derive(Clone, Debug)]
pub struct VideoFrame {
    /// Timestamp in seconds from the start of the video.
    pub timestamp_secs: f64,
    /// Formatted timestamp caption (for example `"01:15"`).
    pub caption: String,
    /// Decoded RGBA8 thumbnail pixels.
    pub image: RgbaImage,
}

/// Complete video preview: probed stream metadata and equidistant frames.
#[derive(Clone, Debug)]
pub struct VideoStrip {
    /// Probed video metadata.
    pub info: VideoInfo,
    /// Preferred balanced column count chosen for the viewport, if auto-sized.
    pub preferred_cols: Option<u32>,
    /// Extracted frames in chronological order.
    pub frames: Vec<VideoFrame>,
}

/// Progressive update emitted while extracting video thumbnails.
#[derive(Clone, Debug)]
pub enum VideoUpdate {
    /// Probed stream metadata and planned sample timestamps, emitted before
    /// frame decoding begins so the UI can lay out all slots immediately.
    Probed {
        /// Probed stream metadata.
        info: VideoInfo,
        /// Preferred balanced column count chosen for the viewport, if any.
        preferred_cols: Option<u32>,
        /// Planned `(timestamp_secs, formatted_caption)` for every slot.
        slots: Vec<(f64, String)>,
    },
    /// One decoded frame arriving for zero-based slot `index`.
    Frame {
        /// Zero-based slot index matching [`Self::Probed`].
        index: usize,
        /// The decoded thumbnail frame.
        frame: VideoFrame,
    },
}

/// Backend capable of probing a video and extracting equidistant frames.
pub trait VideoExtractor: Send + Sync {
    /// Extract up to `frame_count` equidistant frames from `path`, each scaled
    /// to fit within `max_edge` pixels on its longest edge.
    fn extract(
        &self,
        path: &Path,
        frame_count: usize,
        max_edge: u32,
        cancel: &CancelToken,
    ) -> Result<VideoStrip, PreviewError>;

    /// Extract frames progressively, invoking `on_update` after probing
    /// metadata and as each frame finishes decoding.
    ///
    /// When `frame_count == 0` and `viewport` is supplied, implementations
    /// compute a balanced `cols × rows` rectangle matched to the video's
    /// probed aspect ratio.
    fn extract_progressive(
        &self,
        path: &Path,
        frame_count: usize,
        max_edge: u32,
        viewport: Option<GridViewport>,
        cancel: &CancelToken,
        on_update: &mut dyn FnMut(VideoUpdate),
    ) -> Result<VideoStrip, PreviewError> {
        let (count, preferred_cols) = if frame_count == 0 {
            if let Some(vp) = viewport {
                let grid = choose_balanced_grid(vp.cols, vp.rows, 16.0 / 9.0, vp.cell_aspect, true);
                (grid.total(), Some(grid.cols))
            } else {
                (DEFAULT_VIDEO_FRAMES, Some(3))
            }
        } else {
            (frame_count, None)
        };
        let mut strip = self.extract(path, count, max_edge, cancel)?;
        strip.preferred_cols = preferred_cols;
        on_update(VideoUpdate::Probed {
            info: strip.info.clone(),
            preferred_cols: strip.preferred_cols,
            slots: strip
                .frames
                .iter()
                .map(|frame| (frame.timestamp_secs, frame.caption.clone()))
                .collect(),
        });
        for (index, frame) in strip.frames.iter().enumerate() {
            on_update(VideoUpdate::Frame {
                index,
                frame: frame.clone(),
            });
        }
        Ok(strip)
    }
}

/// Return whether `path` has a recognized video extension (case-insensitive).
#[must_use]
pub fn has_video_extension(path: &Path) -> bool {
    crate::has_extension(path, VIDEO_EXTENSIONS)
}

/// Return whether `path` is a previewable video (matching extension and a
/// regular file). Unlike images, videos have no small file-size ceiling because
/// extraction seeks without reading the whole file into memory.
#[must_use]
pub fn is_previewable_video(path: &Path) -> bool {
    has_video_extension(path) && crate::is_regular_within(path, None)
}

/// Compute `count` equidistant sample timestamps across `duration_secs`.
///
/// Samples at the midpoint of each equal segment `((i + 0.5) / count) * D` so
/// black intro/outro fades at `0` and EOF at `D` are avoided. Very short or
/// durationless clips yield a single timestamp at `0.0`.
#[must_use]
pub fn equidistant_timestamps(duration_secs: Option<f64>, count: usize) -> Vec<f64> {
    let count = count.clamp(1, 16);
    let Some(duration) = duration_secs.filter(|&d| d.is_finite() && d >= 0.5) else {
        return vec![0.0];
    };
    #[expect(clippy::cast_precision_loss, reason = "count is clamped to 1..=16")]
    let denom = count as f64;
    (0..count)
        .map(|i| {
            #[expect(clippy::cast_precision_loss, reason = "i is in 0..16")]
            let pos = (i as f64 + 0.5) / denom;
            pos * duration
        })
        .collect()
}

/// Format a non-negative timestamp in seconds as `MM:SS` or `HH:MM:SS`.
#[must_use]
pub fn format_timestamp(secs: f64) -> String {
    if !secs.is_finite() || secs <= 0.0 {
        return "00:00".to_owned();
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "secs is finite and positive"
    )]
    let total = secs.round() as u64;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

/// External `ffmpeg`/`ffprobe` video extractor with configurable program argv.
#[derive(Clone, Debug, Default)]
pub struct FfmpegVideo {
    ffmpeg: Option<Vec<String>>,
    ffprobe: Option<Vec<String>>,
}

impl FfmpegVideo {
    /// Create an extractor using `ffmpeg` and `ffprobe` from `PATH`, or custom
    /// command argvs when configured by the user.
    #[must_use]
    pub fn new(ffmpeg: Option<Vec<String>>, ffprobe: Option<Vec<String>>) -> Self {
        Self { ffmpeg, ffprobe }
    }

    /// Probe stream metadata via `ffprobe`.
    pub(crate) fn probe_info(
        &self,
        path: &Path,
        cancel: &CancelToken,
    ) -> Result<VideoInfo, PreviewError> {
        self.probe(path, cancel)
    }

    fn probe(&self, path: &Path, cancel: &CancelToken) -> Result<VideoInfo, PreviewError> {
        let mut command = build_command(self.ffprobe.as_deref(), "ffprobe")?;
        command
            .args([
                "-v",
                "error",
                "-show_entries",
                "format=duration,bit_rate:stream=codec_type,codec_name,width,height,avg_frame_rate,sample_aspect_ratio,display_aspect_ratio:stream_tags=rotate:stream_side_data=rotation",
                "-of",
                "json",
                "--",
            ])
            .arg(path);
        let output = run_bounded(
            command,
            PROBE_TIMEOUT,
            PROBE_STDOUT_LIMIT,
            cancel,
            "ffprobe",
        )?;
        let parsed: FfprobeOutput = serde_json::from_slice(&output)
            .map_err(|error| PreviewError::Decode(format!("ffprobe output: {error}")))?;
        Ok(parsed.into_info())
    }

    fn extract_single(
        &self,
        path: &Path,
        ts: f64,
        max_edge: u32,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> Result<RgbaImage, PreviewError> {
        let mut command = build_command(self.ffmpeg.as_deref(), "ffmpeg")?;
        // Normalize non-square pixels (SAR) to square pixels first, then scale
        // down with Lanczos preserving exact display aspect ratio.
        let scale = format!(
            "scale='max(2,trunc(iw*sar/2)*2)':'max(2,trunc(ih/2)*2)':flags=lanczos,setsar=1,scale='if(gt(iw,ih),min({max_edge},iw),-2)':'if(gt(iw,ih),-2,min({max_edge},ih))':flags=lanczos"
        );
        command
            .args(["-nostdin", "-v", "error", "-ss", &format!("{ts:.3}"), "-i"])
            .arg(path)
            .args([
                "-frames:v",
                "1",
                "-vf",
                &scale,
                "-f",
                "image2pipe",
                "-vcodec",
                "png",
                "-",
            ]);
        let bytes = run_bounded(command, timeout, FRAME_STDOUT_LIMIT, cancel, "ffmpeg")?;
        if bytes.is_empty() {
            return Err(PreviewError::Decode("ffmpeg produced no frame".into()));
        }
        let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
            .map_err(|error| PreviewError::Decode(format!("PNG frame decode: {error}")))?;
        Ok(decoded.into_rgba8())
    }
}

impl VideoExtractor for FfmpegVideo {
    fn extract(
        &self,
        path: &Path,
        frame_count: usize,
        max_edge: u32,
        cancel: &CancelToken,
    ) -> Result<VideoStrip, PreviewError> {
        self.extract_progressive(path, frame_count, max_edge, None, cancel, &mut |_| {})
    }

    fn extract_progressive(
        &self,
        path: &Path,
        frame_count: usize,
        max_edge: u32,
        viewport: Option<GridViewport>,
        cancel: &CancelToken,
        on_update: &mut dyn FnMut(VideoUpdate),
    ) -> Result<VideoStrip, PreviewError> {
        if cancel.is_cancelled() {
            return Err(PreviewError::Cancelled);
        }
        let metadata = fs::metadata(path)?;
        if !metadata.is_file() {
            return Err(PreviewError::NotRegularFile);
        }
        let max_edge = max_edge.clamp(64, 1280);
        let overall_deadline = Instant::now() + TOTAL_EXTRACT_TIMEOUT;

        let info = match self.probe(path, cancel) {
            Ok(info) => info,
            Err(PreviewError::ToolMissing(tool)) => return Err(PreviewError::ToolMissing(tool)),
            Err(PreviewError::Cancelled) => return Err(PreviewError::Cancelled),
            Err(_) => VideoInfo::default(),
        };
        if cancel.is_cancelled() {
            return Err(PreviewError::Cancelled);
        }

        let (target_count, preferred_cols) = if frame_count == 0 {
            if let Some(vp) = viewport {
                let grid = choose_balanced_grid(
                    vp.cols,
                    vp.rows,
                    info.aspect_ratio().unwrap_or(16.0 / 9.0),
                    vp.cell_aspect,
                    !info.format_header().is_empty(),
                );
                (grid.total(), Some(grid.cols))
            } else {
                (DEFAULT_VIDEO_FRAMES, Some(3))
            }
        } else {
            (frame_count, None)
        };

        let timestamps = equidistant_timestamps(info.duration_secs, target_count);
        let slots: Vec<(f64, String)> = timestamps
            .iter()
            .map(|&ts| (ts, format_timestamp(ts)))
            .collect();
        on_update(VideoUpdate::Probed {
            info: info.clone(),
            preferred_cols,
            slots: slots.clone(),
        });

        let mut frames = Vec::with_capacity(slots.len());
        for (index, (ts, caption)) in slots.into_iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(PreviewError::Cancelled);
            }
            let remaining = overall_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                if frames.is_empty() {
                    return Err(PreviewError::Timeout("ffmpeg"));
                }
                break;
            }
            let timeout = remaining.min(FRAME_TIMEOUT);
            match self.extract_single(path, ts, max_edge, timeout, cancel) {
                Ok(image) => {
                    let frame = VideoFrame {
                        timestamp_secs: ts,
                        caption,
                        image,
                    };
                    on_update(VideoUpdate::Frame {
                        index,
                        frame: frame.clone(),
                    });
                    frames.push(frame);
                }
                Err(PreviewError::ToolMissing(tool)) => {
                    return Err(PreviewError::ToolMissing(tool));
                }
                Err(PreviewError::Cancelled) => return Err(PreviewError::Cancelled),
                Err(_) => {}
            }
        }

        if frames.is_empty() {
            return Err(PreviewError::Decode(
                "could not extract any video frames".into(),
            ));
        }
        Ok(VideoStrip {
            info,
            preferred_cols,
            frames,
        })
    }
}

/// Build a [`Command`] from an optional custom argv or default binary name.
pub(crate) fn build_command(
    argv: Option<&[String]>,
    default_program: &'static str,
) -> Result<Command, PreviewError> {
    match argv {
        Some([program, rest @ ..]) if !program.trim().is_empty() => {
            let mut command = Command::new(program);
            command.args(rest);
            Ok(command)
        }
        Some(_) => Err(PreviewError::ToolMissing(default_program)),
        None => Ok(Command::new(default_program)),
    }
}

/// Spawn `command` with bounded stdout, a hard wall-clock timeout, and
/// immediate kill on `cancel`.
fn run_bounded(
    mut command: Command,
    timeout: Duration,
    max_stdout: usize,
    cancel: &CancelToken,
    tool: &'static str,
) -> Result<Vec<u8>, PreviewError> {
    if cancel.is_cancelled() {
        return Err(PreviewError::Cancelled);
    }
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                PreviewError::ToolMissing(tool)
            } else {
                PreviewError::Io(error)
            }
        })?;

    let child = Arc::new(Mutex::new(Some(child)));
    let stdout = {
        let mut guard = child.lock().unwrap_or_else(PoisonError::into_inner);
        guard
            .as_mut()
            .and_then(|c| c.stdout.take())
            .ok_or_else(|| PreviewError::Decode(format!("{tool} stdout unavailable")))?
    };

    // Kill the child immediately if the caller cancels.
    let kill_child = Arc::clone(&child);
    cancel.on_cancel(move || {
        let mut guard = kill_child.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(c) = guard.as_mut() {
            let _ = c.kill();
        }
    });

    // Read bounded stdout on a helper thread so the current thread can enforce
    // the deadline timeout without blocking indefinitely.
    let reader = thread::spawn(move || -> io::Result<Vec<u8>> {
        let mut buf = Vec::new();
        stdout.take(max_stdout as u64 + 1).read_to_end(&mut buf)?;
        Ok(buf)
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        if cancel.is_cancelled() {
            kill_and_reap(&child);
            let _ = reader.join();
            return Err(PreviewError::Cancelled);
        }
        let exited = {
            let mut guard = child.lock().unwrap_or_else(PoisonError::into_inner);
            match guard.as_mut() {
                Some(c) => {
                    let status = c.try_wait()?;
                    if status.is_some() {
                        // Drop the reaped handle immediately so CancelToken
                        // hooks do not retain dead Child handles.
                        let _ = guard.take();
                    }
                    status
                }
                None => None,
            }
        };
        if let Some(status) = exited {
            break status;
        }
        if Instant::now() >= deadline {
            kill_and_reap(&child);
            let _ = reader.join();
            return Err(PreviewError::Timeout(tool));
        }
        thread::sleep(Duration::from_millis(10));
    };

    let bytes = reader
        .join()
        .map_err(|_| PreviewError::Decode(format!("{tool} reader panicked")))??;

    if cancel.is_cancelled() {
        return Err(PreviewError::Cancelled);
    }
    if bytes.len() > max_stdout {
        return Err(PreviewError::Decode(format!(
            "{tool} output exceeded limit"
        )));
    }
    if !status.success() {
        return Err(PreviewError::Decode(format!(
            "{tool} exited with status {status}"
        )));
    }
    Ok(bytes)
}

/// Kill and reap the child process if it is still owned.
fn kill_and_reap(child: &Mutex<Option<std::process::Child>>) {
    let mut guard = child.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(mut c) = guard.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

#[derive(Deserialize)]
struct FfprobeOutput {
    #[serde(default)]
    format: Option<FfprobeFormat>,
    #[serde(default)]
    streams: Vec<FfprobeStream>,
}

#[derive(Deserialize)]
struct FfprobeFormat {
    duration: Option<String>,
    bit_rate: Option<String>,
}

#[derive(Deserialize)]
struct FfprobeStream {
    codec_type: Option<String>,
    codec_name: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    avg_frame_rate: Option<String>,
    sample_aspect_ratio: Option<String>,
    display_aspect_ratio: Option<String>,
    #[serde(default)]
    tags: Option<FfprobeTags>,
    #[serde(default)]
    side_data_list: Vec<FfprobeSideData>,
}

#[derive(Deserialize)]
struct FfprobeTags {
    rotate: Option<String>,
}

#[derive(Deserialize)]
struct FfprobeSideData {
    rotation: Option<serde_json::Value>,
}

impl FfprobeOutput {
    fn into_info(self) -> VideoInfo {
        let mut info = VideoInfo::default();
        if let Some(format) = self.format {
            info.duration_secs = format
                .duration
                .as_deref()
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|d| d.is_finite() && *d >= 0.0);
            info.bit_rate = format
                .bit_rate
                .as_deref()
                .and_then(|s| s.parse::<u64>().ok());
        }
        for stream in self.streams {
            match stream.codec_type.as_deref() {
                Some("video") if info.video_codec.is_none() => {
                    let rotation = stream_rotation_degrees(&stream);
                    let (dw, dh) = effective_display_dimensions(
                        stream.width,
                        stream.height,
                        stream.sample_aspect_ratio.as_deref(),
                        stream.display_aspect_ratio.as_deref(),
                        rotation,
                    );
                    info.video_codec = stream.codec_name;
                    info.width = dw;
                    info.height = dh;
                    info.fps = stream.avg_frame_rate.as_deref().and_then(parse_ratio);
                }
                Some("audio") if info.audio_codec.is_none() => {
                    info.audio_codec = stream.codec_name;
                }
                _ => {}
            }
        }
        info
    }
}

/// Extract clockwise/counter-clockwise rotation degrees from stream side data
/// or legacy `tags.rotate`.
fn stream_rotation_degrees(stream: &FfprobeStream) -> i32 {
    for entry in &stream.side_data_list {
        if let Some(val) = &entry.rotation {
            if let Some(deg) = val.as_i64() {
                return i32::try_from(deg).unwrap_or(0);
            }
            if let Some(deg) = val.as_f64() {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "rotation degrees are small angles"
                )]
                return deg.round() as i32;
            }
            if let Some(deg) = val.as_str().and_then(|s| s.parse::<f64>().ok()) {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "rotation degrees are small angles"
                )]
                return deg.round() as i32;
            }
        }
    }
    stream
        .tags
        .as_ref()
        .and_then(|tags| tags.rotate.as_deref())
        .and_then(|s| s.parse::<i32>().ok())
        .unwrap_or(0)
}

/// Parse an `ffprobe` aspect ratio string such as `"32:27"` or `"16:9"`.
fn parse_colon_ratio(text: &str) -> Option<f64> {
    let (num, den) = text.split_once(':')?;
    let num = num.parse::<f64>().ok()?;
    let den = den.parse::<f64>().ok()?;
    if num <= 0.0 || den <= 0.0 || !num.is_finite() || !den.is_finite() {
        return None;
    }
    let ratio = num / den;
    (ratio > 0.05 && ratio < 20.0).then_some(ratio)
}

/// Compute square-pixel post-rotation display dimensions `(width, height)`
/// from coded stream dimensions, SAR/DAR, and rotation metadata.
fn effective_display_dimensions(
    width: Option<u32>,
    height: Option<u32>,
    sar: Option<&str>,
    dar: Option<&str>,
    rotation_deg: i32,
) -> (Option<u32>, Option<u32>) {
    let (Some(w), Some(h)) = (width, height) else {
        return (width, height);
    };
    if w == 0 || h == 0 {
        return (Some(w), Some(h));
    }
    let (mut dw, mut dh) = (f64::from(w), f64::from(h));
    if let Some(sar) = sar.and_then(parse_colon_ratio) {
        if (sar - 1.0).abs() > 0.005 {
            if sar > 1.0 {
                dw *= sar;
            } else {
                dh /= sar;
            }
        }
    } else if let Some(dar) = dar.and_then(parse_colon_ratio) {
        let coded_ar = dw / dh;
        if (dar - coded_ar).abs() / coded_ar > 0.005 {
            if dar > coded_ar {
                dw = dh * dar;
            } else {
                dh = dw / dar;
            }
        }
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "display dimensions are positive bounded integers"
    )]
    let (mut out_w, mut out_h) = (dw.round().max(2.0) as u32, dh.round().max(2.0) as u32);
    if rotation_deg.rem_euclid(180) == 90 {
        std::mem::swap(&mut out_w, &mut out_h);
    }
    (Some(out_w), Some(out_h))
}

/// Parse an `ffprobe` rational frame rate string such as `"30000/1001"`.
fn parse_ratio(text: &str) -> Option<f64> {
    let (num, den) = text.split_once('/')?;
    let num = num.parse::<f64>().ok()?;
    let den = den.parse::<f64>().ok()?;
    if den <= 0.0 || !num.is_finite() || !den.is_finite() {
        return None;
    }
    let ratio = num / den;
    (ratio > 0.0 && ratio.is_finite()).then_some(ratio)
}

/// Deterministic in-memory video extractor for tests and headless automation
/// that do not invoke `ffmpeg`.
#[cfg(any(test, feature = "testing"))]
#[derive(Clone, Debug)]
pub struct ScriptedVideo {
    /// Duration reported for every video file.
    pub duration_secs: f64,
    /// Optional error message to simulate failures or missing `ffmpeg`.
    pub error: Option<String>,
}

#[cfg(any(test, feature = "testing"))]
impl Default for ScriptedVideo {
    fn default() -> Self {
        Self {
            duration_secs: 100.0,
            error: None,
        }
    }
}

#[cfg(any(test, feature = "testing"))]
impl VideoExtractor for ScriptedVideo {
    fn extract(
        &self,
        path: &Path,
        frame_count: usize,
        _max_edge: u32,
        cancel: &CancelToken,
    ) -> Result<VideoStrip, PreviewError> {
        if cancel.is_cancelled() {
            return Err(PreviewError::Cancelled);
        }
        let metadata = fs::metadata(path)?;
        if !metadata.is_file() {
            return Err(PreviewError::NotRegularFile);
        }
        if let Some(message) = &self.error {
            return Err(PreviewError::Decode(message.clone()));
        }
        let timestamps = equidistant_timestamps(Some(self.duration_secs), frame_count);
        let palette: [[u8; 4]; 5] = [
            [220, 60, 60, 255],
            [60, 180, 75, 255],
            [65, 105, 225, 255],
            [235, 190, 50, 255],
            [170, 80, 210, 255],
        ];
        let frames = timestamps
            .into_iter()
            .enumerate()
            .map(|(i, ts)| {
                let color = image::Rgba(palette[i % palette.len()]);
                let image = RgbaImage::from_pixel(64, 36, color);
                VideoFrame {
                    timestamp_secs: ts,
                    caption: format_timestamp(ts),
                    image,
                }
            })
            .collect();
        Ok(VideoStrip {
            info: VideoInfo {
                duration_secs: Some(self.duration_secs),
                width: Some(1280),
                height: Some(720),
                video_codec: Some("h264".into()),
                audio_codec: Some("aac".into()),
                fps: Some(30.0),
                bit_rate: Some(2_500_000),
            },
            preferred_cols: None,
            frames,
        })
    }
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn equidistant_timestamps_hit_segment_midpoints() {
        let ts = equidistant_timestamps(Some(100.0), 5);
        assert_eq!(ts.len(), 5);
        for (actual, expected) in ts.iter().zip([10.0, 30.0, 50.0, 70.0, 90.0]) {
            assert!((actual - expected).abs() < 1e-6, "{actual} != {expected}");
        }
        assert_eq!(equidistant_timestamps(Some(100.0), 1), vec![50.0]);
        assert_eq!(equidistant_timestamps(Some(0.2), 5), vec![0.0]);
        assert_eq!(equidistant_timestamps(None, 5), vec![0.0]);
    }

    #[test]
    fn formats_timestamps_and_headers() {
        assert_eq!(format_timestamp(0.0), "00:00");
        assert_eq!(format_timestamp(75.0), "01:15");
        assert_eq!(format_timestamp(3661.0), "1:01:01");

        let info = VideoInfo {
            duration_secs: Some(252.0),
            width: Some(1920),
            height: Some(1080),
            video_codec: Some("h264".into()),
            audio_codec: Some("aac".into()),
            fps: Some(30000.0 / 1001.0),
            bit_rate: Some(4_200_000),
        };
        assert_eq!(
            info.format_header(),
            "1920×1080 · 04:12 · h264 / aac · 29.97 fps · 4.2 Mb/s"
        );
        assert_eq!(info.format_compact(), "04:12 · 1080p");
    }

    #[test]
    fn missing_ffmpeg_reports_tool_missing() -> anyhow::Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("clip.mp4");
        fs::write(&path, b"dummy")?;
        let video = FfmpegVideo::new(
            Some(vec!["canopy-nonexistent-ffmpeg-binary".into()]),
            Some(vec!["canopy-nonexistent-ffprobe-binary".into()]),
        );
        let err = video
            .extract(&path, 5, 320, &CancelToken::new())
            .unwrap_err();
        assert!(matches!(err, PreviewError::ToolMissing(_)), "{err:?}");
        Ok(())
    }

    #[test]
    fn scripted_video_produces_requested_frame_count() -> anyhow::Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("movie.mpg");
        fs::write(&path, b"stub")?;
        let strip = ScriptedVideo::default().extract(&path, 5, 320, &CancelToken::new())?;
        assert_eq!(strip.frames.len(), 5);
        assert_eq!(strip.frames[0].caption, "00:10");
        assert_eq!(strip.frames[4].caption, "01:30");
        Ok(())
    }

    #[test]
    fn ffmpeg_end_to_end_when_available() -> anyhow::Result<()> {
        // Generate a tiny 2-second synthetic MP4 only if ffmpeg is installed.
        let available = Command::new("ffmpeg")
            .arg("-version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if !available {
            return Ok(());
        }
        let dir = tempdir()?;
        let path = dir.path().join("test.mp4");
        let status = Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=2:size=160x90:rate=10",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        assert!(status.success(), "synthetic testsrc mp4 generation failed");

        let mut events = Vec::new();
        let strip = FfmpegVideo::default().extract_progressive(
            &path,
            5,
            160,
            None,
            &CancelToken::new(),
            &mut |update| match update {
                VideoUpdate::Probed { slots, .. } => events.push(("probed", slots.len())),
                VideoUpdate::Frame { index, .. } => events.push(("frame", index)),
            },
        )?;
        assert_eq!(strip.frames.len(), 5);
        assert_eq!(
            events,
            vec![
                ("probed", 5),
                ("frame", 0),
                ("frame", 1),
                ("frame", 2),
                ("frame", 3),
                ("frame", 4),
            ]
        );
        assert_eq!(strip.info.width, Some(160));
        assert_eq!(strip.info.height, Some(90));
        assert!(
            strip
                .frames
                .iter()
                .all(|f| f.image.width() == 160 && f.image.height() == 90)
        );
        Ok(())
    }

    #[test]
    fn balanced_grid_fills_complete_rectangles_without_orphans() {
        let wide = choose_balanced_grid(110, 32, 16.0 / 9.0, 2.0, true);
        assert_eq!(wide, BalancedGrid { cols: 3, rows: 2 });
        assert_eq!(wide.total(), 6);

        let medium = choose_balanced_grid(64, 24, 16.0 / 9.0, 2.0, true);
        assert_eq!(medium, BalancedGrid { cols: 2, rows: 2 });
        assert_eq!(medium.total(), 4);

        let portrait = choose_balanced_grid(110, 32, 9.0 / 16.0, 2.0, true);
        assert!(portrait.cols >= 3 && portrait.total() >= 4, "{portrait:?}");

        let narrow = choose_balanced_grid(28, 24, 16.0 / 9.0, 2.0, true);
        assert_eq!(narrow.cols, 1);
        assert!(narrow.rows >= 2, "{narrow:?}");
    }

    #[test]
    fn display_dimensions_apply_sar_and_rotation() {
        // Anamorphic 16:9 DVD/MPEG (720x480 with SAR 32:27 -> 853x480).
        let (w, h) = effective_display_dimensions(Some(720), Some(480), Some("32:27"), None, 0);
        assert_eq!((w, h), (Some(853), Some(480)));

        // Portrait phone recording (1920x1080 rotated -90 -> 1080x1920).
        let (w, h) = effective_display_dimensions(Some(1920), Some(1080), Some("1:1"), None, -90);
        assert_eq!((w, h), (Some(1080), Some(1920)));

        // DAR fallback when SAR is absent.
        let (w, h) = effective_display_dimensions(Some(720), Some(480), None, Some("16:9"), 0);
        assert_eq!((w, h), (Some(853), Some(480)));
    }
}
