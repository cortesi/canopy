//! Autoplaying animated image widget (`AnimatedImagePane`) for animated GIF
//! and animated WebP previews and pinned tabs.
//!
//! Wraps a child [`ImageView`] (inheriting Kitty `t=s`/`t=t` in-place uploads,
//! mosaic rendering, zoom, and pan) and drives frame advancement through
//! [`Widget::poll`] only while visible and playing.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use canopy::{
    Context, NodeName, Register, Setup, TypedId, ViewContext, Widget, derive_commands,
    error::Result,
    icon::Icon,
    layout::{Layout, LayoutOverride, ScrollDirection},
    status::StatusItem,
    text::Span,
};
use canopy_widgets::{ImageView, image::RgbaImage};

use crate::preview::{AnimatedFrame, AnimatedImage};

/// Footer status priority for animation playback state.
const ANIM_STATUS_PRIORITY: i32 = 41;

/// Minimum frame interval enforced over remote Kitty links (`!local_fast`) so
/// SSH sessions stay responsive (10 fps).
const REMOTE_MIN_DELAY: Duration = Duration::from_millis(100);

/// Widget that plays multi-frame animated GIF/WebP images in place.
#[allow(
    clippy::struct_excessive_bools,
    reason = "playback, visibility, autoplay, focus, and completeness are independent flags"
)]
pub struct AnimatedImagePane {
    /// Mounted child [`ImageView`].
    image: Option<TypedId<ImageView>>,
    /// Whether this pane takes focus directly (enabled for pinned tabs).
    focusable: bool,
    /// Decoded frames in playback order.
    frames: Vec<AnimatedFrame>,
    /// Logical dimensions of the animation.
    width: u32,
    height: u32,
    /// Whether all frames fit within the memory budget.
    complete: bool,
    /// Zero-based index of the currently displayed frame.
    index: usize,
    /// Whether playback is currently active (user play/pause toggle).
    playing: bool,
    /// Whether the user explicitly paused playback (preserved across
    /// progressive frame arrival).
    user_paused: bool,
    /// Whether this pane is currently visible on screen (hidden panes freeze
    /// their timers so they do zero background work).
    visible: bool,
    /// Whether newly loaded animations should start playing automatically.
    autoplay: bool,
    /// When the next frame transition is due.
    next_deadline: Option<Instant>,
}

impl Default for AnimatedImagePane {
    fn default() -> Self {
        Self::new()
    }
}

#[derive_commands]
impl AnimatedImagePane {
    /// Create an empty animated image viewer.
    #[must_use]
    pub fn new() -> Self {
        Self {
            image: None,
            focusable: false,
            frames: Vec::new(),
            width: 0,
            height: 0,
            complete: true,
            index: 0,
            playing: false,
            user_paused: false,
            visible: true,
            autoplay: true,
            next_deadline: None,
        }
    }

    /// Set whether this pane accepts focus directly (enabled for pinned tabs).
    #[must_use]
    pub const fn with_focusable(mut self, focusable: bool) -> Self {
        self.focusable = focusable;
        self
    }

    /// Configure whether newly loaded animations autoplay.
    pub fn set_autoplay(&mut self, context: &mut dyn Context, autoplay: bool) -> Result<()> {
        self.autoplay = autoplay;
        if !autoplay && self.playing {
            self.playing = false;
            self.next_deadline = None;
        } else if autoplay && !self.playing && self.frames.len() > 1 {
            self.user_paused = false;
            self.playing = true;
            if self.visible {
                self.schedule_next(context)?;
            }
        }
        Ok(())
    }

    /// Return whether playback is currently running.
    #[must_use]
    pub const fn playing(&self) -> bool {
        self.playing
    }

    /// Return total decoded frames.
    #[must_use]
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// Return the zero-based current frame index.
    #[must_use]
    pub const fn frame_index(&self) -> usize {
        self.index
    }

    /// Return whether a decoded frame is currently displayed.
    #[must_use]
    pub fn has_current_image(&self) -> bool {
        self.frames.get(self.index).is_some()
    }

    /// Return a clone of the currently shown frame's RGBA image (for copy).
    #[must_use]
    pub fn current_image(&self) -> Option<RgbaImage> {
        self.frames
            .get(self.index)
            .map(|frame| (*frame.image).clone())
    }

