//! Focused in-pane video playback widget (`VideoPlayerPane`) hosted as a child
//! of [`crate::FilmstripPane`].
//!
//! Because this widget is named `"video_player"` and takes focus while playing,
//! Canopy's scoped keymap (`path = "**/video_player"`) overrides global
//! navigation keys cleanly while active and appears automatically in
//! contextual `ctrl-g` help.

use std::{
    cmp::Ordering,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use canopy::{
    Context, NodeId, NodeName, Register, Setup, TypedId, ViewContext, Widget, derive_commands,
    error::Result,
    geom::{Line, Rect},
    layout::{Direction, Layout, LayoutOverride},
    render::Render,
    runtime::PollLifetime,
    status::StatusItem,
    text::Span,
};
use canopy_widgets::{ImageView, image::RgbaImage};

use crate::preview::{MediaOpenSpec, MediaPlayback, MediaPlayer, MediaStatus, PlaybackAudio};

/// Footer status priority while playing video.
const PLAYBACK_STATUS_PRIORITY: i32 = 41;

/// Periodic UI refresh interval while playing so the transport clock updates
/// smoothly even on low-FPS streams or paused/buffering moments.
const TRANSPORT_TICK: Duration = Duration::from_millis(200);

/// Settle delay before re-opening `ffmpeg` at a new target pixel resolution
/// after a significant pane resize (e.g. entering 1-column view-alone mode).
const RESIZE_DEBOUNCE: Duration = Duration::from_millis(180);

/// Coupled state held only while a video playback session is active.
struct ActivePlayback {
    /// Active streaming playback session.
    session: Box<dyn MediaPlayback>,
    /// Player factory retained so significant pane resizes can re-open at the
    /// updated pixel dimensions.
    player_factory: Arc<dyn MediaPlayer>,
    /// Target pixel box `(max_width, max_height)` used when opening `session`.
    open_target_px: (u32, u32),
    /// Debounced pending resize target `(max_width, max_height, observed_at)`.
    pending_resize: Option<(u32, u32, Instant)>,
    /// Currently open file path.
    path: PathBuf,
    /// Last displayed RGBA frame (for copy while paused).
    last_frame: Option<Arc<RgbaImage>>,
    /// Cached latest status snapshot for rendering the transport bar & footer.
    last_status: MediaStatus,
    /// Node to restore focus to when playback stops (typically the parent view
    /// region or pinned strip pane).
    return_focus: Option<NodeId>,
}

/// Focusable video playback widget with a bottom transport bar.
pub struct VideoPlayerPane {
    /// Mounted child [`ImageView`] displaying live decoded frames.
    image: Option<TypedId<ImageView>>,
    /// Active playback session and associated state, or `None` when idle.
    playback: Option<ActivePlayback>,
}

impl Default for VideoPlayerPane {
    fn default() -> Self {
        Self::new()
    }
}

#[derive_commands]
impl VideoPlayerPane {
    /// Create a hidden, idle video player child widget.
    #[must_use]
    pub fn new() -> Self {
        Self {
            image: None,
            playback: None,
        }
    }

    /// Return whether video playback mode is currently open.
    #[must_use]
    pub const fn active(&self) -> bool {
        self.playback.is_some()
    }

    /// Return the path currently open for playback, if active.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.playback.as_ref().map(|pb| pb.path.as_path())
    }

    /// Return whether playback is actively advancing (not paused/stopped).
    #[must_use]
    pub fn is_playing(&self) -> bool {
        self.playback
            .as_ref()
            .is_some_and(|pb| pb.last_status.playing)
    }

    /// Return the current playback status snapshot, if active.
    #[must_use]
    pub fn playback_status(&self) -> Option<MediaStatus> {
        self.playback.as_ref().map(|pb| pb.session.status())
    }

    /// Return whether a playback frame is currently available to copy.
    #[must_use]
    pub fn has_current_image(&self) -> bool {
        self.playback
            .as_ref()
            .is_some_and(|pb| pb.last_frame.is_some())
    }

    /// Return a clone of the most recently displayed frame (for copy).
    #[must_use]
    pub fn current_image(&self) -> Option<RgbaImage> {
        self.playback
            .as_ref()
            .and_then(|pb| pb.last_frame.as_deref().cloned())
    }

    /// Open `path` at `start_secs` using `player`, show this pane, and focus
    /// it.
    pub fn start(
        &mut self,
        context: &mut dyn Context,
        path: &Path,
        player: &Arc<dyn MediaPlayer>,
        start_secs: f64,
        return_focus: Option<NodeId>,
    ) -> Result<()> {
        self.open_session(
            context,
            path,
            player,
            start_secs,
            return_focus,
            true,
            PlaybackAudio::default(),
        )
    }

    /// Switch an active playback pane straight to `path` from `0.0`,
    /// preserving the outgoing session's mute state, volume, and return-focus
    /// target.
    pub fn switch_source(
        &mut self,
        context: &mut dyn Context,
        path: &Path,
        player: &Arc<dyn MediaPlayer>,
        take_focus: bool,
    ) -> Result<()> {
        let carried_audio = self
            .playback_status()
            .map_or_else(PlaybackAudio::default, |s| s.audio());
        let return_focus = self.playback.as_ref().and_then(|pb| pb.return_focus);
        self.open_session(
            context,
            path,
            player,
            0.0,
            return_focus,
            take_focus,
            carried_audio,
        )
    }

    /// Open or switch playback with the host's focus and audio policy.
    #[allow(
        clippy::too_many_arguments,
        reason = "internal helper consolidating start and switch_source"
    )]
    pub(crate) fn open_session(
        &mut self,
        context: &mut dyn Context,
        path: &Path,
        player: &Arc<dyn MediaPlayer>,
        start_secs: f64,
        return_focus: Option<NodeId>,
        take_focus: bool,
        audio: PlaybackAudio,
    ) -> Result<()> {
        self.stop_internal(context, false)?;
        let spec = build_playback_spec(context, start_secs, audio);
        let wake_handle = context.wake_handle(PollLifetime::Node)?;
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = wake_handle.wake();
        });
        let mut session = player
            .open(path, spec, wake)
            .map_err(|error| canopy::error::Error::app(format!("video playback: {error}")))?;
        let status = session.status();
        let mut last_frame = None;
        if let Some(frame) = session.take_frame() {
            if let Some(image) = self.image {
                let rgba = Arc::clone(&frame.image);
                context.update(image, |view: &mut ImageView| view.set_shared_image(rgba))?;
            }
            last_frame = Some(frame.image);
        }
        self.playback = Some(ActivePlayback {
            session,
            player_factory: Arc::clone(player),
            open_target_px: (spec.max_width, spec.max_height),
            pending_resize: None,
            path: path.to_path_buf(),
            last_frame,
            last_status: status,
            return_focus,
        });
        context.set_hidden(context.node_id(), false)?;
        if take_focus {
            context.set_focus(context.node_id())?;
        }
        context.request_poll()?;
        Ok(())
    }

    /// Pause playback without tearing down the session (used when hiding a tab
    /// or opening microphone dictation).
    pub fn pause(&mut self) {
        if let Some(pb) = &mut self.playback {
            pb.session.set_paused(true);
            pb.last_status = pb.session.status();
        }
    }

    /// Stop playback, tear down subprocesses and audio, hide this pane, and
    /// optionally restore focus to `return_focus`.
    pub fn stop_internal(&mut self, context: &mut dyn Context, restore_focus: bool) -> Result<()> {
        let target = if let Some(mut pb) = self.playback.take() {
            pb.session.stop();
            pb.return_focus
        } else {
            None
        };
        if let Some(image) = self.image {
            context.update(image, |view: &mut ImageView| view.clear())?;
        }
        context.set_hidden(context.node_id(), true)?;
        if restore_focus && let Some(node) = target {
            let _ = context.set_focus(node);
        }
        Ok(())
    }

    /// Toggle play / pause while playing video.
    #[command]
    pub fn toggle_play(&mut self, context: &mut dyn Context) -> Result<()> {
        if let Some(pb) = &mut self.playback {
            pb.session.toggle_pause();
            pb.last_status = pb.session.status();
            context.request_poll()?;
        }
        Ok(())
    }

    /// Apply any newly decoded frame from `session` to the child `ImageView`.
    fn drain_frame(&mut self, context: &mut dyn Context) -> Result<()> {
        if let Some(pb) = &mut self.playback
            && let Some(frame) = pb.session.take_frame()
        {
            if let Some(image) = self.image {
                let rgba = Arc::clone(&frame.image);
                context.update(image, |view: &mut ImageView| view.set_frame(rgba, None))?;
            }
            pb.last_frame = Some(frame.image);
        }
        Ok(())
    }

    /// Seek relatively by `delta_secs` seconds.
    #[command]
    pub fn seek_by(&mut self, context: &mut dyn Context, delta_secs: f64) -> Result<()> {
        if let Some(pb) = &mut self.playback {
            pb.session.seek_by(delta_secs);
            pb.last_status = pb.session.status();
            self.drain_frame(context)?;
            context.request_poll()?;
        }
        Ok(())
    }

    /// Jump to `percent` (0..=100) of the video's duration.
    #[command]
    pub fn seek_percent(&mut self, context: &mut dyn Context, percent: u32) -> Result<()> {
        if let Some(pb) = &mut self.playback {
            let status = pb.session.status();
            let target = status
                .duration_secs
                .map_or(0.0, |dur| dur * (f64::from(percent.min(100)) / 100.0));
            pb.session.seek(target);
            pb.last_status = pb.session.status();
            self.drain_frame(context)?;
            context.request_poll()?;
        }
        Ok(())
    }

    /// Step backward or forward by `delta` frames (pausing playback).
    #[command]
    pub fn step_frame(&mut self, context: &mut dyn Context, delta: i32) -> Result<()> {
        if let Some(pb) = &mut self.playback {
            pb.session.step_frame(delta);
            pb.last_status = pb.session.status();
            self.drain_frame(context)?;
            context.request_poll()?;
        }
        Ok(())
    }

    /// Toggle audio mute.
    #[command]
    pub fn toggle_mute(&mut self, context: &mut dyn Context) -> Result<()> {
        if let Some(pb) = &mut self.playback {
            pb.session.toggle_mute();
            pb.last_status = pb.session.status();
            context.request_poll()?;
        }
        Ok(())
    }

    /// Adjust audio volume by `delta` (for example `0.1` or `-0.1`).
    #[command]
    pub fn adjust_volume(&mut self, context: &mut dyn Context, delta: f32) -> Result<()> {
        if let Some(pb) = &mut self.playback {
            let next = (pb.session.status().volume + delta).clamp(0.0, 1.0);
            pb.session.set_volume(next);
            pb.last_status = pb.session.status();
            context.request_poll()?;
        }
        Ok(())
    }

    /// Set absolute audio volume (`0.0..=1.0`).
    pub fn set_volume(&mut self, context: &mut dyn Context, volume: f32) -> Result<()> {
        if let Some(pb) = &mut self.playback {
            pb.session.set_volume(volume.clamp(0.0, 1.0));
            pb.last_status = pb.session.status();
            context.request_poll()?;
        }
        Ok(())
    }

    /// Stop playback and return to the contact-sheet grid.
    #[command]
    pub fn stop_playback(&mut self, context: &mut dyn Context) -> Result<()> {
        self.stop_internal(context, true)
    }
}

