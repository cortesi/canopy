//! Paint a resolved frame before its descendants. Geometry comes from the
//! layout driver for both glyphs and native rules.

use std::borrow::Cow;

use canopy::{
    NodeId, ViewContext,
    error::Result,
    geom::{Line, Rect},
    layout::{FrameLayout, FrameMode},
    render::{Arms, EdgeRole, EdgeStroke, Outline, Render, Side},
    runtime::{FrameInfo, WidgetSemantics},
    text,
};

use crate::{Band, Caption, CaptionPlacement, FrameSpec};

/// A visible caption including any space reserved on either side.
struct FittedCaption<'a> {
    /// Final line, including both spaces for a tab.
    line: Line,
    /// Style of the caption and its spaces.
    style: &'a str,
    /// Graphemes fitted to the available cells.
    text: Cow<'a, str>,
    /// An interruption of the top rule.
    inline: bool,
}

impl FittedCaption<'_> {
    /// Opaque inline tabs inherit the panel ground unless styled explicitly.
    fn paint(&self, render: &mut Render, frame: &BoxPaint<'_>) -> Result<()> {
        if self.inline {
            render.frame_title(
                self.style,
                self.line,
                &self.text,
                frame.layout.outer,
                frame.spec.fill.as_deref(),
            )
        } else {
            render.text(self.style, self.line, &self.text)
        }
    }
}

/// The frame of a single-child container, including unabridged captions.
pub fn describe(ctx: &dyn ViewContext, spec: &FrameSpec) -> WidgetSemantics {
    let frames = ctx.view().frame.map(|layout| {
        let child = ctx.children_of(ctx.node_id()).first().copied();
        BoxPaint::new(spec, layout).info(child)
    });
    WidgetSemantics {
        frames: frames.into_iter().collect(),
        ..WidgetSemantics::default()
    }
}

/// A resolved box, optionally with the captions of a particular pane.
pub struct BoxPaint<'a> {
    /// Ink and fallback rules.
    pub spec: &'a FrameSpec,
    /// Owner-local geometry from the layout driver.
    pub layout: FrameLayout,
    /// Left and right sides occupying the same column as a neighbor.
    pub shared: [bool; 2],
    /// This pane owns the shared divider while marked.
    pub focused: bool,
    /// Replacement header for a pane in a row.
    pane: Option<&'a Band>,
    /// A shorter spelling for a pane label that cannot fit.
    short: Option<&'a str>,
}

impl<'a> BoxPaint<'a> {
    /// Prepare a box for painting.
    pub(crate) fn new(spec: &'a FrameSpec, layout: FrameLayout) -> Self {
        Self {
            spec,
            layout,
            shared: [false; 2],
            focused: false,
            pane: None,
            short: None,
        }
    }

    /// Mark the owner of a shared divider without changing its geometry.
    pub(crate) fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    /// A pane owns its title and label independently of the row's looks.
    pub(crate) fn pane(mut self, header: &'a Band, short: Option<&'a str>) -> Self {
        self.pane = Some(header);
        self.short = short;
        self
    }

    /// Inspect the captions before any fitting or hiding.
    pub(crate) fn info(&self, target: Option<NodeId>) -> FrameInfo {
        let header = self.pane.or(self.spec.header.as_ref());
        let footer = self.spec.footer.as_ref();
        let full = |caption: Option<&Caption>| caption.map(|c| c.text.clone()).unwrap_or_default();
        FrameInfo {
            layout: self.layout,
            target,
            header_start: full(header.and_then(|b| b.start.as_ref())),
            header_end: full(header.and_then(|b| b.end.as_ref())),
            footer_start: full(footer.and_then(|b| b.start.as_ref())),
            footer_end: full(footer.and_then(|b| b.end.as_ref())),
        }
    }

    /// Reserved top, right, bottom and left strips, including a track
    /// without a rule. A missing side can leave a caption on the perimeter.
    fn reserved(&self) -> [bool; 4] {
        let layout = self.layout;
        [
            layout.top,
            layout.right || !layout.vertical.is_empty(),
            layout.bottom || !layout.horizontal.is_empty(),
            layout.left,
        ]
    }

