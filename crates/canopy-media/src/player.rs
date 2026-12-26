//! Streaming A/V video playback backed by dual-pipe `ffmpeg` + `cpal` audio
//! master clock (plus a deterministic scripted player for tests and headless
//! automation).

use std::{
    io::Read as _,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use canopy_fileselect::PlaybackAudio;
use image::RgbaImage;

use crate::{
    CancelToken, PreviewError, VideoInfo,
    audio_out::{AudioOutput, volume_milli},
    video::{FfmpegVideo, build_command},
};

/// One decoded video frame ready for presentation.
#[derive(Clone, Debug)]
pub struct PlaybackFrame {
    /// Decoded RGBA8 pixels sized for the active viewport.
    pub image: Arc<RgbaImage>,
    /// Presentation timestamp in seconds from the start of the media file.
    pub pts_secs: f64,
}

/// Snapshot of a live playback session's state for the transport bar and
/// footer.
#[derive(Clone, Debug, PartialEq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "transport snapshot mirrors independent boolean playback flags"
)]
pub struct PlaybackStatus {
    /// True while playing (false when paused or ended).
    pub playing: bool,
    /// Current playback position in seconds.
    pub position_secs: f64,
    /// Total duration in seconds, if known.
    pub duration_secs: Option<f64>,
    /// True when audio is muted.
    pub muted: bool,
    /// True when the clip has an active audio output stream.
    pub has_audio: bool,
    /// Output volume in `0.0..=1.0`.
    pub volume: f32,
    /// True once playback reached the end of the clip.
    pub ended: bool,
    /// Fatal playback error, if decoding failed.
    pub error: Option<String>,
}

/// Request parameters for opening a playback session.
#[derive(Clone, Copy, Debug)]
pub struct PlaybackSpec {
    /// Mute and volume for the first audio sample.
    pub audio: PlaybackAudio,
    /// Starting timestamp in seconds.
    pub start_secs: f64,
    /// Maximum output frame width in pixels.
    pub max_width: u32,
    /// Maximum output frame height in pixels.
    pub max_height: u32,
    /// Maximum target frames per second.
    pub max_fps: u32,
    /// Whether audio output should be opened when the clip has an audio track.
    pub enable_audio: bool,
}

impl Default for PlaybackSpec {
    fn default() -> Self {
        Self {
            audio: PlaybackAudio::default(),
            start_secs: 0.0,
            max_width: 960,
            max_height: 540,
            max_fps: 30,
            enable_audio: true,
        }
    }
}

/// Control surface for an active video playback session.
pub trait MediaSession: Send {
    /// Take the newest decoded frame if one has arrived since the last call.
    fn take_frame(&mut self) -> Option<PlaybackFrame>;

    /// Return the current playback status snapshot.
    fn status(&self) -> PlaybackStatus;

    /// Toggle between playing and paused.
    fn toggle_pause(&mut self);

    /// Explicitly pause or resume playback.
    fn set_paused(&mut self, paused: bool);

    /// Seek to an absolute timestamp in seconds.
    fn seek(&mut self, target_secs: f64);

    /// Seek relatively by `delta_secs` (clamped to `0..=duration`).
    fn seek_by(&mut self, delta_secs: f64) {
        let status = self.status();
        let target = (status.position_secs + delta_secs).max(0.0);
        let clamped = status.duration_secs.map_or(target, |d| target.min(d));
        self.seek(clamped);
    }

    /// Step backward/forward by `delta` frames while paused.
    fn step_frame(&mut self, delta: i32);

    /// Toggle audio mute.
    fn toggle_mute(&mut self);

    /// Set output volume (`0.0..=1.0`).
    fn set_volume(&mut self, volume: f32);

    /// Stop playback and release all subprocesses and audio handles.
    fn stop(&mut self);
}

/// Factory that creates [`MediaSession`]s for video files.
pub trait VideoPlayerFactory: Send + Sync {
    /// Open a streaming playback session for `path`, invoking `wake` whenever
    /// a new frame or state change is ready for the UI.
    fn open(
        &self,
        path: &Path,
        spec: PlaybackSpec,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Box<dyn MediaSession>, PreviewError>;
}

/// Real `ffmpeg` + `cpal` streaming video player factory.
#[derive(Clone, Debug, Default)]
pub struct FfmpegVideoPlayer {
    ffmpeg: Option<Vec<String>>,
    ffprobe: Option<Vec<String>>,
}

impl FfmpegVideoPlayer {
    /// Create a player factory using configured `ffmpeg`/`ffprobe` argvs (or
    /// `PATH` defaults when `None`).
    #[must_use]
    pub fn new(ffmpeg: Option<Vec<String>>, ffprobe: Option<Vec<String>>) -> Self {
        Self { ffmpeg, ffprobe }
    }
}

impl VideoPlayerFactory for FfmpegVideoPlayer {
    fn open(
        &self,
        path: &Path,
        spec: PlaybackSpec,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Box<dyn MediaSession>, PreviewError> {
        let prober = FfmpegVideo::new(self.ffmpeg.clone(), self.ffprobe.clone());
        let info = prober
            .probe_info(path, &CancelToken::new())
            .unwrap_or_default();
        let session =
            FfmpegSession::start(path.to_path_buf(), self.ffmpeg.clone(), info, spec, wake);
        Ok(Box::new(session))
    }
}

/// Monotonic wall clock fallback when a clip has no audio track or no audio
/// output device is available.
struct WallClock {
    base_secs: f64,
    started_at: Option<Instant>,
}

impl WallClock {
    fn new(start_secs: f64, playing: bool) -> Self {
        Self {
            base_secs: start_secs.max(0.0),
            started_at: playing.then(Instant::now),
        }
    }