    /// Return a clone of the loaded animation for pinning.
    #[must_use]
    pub fn snapshot(&self) -> Option<AnimatedImage> {
        (!self.frames.is_empty()).then(|| AnimatedImage {
            width: self.width,
            height: self.height,
            frames: self.frames.clone(),
            complete: self.complete,
        })
    }

    /// Load or progressively update the displayed animation.
    pub fn set_animation(
        &mut self,
        context: &mut dyn Context,
        anim: AnimatedImage,
        preserve_state: bool,
    ) -> Result<()> {
        let prev_frame = self
            .frames
            .get(self.index)
            .map(|frame| Arc::clone(&frame.image));
        let prev_dims = (self.width, self.height);
        self.width = anim.width;
        self.height = anim.height;
        self.complete = anim.complete;
        let had_frames = !self.frames.is_empty();
        self.frames = anim.frames;
        if self.frames.is_empty() {
            return self.clear(context);
        }
        if preserve_state && had_frames {
            self.index = self.index.min(self.frames.len() - 1);
            let current = &self.frames[self.index].image;
            let frame_changed = !prev_frame
                .as_ref()
                .is_some_and(|prev| Arc::ptr_eq(prev, current));
            if frame_changed {
                let dims_changed = prev_dims != (self.width, self.height)
                    || prev_frame.as_ref().map(|prev| prev.dimensions())
                        != Some(current.dimensions());
                if dims_changed {
                    if let Some(image) = self.image {
                        let shared = Arc::clone(current);
                        context.update(image, |view: &mut ImageView| {
                            view.set_shared_image(shared);
                        })?;
                    }
                } else {
                    self.push_current_frame(context)?;
                }
            }
            if self.frames.len() <= 1 {
                self.playing = false;
                self.next_deadline = None;
            } else if !self.playing && self.autoplay && !self.user_paused {
                self.playing = true;
            }
            if self.playing && self.visible && self.frames.len() > 1 && self.next_deadline.is_none()
            {
                self.schedule_next(context)?;
            }
            return Ok(());
        }
        self.index = 0;
        self.user_paused = false;
        self.playing = self.autoplay && self.frames.len() > 1;
        self.next_deadline = None;
        let first = Arc::clone(&self.frames[0].image);
        if let Some(image) = self.image {
            context.update(image, |view: &mut ImageView| view.set_shared_image(first))?;
        }
        if self.playing && self.visible {
            self.schedule_next(context)?;
        }
        Ok(())
    }

    /// Freeze or resume the animation timer when the pane hides or shows.
    pub fn set_visible(&mut self, context: &mut dyn Context, visible: bool) -> Result<()> {
        if self.visible == visible {
            return Ok(());
        }
        self.visible = visible;
        if !visible {
            self.next_deadline = None;
        } else if self.playing && self.frames.len() > 1 {
            self.schedule_next(context)?;
        }
        Ok(())
    }

    /// Clear all frames and stop timers.
    pub fn clear(&mut self, context: &mut dyn Context) -> Result<()> {
        self.frames.clear();
        self.width = 0;
        self.height = 0;
        self.index = 0;
        self.playing = false;
        self.user_paused = false;
        self.next_deadline = None;
        if let Some(image) = self.image {
            context.update(image, |view: &mut ImageView| view.clear())?;
        }
        Ok(())
    }

    /// Toggle play / pause on the focused animated image.
    #[command]
    pub fn toggle_play(&mut self, context: &mut dyn Context) -> Result<()> {
        if self.frames.len() <= 1 {
            return Ok(());
        }
        self.playing = !self.playing;
        self.user_paused = !self.playing;
        if self.playing && self.visible {
            self.schedule_next(context)?;
        } else {
            self.next_deadline = None;
        }
        Ok(())
    }

    /// Step backward or forward by `delta` frames, pausing playback.
    #[command]
    pub fn step_frame(&mut self, context: &mut dyn Context, delta: i32) -> Result<()> {
        if self.frames.is_empty() || delta == 0 {
            return Ok(());
        }
        self.playing = false;
        self.user_paused = true;
        self.next_deadline = None;
        let len = self.frames.len();
        let offset = delta.rem_euclid(i32::try_from(len).unwrap_or(1));
        self.index = (self.index + offset.unsigned_abs() as usize) % len;
        self.push_current_frame(context)
    }

