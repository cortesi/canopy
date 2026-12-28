//! Responsive multi-frame contact-sheet widget (`FilmstripPane`).
//!
//! Displays a metadata header and a dynamic grid of captioned thumbnail frames
//! (such as equidistant video screenshots) that adapts its column count and
//! tile dimensions to the pane size, falling back smoothly to vertical
//! scrolling on narrow or short viewports. Supports both Kitty native graphics
//! placeholders and cached Canopy mosaic cells, plus full-pane single-frame
//! inspection and zoom.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use canopy::{
    Context, EventOutcome, NodeId, NodeName, TypedId, ViewContext, Widget,
    error::Result,
    geom::{Line, Point, Rect, Size},
    icon::Icon,
    input::Event,
    layout::{CanvasContext, Layout, LayoutOverride, ScrollDirection, ScrollOp},
    render::{GraphicId, GraphicPlacement, MAX_PLACEHOLDER_DIM, Render},
    status::StatusItem,
    text::Span,
};
use canopy_widgets::{
    ImageView,
    image::RgbaImage,
    mosaic::{self, tier_for},
};

use crate::{
    preview::{MediaPlayer, MediaStatus, PlaybackAudio, StripFrame, StripFrames},
    video_player_pane::{VideoPlayerPane, primary_press},
};

/// Footer status priority for compact strip metadata (such as `"04:12 ·
/// 1080p"`).
const STRIP_STATUS_PRIORITY: i32 = 41;

/// Minimum legible width of one thumbnail tile, in terminal columns.
const MIN_TILE_COLS: u32 = 18;

/// Minimum legible height of one thumbnail tile, in terminal rows.
const MIN_TILE_ROWS: u32 = 5;

/// Horizontal gap between adjacent grid columns, in terminal columns.
const COL_GAP: u32 = 2;

/// Vertical gap after a row's caption before the next grid row.
const ROW_GAP: u32 = 1;

/// Outer horizontal margin on each side of the grid.
const MARGIN_X: u32 = 1;

/// Computed layout of the responsive grid for one viewport size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GridLayout {
    /// Number of header rows reserved above the grid (`0`, `1`, or `2`).
    pub(crate) header_rows: u32,
    /// Number of thumbnail columns (`1..=4`).
    pub(crate) cols: u32,
    /// Number of grid rows.
    pub(crate) rows: u32,
    /// Width of each thumbnail tile, in columns.
    pub(crate) tile_w: u32,
    /// Height of each thumbnail tile, in rows.
    pub(crate) tile_h: u32,
    /// Total height of the canvas, in rows.
    pub(crate) total_h: u32,
}

/// Choose the responsive grid geometry for `frame_count` frames of aspect ratio
/// `frame_aspect` (`width / height`) in a viewport of `view` cells.
///
/// Prefers the column count (`1..=4`) that fits all frames inside the viewport
/// with the largest rendered tile area. When no column count fits vertically
/// above [`MIN_TILE_ROWS`], chooses the largest legible column count (down to
/// 1 column on narrow panes) and lets the canvas scroll vertically.
#[must_use]
pub(crate) fn compute_grid(
    view: Size,
    frame_count: usize,
    has_header: bool,
    frame_aspect: f32,
    cell_aspect: f32,
    preferred_cols: Option<u32>,
) -> GridLayout {
    let header_rows = if !has_header || view.h < 6 {
        0
    } else if view.h < 14 {
        1
    } else {
        2
    };
    if frame_count == 0 || view.w == 0 || view.h == 0 {
        return GridLayout {
            header_rows,
            cols: 1,
            rows: 0,
            tile_w: view.w,
            tile_h: 0,
            total_h: view.h.max(header_rows),
        };
    }

    let inner_w = view.w.saturating_sub(MARGIN_X * 2).max(1);
    let avail_h = view.h.saturating_sub(header_rows);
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

    let n = u32::try_from(frame_count).unwrap_or(u32::MAX);
    let max_cols = n.clamp(1, 4);

    // If the producer computed a complete balanced rectangle (e.g. 3×2 = 6),
    // honor its column count whenever it fits cleanly without scrolling.
    if let Some(pref) = preferred_cols
        && (1..=max_cols).contains(&pref)
        && let Some(candidate) = candidate_grid(
            view,
            header_rows,
            inner_w,
            avail_h,
            n,
            pref,
            aspect,
            cell_aspect,
        )
        && let Some((_, layout)) = candidate.fitted
    {
        return layout;
    }

    let mut best_fit: Option<(u64, GridLayout)> = None;
    let mut best_scroll: Option<(u64, GridLayout)> = None;

    for cols in 1..=max_cols {
        let Some(candidate) = candidate_grid(
            view,
            header_rows,
            inner_w,
            avail_h,
            n,
            cols,
            aspect,
            cell_aspect,
        ) else {
            continue;
        };
        if let Some((area, layout)) = candidate.fitted
            && best_fit.as_ref().is_none_or(|(best, _)| area > *best)
        {
            best_fit = Some((area, layout));
        }
        if best_scroll
            .as_ref()
            .is_none_or(|(best, _)| candidate.scroll.0 > *best)
        {
            best_scroll = Some(candidate.scroll);
        }
    }

    best_fit.or(best_scroll).map_or(
        GridLayout {
            header_rows,
            cols: 1,
            rows: n,
            tile_w: inner_w,
            tile_h: MIN_TILE_ROWS,
            total_h: view.h,
        },
        |(_, layout)| layout,
    )
}

/// Fitted and scrollable candidate geometries for one column count.
struct GridCandidate {
    fitted: Option<(u64, GridLayout)>,
    scroll: (u64, GridLayout),
}