    fn pts_secs(&self) -> f64 {
        self.started_at.map_or(self.base_secs, |at| {
            self.base_secs + at.elapsed().as_secs_f64()
        })
    }

    fn set_paused(&mut self, paused: bool) {
        if paused {
            if let Some(at) = self.started_at.take() {
                self.base_secs += at.elapsed().as_secs_f64();
            }
        } else if self.started_at.is_none() {
            self.started_at = Some(Instant::now());
        }
    }

    fn reset(&mut self, target_secs: f64, playing: bool) {
        self.base_secs = target_secs.max(0.0);
        self.started_at = playing.then(Instant::now);
    }
}

struct SharedSessionState {
    latest_frame: Mutex<Option<PlaybackFrame>>,
    wall_clock: Mutex<WallClock>,
    paused: AtomicBool,
    muted: AtomicBool,
    volume_milli: AtomicU32,
    ended: AtomicBool,
    error: Mutex<Option<String>>,
}

struct ActiveStreams {
    cancel: CancelToken,
    video_thread: Option<JoinHandle<()>>,
    audio_thread: Option<JoinHandle<()>>,
}

impl ActiveStreams {
    fn shutdown(&mut self) {
        self.cancel.cancel();
        if let Some(handle) = self.video_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.audio_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ActiveStreams {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Quiet interval after the last scrub seek before resuming full-quality A/V
/// playback streams at the settled position. Longer than typical OS key-repeat
/// intervals (~30–120ms) so holding `l`/`h` stays in live scrub mode without
/// restarting audio, yet short enough to resume crisply upon release.
const SCRUB_SETTLE_DELAY: Duration = Duration::from_millis(160);

/// Seeks arriving within this window of the previous seek are treated as
/// continuous scrubbing (covering both ~33ms repeats and macOS ~250–450ms
/// initial key-repeat delay) and use fast keyframe-only frame grabs.
const RAPID_SCRUB_WINDOW: Duration = Duration::from_millis(500);

/// Pending seek request handled asynchronously by the scrub worker thread.
#[derive(Clone, Copy, Debug)]
struct ScrubRequest {
    target_secs: f64,
    generation: u64,
    /// When true, prefer fast keyframe-only single-frame grabs so live frames
    /// keep updating at ~15–20 fps while holding a seek key.
    fast_keyframe: bool,
    /// When true, skip the settle delay and start full A/V streams right away
    /// (used for restarting from `0.0` at EOF).
    settle_immediately: bool,
}

struct ScrubState {
    pending: Option<ScrubRequest>,
    previewed_generation: u64,
    last_request_at: Option<Instant>,
    active_streams: Option<ActiveStreams>,
    /// Cancelled streams queued for background reaping so the UI thread never
    /// blocks on `Child::wait()` or `JoinHandle::join()` during seeks.
    retired_streams: Vec<ActiveStreams>,
    generation: u64,
    shutdown: bool,
}

struct ScrubControl {
    state: Mutex<ScrubState>,
    wake_cv: Condvar,
    /// Cancelled only on session shutdown so an in-flight scrub frame grab is
    /// allowed to finish and display while newer seeks accumulate, avoiding
    /// frame starvation when holding `l` or `h`.
    shutdown_cancel: CancelToken,
}

#[derive(Clone)]
struct StreamSpawnConfig {
    path: PathBuf,
    ffmpeg: Option<Vec<String>>,
    width: u32,
    height: u32,
    fps: f64,
    duration_secs: Option<f64>,
    shared: Arc<SharedSessionState>,
    audio: Option<Arc<AudioOutput>>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl StreamSpawnConfig {
    fn spawn_av_streams(&self, start_secs: f64) -> ActiveStreams {
        self.shared.ended.store(false, Ordering::Release);
        *self
            .shared
            .error
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        let playing = !self.shared.paused.load(Ordering::Acquire);
        self.shared
            .wall_clock
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .reset(start_secs, playing);
        if let Some(audio) = &self.audio {
            audio.reset_for_seek(start_secs);
            audio.set_paused(!playing);
        }

        let cancel = CancelToken::new();

        // Spawn audio decoder thread when an audio output stream is open.
        let audio_thread = self.audio.as_ref().map(|audio| {
            let path = self.path.clone();
            let ffmpeg = self.ffmpeg.clone();
            let writer = audio.writer();
            let rate = audio.sample_rate();
            let cancel_audio = cancel.clone();
            thread::Builder::new()
                .name("canopy-audio-decode".into())
                .spawn(move || {
                    run_audio_pipe(
                        &path,
                        ffmpeg.as_deref(),
                        start_secs,
                        rate,
                        &writer,
                        &cancel_audio,
                    );
                })
                .expect("spawn audio decoder thread")
        });

        // Spawn video decoder thread.
        let path = self.path.clone();
        let ffmpeg = self.ffmpeg.clone();
        let width = self.width;
        let height = self.height;
        let fps = self.fps;
        let shared = Arc::clone(&self.shared);
        let audio_clock = self.audio.as_ref().map(Arc::clone);
        let wake = Arc::clone(&self.wake);
        let cancel_video = cancel.clone();
        let video_thread = thread::Builder::new()
            .name("canopy-video-decode".into())
            .spawn(move || {
                run_video_pipe(&VideoPipeArgs {
                    path: &path,
                    ffmpeg: ffmpeg.as_deref(),
                    start_secs,
                    width,
                    height,
                    fps,
                    shared: &shared,
                    audio_clock: audio_clock.as_deref(),
                    wake: &wake,
                    cancel: &cancel_video,
                });
            })
            .expect("spawn video decoder thread");

        ActiveStreams {
            cancel,
            video_thread: Some(video_thread),
            audio_thread,
        }
    }
}

struct FfmpegSession {
    info: VideoInfo,
    fps: f64,
    wake: Arc<dyn Fn() + Send + Sync>,
    shared: Arc<SharedSessionState>,
    audio: Option<Arc<AudioOutput>>,
    control: Arc<ScrubControl>,
    scrub_worker: Option<JoinHandle<()>>,
    last_seek_at: Option<Instant>,
}

impl FfmpegSession {
    fn start(
        path: PathBuf,
        ffmpeg: Option<Vec<String>>,
        info: VideoInfo,
        spec: PlaybackSpec,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let (width, height) = fit_even_dimensions(
            info.width.unwrap_or(640),
            info.height.unwrap_or(360),
            spec.max_width.clamp(64, 2048),
            spec.max_height.clamp(64, 2048),
        );
        let source_fps = info
            .fps
            .filter(|f| f.is_finite() && *f >= 1.0)
            .unwrap_or(24.0);
        let fps = source_fps.min(f64::from(spec.max_fps.clamp(1, 60)));
        let start_secs = info
            .duration_secs
            .map_or(spec.start_secs.max(0.0), |d| spec.start_secs.clamp(0.0, d));

        let audio = if spec.enable_audio && info.audio_codec.is_some() {
            AudioOutput::open(start_secs, spec.audio).ok().map(Arc::new)
        } else {
            None
        };

        let shared = Arc::new(SharedSessionState {
            latest_frame: Mutex::new(None),
            wall_clock: Mutex::new(WallClock::new(start_secs, true)),
            paused: AtomicBool::new(false),
            muted: AtomicBool::new(spec.audio.muted),
            volume_milli: AtomicU32::new(volume_milli(spec.audio.volume)),
            ended: AtomicBool::new(false),
            error: Mutex::new(None),
        });

        let spawn_cfg = StreamSpawnConfig {
            path,
            ffmpeg,
            width,
            height,
            fps,
            duration_secs: info.duration_secs,
            shared: Arc::clone(&shared),
            audio: audio.as_ref().map(Arc::clone),
            wake: Arc::clone(&wake),
        };
        let initial_streams = spawn_cfg.spawn_av_streams(start_secs);
        let control = Arc::new(ScrubControl {
            state: Mutex::new(ScrubState {
                pending: None,
                previewed_generation: 0,
                last_request_at: None,
                active_streams: Some(initial_streams),
                retired_streams: Vec::new(),
                generation: 0,
                shutdown: false,
            }),
            wake_cv: Condvar::new(),
            shutdown_cancel: CancelToken::new(),
        });

        let worker_control = Arc::clone(&control);
        let scrub_worker = thread::Builder::new()
            .name("canopy-video-scrub".into())
            .spawn(move || {
                run_scrub_worker(&spawn_cfg, &worker_control);
            })
            .expect("spawn video scrub worker");

        Self {
            info,
            fps,
            wake,
            shared,
            audio,
            control,
            scrub_worker: Some(scrub_worker),
            last_seek_at: None,
        }
    }

    /// Schedule a non-blocking scrub seek. Cancels any live A/V streams for
    /// background reaping, updates the logical position immediately, and wakes
    /// the scrub worker to emit live preview frames without starving while
    /// keys are held.
    fn request_seek(
        &mut self,
        target_secs: f64,
        allow_fast_keyframe: bool,
        settle_immediately: bool,
    ) {
        let clamped = self
            .info
            .duration_secs
            .map_or(target_secs.max(0.0), |d| target_secs.clamp(0.0, d));
        let now = Instant::now();
        let fast_keyframe = allow_fast_keyframe
            && !settle_immediately
            && self
                .last_seek_at
                .is_some_and(|prev| now.duration_since(prev) <= RAPID_SCRUB_WINDOW);
        self.last_seek_at = if settle_immediately { None } else { Some(now) };

        {
            let mut state = self
                .control
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if state.shutdown {
                return;
            }
            if let Some(old) = state.active_streams.take() {
                old.cancel.cancel();
                state.retired_streams.push(old);
            }
            self.shared.ended.store(false, Ordering::Release);
            *self
                .shared
                .error
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = None;
            self.shared
                .wall_clock
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .reset(clamped, false);
            if let Some(audio) = &self.audio {
                audio.reset_for_seek(clamped);
                audio.set_paused(true);
            }

            // If the user is holding `l` at EOF or `h` at 0.0, keep the
            // settle timer alive without re-decoding the exact same frame.
            let same_target = !settle_immediately
                && state
                    .pending
                    .is_some_and(|req| (req.target_secs - clamped).abs() < 1e-6);
            if same_target {
                state.last_request_at = Some(now);
            } else {
                state.generation = state.generation.wrapping_add(1);
                state.pending = Some(ScrubRequest {
                    target_secs: clamped,
                    generation: state.generation,
                    fast_keyframe,
                    settle_immediately,
                });
                state.last_request_at = Some(now);
            }
            self.control.wake_cv.notify_one();
        }
        (self.wake)();
    }

    fn current_pts(&self) -> f64 {
        if let Some(req) = self
            .control
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pending
        {
            return req.target_secs;
        }
        if let Some(audio) = &self.audio {
            audio.pts_secs()
        } else {
            self.shared
                .wall_clock
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pts_secs()
        }
    }
}

impl Drop for FfmpegSession {
    fn drop(&mut self) {
        self.stop();
    }
}

impl MediaSession for FfmpegSession {
    fn take_frame(&mut self) -> Option<PlaybackFrame> {
        self.shared
            .latest_frame
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    fn status(&self) -> PlaybackStatus {
        let ended = self.shared.ended.load(Ordering::Acquire);
        let paused = self.shared.paused.load(Ordering::Acquire);
        let error = self
            .shared
            .error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        #[expect(clippy::cast_precision_loss, reason = "volume_milli is 0..=1000")]
        let volume = self.shared.volume_milli.load(Ordering::Acquire) as f32 / 1000.0;
        PlaybackStatus {
            playing: !paused && !ended && error.is_none(),
            position_secs: self.current_pts(),
            duration_secs: self.info.duration_secs,
            muted: self.shared.muted.load(Ordering::Acquire),
            has_audio: self.audio.is_some(),
            volume,
            ended,
            error,
        }
    }

    fn toggle_pause(&mut self) {
        if self.shared.ended.load(Ordering::Acquire) {
            self.shared.paused.store(false, Ordering::Release);
            self.request_seek(0.0, false, true);
            return;
        }
        let paused = !self.shared.paused.load(Ordering::Acquire);
        self.set_paused(paused);
    }

    fn set_paused(&mut self, paused: bool) {
        let scrubbing = {
            let state = self
                .control
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            self.shared.paused.store(paused, Ordering::Release);
            state.pending.is_some()
        };
        if !scrubbing {
            self.shared
                .wall_clock
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .set_paused(paused);
            if let Some(audio) = &self.audio {
                audio.set_paused(paused);
            }
        }
        (self.wake)();
    }

    fn seek(&mut self, target_secs: f64) {
        self.request_seek(target_secs, true, false);
    }

    fn step_frame(&mut self, delta: i32) {
        self.set_paused(true);
        let step = f64::from(delta) / self.fps.max(1.0);
        let target = (self.current_pts() + step).max(0.0);
        self.request_seek(target, false, false);
    }

    fn toggle_mute(&mut self) {
        let muted = !self.shared.muted.load(Ordering::Acquire);
        self.shared.muted.store(muted, Ordering::Release);
        if let Some(audio) = &self.audio {
            audio.set_muted(muted);
        }
        (self.wake)();
    }

    fn set_volume(&mut self, volume: f32) {
        let milli = volume_milli(volume);
        self.shared.volume_milli.store(milli, Ordering::Release);
        if let Some(audio) = &self.audio {
            audio.set_volume(milli);
        }
        (self.wake)();
    }

    fn stop(&mut self) {
        if let Some(audio) = &self.audio {
            audio.close();
        }
        self.control.shutdown_cancel.cancel();
        {
            let mut state = self
                .control
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            state.shutdown = true;
            state.pending = None;
            if let Some(old) = state.active_streams.take() {
                old.cancel.cancel();
                state.retired_streams.push(old);
            }
            for retired in &state.retired_streams {
                retired.cancel.cancel();
            }
            self.control.wake_cv.notify_all();
        }
        if let Some(worker) = self.scrub_worker.take() {
            let _ = worker.join();
        }
        let leftover: Vec<ActiveStreams> = {
            let mut state = self
                .control
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut all = std::mem::take(&mut state.retired_streams);
            if let Some(active) = state.active_streams.take() {
                all.push(active);
            }
            all
        };
        for mut stream in leftover {
            stream.shutdown();
        }
        self.audio = None;
    }
}

fn run_scrub_worker(cfg: &StreamSpawnConfig, control: &ScrubControl) {
    loop {
        let work = {
            let mut state = control.state.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if !state.retired_streams.is_empty() {
                    break WorkerStep::Reap(std::mem::take(&mut state.retired_streams));
                }
                if state.shutdown {
                    let active = state.active_streams.take();
                    break WorkerStep::Shutdown(active);
                }
                let Some(req) = state.pending else {
                    state = control
                        .wake_cv
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                    continue;
                };
                if req.settle_immediately {
                    state.pending = None;
                    state.previewed_generation = req.generation;
                    let streams = cfg.spawn_av_streams(req.target_secs);
                    state.active_streams = Some(streams);
                    break WorkerStep::NotifyWake;
                }
                if req.generation != state.previewed_generation {
                    break WorkerStep::GrabPreview(req);
                }
                let elapsed = state
                    .last_request_at
                    .map_or(SCRUB_SETTLE_DELAY, |at| at.elapsed());
                if elapsed >= SCRUB_SETTLE_DELAY {
                    state.pending = None;
                    let streams = cfg.spawn_av_streams(req.target_secs);
                    state.active_streams = Some(streams);
                    break WorkerStep::NotifyWake;
                }
                let remaining = SCRUB_SETTLE_DELAY.checked_sub(elapsed).unwrap();
                let (next, _) = control
                    .wake_cv
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(PoisonError::into_inner);
                state = next;
            }
        };

        match work {
            WorkerStep::Reap(streams) => {
                for mut stream in streams {
                    stream.shutdown();
                }
            }
            WorkerStep::Shutdown(active) => {
                if let Some(mut stream) = active {
                    stream.shutdown();
                }
                break;
            }
            WorkerStep::NotifyWake => {
                (cfg.wake)();
            }
            WorkerStep::GrabPreview(req) => {
                let grab_ts = scrub_grab_timestamp(req.target_secs, cfg.duration_secs);
                let frame = grab_scrub_frame(
                    &cfg.path,
                    cfg.ffmpeg.as_deref(),
                    grab_ts,
                    cfg.width,
                    cfg.height,
                    req.fast_keyframe,
                    &control.shutdown_cancel,
                );
                let should_wake = {
                    let mut state = control.state.lock().unwrap_or_else(PoisonError::into_inner);
                    state.previewed_generation = req.generation;
                    if !state.shutdown
                        && state.active_streams.is_none()
                        && let Some(image) = frame
                    {
                        *cfg.shared
                            .latest_frame
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner) = Some(PlaybackFrame {
                            image,
                            pts_secs: req.target_secs,
                        });
                        true
                    } else {
                        false
                    }
                };
                if should_wake {
                    (cfg.wake)();
                }
            }
        }
    }
}

enum WorkerStep {
    Reap(Vec<ActiveStreams>),
    Shutdown(Option<ActiveStreams>),
    NotifyWake,
    GrabPreview(ScrubRequest),
}

/// Clamp a scrub probe timestamp slightly before EOF when duration is known so
/// seeking to `100%` still produces the final visible frame instead of EOF.
fn scrub_grab_timestamp(target_secs: f64, duration_secs: Option<f64>) -> f64 {
    let clamped = target_secs.max(0.0);
    match duration_secs {
        Some(dur) if dur > 0.25 => clamped.min(dur - 0.25),
        Some(_) => 0.0,
        None => clamped,
    }
}

fn grab_scrub_frame(
    path: &Path,
    ffmpeg: Option<&[String]>,
    target_secs: f64,
    width: u32,
    height: u32,
    fast_keyframe: bool,
    cancel: &CancelToken,
) -> Option<Arc<RgbaImage>> {
    if fast_keyframe {
        if let Some(img) = grab_single_frame(path, ffmpeg, target_secs, width, height, true, cancel)
        {
            return Some(img);
        }
        if cancel.is_cancelled() {
            return None;
        }
    }
    grab_single_frame(path, ffmpeg, target_secs, width, height, false, cancel)
}

fn grab_single_frame(
    path: &Path,
    ffmpeg: Option<&[String]>,
    target_secs: f64,
    width: u32,
    height: u32,
    fast_keyframe: bool,
    cancel: &CancelToken,
) -> Option<Arc<RgbaImage>> {
    let mut command = build_command(ffmpeg, "ffmpeg").ok()?;
    let vf = format!("scale={width}:{height}:flags=fast_bilinear,setsar=1");
    command.args(["-nostdin", "-v", "error"]);
    if fast_keyframe {
        command.args(["-noaccurate_seek", "-skip_frame", "nokey"]);
    }
    command
        .args(["-ss", &format!("{target_secs:.3}"), "-i"])
        .arg(path)
        .args([
            "-an",
            "-frames:v",
            "1",
            "-vf",
            &vf,
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-",
        ]);

    let (child, mut stdout) = spawn_cancellable(command, cancel)?;
    let frame_bytes = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    let mut buf = vec![0u8; frame_bytes];
    let ok = read_exact_or_eof(&mut stdout, &mut buf).is_ok();
    reap_child(&child);
    if !ok || cancel.is_cancelled() {
        return None;
    }
    RgbaImage::from_raw(width, height, buf).map(Arc::new)
}

struct VideoPipeArgs<'a> {
    path: &'a Path,
    ffmpeg: Option<&'a [String]>,
    start_secs: f64,
    width: u32,
    height: u32,
    fps: f64,
    shared: &'a SharedSessionState,
    audio_clock: Option<&'a AudioOutput>,
    wake: &'a Arc<dyn Fn() + Send + Sync>,
    cancel: &'a CancelToken,
}

fn run_video_pipe(args: &VideoPipeArgs<'_>) {
    let Ok(mut command) = build_command(args.ffmpeg, "ffmpeg") else {
        set_error(args.shared, "ffmpeg is not installed", args.wake);
        return;
    };
    let vf = format!(
        "scale={}:{}:flags=lanczos,setsar=1,fps={:.3}",
        args.width, args.height, args.fps
    );
    command
        .args([
            "-nostdin",
            "-v",
            "error",
            "-ss",
            &format!("{:.3}", args.start_secs),
            "-i",
        ])
        .arg(args.path)
        .args(["-an", "-vf", &vf, "-f", "rawvideo", "-pix_fmt", "rgba", "-"]);

    let Some((child, mut stdout)) = spawn_cancellable(command, args.cancel) else {
        set_error(
            args.shared,
            "failed to launch ffmpeg for playback",
            args.wake,
        );
        return;
    };

    let frame_bytes = (args.width as usize)
        .saturating_mul(args.height as usize)
        .saturating_mul(4);
    let frame_interval = 1.0 / args.fps.max(1.0);
    let mut buf = vec![0u8; frame_bytes];
    let mut frame_index: u64 = 0;

    while !args.cancel.is_cancelled() {
        if read_exact_or_eof(&mut stdout, &mut buf).is_err() {
            break;
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "frame index in playback session fits f64"
        )]
        let pts = args.start_secs + (frame_index as f64) * frame_interval;
        frame_index += 1;

        // Always emit frame 0 immediately (even while paused, so seek/step
        // updates the displayed frame right away).
        if frame_index > 1 {
            loop {
                if args.cancel.is_cancelled() {
                    reap_child(&child);
                    return;
                }
                if args.shared.paused.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(15));
                    continue;
                }
                let clock = current_clock_secs(args.shared, args.audio_clock);
                let ahead = pts - clock;
                if ahead > 0.004 {
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "ahead is positive and clamped to 40ms"
                    )]
                    let sleep_ms = (ahead * 1000.0).min(40.0) as u64;
                    thread::sleep(Duration::from_millis(sleep_ms.max(1)));
                    continue;
                }
                // Drop stale frames when lagging behind audio by > 1.5 frames.
                if ahead < -(frame_interval * 1.5) {
                    break;
                }
                break;
            }
            let clock = current_clock_secs(args.shared, args.audio_clock);
            if !args.shared.paused.load(Ordering::Acquire) && pts < clock - frame_interval * 1.5 {
                continue;
            }
        }

