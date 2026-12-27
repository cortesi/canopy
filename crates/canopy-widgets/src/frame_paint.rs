//! Paint a resolved frame before its descendants. Geometry comes from the
//! layout driver for both glyphs and native rules.

use canopy::{
    NodeId, ViewContext,
    error::Result,
    geom::{Line, Rect},
    layout::{FrameLayout, FrameMode},
    render::{Arms, EdgeRole, EdgeStroke, Outline, Render, Side},
    runtime::{FrameInfo, WidgetSemantics},
    text,
};

use crate::{Band, Caption, FrameSpec};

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
    pub(crate) fn ground(&self, render: &mut Render) -> Result<()> {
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
        render.blank(layout.header)?;
        render.blank(layout.footer)?;
        if layout.mode != FrameMode::Glyphs {
            return Ok(());
        }
        render.blank(layout.horizontal)?;
        let (x, y) = (outer.tl.x, outer.tl.y);
        if layout.top {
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
        self.ground(render)?;
        match outline {
            Some(token) => self.edges(render, token),
            None => self.glyphs(render)?,
        }
        if let Some(band) = self.pane.or(self.spec.header.as_ref()) {
            self.captions(render, band, layout.header)?;
        }
        if let Some(band) = &self.spec.footer {
            self.captions(render, band, layout.footer)?;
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
    fn glyphs(&self, render: &mut Render) -> Result<()> {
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
            let strip = Rect::new(x, row, outer.w, 1);
            render.fill(style, strip, glyphs.horizontal)?;
            render.frame_glyphs(strip, Arms::LEFT_RIGHT, EdgeRole::Frame);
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

    /// Fit the end caption first. A glyph pane retains a cell of its rule
    /// between captions and at each corner.
    fn captions(&self, render: &mut Render, band: &Band, rect: Rect) -> Result<()> {
        if rect.is_empty() {
            return Ok(());
        }
        let glyphs = self.layout.mode == FrameMode::Glyphs;
        let rim = u32::from(glyphs && self.pane.is_some());
        let mut width = rect.w.saturating_sub(rim * 2);
        let x = rect.tl.x.saturating_add(rim);
        let y = rect.tl.y;
        let pad = u32::from(glyphs);
        let inline = glyphs && self.layout.top && y == self.layout.outer.tl.y;
        let placement = if inline { "inline" } else { "separate" };
        if let Some(end) = &band.end {
            let room = width.saturating_sub(2 * pad);
            let full = end.text.as_str();
            let text = if self.pane.is_some() && text::width(full) > room {
                self.short
                    .filter(|short| text::width(short) <= room)
                    .unwrap_or_default()
            } else {
                full
            };
            if !text.is_empty() && room > 0 {
                let shown = end.truncate.apply(text, room as usize);
                let used = text::width(&shown);
                if used > 0 {
                    let start = width - pad - used;
                    let line = Line::new(x + start, y, used);
                    render.text(&end.style, line, &shown)?;
                    if glyphs {
                        render.text(&end.style, Line::new(x + start - 1, y, 1), " ")?;
                        render.text(&end.style, Line::new(x + start + used, y, 1), " ")?;
                    }
                    let tab = inline.then(|| Rect::new(x + start - 1, y, used + 2, 1));
                    render.frame_caption(line.rect(), tab, placement, placement);
                    width = start.saturating_sub(1 + pad);
                }
            }
        }
        let Some(start) = &band.start else {
            return Ok(());
        };
        let room = width.saturating_sub(2 * pad);
        if room == 0 || start.text.is_empty() {
            return Ok(());
        }
        if rim > 0 && room < 3 && text::width(&start.text) > room {
            return Ok(());
        }
        let text = start.truncate.apply(&start.text, room as usize);
        let used = text::width(&text);
        if glyphs {
            render.text(
                &start.style,
                Line::new(x, y, used + 2),
                &format!(" {text} "),
            )?;
        } else {
            render.text(&start.style, Line::new(x, y, used), &text)?;
        }
        let tab = inline.then(|| Rect::new(x, y, used + 2, 1));
        render.frame_caption(Rect::new(x + pad, y, used, 1), tab, placement, placement);
        Ok(())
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