    /// Declare all pane perimeters before any body paint. This leaves
    /// lower text and images intact until each visible rule is known.
    pub(crate) fn sample(&self, render: &mut Render) -> Option<Outline> {
        render.frame_panel(self.layout.outer, self.layout.mode);
        if self.layout.mode == FrameMode::Glyphs || self.layout.outer.is_empty() {
            return None;
        }
        let outline = render.frame_outline(
            self.layout.outer,
            self.spec.radii(),
            self.spec.clearance,
            self.shared,
        );
        if self.layout.caption_placement == CaptionPlacement::Inline {
            render.center_top(outline);
        }
        render.frame_ground(
            outline,
            self.reserved(),
            self.spec.fill.as_deref(),
            self.focused,
        );
        Some(outline)
    }

    /// Paint one isolated box.
    pub(crate) fn paint(&self, render: &mut Render) -> Result<()> {
        let outline = self.sample(render);
        self.paint_sampled(render, outline)
    }

    /// A native box paints its interior, including deliberate padding,
    /// in the coordinate system of the whole box. The renderer owns the
    /// reserved strips. Glyphs paint their backing cells immediately.
    fn ground(&self, render: &mut Render) -> Result<()> {
        let layout = self.layout;
        let outer = layout.outer;
        if outer.is_empty() {
            return Ok(());
        }
        if let Some(style) = &self.spec.fill {
            if layout.mode == FrameMode::Glyphs {
                return render.fill(style, outer, ' ');
            }
            let [top, right, bottom, left] = self.reserved().map(u32::from);
            let inner = Rect::new(
                outer.tl.x + left,
                outer.tl.y + top,
                outer.w.saturating_sub(left + right),
                outer.h.saturating_sub(top + bottom),
            );
            return render.fill_region(style, outer, inner, ' ');
        }
        if layout.caption_placement == CaptionPlacement::Separate {
            render.blank(layout.header)?;
        }
        render.blank(layout.footer)?;
        if layout.mode != FrameMode::Glyphs {
            return Ok(());
        }
        render.blank(layout.horizontal)?;
        let (x, y) = (outer.tl.x, outer.tl.y);
        if layout.top && layout.caption_placement == CaptionPlacement::Separate {
            render.blank(Rect::new(x, y, outer.w, 1))?;
        }
        if layout.bottom {
            render.blank(Rect::new(x, outer.bottom() - 1, outer.w, 1))?;
        }
        if layout.left {
            render.blank(Rect::new(x, y, 1, outer.h))?;
        }
        if layout.right || !layout.vertical.is_empty() {
            render.blank(Rect::new(outer.right() - 1, y, 1, outer.h))?;
        }
        Ok(())
    }

    /// Paint the previously sampled outline and its captions.
    pub(crate) fn paint_sampled(
        &self,
        render: &mut Render,
        outline: Option<Outline>,
    ) -> Result<()> {
        let layout = self.layout;
        if layout.outer.is_empty() {
            return Ok(());
        }
        let header = self.captions(true);
        self.ground(render)?;
        match outline {
            Some(token) => self.edges(render, token),
            None => self.glyphs(render, &header)?,
        }
        for caption in header.into_iter().flatten() {
            caption.paint(render, self)?;
            let mut text = caption.line.rect();
            let tab = caption.inline.then_some(text);
            if caption.inline {
                text.tl.x += 1;
                text.w -= 2;
            }
            let name = |placement| match placement {
                CaptionPlacement::Inline => "inline",
                CaptionPlacement::Separate => "separate",
            };
            render.frame_caption(
                text,
                tab,
                name(self.spec.caption_placement),
                name(layout.caption_placement),
            );
        }
        for caption in self.captions(false).into_iter().flatten() {
            caption.paint(render, self)?;
        }
        Ok(())
    }