fn build_playback_spec(
    context: &dyn ViewContext,
    start_secs: f64,
    audio: PlaybackAudio,
) -> MediaOpenSpec {
    let caps = context.graphics();
    let pane_cells = {
        let own = context.view().content_size();
        if own.w > 0 && own.h > 0 {
            own
        } else {
            context
                .parent_of(context.node_id())
                .and_then(|parent| context.view_of(parent))
                .map(|view| view.content_size())
                .filter(|size| size.w > 0 && size.h > 0)
                .unwrap_or(canopy::geom::Size::new(80, 24))
        }
    };
    let video_rows = pane_cells.h.saturating_sub(1).max(1);
    if caps.kitty_placeholders {
        let (raw_w, raw_h) = caps.cell_pixels.unwrap_or((16, 32));
        // Terminals on 2x HiDPI/Retina displays often report logical cell
        // pixels (e.g. 9x18) via TIOCGWINSZ. Double small logical cell sizes
        // so local decoding targets physical display pixels (and fit_even
        // never upscales beyond source native resolution).
        let (cell_w, cell_h) = if raw_w <= 12 && raw_h <= 24 {
            (u32::from(raw_w) * 2, u32::from(raw_h) * 2)
        } else {
            (u32::from(raw_w), u32::from(raw_h))
        };
        let pane_w = pane_cells.w.saturating_mul(cell_w);
        let pane_h = video_rows.saturating_mul(cell_h);
        if context.kitty_local_transfer() {
            MediaOpenSpec {
                audio,
                start_secs,
                max_width: pane_w.clamp(640, 2048),
                max_height: pane_h.clamp(360, 2048),
                max_fps: 30,
            }
        } else {
            MediaOpenSpec {
                audio,
                start_secs,
                max_width: pane_w.clamp(480, 960),
                max_height: pane_h.clamp(270, 540),
                max_fps: 12,
            }
        }
    } else {
        // Mosaic cells sample 8x8 pixels each.
        let pane_w = pane_cells.w.saturating_mul(8);
        let pane_h = video_rows.saturating_mul(8);
        MediaOpenSpec {
            audio,
            start_secs,
            max_width: pane_w.clamp(480, 960),
            max_height: pane_h.clamp(270, 540),
            max_fps: 15,
        }
    }
}