    /// Return whether the inner image is zoomed larger than its viewport.
    #[must_use]
    pub fn is_zoomed(&self, context: &dyn ViewContext) -> bool {
        self.image
            .and_then(|node| context.view_of(node))
            .is_some_and(|view| {
                let size = view.content_size();
                view.canvas.w > size.w || view.canvas.h > size.h
            })
    }

    /// Return whether a zoomed animation still has content to its right.
    #[must_use]
    pub fn can_pan_right(&self, context: &dyn ViewContext) -> bool {
        self.image
            .and_then(|node| context.view_of(node))
            .is_some_and(|view| view.scroll.x.saturating_add(view.content_size().w) < view.canvas.w)
    }

    /// Refit the animation image to the viewport.
    pub fn fit(&mut self, context: &mut dyn Context) -> Result<()> {
        if let Some(image) = self.image {
            context.with_widget_mut(image, |view: &mut ImageView, ctx| view.fit(ctx))?;
        }
        Ok(())
    }

    /// Pan the zoomed animation image in `dir`.
    pub fn pan(&mut self, context: &mut dyn Context, dir: ScrollDirection) -> Result<()> {
        if let Some(image) = self.image {
            context.with_widget_mut(image, |view: &mut ImageView, ctx| view.pan(ctx, dir))?;
        }
        Ok(())
    }

    fn effective_delay(&self, context: &dyn ViewContext, index: usize) -> Duration {
        let raw = self
            .frames
            .get(index)
            .map_or(Duration::from_millis(100), |frame| frame.delay);
        let remote_kitty = context.graphics().kitty_placeholders && !context.kitty_local_transfer();
        if remote_kitty {
            raw.max(REMOTE_MIN_DELAY)
        } else {
            raw
        }
    }

    fn schedule_next(&mut self, context: &mut dyn Context) -> Result<()> {
        let delay = self.effective_delay(context, self.index);
        self.next_deadline = Some(Instant::now() + delay);
        context.request_poll()
    }

    fn push_current_frame(&self, context: &mut dyn Context) -> Result<()> {
        if let (Some(image), Some(frame)) = (self.image, self.frames.get(self.index)) {
            let rgba = Arc::clone(&frame.image);
            context.update(image, |view: &mut ImageView| view.set_frame(rgba, None))?;
        }
        Ok(())
    }
}

impl Widget for AnimatedImagePane {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn name(&self) -> NodeName {
        NodeName::new("animated_image")
    }

    fn on_mount(&mut self, context: &mut dyn Context) -> Result<()> {
        let image =
            context.add_child(context.node_id(), ImageView::empty().with_focusable(false))?;
        context.set_layout_override(image, LayoutOverride::fill())?;
        if let Some(frame) = self.frames.get(self.index) {
            let rgba = Arc::clone(&frame.image);
            context.update(image, |view: &mut ImageView| view.set_shared_image(rgba))?;
        }
        self.image = Some(image);
        if self.playing && self.visible && self.frames.len() > 1 {
            self.schedule_next(context)?;
        }
        Ok(())
    }

    fn poll(&mut self, context: &mut dyn Context) -> Result<Option<Duration>> {
        if !self.playing || !self.visible || self.frames.len() <= 1 {
            self.next_deadline = None;
            return Ok(None);
        }
        let now = Instant::now();
        let Some(deadline) = self.next_deadline else {
            let delay = self.effective_delay(context, self.index);
            self.next_deadline = Some(now + delay);
            return Ok(Some(delay));
        };
        if now < deadline {
            return Ok(Some(deadline.saturating_duration_since(now)));
        }
        self.index = (self.index + 1) % self.frames.len();
        self.push_current_frame(context)?;
        let delay = self.effective_delay(context, self.index);
        self.next_deadline = Some(now + delay);
        Ok(Some(delay))
    }

    fn accept_focus(&self, _context: &dyn ViewContext) -> bool {
        self.focusable
    }

