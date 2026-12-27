//! Paint a resolved frame before its descendants. Geometry comes from the
//! layout driver for both glyph and cell-edge modes.

use canopy::{
    NodeId, ViewContext,
    error::Result,
    geom::{Line, Rect},
    layout::{FrameLayout, FrameMode},
    render::{EdgeStroke, Outline, Render, Side},
    runtime::{FrameInfo, WidgetSemantics},
    text,
};

use crate::{Band, Caption, Corner, FrameSpec, Stroke};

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

/// Radius of a requested elbow, in 256ths of a cell width.
fn radius(corner: Corner) -> Option<u16> {
    match corner {
        Corner::Square => None,
        Corner::Round(r) => Some(r.get()),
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
            pane: None,
            short: None,
        }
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

    /// Sample all corner backgrounds at once, before any part of the box
    /// overwrites the ground or the other half of a wide character.
    pub(crate) fn sample(&self, render: &mut Render) -> Option<Outline> {
        if self.layout.mode == FrameMode::Glyphs || self.layout.outer.is_empty() {
            return None;
        }
        let c = self.spec.corners;
        Some(render.frame_outline(
            self.layout.outer,
            [c.top_left, c.top_right, c.bottom_right, c.bottom_left].map(radius),
            self.spec.clearance,
            self.shared,
        ))
    }

    /// Paint one isolated box.
    pub(crate) fn paint(&self, render: &mut Render) -> Result<()> {
        let outline = self.sample(render);
        self.paint_sampled(render, outline)
    }

    /// Fill the entire box or clear only the reserved slots over inherited
    /// backgrounds. A track's supporting strip extends past its hit target
    /// through the captions and corners.
    pub(crate) fn ground(&self, render: &mut Render) -> Result<()> {
        let layout = self.layout;
        let outer = layout.outer;
        if outer.is_empty() {
            return Ok(());
        }
        if let Some(style) = &self.spec.fill {
            return render.fill(style, outer, ' ');
        }
        for slot in [layout.header, layout.footer, layout.horizontal] {
            render.blank(slot)?;
        }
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
        for (side, present, stroke, span, track) in [
            (Side::Top, layout.top, &sides.top, x.clone(), Rect::ZERO),
            (
                Side::Right,
                layout.right,
                &sides.right,
                y.clone(),
                layout.vertical,
            ),
            (
                Side::Bottom,
                layout.bottom,
                &sides.bottom,
                x,
                layout.horizontal,
            ),
            (Side::Left, layout.left, &sides.left, y, Rect::ZERO),
        ] {
            if present && let Some(stroke) = stroke {
                let gutter = layout.mode == FrameMode::Gutters && !track.is_empty();
                render.edge(outline, side, span, edge_ink(stroke, gutter));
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
            if let Some(stroke) = side {
                render.fill(&stroke.style, Rect::new(at, y, 1, outer.h), glyphs.vertical)?;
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
            let Some(stroke) = side else { continue };
            render.fill(
                &stroke.style,
                Rect::new(x, row, outer.w, 1),
                glyphs.horizontal,
            )?;
            if left.is_some() {
                render.fill(&stroke.style, Rect::new(x, row, 1, 1), first)?;
            }
            if right_side.is_some() {
                render.fill(&stroke.style, Rect::new(right, row, 1, 1), last)?;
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
            )
        } else {
            render.text(&start.style, Line::new(x, y, used), &text)
        }
    }
}

/// Project widget policy onto a core stroke with no text style side effects.
fn edge_ink(stroke: &Stroke, gutter: bool) -> EdgeStroke<'_> {
    EdgeStroke {
        style: &stroke.style,
        width: stroke.width.get(),
        priority: stroke.priority.get(),
        pattern: stroke.pattern,
        gutter,
    }
}
