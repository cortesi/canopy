//! A scrollable frame with an optional title.

use std::result;

use canopy::{
    Context, EventOutcome, ViewContext, Widget,
    error::Result,
    input::{Event, mouse::ScrollTrack},
    layout::{Layout, ScrollAxis},
    render::Render,
    runtime::WidgetSemantics,
    text::Truncate,
};

use crate::{
    Band, BoxGlyphs, Caption, CaptionPlacement, Corner, FrameError, FrameSpec, Track,
    frame_paint::{BoxPaint, describe},
    scrollbar::{Projection, Scrollbar, ScrollbarGlyphs},
};

/// A frame around an element with optional captions and scroll positions.
///
/// On each configured axis the frame finds the one node beneath it whose
/// canvas overflows and draws a thumb beside that node's visible rows or
/// columns. A sidebar, header or footer keeps a plain border. Wheel input,
/// presses and drags on a track scroll the node. Thumbs use `frame/thumb`
/// and `frame/thumb/active` while a drag holds them.
pub struct Frame {
    /// The usual look and the look on the focus path.
    looks: [FrameSpec; 2],
    /// Show a title automatically until the caller decides explicitly.
    header: Option<bool>,
    /// Reserve a footer even if it has no text yet.
    footer: bool,
    /// Convenience glyphs without an edge equivalent.
    force_glyphs: bool,
    /// Scrollbars on the right and bottom respectively.
    bars: [Scrollbar; 2],
}

impl Frame {
    /// Construct a rounded frame with two scrollbars.
    pub fn new() -> Self {
        Self {
            looks: [FrameSpec::dialog(), FrameSpec::focused()],
            header: None,
            footer: false,
            force_glyphs: false,
            bars: Self::scrollbars(ScrollbarGlyphs::THIN),
        }
    }

    /// Use the same appearance with and without focus.
    pub fn from_spec(spec: FrameSpec) -> result::Result<Self, FrameError> {
        spec.validate()?;
        Ok(Self {
            header: spec.header.as_ref().map(|_| true),
            footer: spec.footer.is_some(),
            looks: [spec.clone(), spec],
            force_glyphs: false,
            bars: Self::scrollbars(ScrollbarGlyphs::THIN),
        })
    }

    /// Replace both looks, including captions and tracks, on a mounted
    /// frame. Validation precedes any change. Scrollbar glyphs and any
    /// drag whose track still fits are preserved.
    pub fn set_spec(
        &mut self,
        normal: FrameSpec,
        focused: FrameSpec,
    ) -> result::Result<(), FrameError> {
        normal.validate()?;
        normal.validate_focus(&focused)?;
        self.header = normal.header.as_ref().map(|_| true);
        self.footer = normal.footer.is_some();
        self.force_glyphs = false;
        self.looks = [normal, focused];
        Ok(())
    }

    /// Change colors or glyphs on focus, keeping the same geometry and text.
    pub fn with_focus_spec(mut self, focused: FrameSpec) -> result::Result<Self, FrameError> {
        self.looks[0].validate_focus(&focused)?;
        self.looks[1] = focused;
        Ok(self)
    }

    /// Replace the glyphs of both scrollbars before mounting.
    #[must_use]
    pub fn with_scrollbar_glyphs(mut self, glyphs: ScrollbarGlyphs) -> Self {
        self.bars = Self::scrollbars(glyphs);
        self
    }

    /// Build the vertical and horizontal thumbs for a glyph set.
    fn scrollbars(glyphs: ScrollbarGlyphs) -> [Scrollbar; 2] {
        [
            Scrollbar::vertical("frame/thumb", glyphs.thumb_vertical)
                .with_active("frame/thumb/active"),
            Scrollbar::horizontal("frame/thumb", glyphs.thumb_horizontal)
                .with_active("frame/thumb/active"),
        ]
    }

    /// Use these glyphs and their matching edge style, if any. Round a
    /// native elbow only when its arms share a color source in both looks.
    #[must_use]
    pub fn with_glyphs(mut self, glyphs: BoxGlyphs) -> Self {
        for look in &mut self.looks {
            look.use_glyphs(glyphs);
        }
        // A pair validated as square can acquire radii here. Keep each
        // affected corner square across focus changes.
        if glyphs == BoxGlyphs::ROUND {
            let [normal, focused] = self.looks.each_ref().map(FrameSpec::radii);
            for look in &mut self.looks {
                let c = &mut look.corners;
                let corners = [
                    &mut c.top_left,
                    &mut c.top_right,
                    &mut c.bottom_right,
                    &mut c.bottom_left,
                ];
                for (i, corner) in corners.into_iter().enumerate() {
                    if normal[i] != focused[i] {
                        *corner = Corner::Square;
                    }
                }
            }
        }
        self.force_glyphs = glyphs.custom();
        self
    }