fn significant_resize(old: (u32, u32), new: (u32, u32)) -> bool {
    let diff_w = old.0.abs_diff(new.0);
    let diff_h = old.1.abs_diff(new.1);
    diff_w.saturating_mul(5) >= old.0.max(1) || diff_h.saturating_mul(5) >= old.1.max(1)
}

impl Widget for VideoPlayerPane {
    fn layout(&self) -> Layout {
        Layout::fill().direction(Direction::Column)
    }

    fn name(&self) -> NodeName {
        NodeName::new("video_player")
    }

    fn on_mount(&mut self, context: &mut dyn Context) -> Result<()> {
        let player = context.node_id();
        let image = context.add_child(player, ImageView::empty().with_focusable(false))?;
        context.set_layout_override(image, LayoutOverride::fill())?;
        context.add_child(player, TransportBar { player })?;
        self.image = Some(image);
        Ok(())
    }

    fn on_unmount(&mut self, _context: &mut dyn Context) {
        if let Some(mut pb) = self.playback.take() {
            pb.session.stop();
        }
    }

    fn poll(&mut self, context: &mut dyn Context) -> Result<Option<Duration>> {
        if self.playback.is_none() {
            return Ok(None);
        }
        self.drain_frame(context)?;
        let Some(pb) = &mut self.playback else {
            return Ok(None);
        };
        let status = pb.session.status();
        let playing = status.playing;
        pb.last_status = status.clone();

        // If the pane grew or shrank substantially (e.g. toggling view-alone
        // mode or resizing the terminal window), re-open at the new pixel size
        // once the resize settles so resolution stays crisp.
        let desired = build_playback_spec(context, status.position_secs, status.audio());
        let target_px = (desired.max_width, desired.max_height);
        if significant_resize(pb.open_target_px, target_px) {
            let now = Instant::now();
            match pb.pending_resize {
                Some((pw, ph, since)) if pw == target_px.0 && ph == target_px.1 => {
                    let elapsed = now.duration_since(since);
                    if elapsed >= RESIZE_DEBOUNCE {
                        pb.pending_resize = None;
                        // Record the target size even if re-open fails so we do
                        // not spin-retry spawning ffmpeg every 180 ms.
                        pb.open_target_px = target_px;
                        let wake_handle = context.wake_handle(PollLifetime::Node)?;
                        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                            let _ = wake_handle.wake();
                        });
                        if let Ok(mut next_session) =
                            pb.player_factory.open(&pb.path, desired, wake)
                        {
                            if !status.playing {
                                next_session.set_paused(true);
                            }
                            let mut old = std::mem::replace(&mut pb.session, next_session);
                            old.stop();
                        }
                    } else {
                        return Ok(Some(
                            RESIZE_DEBOUNCE.saturating_sub(elapsed).min(TRANSPORT_TICK),
                        ));
                    }
                }
                _ => {
                    pb.pending_resize = Some((target_px.0, target_px.1, now));
                    return Ok(Some(RESIZE_DEBOUNCE));
                }
            }
        } else {
            pb.pending_resize = None;
        }
        Ok(playing.then_some(TRANSPORT_TICK))
    }

    fn render(&mut self, _render: &mut Render, _ctx: &dyn ViewContext) -> Result<()> {
        Ok(())
    }

    fn accept_focus(&self, _context: &dyn ViewContext) -> bool {
        self.playback.is_some()
    }

    fn status(&self, _context: &dyn ViewContext) -> Vec<StatusItem> {
        let Some(pb) = self.playback.as_ref() else {
            return Vec::new();
        };
        let status = &pb.last_status;
        let glyph = if status.playing { "▶" } else { "⏸" };
        let pos = format_mm_ss(status.position_secs);
        let text = match status.duration_secs {
            Some(dur) => format!("{glyph} {pos} / {}", format_mm_ss(dur)),
            None => format!("{glyph} {pos}"),
        };
        vec![
            StatusItem::new("playback")
                .at_end()
                .priority(PLAYBACK_STATUS_PRIORITY)
                .span("metadata", text)
                .compact(Span::new("metadata", format!("{glyph} {pos}"))),
        ]
    }
}