    /// Emit each present side over the original, unclipped box.
    fn edges(&self, render: &mut Render, outline: Outline) {
        let layout = self.layout;
        let outer = layout.outer;
        let x = outer.tl.x..outer.right();
        let y = outer.tl.y..outer.bottom();
        let sides = &self.spec.sides;
        for (side, present, source, span) in [
            (Side::Top, layout.top, &sides.top, x.clone()),
            (Side::Right, layout.right, &sides.right, y.clone()),
            (Side::Bottom, layout.bottom, &sides.bottom, x),
            (Side::Left, layout.left, &sides.left, y),
        ] {
            if present && let Some(style) = source {
                render.edge(
                    outline,
                    side,
                    span,
                    EdgeStroke {
                        style,
                        width: self.spec.width.get(),
                        pattern: self.spec.pattern,
                        role: EdgeRole::Frame,
                    },
                );
            }
        }
    }

    /// Draw only the sides that survived pressure. At an open corner the
    /// remaining rule runs all the way to its end.
    fn glyphs(&self, render: &mut Render, header: &[Option<FittedCaption<'_>>]) -> Result<()> {
        let layout = self.layout;
        let outer = layout.outer;
        let (x, y) = (outer.tl.x, outer.tl.y);
        let (right, bottom) = (outer.right() - 1, outer.bottom() - 1);
        let glyphs = self.spec.fallback;
        let sides = &self.spec.sides;
        let left = sides.left.as_ref().filter(|_| layout.left);
        let right_side = sides.right.as_ref().filter(|_| layout.right);
        for (side, at) in [(left, x), (right_side, right)] {
            if let Some(style) = side {
                let strip = Rect::new(at, y, 1, outer.h);
                render.fill(style, strip, glyphs.vertical)?;
                render.frame_glyphs(strip, Arms::UP_DOWN, EdgeRole::Frame);
            }
        }
        for (side, row, first, last) in [
            (
                sides.top.as_ref().filter(|_| layout.top),
                y,
                glyphs.topleft,
                glyphs.topright,
            ),
            (
                sides.bottom.as_ref().filter(|_| layout.bottom),
                bottom,
                glyphs.bottomleft,
                glyphs.bottomright,
            ),
        ] {
            let Some(style) = side else { continue };
            // Avoid covering the inherited backgrounds beneath unfilled tabs.
            let mut strip = |start, end| -> Result<()> {
                let line = Rect::new(start, row, end - start, 1);
                render.fill(style, line, glyphs.horizontal)?;
                render.frame_glyphs(line, Arms::LEFT_RIGHT, EdgeRole::Frame);
                Ok(())
            };
            let mut start = x;
            for tab in header.iter().flatten().filter(|c| c.inline && row == y) {
                strip(start, tab.line.tl.x)?;
                start = tab.line.rect().right();
            }
            strip(start, outer.right())?;
            if left.is_some() {
                let corner = Rect::new(x, row, 1, 1);
                render.fill(style, corner, first)?;
                render.frame_glyphs(
                    corner,
                    if row == y {
                        Arms::RIGHT_DOWN
                    } else {
                        Arms::RIGHT_UP
                    },
                    EdgeRole::Frame,
                );
            }
            if right_side.is_some() {
                let corner = Rect::new(right, row, 1, 1);
                render.fill(style, corner, last)?;
                render.frame_glyphs(
                    corner,
                    if row == y {
                        Arms::LEFT_DOWN
                    } else {
                        Arms::LEFT_UP
                    },
                    EdgeRole::Frame,
                );
            }
        }
        Ok(())
    }

    /// Fit the end label first, then return the visible captions left to right.
    /// Every inline tab has a space at each end and a rule cell beyond it.
    fn captions(&self, header: bool) -> [Option<FittedCaption<'a>>; 2] {
        let (band, rect) = if header {
            (self.pane.or(self.spec.header.as_ref()), self.layout.header)
        } else {
            (self.spec.footer.as_ref(), self.layout.footer)
        };
        let Some(band) = band.filter(|_| !rect.is_empty()) else {
            return [None, None];
        };
        let inline = header && self.layout.caption_placement == CaptionPlacement::Inline;
        let rim = u32::from(inline);
        let pad = u32::from(inline || !header && self.layout.mode == FrameMode::Glyphs);
        let x = rect.tl.x + rim;
        let width = rect.w.saturating_sub(rim * 2);
        let fit = |caption: &'a Caption, end: bool, width: u32| {
            let room = width.saturating_sub(pad * 2);
            if room == 0 || caption.text.is_empty() {
                return None;
            }
            let full = caption.text.as_str();
            let source = if end && self.pane.is_some() && text::width(full) > room {
                self.short.filter(|s| text::width(s) <= room)?
            } else {
                full
            };
            // An ellipsis by itself makes a poor inline title.
            if inline && room < 3 && text::width(source) > room {
                return None;
            }
            let text = caption.truncate.apply(source, room as usize);
            let used = text::width(&text);
            if used == 0 {
                return None;
            }
            let w = used + pad * 2;
            let left = if end { x + width - w } else { x };
            Some(FittedCaption {
                line: Line::new(left, rect.tl.y, w),
                style: &caption.style,
                text: if pad > 0 {
                    Cow::Owned(format!(" {text} "))
                } else {
                    text
                },
                inline,
            })
        };
        let end = band.end.as_ref().and_then(|c| fit(c, true, width));
        let remaining = end
            .as_ref()
            .map_or(width, |c| (width - c.line.w).saturating_sub(1));
        let start = band.start.as_ref().and_then(|c| fit(c, false, remaining));
        [start, end]
    }
}