    /// Put the title in the top rule or in a row of its own.
    #[must_use]
    pub fn with_caption_placement(mut self, placement: CaptionPlacement) -> Self {
        for look in &mut self.looks {
            look.caption_placement = placement;
        }
        self
    }

    /// Build a frame with a title.
    #[must_use]
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.set_title(title);
        self
    }

    /// Replace the left header caption, preserving explicit reservations.
    pub fn set_title(&mut self, title: impl Into<String>) {
        let text = title.into();
        for look in &mut self.looks {
            let band = look.header.get_or_insert_with(Band::default);
            if text.is_empty() {
                band.start = None;
            } else if let Some(caption) = &mut band.start {
                caption.text.clone_from(&text);
            } else {
                band.start = Some(Caption {
                    text: text.clone(),
                    style: "frame/title".into(),
                    truncate: Truncate::End,
                });
            }
            if self.header.is_none() && band.start.is_none() && band.end.is_none() {
                look.header = None;
            }
        }
    }

    /// Show or hide the header in both looks without losing its captions.
    pub fn set_header_reserved(&mut self, reserved: bool) {
        self.header = Some(reserved);
    }

    /// Show or hide the footer in both looks without losing its captions.
    pub fn set_footer_reserved(&mut self, reserved: bool) {
        self.footer = reserved;
    }

    /// Focus changes only which set of strokes and ground to paint.
    fn current(&self, ctx: &dyn ViewContext) -> &FrameSpec {
        &self.looks[usize::from(ctx.is_on_focus_path(ctx.node_id()))]
    }

    /// Settle tracks for dispatch or inspection without using the last paint.
    fn tracks(&self, ctx: &dyn ViewContext) -> Result<Vec<Projection>> {
        let mut tracks = Vec::new();
        if let Some(layout) = ctx.view().frame {
            let spec = self.current(ctx);
            for axis in [ScrollAxis::Vertical, ScrollAxis::Horizontal] {
                tracks.extend(Projection::resolve(ctx, spec, layout, None, axis)?);
            }
        }
        Ok(tracks)
    }
}

impl Default for Frame {
    fn default() -> Self {
        Self::new()
    }
}

impl Widget for Frame {
    fn semantics(&self, ctx: &dyn ViewContext) -> Result<WidgetSemantics> {
        Ok(describe(ctx, self.current(ctx)))
    }

    fn scroll_tracks(&self, ctx: &dyn ViewContext) -> Result<Vec<ScrollTrack>> {
        Ok(self.tracks(ctx)?.into_iter().map(|p| p.region).collect())
    }

    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let Some(layout) = ctx.view().frame else {
            return Ok(());
        };
        let mut tracks = self.tracks(ctx)?;
        let paint =
            BoxPaint::new(self.current(ctx), layout).focused(ctx.is_on_focus_path(ctx.node_id()));
        let outline = paint.sample(render);
        paint.paint_sampled(render, outline)?;
        for track in &mut tracks {
            track.outline = outline;
        }
        for bar in &mut self.bars {
            bar.paint_tracks(render, ctx, &tracks)?;
        }
        Ok(())
    }

    fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        let Event::Mouse(mouse) = event else {
            return Ok(EventOutcome::Ignore);
        };
        let tracks = self.tracks(ctx)?;
        for bar in &mut self.bars {
            if bar.handle_tracks(ctx, mouse, &tracks)? == EventOutcome::Handle {
                return Ok(EventOutcome::Handle);
            }
        }
        Ok(EventOutcome::Ignore)
    }

    fn owns_scrollbars(&self) -> bool {
        let spec = &self.looks[0];
        spec.vertical != Track::Off || spec.horizontal != Track::Off
    }

    fn layout(&self) -> Layout {
        let spec = &self.looks[0];
        let mut insets = spec.insets();
        insets.header = self.header.unwrap_or(insets.header);
        insets.footer = self.footer;
        insets.force_glyphs |= self.force_glyphs;
        Layout::fill().frame(insets).padding(spec.padding)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding_an_existing_focus_pair_keeps_each_elbow_stable() -> Result<()> {
        let regular = FrameSpec::outline("frame");
        let mut focused = regular.clone();
        focused.sides.left = Some("highlight".into());
        let frame = Frame::from_spec(regular)?
            .with_focus_spec(focused)?
            .with_glyphs(BoxGlyphs::ROUND);
        for look in &frame.looks {
            assert_eq!(look.radii(), [None, Some(96), Some(96), None]);
        }
        Ok(())
    }
}