impl Register for VideoPlayerPane {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        Ok(())
    }
}

/// 1-row transport bar drawn cleanly below the video's [`ImageView`].
struct TransportBar {
    player: NodeId,
}

impl Widget for TransportBar {
    fn layout(&self) -> Layout {
        Layout::row().flex_horizontal(1).fixed_height(1)
    }

    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let area = ctx.view().view_rect_local();
        if area.w == 0 || area.h == 0 {
            return Ok(());
        }
        render.fill(
            "background",
            Rect::new(area.tl.x, area.tl.y, area.w, 1),
            ' ',
        )?;
        let status = ctx.with_widget(self.player, |player: &VideoPlayerPane| {
            Ok(player.playback.as_ref().map(|pb| pb.last_status.clone()))
        })?;
        let Some(status) = status else {
            return Ok(());
        };
        let line = format_transport_bar(&status, area.w as usize);
        render.text(
            "file_select/metadata",
            Line::new(area.tl.x, area.tl.y, area.w),
            &line,
        )?;
        Ok(())
    }
}

fn format_mm_ss(secs: f64) -> String {
    if !secs.is_finite() || secs <= 0.0 {
        return "00:00".to_owned();
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "secs is finite and positive"
    )]
    let total = secs.round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

fn format_transport_bar(status: &MediaStatus, width: usize) -> String {
    if let Some(error) = &status.error {
        return format!(" ! {error}");
    }
    let glyph = if status.playing { "▶" } else { "⏸" };
    let pos = format_mm_ss(status.position_secs);
    let left = match status.duration_secs {
        Some(dur) => format!(" {glyph} {pos} / {} ", format_mm_ss(dur)),
        None => format!(" {glyph} {pos} "),
    };
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "volume is clamped to 0.0..=1.0"
    )]
    let pct = (status.volume.clamp(0.0, 1.0) * 100.0).round() as u32;
    let right = if !status.has_audio {
        " [no audio] ".to_owned()
    } else if status.muted || pct == 0 {
        " muted ".to_owned()
    } else {
        format!(" vol {pct}% ")
    };

    let fixed = left.chars().count() + right.chars().count();
    if width <= fixed + 4 {
        return format!("{left}{right}");
    }
    let track = width - fixed;
    let frac = status
        .duration_secs
        .filter(|&d| d > 0.0 && d.is_finite())
        .map_or(0.0, |d| (status.position_secs / d).clamp(0.0, 1.0));
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "track width fits in usize and frac is in 0.0..=1.0"
    )]
    let knob = ((track.saturating_sub(1)) as f64 * frac).round() as usize;
    let mut bar = String::with_capacity(width + 16);
    bar.push_str(&left);
    for i in 0..track {
        match i.cmp(&knob) {
            Ordering::Equal => bar.push('●'),
            Ordering::Less => bar.push('━'),
            Ordering::Greater => bar.push('─'),
        }
    }
    bar.push_str(&right);
    bar
}