#[cfg(test)]
mod tests {
    use canopy::{style::Color, testing::harness::Harness};
    use itty_protocol::Style;

    use super::*;
    use crate::{Border, BoxGlyphs, Frame};

    #[test]
    fn a_double_frame_uses_the_same_pattern_at_each_corner() -> Result<()> {
        let frame = Frame::new().with_glyphs(BoxGlyphs::DOUBLE);
        let mut harness = Harness::builder(frame).size(7, 5).build()?;
        harness.render()?;
        let rules = harness.buf().borders();
        assert_eq!(rules.iter().map(|r| r.len).sum::<u32>(), 20);
        for run in rules {
            let rule = run.junction;
            assert_eq!(
                (rule.width, rule.style, rule.radius),
                (64, Style::Double, 0)
            );
        }
        Ok(())
    }

    #[test]
    fn matching_colors_from_different_sources_still_make_a_square_turn() -> Result<()> {
        let mut spec = FrameSpec::framed();
        spec.sides.left = Some("alternate".into());
        let mut harness = Harness::builder(Frame::from_spec(spec)?)
            .size(7, 5)
            .build()?;
        harness
            .canopy
            .style_mut()
            .rules()
            .fg("frame", Color::Red)
            .fg("alternate", Color::Red)
            .apply();
        harness.render()?;
        let rules = harness.buf().borders();
        for y in [0, 4] {
            let corner = |x| {
                rules
                    .iter()
                    .find(|r| (r.x, r.y) == (x, y))
                    .unwrap()
                    .junction
            };
            assert_eq!(corner(0).color, corner(6).color);
            assert_eq!((corner(0).radius, corner(6).radius), (0, 96));
        }
        Ok(())
    }

    #[test]
    fn unsafe_pitch_removes_a_whole_side_without_reflowing_the_body() -> Result<()> {
        let mut harness = Harness::builder(Border::new()).size(7, 5).build()?;
        for (pitch, arms, cells) in [((2, 37), 768, 14), ((17, 3), 3072, 10), ((2, 2), 0, 0)] {
            let mut features = harness.canopy.frame_features();
            features.pitch = Some(pitch);
            harness.canopy.set_frame_features(features);
            harness.render()?;
            let content = harness
                .canopy
                .with_root_view(|ctx| ctx.view().frame.unwrap().content);
            assert_eq!(content, Rect::new(1, 1, 5, 3));
            let rules = harness.buf().borders();
            assert_eq!(rules.iter().map(|r| r.len).sum::<u32>(), cells, "{pitch:?}");
            assert!(rules.iter().all(|r| r.junction.arms == arms));
        }
        Ok(())
    }
}