/// Evaluate one candidate column count `cols`, returning an optional fitted
/// layout (no scrolling required) alongside its scrollable fallback.
#[allow(
    clippy::too_many_arguments,
    reason = "pure geometry helper splitting compute_grid cleanly"
)]
fn candidate_grid(
    view: Size,
    header_rows: u32,
    inner_w: u32,
    avail_h: u32,
    n: u32,
    cols: u32,
    aspect: f32,
    cell_aspect: f32,
) -> Option<GridCandidate> {
    let gaps = COL_GAP.saturating_mul(cols - 1);
    if cols > 1 && inner_w < cols.saturating_mul(MIN_TILE_COLS).saturating_add(gaps) {
        return None;
    }
    let max_tile_w = inner_w.saturating_sub(gaps) / cols;
    if max_tile_w == 0 {
        return None;
    }
    let rows = n.div_ceil(cols);
    let fixed_row_overhead = rows.saturating_add(ROW_GAP.saturating_mul(rows.saturating_sub(1)));
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "terminal cell dimensions are small positive integers"
    )]
    let ideal_h = ((max_tile_w as f32) / (aspect * cell_aspect))
        .round()
        .max(1.0) as u32;

    let build = |tile_h: u32| -> (u64, GridLayout) {
        #[expect(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "terminal cell dimensions are small positive integers"
        )]
        let tile_w = ((tile_h as f32) * aspect * cell_aspect)
            .round()
            .clamp(1.0, max_tile_w as f32) as u32;
        let total_h = header_rows
            .saturating_add(rows.saturating_mul(tile_h))
            .saturating_add(fixed_row_overhead)
            .max(view.h);
        let area = u64::from(tile_w).saturating_mul(u64::from(tile_h));
        (
            area,
            GridLayout {
                header_rows,
                cols,
                rows,
                tile_w,
                tile_h,
                total_h,
            },
        )
    };

    let fitted = (avail_h >= fixed_row_overhead.saturating_add(rows.saturating_mul(MIN_TILE_ROWS)))
        .then(|| {
            let max_row_h = (avail_h.saturating_sub(fixed_row_overhead)) / rows;
            build(ideal_h.min(max_row_h).max(1))
        });
    let scroll = build(ideal_h.clamp(MIN_TILE_ROWS, 18));
    Some(GridCandidate { fitted, scroll })
}

/// Cached mosaic rendering for one thumbnail slot.
struct CachedTile {
    size: Size,
    ground: [u8; 3],
    tier: canopy_widgets::mosaic::Tier,
    revision: u64,
    cells: Vec<canopy_widgets::mosaic::Cell<[u8; 3]>>,
}

/// Decoded pixels and cached mosaic for a ready slot.
struct ReadySlot {
    revision: u64,
    rgba_arc: std::sync::Arc<Vec<u8>>,
    width: u32,
    height: u32,
    mosaic: Option<CachedTile>,
}

/// Per-frame rendering cache (stable Kitty ID + optional ready pixels).
struct SlotRender {
    graphic_id: GraphicId,
    ready: Option<ReadySlot>,
}

/// Responsive contact-sheet widget for multi-frame previews (videos, etc.).
pub struct FilmstripPane {
    /// Mounted child [`ImageView`] shown only while inspecting a single frame.
    inspect_view: Option<TypedId<ImageView>>,
    /// Mounted child [`VideoPlayerPane`] shown while streaming live playback.
    video_player: Option<TypedId<VideoPlayerPane>>,
    /// Path of the media file displayed by this pane (for live playback).
    media_path: Option<PathBuf>,
    /// Pluggable media player factory used when the user launches playback.
    media_player: Option<Arc<dyn MediaPlayer>>,
    /// Whether this pane accepts focus directly (enabled for main view and
    /// pinned tabs).
    focusable: bool,
    /// Metadata header text shown above the grid.
    header: String,
    /// Compact metadata string for the footer.
    compact_status: String,
    /// Optional known aspect ratio from probed stream metadata.
    aspect_ratio: Option<f32>,
    /// Optional preferred column count for a complete balanced rectangle.
    preferred_cols: Option<u32>,
    /// Displayed frames (some slots may hold `image: None` while loading).
    frames: Vec<StripFrame>,
    /// Per-slot graphics & mosaic caches aligned with `frames`.
    slots: Vec<SlotRender>,
    /// Monotonic counter bumped whenever a slot's pixels are assigned.
    revision: u64,
    /// Active single-frame inspect index, or `None` in grid overview mode.
    inspecting: Option<usize>,
    /// Last selected tile index (remembered across inspect enter/exit).
    selected: usize,
}

impl Default for FilmstripPane {
    fn default() -> Self {
        Self::new()
    }
}

