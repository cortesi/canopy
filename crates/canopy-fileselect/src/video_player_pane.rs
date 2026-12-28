//! Focused in-pane video playback widget (`VideoPlayerPane`) hosted as a child
//! of [`crate::FilmstripPane`].
//!
//! Because this widget is named `"video_player"` and takes focus while playing,
//! Canopy's scoped keymap (`path = "**/video_player"`) overrides global
//! navigation keys cleanly while active and appears automatically in
//! contextual `ctrl-g` help.

use std::{
    cmp::Ordering,
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use canopy::{
    Context, EventOutcome, NodeId, NodeName, Register, Setup, TypedId, ViewContext, Widget,
    derive_commands,
    error::Result,
    geom::{Line, Rect},
    icon::Icon,
    input::{Event, mouse},
    layout::{Direction, Layout, LayoutOverride, ScrollAxis},
    render::Render,
    runtime::PollLifetime,
    status::StatusItem,
    text::{Span, SpanLine},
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

/// Steps that a press resolves within one cell of the timeline.
const TIMELINE_PITCH: u32 = 256;

/// Return the mouse event of a press of the left button.
pub(crate) fn primary_press(event: &Event) -> Option<mouse::MouseEvent> {
    match event {
        Event::Mouse(mouse)
            if mouse.action == mouse::Action::Down && mouse.button == mouse::Button::Left =>
        {
            Some(*mouse)
        }
        _ => None,
    }
}

/// What a press on the player does.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Control {
    /// Play or pause.
    PlayPause,
    /// Go to a fraction of the duration, in `0.0..=1.0`.
    Seek(f64),
}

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
        self.seek_fraction(context, f64::from(percent.min(100)) / 100.0)
    }

    /// Act on a press of `control`, or of a part of the player without one.
    /// The player takes the keys, as any pane does on a press.
    fn press(&mut self, context: &mut dyn Context, control: Option<Control>) -> Result<()> {
        context.set_focus(context.node_id())?;
        match control {
            Some(Control::PlayPause) => self.toggle_play(context),
            Some(Control::Seek(fraction)) => self.seek_fraction(context, fraction),
            None => Ok(()),
        }
    }

    /// Jump to `fraction` (`0.0..=1.0`) of the video's duration, or to the
    /// start when the duration is unknown.
    fn seek_fraction(&mut self, context: &mut dyn Context, fraction: f64) -> Result<()> {
        if let Some(pb) = &mut self.playback {
            let status = pb.session.status();
            let target = status.duration_secs.map_or(0.0, |dur| dur * fraction);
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
        let (cell_w, cell_h) = caps.physical_cell_pixels();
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
        context.add_child(player, TransportBar::new(player))?;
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

    /// Play or pause on a press of the picture. The transport bar takes the
    /// presses on itself.
    fn on_event(&mut self, event: &Event, context: &mut dyn Context) -> Result<EventOutcome> {
        if primary_press(event).is_none() || self.playback.is_none() {
            return Ok(EventOutcome::Ignore);
        }
        self.press(context, Some(Control::PlayPause))?;
        Ok(EventOutcome::Handle)
    }

    fn accept_focus(&self, _context: &dyn ViewContext) -> bool {
        self.playback.is_some()
    }

    fn status(&self, _context: &dyn ViewContext) -> Vec<StatusItem> {
        let Some(pb) = self.playback.as_ref() else {
            return Vec::new();
        };
        let status = &pb.last_status;
        let (icon_name, fallback) = play_pause_icon(status.playing);
        let icon_style = if status.playing { "playing" } else { "paused" };
        let pos = format_mm_ss(status.position_secs);
        let time_text = match status.duration_secs {
            Some(dur) => format!("{pos} / {}", format_mm_ss(dur)),
            None => pos.clone(),
        };
        let compact = SpanLine::from([
            Span::icon(icon_style, Icon::new(icon_name), fallback),
            Span::new("metadata", pos),
        ]);
        vec![
            StatusItem::new("playback")
                .at_end()
                .priority(PLAYBACK_STATUS_PRIORITY)
                .icon(icon_style, Icon::new(icon_name), fallback)
                .span("metadata", time_text)
                .compact(compact),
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
    /// The controls as last drawn, so a press acts on what the user sees.
    controls: TransportControls,
}

impl TransportBar {
    /// Create the bar of `player`.
    fn new(player: NodeId) -> Self {
        Self {
            player,
            controls: TransportControls::default(),
        }
    }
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
        self.controls = TransportControls::default();
        let status = ctx.with_widget(self.player, |player: &VideoPlayerPane| {
            Ok(player.playback.as_ref().map(|pb| pb.last_status.clone()))
        })?;
        let Some(status) = status else {
            return Ok(());
        };
        let (line, controls) = format_transport_bar(&status, area.w, ctx.icons_active());
        self.controls = controls;
        render.spans_over(
            Line::new(area.tl.x, area.tl.y, area.w),
            "file_select/metadata",
            &line,
        )?;
        Ok(())
    }

    fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        let Some(press) = primary_press(event) else {
            return Ok(EventOutcome::Ignore);
        };
        // A press beside the controls also ends here, so that it does not
        // count as one on the picture.
        let control = self.controls.at(press);
        ctx.with_widget_mut(self.player, |player: &mut VideoPlayerPane, ctx| {
            player.press(ctx, control)
        })?;
        Ok(EventOutcome::Handle)
    }
}

/// Columns of the transport bar that take a press.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct TransportControls {
    /// The play/pause icon with the blank before it.
    button: Range<u32>,
    /// The timeline, empty while the duration is unknown.
    timeline: Range<u32>,
}