        if let Some(rgba) = RgbaImage::from_raw(args.width, args.height, buf.clone()) {
            *args
                .shared
                .latest_frame
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(PlaybackFrame {
                image: Arc::new(rgba),
                pts_secs: pts,
            });
            (args.wake)();
        }
    }

    reap_child(&child);
    if !args.cancel.is_cancelled() {
        args.shared.ended.store(true, Ordering::Release);
        (args.wake)();
    }
}

fn run_audio_pipe(
    path: &Path,
    ffmpeg: Option<&[String]>,
    start_secs: f64,
    sample_rate: u32,
    writer: &crate::audio_out::AudioWriter,
    cancel: &CancelToken,
) {
    let Ok(mut command) = build_command(ffmpeg, "ffmpeg") else {
        return;
    };
    command
        .args([
            "-nostdin",
            "-v",
            "error",
            "-ss",
            &format!("{start_secs:.3}"),
            "-i",
        ])
        .arg(path)
        .args([
            "-vn",
            "-f",
            "f32le",
            "-ac",
            "2",
            "-ar",
            &sample_rate.to_string(),
            "-",
        ]);

    let Some((child, mut stdout)) = spawn_cancellable(command, cancel) else {
        return;
    };

    // Wake a writer blocked on a full ring buffer immediately upon cancel
    // (critical when stopping or seeking while playback is paused).
    let wake_writer = writer.clone();
    cancel.on_cancel(move || wake_writer.wake());

    // Read ~20 ms chunks of stereo f32 PCM (sample_rate * 2 * 4 / 50).
    let chunk_bytes = ((writer.sample_rate() as usize * 8) / 50).max(1024) & !7;
    let mut buf = vec![0u8; chunk_bytes];
    let mut carry = Vec::new();
    while !cancel.is_cancelled() {
        match stdout.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                carry.extend_from_slice(&buf[..n]);
                let usable = carry.len() & !7;
                if usable > 0 {
                    if !writer.push_f32_le(&carry[..usable], cancel) {
                        break;
                    }
                    carry.drain(..usable);
                }
            }
        }
    }
    reap_child(&child);
}