    fn status(&self, _context: &dyn ViewContext) -> Vec<StatusItem> {
        if self.frames.len() <= 1 {
            return Vec::new();
        }
        let (icon_name, icon_style, full_fallback, compact_fallback) = if self.playing {
            ("play", "playing", "▶ ", "▶")
        } else {
            ("pause", "paused", "⏸ ", "⏸")
        };
        let current = self.index + 1;
        let total = self.frames.len();
        let count = if self.playing {
            format!("{total}f")
        } else {
            format!("{current}/{total}")
        };
        vec![
            StatusItem::new("animation")
                .at_end()
                .priority(ANIM_STATUS_PRIORITY)
                .icon(icon_style, Icon::new(icon_name), full_fallback)
                .span("metadata", count)
                .compact(Span::icon(
                    icon_style,
                    Icon::new(icon_name).with_cols(1),
                    compact_fallback,
                )),
        ]
    }
}

impl Register for AnimatedImagePane {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use canopy::testing::harness::Harness;

    use super::*;

    fn solid_frame(w: u32, h: u32, rgba: [u8; 4]) -> AnimatedFrame {
        let img = RgbaImage::from_fn(w, h, |_, _| canopy_widgets::image::Rgba(rgba));
        AnimatedFrame {
            image: Arc::new(img),
            delay: Duration::from_millis(100),
        }
    }

    #[test]
    fn preserve_state_reload_refreshes_paused_frame_and_pixel_dimensions() -> anyhow::Result<()> {
        let mut harness = Harness::builder(AnimatedImagePane::new())
            .register::<AnimatedImagePane>()
            .size(40, 20)
            .build()?;

        // Load a 2-frame animation, then pause on frame 1.
        harness.with_root_widget_context(|pane: &mut AnimatedImagePane, ctx| {
            pane.set_animation(
                ctx,
                AnimatedImage {
                    width: 8,
                    height: 8,
                    frames: vec![
                        solid_frame(8, 8, [255, 0, 0, 255]),
                        solid_frame(8, 8, [0, 255, 0, 255]),
                    ],
                    complete: true,
                },
                false,
            )?;
            pane.step_frame(ctx, 1)
        })?;
        assert!(!harness.with_root_widget(|p: &mut AnimatedImagePane| p.playing()));
        assert_eq!(
            harness.with_root_widget(|p: &mut AnimatedImagePane| p.frame_index()),
            1
        );

        // Reload in place with different decoded pixel dimensions even when
        // logical width/height match: the child ImageView must update its size
        // while staying paused on frame 1.
        let image_id = harness
            .with_root_widget(|p: &mut AnimatedImagePane| p.image)
            .expect("mounted image");
        harness.with_root_widget_context(|pane: &mut AnimatedImagePane, ctx| {
            pane.set_animation(
                ctx,
                AnimatedImage {
                    width: 8,
                    height: 8,
                    frames: vec![
                        solid_frame(16, 12, [0, 0, 255, 255]),
                        solid_frame(16, 12, [255, 255, 0, 255]),
                    ],
                    complete: true,
                },
                true,
            )
        })?;
        assert_eq!(
            harness.with_widget(image_id, |view: &mut ImageView| view.image_size()),
            canopy::geom::Size::new(16, 12)
        );
        assert!(!harness.with_root_widget(|p: &mut AnimatedImagePane| p.playing()));
        assert_eq!(
            harness.with_root_widget(|p: &mut AnimatedImagePane| p.frame_index()),
            1
        );

        // Reloading with a single frame stops playback and clamps index to 0.
        harness.with_root_widget_context(|pane: &mut AnimatedImagePane, ctx| {
            pane.toggle_play(ctx)?;
            assert!(pane.playing());
            pane.set_animation(
                ctx,
                AnimatedImage {
                    width: 16,
                    height: 12,
                    frames: vec![solid_frame(16, 12, [10, 20, 30, 255])],
                    complete: true,
                },
                true,
            )
        })?;
        assert!(!harness.with_root_widget(|p: &mut AnimatedImagePane| p.playing()));
        assert_eq!(
            harness.with_root_widget(|p: &mut AnimatedImagePane| p.frame_index()),
            0
        );
        Ok(())
    }
}