impl TransportControls {
    /// Return the control under `press`, which is local to the bar.
    fn at(&self, press: mouse::MouseEvent) -> Option<Control> {
        let column = u32::try_from(press.location.x).ok()?;
        if self.button.contains(&column) {
            return Some(Control::PlayPause);
        }
        if !self.timeline.contains(&column) {
            return None;
        }
        // The knob stands on the first cell at the start and on the last cell
        // at the end, so the fractions run between the centers of the two.
        let step = press.track_step(ScrollAxis::Horizontal, TIMELINE_PITCH);
        let within = f64::from(step) / f64::from(TIMELINE_PITCH) - 0.5;
        let cells = f64::from(column - self.timeline.start) + within;
        let last = self.timeline.end - self.timeline.start - 1;
        Some(Control::Seek(
            (cells / f64::from(last.max(1))).clamp(0.0, 1.0),
        ))
    }
}

/// Return the canonical Lucide icon name and 2-column fallback for play/pause.
const fn play_pause_icon(playing: bool) -> (&'static str, &'static str) {
    if playing {
        ("play", "▶ ")
    } else {
        ("pause", "⏸ ")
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

/// Build the styled transport bar spans for `status` sized to `width` display
/// columns, and the columns of its controls.
///
/// When `icons_active` is true, volume states render with Lucide volume icons
/// alongside compact labels; otherwise the plain-text labels (`vol 100%`,
/// `muted`, `[no audio]`) are preserved verbatim.
fn format_transport_bar(
    status: &MediaStatus,
    width: u32,
    icons_active: bool,
) -> (SpanLine<'static>, TransportControls) {
    const STYLE: &str = "file_select/metadata";

    if let Some(error) = &status.error {
        let line = SpanLine::from(Span::new(STYLE, format!(" ! {error}")));
        return (line, TransportControls::default());
    }

    let (icon_name, fallback) = play_pause_icon(status.playing);
    let play_style = if status.playing {
        "file_select/metadata/playing"
    } else {
        "file_select/metadata/paused"
    };
    let pos = format_mm_ss(status.position_secs);
    let time_tail = match status.duration_secs {
        Some(dur) => format!("{pos} / {} ", format_mm_ss(dur)),
        None => format!("{pos} "),
    };
    let mut left = SpanLine::new();
    left.push(STYLE, " ");
    left.push_icon(play_style, Icon::new(icon_name), fallback);
    let mut controls = TransportControls {
        button: 0..left.width(),
        timeline: 0..0,
    };
    left.push(STYLE, time_tail);

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "volume is clamped to 0.0..=1.0"
    )]
    let pct = (status.volume.clamp(0.0, 1.0) * 100.0).round() as u32;
    let mut right = SpanLine::new();
    if icons_active {
        right.push(STYLE, " ");
        if !status.has_audio {
            right.push_icon(STYLE, Icon::new("volume-off"), "— ");
            right.push(STYLE, "no audio ");
        } else if status.muted || pct == 0 {
            right.push_icon(STYLE, Icon::new("volume-x"), "✕ ");
            right.push(STYLE, "muted ");
        } else if pct < 50 {
            right.push_icon(STYLE, Icon::new("volume-1"), "♪ ");
            right.push(STYLE, format!("{pct}% "));
        } else {
            right.push_icon(STYLE, Icon::new("volume-2"), "♪ ");
            right.push(STYLE, format!("{pct}% "));
        }
    } else if !status.has_audio {
        right.push(STYLE, " [no audio] ");
    } else if status.muted || pct == 0 {
        right.push(STYLE, " muted ");
    } else {
        right.push(STYLE, format!(" vol {pct}% "));
    }

    let fixed = left.width().saturating_add(right.width());
    if width <= fixed.saturating_add(4) {
        let mut line = left;
        line.extend(right);
        return (line, controls);
    }

    let track = usize::try_from(width - fixed).unwrap_or(0);
    let duration = status.duration_secs.filter(|&d| d > 0.0 && d.is_finite());
    if duration.is_some() {
        controls.timeline = left.width()..width - right.width();
    }
    let frac = duration.map_or(0.0, |d| (status.position_secs / d).clamp(0.0, 1.0));
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "track width fits in usize and frac is in 0.0..=1.0"
    )]
    let knob = ((track.saturating_sub(1)) as f64 * frac).round() as usize;
    let mut track_text = String::with_capacity(track * 3);
    for idx in 0..track {
        match idx.cmp(&knob) {
            Ordering::Equal => track_text.push('●'),
            Ordering::Less => track_text.push('━'),
            Ordering::Greater => track_text.push('─'),
        }
    }

    let mut line = left;
    line.push(STYLE, track_text);
    line.extend(right);
    (line, controls)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_status() -> MediaStatus {
        MediaStatus {
            playing: true,
            position_secs: 15.0,
            duration_secs: Some(60.0),
            volume: 0.75,
            muted: false,
            has_audio: true,
            ended: false,
            error: None,
        }
    }

    #[test]
    fn transport_bar_preserves_plain_text_layout_when_icons_inactive() {
        let (bar, _) = format_transport_bar(&sample_status(), 60, false);
        assert_eq!(bar.width(), 60);
        let text = bar.text();
        assert!(text.starts_with(" ▶ 00:15 / 01:00 "), "got: {text:?}");
        assert!(text.ends_with(" vol 75% "), "got: {text:?}");
        assert!(text.contains('●'));
    }

    #[test]
    fn transport_bar_uses_lucide_icons_when_active() {
        let mut status = sample_status();
        let (high, _) = format_transport_bar(&status, 60, true);
        assert_eq!(high.width(), 60);
        let icon_names: Vec<_> = high
            .spans()
            .iter()
            .filter_map(|span| span.icon.as_ref().map(Icon::name))
            .collect();
        assert_eq!(icon_names, ["play", "volume-2"]);
        let play_span = high
            .spans()
            .iter()
            .find(|span| span.icon.as_ref().map(Icon::name) == Some("play"))
            .expect("play span");
        assert_eq!(play_span.style, "file_select/metadata/playing");

        status.playing = false;
        status.volume = 0.25;
        let (low, _) = format_transport_bar(&status, 60, true);
        let icon_names: Vec<_> = low
            .spans()
            .iter()
            .filter_map(|span| span.icon.as_ref().map(Icon::name))
            .collect();
        assert_eq!(icon_names, ["pause", "volume-1"]);
        let pause_span = low
            .spans()
            .iter()
            .find(|span| span.icon.as_ref().map(Icon::name) == Some("pause"))
            .expect("pause span");
        assert_eq!(pause_span.style, "file_select/metadata/paused");

        status.muted = true;
        let (muted, _) = format_transport_bar(&status, 60, true);
        assert!(
            muted
                .spans()
                .iter()
                .any(|s| s.icon.as_ref().map(Icon::name) == Some("volume-x"))
        );

        status.has_audio = false;
        let (no_audio, _) = format_transport_bar(&status, 60, true);
        assert!(
            no_audio
                .spans()
                .iter()
                .any(|s| s.icon.as_ref().map(Icon::name) == Some("volume-off"))
        );

        // Narrow width omits progress track cleanly without panicking.
        status.duration_secs = None;
        let (narrow, _) = format_transport_bar(&status, 18, true);
        assert!(!narrow.text().contains('●'));
    }

    struct StubPlayback {
        frame: Option<crate::preview::MediaFrame>,
        status: MediaStatus,
    }

    impl MediaPlayback for StubPlayback {
        fn take_frame(&mut self) -> Option<crate::preview::MediaFrame> {
            self.frame.take()
        }

        fn status(&self) -> MediaStatus {
            self.status.clone()
        }

        fn toggle_pause(&mut self) {
            self.status.playing = !self.status.playing;
        }
        fn set_paused(&mut self, _paused: bool) {}
        fn seek(&mut self, target_secs: f64) {
            self.status.position_secs = target_secs;
        }
        fn seek_by(&mut self, _delta_secs: f64) {}
        fn step_frame(&mut self, _delta: i32) {}
        fn toggle_mute(&mut self) {}
        fn set_volume(&mut self, _volume: f32) {}
        fn stop(&mut self) {}
    }

    struct StubPlayer;

    impl MediaPlayer for StubPlayer {
        fn open(
            &self,
            _path: &Path,
            _spec: MediaOpenSpec,
            _wake: Arc<dyn Fn() + Send + Sync>,
        ) -> std::result::Result<Box<dyn MediaPlayback>, String> {
            let img = RgbaImage::from_fn(16, 16, |_, _| {
                canopy_widgets::image::Rgba([20, 40, 80, 255])
            });
            Ok(Box::new(StubPlayback {
                frame: Some(crate::preview::MediaFrame {
                    image: Arc::new(img),
                    pts_secs: 15.0,
                }),
                status: sample_status(),
            }))
        }
    }

    #[test]
    fn a_press_plays_pauses_or_seeks_by_where_it_lands() -> anyhow::Result<()> {
        use canopy::testing::harness::Harness;

        use crate::test_support::mouse_at;

        let mut harness = Harness::builder(VideoPlayerPane::new())
            .register::<VideoPlayerPane>()
            .size(60, 12)
            .build()?;
        let player: Arc<dyn MediaPlayer> = Arc::new(StubPlayer);
        harness.with_root_widget_context(|pane: &mut VideoPlayerPane, ctx| {
            pane.start(ctx, Path::new("clip.mp4"), &player, 15.0, None)
        })?;
        harness.render()?;
        let bar = harness.tbuf().lines()[11].clone();
        let column = |text: &str| {
            let at = bar.find(text).expect("drawn on the bar");
            i32::try_from(bar[..at].chars().count()).expect("a column")
        };
        let first = column("━");
        let last = column(" vol") - 1;
        let state = |harness: &mut Harness| {
            harness.with_root_widget(|pane: &mut VideoPlayerPane| {
                let status = pane.playback_status().expect("playback");
                (status.playing, status.position_secs)
            })
        };
        let mut press = |x: i32, y: i32| -> anyhow::Result<(bool, f64)> {
            mouse_at(&mut harness, mouse::Action::Down, x, y)?;
            mouse_at(&mut harness, mouse::Action::Up, x, y)?;
            harness.render()?;
            Ok(state(&mut harness))
        };

        // The picture and the icon both play and pause.
        assert_eq!(press(30, 5)?, (false, 15.0));
        assert_eq!(press(30, 5)?, (true, 15.0));
        assert_eq!(press(1, 11)?, (false, 15.0));

        // The timeline seeks, and a paused video stays paused.
        assert_eq!(press(first, 11)?, (false, 0.0));
        assert_eq!(press(last, 11)?, (false, 60.0));
        let (_, middle) = press(i32::midpoint(first, last), 11)?;
        assert!((middle - 30.0).abs() < 1.0, "middle: {middle}");

        // The clock and the volume are not controls.
        assert_eq!(press(5, 11)?, (false, middle));
        assert_eq!(press(last + 3, 11)?, (false, middle));
        Ok(())
    }

    #[test]
    fn the_timeline_follows_the_pixel_and_needs_a_duration() {
        let press = |x: i32, pixel: u16| mouse::MouseEvent {
            offset: Some(mouse::CellOffset {
                x: pixel,
                y: 0,
                width: 10,
                height: 20,
            }),
            action: mouse::Action::Down,
            button: mouse::Button::Left,
            modifiers: canopy::input::key::Empty,
            location: canopy::geom::PointI32 { x, y: 0 },
        };
        let mut status = sample_status();
        let (_, controls) = format_transport_bar(&status, 60, false);
        let seek = |x, pixel| match controls.at(press(x, pixel)) {
            Some(Control::Seek(fraction)) => fraction,
            other => panic!("not on the timeline: {other:?}"),
        };
        let start = i32::try_from(controls.timeline.start).expect("a column");
        assert!(seek(start + 4, 1) < seek(start + 4, 8));
        assert!(seek(start + 4, 8) < seek(start + 5, 1));

        status.duration_secs = None;
        let (_, controls) = format_transport_bar(&status, 60, false);
        assert!(controls.timeline.is_empty() && !controls.button.is_empty());
        status.error = Some("no decoder".into());
        let (_, controls) = format_transport_bar(&status, 60, false);
        assert_eq!(controls, TransportControls::default());
    }

    #[test]
    fn video_player_renders_kitty_icons_updates_stroke_and_keeps_video_when_icons_disabled()
    -> anyhow::Result<()> {
        use canopy::{
            icon::IconStyle,
            render::{GraphicsCapabilities, PLACEHOLDER_CHAR},
            testing::harness::Harness,
        };

        let mut harness = Harness::builder(VideoPlayerPane::new())
            .register::<VideoPlayerPane>()
            .size(60, 12)
            .build()?;
        harness.canopy.set_graphics(GraphicsCapabilities {
            kitty_placeholders: true,
            cell_pixels: Some((18, 36)),
        });
        harness
            .canopy
            .set_icon_provider(Some(Box::new(canopy_icons::IconCache::lucide())));

        let player: Arc<dyn MediaPlayer> = Arc::new(StubPlayer);
        harness.with_root_widget_context(|pane: &mut VideoPlayerPane, ctx| {
            pane.start(ctx, Path::new("clip.mp4"), &player, 15.0, None)
        })?;
        harness.render()?;

        // Frame carries 3 graphics: video ImageView + 2 transport icons (play &
        // volume-2).
        let graphics_initial = harness.buf().graphics().to_vec();
        let icon_graphics: Vec<_> = graphics_initial
            .iter()
            .filter(|g| g.rows == 1 && g.cols == 2)
            .collect();
        assert_eq!(icon_graphics.len(), 2, "expected play and volume-2 icons");
        assert!(
            graphics_initial.iter().any(|g| g.rows > 1),
            "expected video ImageView graphic"
        );
        // Bottom row contains Kitty placeholder cells AND readable screen_text.
        let bottom_y = 11;
        let has_placeholder = (0..60).any(|x| {
            harness
                .buf()
                .get(canopy::geom::Point { x, y: bottom_y })
                .is_some_and(|cell| cell.ch == PLACEHOLDER_CHAR)
        });
        assert!(
            has_placeholder,
            "transport bar should emit Kitty icon placeholders"
        );
        let text = harness.buf().screen_text();
        assert!(text.contains("▶ 00:15 / 01:00"), "screen_text: {text}");

        // Increasing stroke_width re-rasterizes icons with new GraphicIds and
        // more ink.
        let initial_alpha: u64 = icon_graphics
            .iter()
            .flat_map(|g| g.rgba.as_chunks::<4>().0.iter().map(|px| u64::from(px[3])))
            .sum();
        let initial_ids: Vec<_> = icon_graphics.iter().map(|g| g.id).collect();
        harness
            .canopy
            .set_icon_style(IconStyle::new().with_stroke_tenths(36));
        harness.render()?;
        let graphics_thick = harness.buf().graphics().to_vec();
        let thick_icons: Vec<_> = graphics_thick
            .iter()
            .filter(|g| g.rows == 1 && g.cols == 2)
            .collect();
        assert_eq!(thick_icons.len(), 2);
        let thick_ids: Vec<_> = thick_icons.iter().map(|g| g.id).collect();
        assert_ne!(initial_ids, thick_ids);
        let thick_alpha: u64 = thick_icons
            .iter()
            .flat_map(|g| g.rgba.as_chunks::<4>().0.iter().map(|px| u64::from(px[3])))
            .sum();
        assert!(thick_alpha > initial_alpha);

        // Disabling icons removes icon graphics while keeping video ImageView
        // intact.
        harness.canopy.set_icons_enabled(false);
        harness.render()?;
        let graphics_disabled = harness.buf().graphics().to_vec();
        assert!(
            graphics_disabled.iter().all(|g| g.rows > 1),
            "icon graphics should be absent when icons are disabled"
        );
        assert!(
            !graphics_disabled.is_empty(),
            "video ImageView Kitty graphic must stay active when icons are disabled"
        );
        assert!(harness.buf().screen_text().contains("vol 75%"));
        Ok(())
    }
}