fn spawn_cancellable(
    mut command: Command,
    cancel: &CancelToken,
) -> Option<(Arc<Mutex<Option<Child>>>, std::process::ChildStdout)> {
    if cancel.is_cancelled() {
        return None;
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let shared = Arc::new(Mutex::new(Some(child)));
    let killer = Arc::clone(&shared);
    cancel.on_cancel(move || {
        let mut guard = killer.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(c) = guard.as_mut() {
            let _ = c.kill();
        }
    });
    Some((shared, stdout))
}

fn reap_child(child: &Mutex<Option<Child>>) {
    let taken = {
        let mut guard = child.lock().unwrap_or_else(PoisonError::into_inner);
        guard.take()
    };
    if let Some(mut c) = taken {
        let _ = c.kill();
        let _ = c.wait();
    }
}

fn read_exact_or_eof(reader: &mut impl std::io::Read, buf: &mut [u8]) -> std::io::Result<()> {
    reader.read_exact(buf)
}

fn current_clock_secs(shared: &SharedSessionState, audio: Option<&AudioOutput>) -> f64 {
    if let Some(audio) = audio {
        audio.pts_secs()
    } else {
        shared
            .wall_clock
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pts_secs()
    }
}

fn set_error(shared: &SharedSessionState, message: &str, wake: &Arc<dyn Fn() + Send + Sync>) {
    *shared.error.lock().unwrap_or_else(PoisonError::into_inner) = Some(message.to_owned());
    wake();
}

/// Fit `(src_w, src_h)` into `(max_w, max_h)` preserving aspect ratio with
/// even pixel dimensions required by video scalers.
fn fit_even_dimensions(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 {
        return (max_w & !1, max_h & !1);
    }
    let scale = (f64::from(max_w) / f64::from(src_w))
        .min(f64::from(max_h) / f64::from(src_h))
        .min(1.0);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "scaled dimensions are positive and <= max_w/max_h"
    )]
    let mut w = (f64::from(src_w) * scale).round() as u32;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "scaled dimensions are positive and <= max_w/max_h"
    )]
    let mut h = (f64::from(src_h) * scale).round() as u32;
    w = (w.max(2)) & !1;
    h = (h.max(2)) & !1;
    (w, h)
}