impl FilmstripPane {
    /// Create an empty contact-sheet widget.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inspect_view: None,
            video_player: None,
            media_path: None,
            media_player: None,
            focusable: false,
            header: String::new(),
            compact_status: String::new(),
            aspect_ratio: None,
            preferred_cols: None,
            frames: Vec::new(),
            slots: Vec::new(),
            revision: 1,
            inspecting: None,
            selected: 0,
        }
    }

    /// Associate a media file path and player factory so this strip can launch
    /// live in-pane video playback.
    pub fn set_media_source(
        &mut self,
        path: Option<PathBuf>,
        player: Option<Arc<dyn MediaPlayer>>,
    ) {
        self.media_path = path;
        self.media_player = player;
    }

    /// Return whether live video playback is currently open in this pane.
    #[must_use]
    pub fn playback_active(&self, context: &dyn ViewContext) -> bool {
        self.video_player.is_some_and(|node| {
            context
                .with_widget(node, |player: &VideoPlayerPane| Ok(player.active()))
                .unwrap_or(false)
        })
    }

    /// Find the live player's focus target, including while it is paused.
    pub(crate) fn active_player(&self, context: &dyn ViewContext) -> Option<canopy::NodeId> {
        self.video_player
            .filter(|_| self.playback_active(context))
            .map(Into::into)
    }

    /// Return the path currently open in live video playback, if active.
    #[must_use]
    pub fn active_media_path(&self, context: &dyn ViewContext) -> Option<PathBuf> {
        let node = self.video_player?;
        context
            .with_widget(node, |player: &VideoPlayerPane| {
                Ok(player.path().map(Path::to_path_buf))
            })
            .ok()
            .flatten()
    }

    /// Return whether live video playback is actively playing (not paused).
    #[must_use]
    pub fn is_playing(&self, context: &dyn ViewContext) -> bool {
        self.video_player.is_some_and(|node| {
            context
                .with_widget(node, |player: &VideoPlayerPane| Ok(player.is_playing()))
                .unwrap_or(false)
        })
    }

    /// Return the live playback status snapshot, if active.
    #[must_use]
    pub fn playback_status(&self, context: &dyn ViewContext) -> Option<MediaStatus> {
        let node = self.video_player?;
        context
            .with_widget(
                node,
                |player: &VideoPlayerPane| Ok(player.playback_status()),
            )
            .ok()
            .flatten()
    }

    /// Start live video playback for the configured media source, returning
    /// `true` if playback launched. Starts from the inspected frame's
    /// timestamp when in single-frame inspect mode.
    pub fn start_playback(
        &mut self,
        context: &mut dyn Context,
        return_focus: Option<NodeId>,
    ) -> Result<bool> {
        self.open_player(context, return_focus, true, PlaybackAudio::default())
    }

    /// Start from the selected timestamp and optionally give the player focus.
    pub(crate) fn open_player(
        &mut self,
        context: &mut dyn Context,
        return_focus: Option<canopy::NodeId>,
        take_focus: bool,
        audio: PlaybackAudio,
    ) -> Result<bool> {
        let (Some(player_node), Some(path), Some(factory)) = (
            self.video_player,
            self.media_path.clone(),
            self.media_player.clone(),
        ) else {
            return Ok(false);
        };
        let start_secs = self
            .inspecting
            .and_then(|idx| self.frames.get(idx))
            .map_or(0.0, |frame| frame.timestamp_secs);
        self.leave_inspect(context)?;
        context.with_widget_mut(player_node, |player: &mut VideoPlayerPane, ctx| {
            player.open_session(
                ctx,
                &path,
                &factory,
                start_secs,
                return_focus,
                take_focus,
                audio,
            )
        })?;
        Ok(true)
    }

    /// Switch an active video playback pane directly to `path` from `0.0`
    /// without dropping back to the contact-sheet thumbnails.
    pub fn switch_playback(
        &mut self,
        context: &mut dyn Context,
        path: &Path,
        player: &Arc<dyn MediaPlayer>,
        take_focus: bool,
    ) -> Result<bool> {
        let Some(player_node) = self.video_player else {
            return Ok(false);
        };
        self.media_path = Some(path.to_path_buf());
        self.media_player = Some(Arc::clone(player));
        self.clear_frames(context)?;
        context.with_widget_mut(player_node, |pane: &mut VideoPlayerPane, ctx| {
            pane.switch_source(ctx, path, player, take_focus)
        })?;
        Ok(true)
    }

    /// Toggle play/pause if playback is active, or launch playback from the
    /// contact sheet otherwise.
    pub fn toggle_playback(
        &mut self,
        context: &mut dyn Context,
        return_focus: Option<NodeId>,
    ) -> Result<bool> {
        if self.with_active_player(context, VideoPlayerPane::toggle_play)? {
            return Ok(true);
        }
        self.start_playback(context, return_focus)
    }

    /// Pause live video playback without tearing down the session.
    pub fn pause_playback(&mut self, context: &mut dyn Context) -> Result<()> {
        if let Some(player_node) = self.video_player {
            context.update(player_node, VideoPlayerPane::pause)?;
        }
        Ok(())
    }

    /// Stop live video playback and tear down subprocesses and audio handles.
    pub fn stop_playback(
        &mut self,
        context: &mut dyn Context,
        restore_focus: bool,
    ) -> Result<bool> {
        self.with_active_player(context, |player, ctx| {
            player.stop_internal(ctx, restore_focus)
        })
    }

    /// Run `f` against the mounted video player if playback is currently
    /// active, returning `true` when invoked.
    fn with_active_player(
        &self,
        context: &mut dyn Context,
        f: impl FnOnce(&mut VideoPlayerPane, &mut dyn Context) -> Result<()>,
    ) -> Result<bool> {
        let Some(player_node) = self.video_player else {
            return Ok(false);
        };
        context.with_widget_mut(player_node, |player: &mut VideoPlayerPane, ctx| {
            if !player.active() {
                return Ok(false);
            }
            f(player, ctx)?;
            Ok(true)
        })
    }

    /// Seek active video playback relatively by `delta_secs`.
    pub fn seek_media(&mut self, context: &mut dyn Context, delta_secs: f64) -> Result<bool> {
        self.with_active_player(context, |player, ctx| player.seek_by(ctx, delta_secs))
    }

    /// Toggle mute on active video playback.
    pub fn toggle_mute(&mut self, context: &mut dyn Context) -> Result<bool> {
        self.with_active_player(context, |player, ctx| player.toggle_mute(ctx))
    }

    /// Set absolute volume (`0.0..=1.0`) on active video playback.
    pub fn set_volume(&mut self, context: &mut dyn Context, volume: f32) -> Result<bool> {
        self.with_active_player(context, |player, ctx| player.set_volume(ctx, volume))
    }

    /// Return whether the active video player or inspected contact-sheet slot
    /// currently has an image available to copy.
    #[must_use]
    pub fn has_current_image(&self, context: &dyn ViewContext) -> bool {
        if let Some(player_node) = self.video_player
            && context
                .with_widget(player_node, |player: &VideoPlayerPane| {
                    Ok(player.has_current_image())
                })
                .unwrap_or(false)
        {
            return true;
        }
        self.inspecting
            .and_then(|idx| self.frames.get(idx))
            .is_some_and(|frame| frame.image.is_some())
    }

    /// Return the active video player's current frame (if playing) or the
    /// currently inspected contact-sheet frame's RGBA image (for copy).
    #[must_use]
    pub fn current_image(&self, context: &dyn ViewContext) -> Option<RgbaImage> {
        if let Some(player_node) = self.video_player
            && let Ok(Some(img)) = context.with_widget(player_node, |player: &VideoPlayerPane| {
                Ok(player.current_image())
            })
        {
            return Some(img);
        }
        self.inspected_image()
    }

    /// Set whether this pane accepts focus directly (enabled for main view and
    /// pinned tabs).
    #[must_use]
    pub const fn with_focusable(mut self, focusable: bool) -> Self {
        self.focusable = focusable;
        self
    }

    /// Return the total number of frame slots currently held (including
    /// placeholders still decoding).
    #[must_use]
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// Return how many frame slots currently hold decoded pixels.
    #[must_use]
    pub fn loaded_frame_count(&self) -> usize {
        self.frames.iter().filter(|f| f.image.is_some()).count()
    }

    /// Return whether single-frame inspect mode is active.
    #[must_use]
    pub const fn inspecting(&self) -> bool {
        self.inspecting.is_some()
    }

    /// Return the current inspect frame index, if inspecting.
    #[must_use]
    pub const fn inspect_index(&self) -> Option<usize> {
        self.inspecting
    }

    /// Return a clone of the current strip data (used when pinning an already
    /// loaded video so the pin shows immediately).
    #[must_use]
    pub fn snapshot(&self) -> Option<StripFrames> {
        (!self.frames.is_empty()).then(|| StripFrames {
            header: self.header.clone(),
            compact_status: self.compact_status.clone(),
            aspect_ratio: self.aspect_ratio,
            preferred_cols: self.preferred_cols,
            frames: self.frames.clone(),
        })
    }

    /// Return the currently inspected frame's RGBA image (for `y t` copy).
    #[must_use]
    pub fn inspected_image(&self) -> Option<RgbaImage> {
        let index = self.inspecting?;
        self.frames
            .get(index)
            .and_then(|frame| frame.image.as_deref().cloned())
    }

    /// Replace the displayed strip, stopping any active playback, exiting
    /// inspect mode, and scrolling to top.
    pub fn set_strip(&mut self, context: &mut dyn Context, strip: StripFrames) -> Result<()> {
        self.stop_playback(context, true)?;
        self.set_strip_frames(context, strip)
    }

    /// Replace the underlying contact-sheet frames without disturbing active
    /// video playback (used when background thumbnails finish for a video that
    /// is already playing).
    pub fn set_strip_frames(
        &mut self,
        context: &mut dyn Context,
        strip: StripFrames,
    ) -> Result<()> {
        self.apply_strip(strip, false);
        self.selected = 0;
        self.inspecting = None;
        if let Some(view) = self.inspect_view {
            context.set_hidden(view, true)?;
            context.update(view, |image: &mut ImageView| image.clear())?;
        }
        context.scroll(ScrollOp::To(Point::ZERO));
        Ok(())
    }

    /// Apply a progressive update to the displayed strip without resetting
    /// scroll position, exiting inspect mode, or recomputing mosaic/Kitty
    /// state for frames that were already decoded.
    pub fn update_strip(&mut self, context: &mut dyn Context, strip: StripFrames) -> Result<()> {
        let prev_inspected = self
            .inspecting
            .and_then(|idx| self.frames.get(idx))
            .and_then(|frame| frame.image.clone());
        self.apply_strip(strip, true);
        if let Some(index) = self.inspecting {
            match self.frames.get(index).and_then(|f| f.image.as_ref()) {
                None => {
                    self.leave_inspect(context)?;
                }
                Some(rgba)
                    if !prev_inspected
                        .as_ref()
                        .is_some_and(|prev| Arc::ptr_eq(prev, rgba)) =>
                {
                    self.show_inspect_frame(context, index)?;
                }
                Some(_) => {}
            }
        }
        Ok(())
    }

    /// Synchronize `frames` and per-slot caches, reusing already-ready slots
    /// when `preserve_ready` is set and their pixel dimensions/contents match.
    fn apply_strip(&mut self, strip: StripFrames, preserve_ready: bool) {
        self.header = strip.header;
        self.compact_status = strip.compact_status;
        self.aspect_ratio = strip.aspect_ratio;
        self.preferred_cols = strip.preferred_cols;
        let old_slots = std::mem::take(&mut self.slots);
        let old_frames = std::mem::replace(&mut self.frames, strip.frames);

        let mut old_slots_iter = old_slots.into_iter();
        for (idx, frame) in self.frames.iter().enumerate() {
            let prev = old_slots_iter.next();
            let graphic_id = prev
                .as_ref()
                .map_or_else(GraphicId::allocate, |slot| slot.graphic_id);
            let ready = match &frame.image {
                Some(rgba) => {
                    let unchanged = preserve_ready
                        && old_frames
                            .get(idx)
                            .and_then(|old| old.image.as_ref())
                            .is_some_and(|old| std::sync::Arc::ptr_eq(old, rgba));
                    if unchanged && let Some(Some(existing)) = prev.map(|slot| slot.ready) {
                        Some(existing)
                    } else {
                        self.revision = self.revision.wrapping_add(1);
                        Some(ReadySlot {
                            revision: self.revision,
                            rgba_arc: std::sync::Arc::new(rgba.as_raw().clone()),
                            width: rgba.width(),
                            height: rgba.height(),
                            mosaic: None,
                        })
                    }
                }
                None => None,
            };
            self.slots.push(SlotRender { graphic_id, ready });
        }
    }

    /// Clear all frames and reset state.
    pub fn clear(&mut self, context: &mut dyn Context) -> Result<()> {
        self.stop_playback(context, true)?;
        self.clear_frames(context)
    }

    /// Clear contact-sheet frames and inspect state without stopping active
    /// video playback.
    pub fn clear_frames(&mut self, context: &mut dyn Context) -> Result<()> {
        self.header.clear();
        self.compact_status.clear();
        self.aspect_ratio = None;
        self.preferred_cols = None;
        self.frames.clear();
        self.slots.clear();
        self.inspecting = None;
        self.selected = 0;
        if let Some(view) = self.inspect_view {
            context.set_hidden(view, true)?;
            context.update(view, |image: &mut ImageView| image.clear())?;
        }
        Ok(())
    }

    /// Enter single-frame full-pane inspection on the first ready frame.
    pub fn enter_inspect(&mut self, context: &mut dyn Context) -> Result<bool> {
        let target = self
            .frames
            .get(self.selected)
            .is_some_and(|f| f.image.is_some())
            .then_some(self.selected)
            .or_else(|| self.frames.iter().position(|f| f.image.is_some()));
        let Some(idx) = target else {
            return Ok(false);
        };
        self.show_inspect_frame(context, idx)?;
        Ok(true)
    }

    /// Step to the next or previous loaded frame while in single-frame inspect
    /// mode.
    pub fn step_inspect(&mut self, context: &mut dyn Context, delta: i32) -> Result<bool> {
        let Some(current) = self.inspecting else {
            return Ok(false);
        };
        if self.frames.is_empty() || delta == 0 {
            return Ok(true);
        }
        let target = if delta > 0 {
            let steps = delta.unsigned_abs() as usize;
            self.frames
                .iter()
                .enumerate()
                .skip(current + 1)
                .filter(|(_, f)| f.image.is_some())
                .nth(steps.saturating_sub(1))
                .or_else(|| {
                    self.frames
                        .iter()
                        .enumerate()
                        .skip(current + 1)
                        .rfind(|(_, f)| f.image.is_some())
                })
                .map_or(current, |(i, _)| i)
        } else {
            let steps = delta.unsigned_abs() as usize;
            self.frames
                .iter()
                .enumerate()
                .take(current)
                .rev()
                .filter(|(_, f)| f.image.is_some())
                .nth(steps.saturating_sub(1))
                .or_else(|| {
                    self.frames
                        .iter()
                        .enumerate()
                        .take(current)
                        .find(|(_, f)| f.image.is_some())
                })
                .map_or(current, |(i, _)| i)
        };
        if target != current {
            self.show_inspect_frame(context, target)?;
        }
        Ok(true)
    }

    /// Translate a page/top/bottom scroll operation into frame steps while
    /// inspecting a single frame. Returns whether inspect mode was active.
    pub fn scroll_inspect(&mut self, context: &mut dyn Context, op: ScrollOp) -> Result<bool> {
        if self.inspecting.is_none() {
            return Ok(false);
        }
        let delta = match op {
            ScrollOp::Pages(ScrollDirection::Up, count) => {
                -i32::try_from(count).unwrap_or(i32::MAX)
            }
            ScrollOp::Pages(_, count) => i32::try_from(count).unwrap_or(i32::MAX),
            ScrollOp::To(Point { y: 0, .. }) | ScrollOp::Top => i32::MIN / 2,
            ScrollOp::To(Point { y: u32::MAX, .. }) | ScrollOp::Bottom => i32::MAX / 2,
            _ => 0,
        };
        if delta != 0 {
            self.step_inspect(context, delta)?;
        }
        Ok(true)
    }

    /// Exit single-frame inspect mode back to the responsive contact sheet.
    pub fn leave_inspect(&mut self, context: &mut dyn Context) -> Result<bool> {
        if self.inspecting.is_none() {
            return Ok(false);
        }
        self.inspecting = None;
        if let Some(view) = self.inspect_view {
            context.set_hidden(view, true)?;
            context.update(view, |image: &mut ImageView| image.clear())?;
        }
        Ok(true)
    }

    /// Return whether the inspected single frame is currently zoomed.
    #[must_use]
    pub fn is_inspect_zoomed(&self, context: &dyn ViewContext) -> bool {
        self.inspecting.is_some()
            && self
                .inspect_view
                .and_then(|node| context.view_of(node))
                .is_some_and(|view| {
                    let size = view.content_size();
                    view.canvas.w > size.w || view.canvas.h > size.h
                })
    }

    /// Return whether a zoomed inspected frame still has content to its right.
    #[must_use]
    pub fn can_pan_inspect_right(&self, context: &dyn ViewContext) -> bool {
        self.inspecting.is_some()
            && self
                .inspect_view
                .and_then(|node| context.view_of(node))
                .is_some_and(|view| {
                    view.scroll.x.saturating_add(view.content_size().w) < view.canvas.w
                })
    }

    /// Refit the inspected frame to the viewport.
    pub fn fit(&mut self, context: &mut dyn Context) -> Result<()> {
        if self.inspecting.is_some()
            && let Some(view) = self.inspect_view
        {
            context.with_widget_mut(view, |image: &mut ImageView, ctx| image.fit(ctx))?;
        }
        Ok(())
    }

    /// Pan the inspected frame when zoomed, or step to the adjacent frame when
    /// unzoomed. Return `false` if not in inspect mode.
    pub fn pan_inspect(&mut self, context: &mut dyn Context, dir: ScrollDirection) -> Result<bool> {
        if self.inspecting.is_none() {
            return Ok(false);
        }
        if self.is_inspect_zoomed(context) {
            self.pan(context, dir)?;
        } else {
            let delta = match dir {
                ScrollDirection::Right | ScrollDirection::Down => 1,
                ScrollDirection::Left | ScrollDirection::Up => -1,
            };
            self.step_inspect(context, delta)?;
        }
        Ok(true)
    }

    /// Pan the inspected frame when zoomed.
    pub fn pan(&mut self, context: &mut dyn Context, dir: ScrollDirection) -> Result<()> {
        if self.inspecting.is_some()
            && let Some(view) = self.inspect_view
        {
            context.with_widget_mut(view, |image: &mut ImageView, ctx| image.pan(ctx, dir))?;
        }
        Ok(())
    }

    /// Show frame `index` in the child [`ImageView`].
    fn show_inspect_frame(&mut self, context: &mut dyn Context, index: usize) -> Result<()> {
        let Some(rgba) = self.frames.get(index).and_then(|f| f.image.as_ref()) else {
            return Ok(());
        };
        let rgba = std::sync::Arc::clone(rgba);
        self.inspecting = Some(index);
        self.selected = index;
        if let Some(view) = self.inspect_view {
            context.set_hidden(view, false)?;
            context.update(view, |image: &mut ImageView| image.set_shared_image(rgba))?;
        }
        Ok(())
    }

    /// Representative aspect ratio of the displayed frames (falling back to
    /// probed stream metadata before frame 0 arrives).
    fn frame_aspect(&self) -> f32 {
        self.frames
            .iter()
            .filter_map(|f| f.image.as_ref())
            .find(|img| img.height() > 0)
            .map(|img| {
                #[expect(clippy::cast_precision_loss, reason = "thumbnail dimensions <= 1280")]
                {
                    img.width() as f32 / img.height() as f32
                }
            })
            .or(self.aspect_ratio)
            .unwrap_or(16.0 / 9.0)
    }

    /// Render the contact-sheet grid into `render` within the visible rect.
    fn render_grid(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let view = ctx.view();
        let visible = view.view_rect();
        if visible.w == 0 || visible.h == 0 {
            return Ok(());
        }
        let origin = view.content_origin();
        let bounds = Rect::new(origin.x, origin.y, visible.w, visible.h);
        render.fill("background", bounds, ' ')?;

        if self.frames.is_empty() {
            return Ok(());
        }

        let graphics = render.graphics();
        let grid = compute_grid(
            view.content_size(),
            self.frames.len(),
            !self.header.is_empty(),
            self.frame_aspect(),
            graphics.cell_aspect(),
            self.preferred_cols,
        );

        // Draw metadata header and divider when scrolled into view.
        if grid.header_rows >= 1 && !self.header.is_empty() && visible.tl.y == 0 {
            let text_w = visible.w.saturating_sub(MARGIN_X * 2);
            let clipped = clip_chars(&self.header, text_w as usize);
            render.text(
                "file_select/heading",
                Line::new(origin.x + MARGIN_X, origin.y, text_w),
                &clipped,
            )?;
        }
        if grid.header_rows >= 2 && visible.tl.y <= 1 {
            let local_y = 1 - visible.tl.y;
            let rule_w = visible.w.saturating_sub(MARGIN_X * 2);
            let rule = "─".repeat(rule_w as usize);
            render.text(
                "file_select/separator",
                Line::new(origin.x + MARGIN_X, origin.y + local_y, rule_w),
                &rule,
            )?;
        }

        let row_stride = grid.tile_h + 1 + ROW_GAP;
        let inner_w = visible.w.saturating_sub(MARGIN_X * 2);
        let grid_w = grid
            .cols
            .saturating_mul(grid.tile_w)
            .saturating_add(COL_GAP.saturating_mul(grid.cols.saturating_sub(1)));
        let left_pad = MARGIN_X + inner_w.saturating_sub(grid_w) / 2;

        let tier = tier_for(render.glyphs());
        let use_kitty = graphics.kitty_placeholders;

        for idx in 0..self.frames.len() {
            let idx_u32 = u32::try_from(idx).unwrap_or(0);
            let row = idx_u32 / grid.cols;
            let col = idx_u32 % grid.cols;
            let tile_x = left_pad + col * (grid.tile_w + COL_GAP);
            let tile_y = grid.header_rows + row * row_stride;
            let tile_area = Rect::new(tile_x, tile_y, grid.tile_w, grid.tile_h);

            if let Some(shown) = tile_area.intersect(visible) {
                self.render_tile(
                    render, idx, tile_area, shown, visible, origin, bounds, tier, use_kitty,
                )?;
            }

            // Draw timestamp caption directly below the tile.
            let caption_y = tile_y + grid.tile_h;
            if caption_y >= visible.tl.y && caption_y < visible.tl.y + visible.h {
                let local_y = origin.y + (caption_y - visible.tl.y);
                let caption = &self.frames[idx].caption;
                if !caption.is_empty() && tile_x >= visible.tl.x {
                    let local_x = origin.x + (tile_x - visible.tl.x);
                    let max_w = (origin.x + visible.w)
                        .saturating_sub(local_x)
                        .min(grid.tile_w);
                    let clipped = clip_chars(caption, max_w as usize);
                    render.text(
                        "file_select/metadata",
                        Line::new(local_x, local_y, max_w),
                        &clipped,
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Render a single visible tile either via Kitty placeholders or cached
    /// mosaic cells.
    #[allow(
        clippy::too_many_arguments,
        reason = "render helper carries viewport rectangles and graphics mode"
    )]
    fn render_tile(
        &mut self,
        render: &mut Render,
        idx: usize,
        tile_area: Rect,
        shown: Rect,
        visible: Rect,
        origin: Point,
        bounds: Rect,
        tier: canopy_widgets::mosaic::Tier,
        use_kitty: bool,
    ) -> Result<()> {
        let dest_local = Rect::new(
            origin.x + (shown.tl.x - visible.tl.x),
            origin.y + (shown.tl.y - visible.tl.y),
            shown.w,
            shown.h,
        );
        let graphic_id = self.slots[idx].graphic_id;
        let Some(ready) = self.slots[idx].ready.as_mut() else {
            return render_placeholder(render, tile_area, visible, origin, dest_local);
        };
        let revision = ready.revision;
        if use_kitty {
            let cols = tile_area.w.min(MAX_PLACEHOLDER_DIM);
            let rows = tile_area.h.min(MAX_PLACEHOLDER_DIM);
            let kitty_dest = Rect::new(
                dest_local.tl.x,
                dest_local.tl.y,
                dest_local.w.min(cols),
                dest_local.h.min(rows),
            );
            let tile_origin = Point {
                x: shown.tl.x - tile_area.tl.x,
                y: shown.tl.y - tile_area.tl.y,
            };
            return render.put_image(
                "background",
                kitty_dest,
                tile_origin,
                GraphicPlacement {
                    id: graphic_id,
                    revision,
                    rgba: std::sync::Arc::clone(&ready.rgba_arc),
                    width: ready.width,
                    height: ready.height,
                    cols,
                    rows,
                    src_x: 0,
                    src_y: 0,
                    src_width: ready.width,
                    src_height: ready.height,
                },
            );
        }

        let ground_style = render.resolve_base_style("background");
        let sample_pt = Point {
            x: dest_local.tl.x,
            y: dest_local.tl.y,
        };
        let (r, g, b) = ground_style.resolve_at(bounds, sample_pt).bg.rgb();
        let ground = [r, g, b];
        let tile_size = Size::new(tile_area.w, tile_area.h);
        let needs_match = ready.mosaic.as_ref().is_none_or(|cached| {
            cached.size != tile_size
                || cached.ground != ground
                || cached.tier != tier
                || cached.revision != revision
        });
        if needs_match && let Some(image) = self.frames[idx].image.as_ref() {
            let cells = canopy_widgets::image_cells(image, tile_size, ground, tier);
            ready.mosaic = Some(CachedTile {
                size: tile_size,
                ground,
                tier,
                revision,
                cells,
            });
        }
        if let Some(cached) = &ready.mosaic {
            let w = tile_area.w;
            for (cell_idx, cell) in cached.cells.iter().enumerate() {
                let cell_idx = u32::try_from(cell_idx).unwrap_or(0);
                let at = Point {
                    x: tile_area.tl.x + cell_idx % w,
                    y: tile_area.tl.y + cell_idx / w,
                };
                if !visible.contains_point(at) {
                    continue;
                }
                let local = Point {
                    x: origin.x + (at.x - visible.tl.x),
                    y: origin.y + (at.y - visible.tl.y),
                };
                mosaic::put_cell(render, bounds, local, cell.fg, cell.bg, cell.ch)?;
            }
        }
        Ok(())
    }
}

/// Render a recessed loading placeholder for a tile whose pixels have not
/// arrived yet.
fn render_placeholder(
    render: &mut Render,
    tile_area: Rect,
    visible: Rect,
    origin: Point,
    dest_local: Rect,
) -> Result<()> {
    render.fill("file_select/notice", dest_local, ' ')?;
    let mid_x = tile_area.tl.x + tile_area.w / 2;
    let mid_y = tile_area.tl.y + tile_area.h / 2;
    let center = Point { x: mid_x, y: mid_y };
    if visible.contains_point(center) {
        let local_x = origin.x + (mid_x - visible.tl.x);
        let local_y = origin.y + (mid_y - visible.tl.y);
        render.text("file_select/notice", Line::new(local_x, local_y, 1), "…")?;
    }
    Ok(())
}

/// Clip `text` to at most `max_chars` Unicode scalar values.
fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    if max_chars <= 1 {
        return text.chars().take(max_chars).collect();
    }
    let mut clipped: String = text.chars().take(max_chars - 1).collect();
    clipped.push('…');
    clipped
}

impl Widget for FilmstripPane {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn name(&self) -> NodeName {
        NodeName::new("filmstrip")
    }

    fn canvas(&self, view: Size, ctx: &CanvasContext) -> Size {
        if self.inspecting.is_some() || self.frames.is_empty() {
            return view;
        }
        let grid = compute_grid(
            view,
            self.frames.len(),
            !self.header.is_empty(),
            self.frame_aspect(),
            ctx.graphics().cell_aspect(),
            self.preferred_cols,
        );
        Size::new(view.w, grid.total_h.max(view.h))
    }

    fn on_mount(&mut self, context: &mut dyn Context) -> Result<()> {
        let view =
            context.add_child(context.node_id(), ImageView::empty().with_focusable(false))?;
        context.set_layout_override(view, LayoutOverride::fill())?;
        context.set_hidden(view, true)?;
        self.inspect_view = Some(view);

        let player = context.add_child(context.node_id(), VideoPlayerPane::new())?;
        context.set_layout_override(player, LayoutOverride::fill())?;
        context.set_hidden(player, true)?;
        self.video_player = Some(player);
        Ok(())
    }

    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        if self.inspecting.is_some() || self.playback_active(ctx) {
            // The child ImageView or VideoPlayerPane fills the pane and
            // renders.
            return Ok(());
        }
        self.render_grid(render, ctx)
    }

    /// Play the video on a press, as the player pauses and resumes on one.
    fn on_event(&mut self, event: &Event, context: &mut dyn Context) -> Result<EventOutcome> {
        if primary_press(event).is_none() || self.playback_active(context) {
            return Ok(EventOutcome::Ignore);
        }
        let return_focus = self.focusable.then(|| context.node_id());
        let started = self.start_playback(context, return_focus)?;
        Ok(EventOutcome::from_handled(started))
    }

    fn accept_focus(&self, _context: &dyn ViewContext) -> bool {
        self.focusable
    }

    fn status(&self, context: &dyn ViewContext) -> Vec<StatusItem> {
        if self.playback_active(context)
            && let Some(player) = self.video_player
            && let Ok(items) = context.status_of(player)
        {
            return items;
        }
        if let Some(index) = self.inspecting
            && let Some(frame) = self.frames.get(index)
        {
            let total = self.frames.len();
            let caption = if frame.caption.is_empty() {
                String::new()
            } else {
                format!(" · {}", frame.caption)
            };
            let item = StatusItem::new("frame")
                .at_end()
                .priority(STRIP_STATUS_PRIORITY);
            let item = if context.icons_active() {
                item.icon("unit", Icon::new("film"), "f ")
            } else {
                item.span("unit", "frame ")
            };
            return vec![
                item.span("value", (index + 1).to_string())
                    .span("label", " / ")
                    .span("value", total.to_string())
                    .span("metadata", caption)
                    .compact(Span::new("value", format!("{}/{total}", index + 1))),
            ];
        }
        if self.compact_status.is_empty() {
            return Vec::new();
        }
        let item = StatusItem::new("strip")
            .at_end()
            .priority(STRIP_STATUS_PRIORITY);
        let item = if context.icons_active() {
            item.icon("metadata", Icon::new("film"), "  ")
        } else {
            item
        };
        vec![item.span("metadata", self.compact_status.clone())]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_adapts_columns_from_wide_to_narrow_and_scrolls_when_small() {
        // Wide pane: fits 5 frames in 3 columns (3+2) or 2 columns with no
        // scroll.
        let wide = compute_grid(Size::new(120, 36), 5, true, 16.0 / 9.0, 2.0, None);
        assert!(wide.cols >= 2 && wide.cols <= 3, "{wide:?}");
        assert_eq!(wide.total_h, 36, "fits without scrolling");

        // Medium pane: fits in 2 columns.
        let medium = compute_grid(Size::new(60, 32), 5, true, 16.0 / 9.0, 2.0, None);
        assert_eq!(medium.cols, 2, "{medium:?}");
        assert_eq!(medium.total_h, 32);

        // Narrow pane (< 2 * MIN_TILE_COLS + gap): drops to 1 column.
        let narrow = compute_grid(Size::new(30, 30), 5, true, 16.0 / 9.0, 2.0, None);
        assert_eq!(narrow.cols, 1, "{narrow:?}");
        assert!(
            narrow.total_h > 30,
            "scrolls vertically when narrow: {narrow:?}"
        );

        // Many frames (12) on a short pane: scrolls vertically.
        let many = compute_grid(Size::new(80, 20), 12, true, 16.0 / 9.0, 2.0, None);
        assert!(many.total_h > 20, "scrolls for 12 frames: {many:?}");

        // Preferred column count from balanced grid is honored when it fits.
        let balanced = compute_grid(Size::new(120, 36), 6, true, 16.0 / 9.0, 2.0, Some(3));
        assert_eq!((balanced.cols, balanced.rows), (3, 2));
        assert_eq!(balanced.total_h, 36);
    }

    #[test]
    fn update_strip_refreshes_inspected_frame_and_leaves_when_removed() -> anyhow::Result<()> {
        let make_strip = |frames: Vec<StripFrame>| StripFrames {
            header: "video".to_owned(),
            compact_status: "10s".to_owned(),
            aspect_ratio: Some(16.0 / 9.0),
            preferred_cols: None,
            frames,
        };
        let frame = |w: u32, h: u32, rgba: [u8; 4]| StripFrame {
            timestamp_secs: 1.0,
            caption: "00:01".to_owned(),
            image: Some(Arc::new(RgbaImage::from_fn(w, h, |_, _| {
                canopy_widgets::image::Rgba(rgba)
            }))),
        };

        let mut harness = canopy::testing::harness::Harness::builder(FilmstripPane::new())
            .size(60, 20)
            .build()?;
        let inspect_id = harness
            .with_root_widget(|p: &mut FilmstripPane| p.inspect_view)
            .expect("mounted inspect image");

        harness.with_root_widget_context(|pane: &mut FilmstripPane, ctx| {
            pane.set_strip(
                ctx,
                make_strip(vec![
                    frame(8, 6, [255, 0, 0, 255]),
                    frame(8, 6, [0, 255, 0, 255]),
                ]),
            )?;
            assert!(pane.enter_inspect(ctx)?);
            assert!(pane.step_inspect(ctx, 1)?);
            Ok(())
        })?;
        assert_eq!(
            harness.with_widget(inspect_id, |view: &mut ImageView| view.image_size()),
            Size::new(8, 6)
        );

        // Live reload replaces frame 1 with new pixels/dimensions: inspect view
        // refreshes in place.
        harness.with_root_widget_context(|pane: &mut FilmstripPane, ctx| {
            pane.update_strip(
                ctx,
                make_strip(vec![
                    frame(16, 10, [0, 0, 255, 255]),
                    frame(16, 10, [255, 255, 0, 255]),
                ]),
            )
        })?;
        assert_eq!(
            harness.with_root_widget(|p: &mut FilmstripPane| p.inspect_index()),
            Some(1)
        );
        assert_eq!(
            harness.with_widget(inspect_id, |view: &mut ImageView| view.image_size()),
            Size::new(16, 10)
        );

        // If a reload removes frame 1, inspect mode exits cleanly.
        harness.with_root_widget_context(|pane: &mut FilmstripPane, ctx| {
            pane.update_strip(ctx, make_strip(vec![frame(16, 10, [0, 0, 255, 255])]))
        })?;
        assert!(!harness.with_root_widget(|p: &mut FilmstripPane| p.inspecting()));
        Ok(())
    }
}