/// Deterministic in-memory video player factory for tests and headless Luau
/// automation (spawns no `ffmpeg` and opens no audio device).
#[cfg(any(test, feature = "testing"))]
#[derive(Clone, Debug)]
pub struct ScriptedPlayer {
    /// Synthetic clip duration in seconds.
    pub duration_secs: f64,
    /// Synthetic frames per second.
    pub fps: f64,
}

#[cfg(any(test, feature = "testing"))]
impl Default for ScriptedPlayer {
    fn default() -> Self {
        Self {
            duration_secs: 100.0,
            fps: 25.0,
        }
    }
}

#[cfg(any(test, feature = "testing"))]
impl VideoPlayerFactory for ScriptedPlayer {
    fn open(
        &self,
        _path: &Path,
        spec: PlaybackSpec,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Box<dyn MediaSession>, PreviewError> {
        let start = spec.start_secs.clamp(0.0, self.duration_secs);
        let session = ScriptedSession {
            position_secs: start,
            duration_secs: self.duration_secs,
            fps: self.fps,
            playing: true,
            muted: spec.audio.muted,
            volume: spec.audio.volume.clamp(0.0, 1.0),
            pending: Some(scripted_frame(start)),
            wake,
        };
        (session.wake)();
        Ok(Box::new(session))
    }
}

#[cfg(any(test, feature = "testing"))]
struct ScriptedSession {
    position_secs: f64,
    duration_secs: f64,
    fps: f64,
    playing: bool,
    muted: bool,
    volume: f32,
    pending: Option<PlaybackFrame>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

#[cfg(any(test, feature = "testing"))]
fn scripted_frame(pts_secs: f64) -> PlaybackFrame {
    let palette: [[u8; 4]; 4] = [
        [210, 60, 60, 255],
        [60, 190, 80, 255],
        [60, 110, 220, 255],
        [230, 190, 50, 255],
    ];
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "pts_secs is non-negative"
    )]
    let idx = (pts_secs.max(0.0).round() as usize) % palette.len();
    let image = RgbaImage::from_pixel(64, 36, image::Rgba(palette[idx]));
    PlaybackFrame {
        image: Arc::new(image),
        pts_secs,
    }
}

#[cfg(any(test, feature = "testing"))]
impl MediaSession for ScriptedSession {
    fn take_frame(&mut self) -> Option<PlaybackFrame> {
        self.pending.take()
    }

    fn status(&self) -> PlaybackStatus {
        PlaybackStatus {
            playing: self.playing,
            position_secs: self.position_secs,
            duration_secs: Some(self.duration_secs),
            muted: self.muted,
            has_audio: true,
            volume: self.volume,
            ended: false,
            error: None,
        }
    }

    fn toggle_pause(&mut self) {
        self.playing = !self.playing;
        (self.wake)();
    }

    fn set_paused(&mut self, paused: bool) {
        self.playing = !paused;
        (self.wake)();
    }

    fn seek(&mut self, target_secs: f64) {
        self.position_secs = target_secs.clamp(0.0, self.duration_secs);
        self.pending = Some(scripted_frame(self.position_secs));
        (self.wake)();
    }

    fn step_frame(&mut self, delta: i32) {
        self.playing = false;
        let step = f64::from(delta) / self.fps.max(1.0);
        self.seek(self.position_secs + step);
    }

    fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        (self.wake)();
    }

    fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
        (self.wake)();
    }

    fn stop(&mut self) {
        self.playing = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_even_dimensions_preserving_aspect() {
        assert_eq!(fit_even_dimensions(1920, 1080, 960, 540), (960, 540));
        assert_eq!(fit_even_dimensions(1080, 1920, 960, 540), (304, 540));
        assert_eq!(fit_even_dimensions(321, 241, 960, 540), (320, 240));
    }

    #[test]
    fn scrub_grab_timestamp_clamps_before_eof() {
        assert!((scrub_grab_timestamp(100.0, Some(100.0)) - 99.75).abs() < 1e-6);
        assert!((scrub_grab_timestamp(50.0, Some(100.0)) - 50.0).abs() < 1e-6);
        assert!((scrub_grab_timestamp(-3.0, Some(100.0))).abs() < 1e-6);
        assert!((scrub_grab_timestamp(0.2, Some(0.2))).abs() < 1e-6);
        assert!((scrub_grab_timestamp(12.5, None) - 12.5).abs() < 1e-6);
    }

    fn synthesize_test_clip(dir: &Path) -> anyhow::Result<Option<PathBuf>> {
        let has_ffmpeg = Command::new("ffmpeg")
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !has_ffmpeg {
            return Ok(None);
        }
        let clip = dir.join("scrub.mp4");
        let status = Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=15:duration=20",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-g",
                "15",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&clip)
            .status()?;
        assert!(status.success(), "ffmpeg failed to synthesize clip");
        Ok(Some(clip))
    }

    #[test]
    fn holding_seek_delivers_live_preview_frames_and_settles_cleanly() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let Some(clip) = synthesize_test_clip(dir.path())? else {
            return Ok(());
        };
        let info = VideoInfo {
            duration_secs: Some(20.0),
            width: Some(320),
            height: Some(180),
            fps: Some(15.0),
            video_codec: Some("h264".into()),
            audio_codec: None,
            ..VideoInfo::default()
        };
        let mut session = FfmpegSession::start(
            clip,
            None,
            info,
            PlaybackSpec {
                start_secs: 0.0,
                max_width: 320,
                max_height: 180,
                max_fps: 15,
                enable_audio: false,
                audio: PlaybackAudio::default(),
            },
            Arc::new(|| {}),
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        while session.take_frame().is_none() {
            assert!(Instant::now() < deadline, "timed out waiting for frame 0");
            thread::sleep(Duration::from_millis(10));
        }

        // Simulate holding `l` (repeating every 35ms across ~630ms).
        let mut live_scrub_frames = Vec::new();
        for step in 0..18 {
            let t0 = Instant::now();
            session.seek_by(1.0);
            let elapsed = t0.elapsed();
            assert!(
                elapsed < Duration::from_millis(50),
                "seek_by blocked UI thread for {elapsed:?} on repeat {step}"
            );
            thread::sleep(Duration::from_millis(35));
            if let Some(frame) = session.take_frame() {
                live_scrub_frames.push(frame.pts_secs);
            }
        }
        assert!(
            live_scrub_frames.len() >= 2,
            "expected multiple live preview frames while holding seek, got {live_scrub_frames:?}"
        );
        let final_pos = session.status().position_secs;
        assert!(final_pos >= 15.0, "expected >= 15s, got {final_pos}");

        let settle_deadline = Instant::now() + Duration::from_secs(3);
        let mut settled = false;
        while Instant::now() < settle_deadline {
            if let Some(frame) = session.take_frame()
                && frame.pts_secs >= final_pos - 0.5
            {
                settled = true;
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        assert!(settled, "playback did not settle after key release");

        session.set_paused(true);
        session.seek_by(-5.0);
        let stop_start = Instant::now();
        session.stop();
        assert!(stop_start.elapsed() < Duration::from_secs(2));
        Ok(())
    }

    #[test]
    fn scripted_player_supports_play_pause_seek_mute_and_volume() -> anyhow::Result<()> {
        let player = ScriptedPlayer::default();
        let mut session = player.open(
            Path::new("clip.mp4"),
            PlaybackSpec {
                start_secs: 10.0,
                ..PlaybackSpec::default()
            },
            Arc::new(|| {}),
        )?;
        let first = session.take_frame().expect("initial frame");
        assert!((first.pts_secs - 10.0).abs() < 1e-6);
        assert!(session.status().playing);

        session.seek_by(5.0);
        assert!((session.status().position_secs - 15.0).abs() < 1e-6);
        assert!(session.take_frame().is_some());

        session.toggle_pause();
        assert!(!session.status().playing);
        session.step_frame(1);
        assert!(session.status().position_secs > 15.0);

        session.toggle_mute();
        assert!(session.status().muted);
        session.set_volume(0.5);
        assert!((session.status().volume - 0.5).abs() < 1e-3);
        Ok(())
    }
}
