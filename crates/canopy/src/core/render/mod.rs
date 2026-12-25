use std::borrow::Borrow;

/// Native Kitty Unicode placeholder (`U=1`) graphics primitives.
mod graphics;
pub use graphics::{
    GraphicId, GraphicPlacement, GraphicsCapabilities, MAX_PLACEHOLDER_DIM, PLACEHOLDER_CHAR,
    index_to_diacritic,
};

use super::termbuf::{MotionStyle, TermBuf};
use crate::{
    NodeId,
    core::{
        cursor::CursorRequest,
        text::{self, Span},
    },
    error::Result,
    geom,
    style::{
        AttrSet, Coverage, MotionClocks, ResolvedStyle, Style, StyleManager, StyleMap,
        effects::Effect,
    },
};

/// The block mosaic characters that the terminal draws well.
///
/// Which characters a terminal draws cleanly depends on the terminal and its
/// font, and Canopy cannot detect it. An application sets it, and widgets
/// that draw pictures or large text, such as image views, font banners, and
/// big text, choose their symbols from it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, crate::ScriptEnum)]
pub enum Glyphs {
    /// The block elements, plus the octants, sextants, bars, and smooth
    /// mosaics of Symbols for Legacy Computing. It draws the best pictures,
    /// and it is the default. Some fonts lack these mosaics.
    #[default]
    Full,
    /// The block elements, U+2580 to U+259F, except the shades. Nearly every
    /// terminal font has them, so this is the fallback for a font that lacks
    /// the mosaics of the full set.
    Blocks,
}

/// The trait implemented by renderers.
pub trait RenderBackend {
    /// Apply a style to the following text output
    fn style(&mut self, style: &ResolvedStyle) -> Result<()>;
    /// Output text to screen. This method is used for all text output.
    fn text(&mut self, loc: geom::Point, txt: &str) -> Result<()>;
    /// Return true if the backend can shift characters within a line.
    fn supports_char_shift(&self) -> bool {
        false
    }
    /// Shift characters within a line starting at the location.
    /// Positive counts insert blanks and shift right, negative counts delete
    /// and shift left.
    fn shift_chars(&mut self, _loc: geom::Point, _count: i32) -> Result<()> {
        Ok(())
    }
    /// Return true if the backend can shift lines within a region.
    fn supports_line_shift(&self) -> bool {
        false
    }
    /// Shift lines within the inclusive (top..=bottom) region.
    /// Positive counts shift content down, negative counts shift content up.
    fn shift_lines(&mut self, _top: u32, _bottom: u32, _count: i32) -> Result<()> {
        Ok(())
    }
    /// Flush output to the terminal.
    fn flush(&mut self) -> Result<()>;
    /// Move the hidden terminal cursor to the primary soft cursor, where input
    /// methods and screen magnifiers look for it. `None` leaves it in place.
    fn park_cursor(&mut self, _location: Option<geom::Point>) -> Result<()> {
        Ok(())
    }
    /// Reset the backend to a clean state.
    fn reset(&mut self) -> Result<()> {
        Ok(())
    }
    /// Synchronize native terminal graphics referenced by the current frame
    /// before its placeholder cells are emitted.
    fn sync_graphics(&mut self, _graphics: &[GraphicPlacement]) -> Result<()> {
        Ok(())
    }
}

/// A render backend that discards all output.
///
/// Rendering through this backend refreshes the terminal buffer without
/// producing user-visible output, so callers can inspect the buffer directly.
pub struct NopBackend;

impl NopBackend {
    /// Construct a no-op backend.
    pub fn new() -> Self {
        Self
    }
}

impl Default for NopBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl RenderBackend for NopBackend {
    fn style(&mut self, _style: &ResolvedStyle) -> Result<()> {
        Ok(())
    }

    fn text(&mut self, _loc: geom::Point, _txt: &str) -> Result<()> {
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Signed translation offset in cell coordinates.
struct Offset {
    /// Horizontal offset.
    x: i64,
    /// Vertical offset.
    y: i64,
}

impl Offset {
    /// Compute the translation from a source point to a destination point.
    fn between(dest: geom::Point, src: geom::Point) -> Self {
        Self {
            x: i64::from(dest.x) - i64::from(src.x),
            y: i64::from(dest.y) - i64::from(src.y),
        }
    }
}

/// A cursor a node declared while it rendered.
#[derive(Clone)]
pub struct DeclaredCursor {
    /// Node that declared the cursor.
    pub node: NodeId,
    /// Screen location of the cursor.
    pub location: geom::Point,
    /// The declaration.
    pub request: CursorRequest,
    /// Style effects of the node, which apply to the cursor color.
    pub effects: Vec<Effect>,
}

/// Frame state that one node's render shares with the whole frame.
pub struct RenderFrame<'a> {
    /// Node being rendered.
    pub node: NodeId,
    /// Clocks of the frame, which start animations shown for the first time.
    pub clocks: MotionClocks,
    /// Cursors declared so far in the frame.
    pub cursors: &'a mut Vec<DeclaredCursor>,
}

/// A renderer that only renders to a specific rectangle within the target
/// terminal buffer.
pub struct Render<'a> {
    /// The terminal buffer to render to.
    buf: &'a mut TermBuf,
    /// The style manager used to apply styles.
    style: &'a mut StyleManager,
    /// The style map used to resolve style names to styles.
    stylemap: &'a StyleMap,
    /// The rectangle in canvas coordinates that is visible for rendering.
    clip: geom::Rect,
    /// Translation offset from canvas coordinates to buffer coordinates.
    origin: Offset,
    /// Current effect stack, applied in order to resolved styles.
    effects: &'a [Effect],
    /// The block mosaic characters that the terminal draws well.
    glyphs: Glyphs,
    /// Native terminal graphics capabilities for the active session.
    graphics: GraphicsCapabilities,
    /// Frame state, absent when rendering outside a frame.
    frame: Option<RenderFrame<'a>>,
}

impl<'a> Render<'a> {
    /// Construct a renderer that writes into `buf`.
    ///
    /// `clip` is the visible rectangle in canvas coordinates, and
    /// `screen_origin` is where the clip's top-left lands in the buffer.
    pub(crate) fn new(
        stylemap: &'a StyleMap,
        style: &'a mut StyleManager,
        buf: &'a mut TermBuf,
        clip: geom::Rect,
        screen_origin: geom::Point,
    ) -> Self {
        Self {
            buf,
            style,
            stylemap,
            clip,
            origin: Offset::between(screen_origin, clip.tl),
            effects: &[],
            glyphs: Glyphs::default(),
            graphics: GraphicsCapabilities::default(),
            frame: None,
        }
    }

    /// Set the block mosaic characters that the terminal draws well.
    pub(crate) fn with_glyphs(mut self, glyphs: Glyphs) -> Self {
        self.glyphs = glyphs;
        self
    }

    /// The block mosaic characters that the terminal draws well, as the
    /// application set them.
    pub fn glyphs(&self) -> Glyphs {
        self.glyphs
    }

    /// Set the native terminal graphics capabilities for this frame.
    pub(crate) fn with_graphics(mut self, graphics: GraphicsCapabilities) -> Self {
        self.graphics = graphics;
        self
    }

    /// Native terminal graphics capabilities probed or configured for this
    /// session.
    pub fn graphics(&self) -> GraphicsCapabilities {
        self.graphics
    }

    /// Attach the frame state for one node's render.
    pub(crate) fn with_frame(mut self, frame: RenderFrame<'a>) -> Self {
        self.frame = Some(frame);
        self
    }

    /// Declare the cursor of this node at a location, in the coordinates of
    /// its other drawing.
    ///
    /// A cursor outside the visible view is not drawn. A node holds at most
    /// one cursor, so a later declaration replaces an earlier one. The
    /// cursor of the deepest node on the focus path is the primary cursor,
    /// which moves; every other cursor stays steady.
    pub fn cursor(&mut self, location: geom::Point, request: CursorRequest) {
        if !self.clip.contains_point(location) {
            return;
        }
        let screen = location.translate(self.origin.x, self.origin.y);
        let Some(frame) = self.frame.as_mut() else {
            return;
        };
        let effects = self.effects.to_vec();
        let node = frame.node;
        frame.cursors.retain(|cursor| cursor.node != node);
        frame.cursors.push(DeclaredCursor {
            node,
            location: screen,
            request,
            effects,
        });
    }

    /// Record motion for the graphemes in a buffer rectangle when a style
    /// moves. `rect` is the canvas rectangle that resolves a gradient.
    fn mark_motion(&mut self, style: &Style, area: geom::Rect, rect: geom::Rect) {
        self.mark_covered_motion(style, area, rect, None);
    }

    /// Record motion as [`Self::mark_motion`] does, for cells with a glyph
    /// coverage.
    fn mark_covered_motion(
        &mut self,
        style: &Style,
        area: geom::Rect,
        rect: geom::Rect,
        coverage: Option<Coverage>,
    ) {
        if !style.moves() {
            return;
        }
        if let Some(frame) = &self.frame {
            // Bind both paints, since each may start when shown.
            let fg = style.fg.show(&frame.clocks);
            let bg = style.bg.show(&frame.clocks);
            if !fg && !bg {
                return;
            }
        }
        let origin = self.origin;
        let (fg, bg, attrs) = (style.fg.clone(), style.bg.clone(), style.attrs);
        self.buf.set_motion(area, |p| MotionStyle::Paint {
            fg: fg.clone(),
            bg: bg.clone(),
            attrs,
            rect,
            point: p.translate(-origin.x, -origin.y),
            coverage,
        });
    }

    /// Set the effect stack for this renderer.
    pub(crate) fn with_effects(mut self, effects: &'a [Effect]) -> Self {
        self.effects = effects;
        self
    }

    /// Run `paint` on a renderer whose point zero lies at `origin` of this
    /// one. Its drawing clips to this renderer's visible cells at or past
    /// `origin`, so a widget can paint a part of its view through code that
    /// draws from point zero.
    pub fn with_origin<R>(
        &mut self,
        origin: geom::Point,
        paint: impl FnOnce(&mut Render<'_>) -> R,
    ) -> R {
        let effects = self.effects;
        self.scoped(origin, effects, paint)
    }

    /// Run `paint` with `effect` on top of the effect stack, so every style
    /// that it resolves takes the effect too.
    pub fn with_effect<R>(
        &mut self,
        effect: Effect,
        paint: impl FnOnce(&mut Render<'_>) -> R,
    ) -> R {
        let mut effects = self.effects.to_vec();
        effects.push(effect);
        self.scoped(geom::Point::ZERO, &effects, paint)
    }

    /// Run `paint` on a renderer that shares this one's targets, with point
    /// zero at `origin` and the effect stack `effects`.
    fn scoped<R>(
        &mut self,
        origin: geom::Point,
        effects: &[Effect],
        paint: impl FnOnce(&mut Render<'_>) -> R,
    ) -> R {
        // The visible cells at or past the origin, in the scoped renderer's
        // coordinates. A clip wholly before the origin leaves nothing visible.
        let clip = self
            .clip
            .intersect(geom::Rect::new(
                origin.x,
                origin.y,
                u32::MAX - origin.x,
                u32::MAX - origin.y,
            ))
            .map_or(geom::Rect::ZERO, |visible| {
                visible.translate(-i64::from(origin.x), -i64::from(origin.y))
            });
        let to_buffer = Offset {
            x: self.origin.x + i64::from(origin.x),
            y: self.origin.y + i64::from(origin.y),
        };
        // Drawing clips before it moves to the buffer, so a clip that starts
        // in the buffer keeps every cell in it.
        debug_assert!(
            clip.is_empty()
                || (i64::from(clip.tl.x) + to_buffer.x >= 0
                    && i64::from(clip.tl.y) + to_buffer.y >= 0),
            "clip {clip:?} starts before the buffer: {to_buffer:?}"
        );
        let mut scoped = Render {
            buf: &mut *self.buf,
            style: &mut *self.style,
            stylemap: self.stylemap,
            clip,
            origin: to_buffer,
            effects,
            glyphs: self.glyphs,
            graphics: self.graphics,
            frame: self.frame.as_mut().map(|frame| RenderFrame {
                node: frame.node,
                clocks: frame.clocks,
                cursors: &mut *frame.cursors,
            }),
        };
        paint(&mut scoped)
    }

    /// Apply the current effect stack to a style.
    /// Use this when you have a Style from a source other than the style
    /// manager.
    pub fn apply_effects(&self, style: Style) -> Style {
        let mut result = style;
        for effect in self.effects {
            result = effect.apply(result);
        }
        result
    }

    /// Resolve a style by name and apply the current effect stack.
    pub fn resolve_style(&self, name: &str) -> Style {
        self.apply_effects(self.resolve_base_style(name))
    }

    /// Resolve a style by name without the effect stack. A widget that
    /// applies the effects itself, after its own drawing, starts here.
    pub fn resolve_base_style(&self, name: &str) -> Style {
        self.style.get(self.stylemap, name)
    }

    /// Push a style layer.
    pub fn push_layer(&mut self, name: &str) {
        self.style.push_layer(name);
    }

    /// Fill a rectangle with a specified character. Writes out of bounds will
    /// be clipped.
    pub fn fill(&mut self, style: &str, r: geom::Rect, c: char) -> Result<()> {
        let Some(intersection) = r.intersect(self.clip) else {
            return Ok(());
        };
        let style = self.resolve_style(style);
        let adjusted = intersection.translate(self.origin.x, self.origin.y);
        if let Some(solid) = style.resolve_solid() {
            return self.buf.fill(&solid, adjusted, c);
        }
        let origin = self.origin;
        self.buf.fill_with(adjusted, c, |p| {
            style.resolve_at(r, p.translate(-origin.x, -origin.y))
        })?;
        self.mark_motion(&style, adjusted, r);
        Ok(())
    }

    /// Print text in the specified line. If the text is wider than the
    /// rectangle, it will be truncated; if it is shorter, it will be padded.
    pub fn text(&mut self, style: &str, l: geom::Line, txt: &str) -> Result<()> {
        let line_rect = l.rect();
        let Some(intersection) = line_rect.intersect(self.clip) else {
            return Ok(());
        };
        let style = self.resolve_style(style);

        let skip_amount = intersection.tl.x.saturating_sub(l.tl.x) as usize;
        let (out, _) = text::slice_by_columns(txt, skip_amount, intersection.w as usize);
        let adjusted_line = geom::Line {
            tl: intersection.tl.translate(self.origin.x, self.origin.y),
            w: intersection.w,
        };
        let origin = self.origin;
        self.buf.text_with(adjusted_line, &out, |p| {
            style.resolve_at(line_rect, p.translate(-origin.x, -origin.y))
        })?;
        self.mark_motion(&style, adjusted_line.rect(), line_rect);
        Ok(())
    }

    /// Paint `spans` from the start of `line`, each in its own style, cut at
    /// the end of the line.
    ///
    /// Each span paints as [`Self::text`] does, so its style gives the ground
    /// and the attributes too. Return the columns painted. The rest of the
    /// line is not touched.
    pub fn spans<'s>(
        &mut self,
        line: geom::Line,
        spans: impl IntoIterator<Item = impl Borrow<Span<'s>>>,
    ) -> Result<u32> {
        let mut painted = 0;
        for span in spans {
            if painted >= line.w {
                break;
            }
            let span = span.borrow();
            let width = span.width().min(line.w - painted);
            let x = line.tl.x.saturating_add(painted);
            self.text(
                &span.style,
                geom::Line::new(x, line.tl.y, width),
                &span.text,
            )?;
            painted += width;
        }
        Ok(painted)
    }

    /// Paint `spans` from the start of `line`, each in its own foreground over
    /// the style `base`, cut at the end of the line.
    ///
    /// A span takes its foreground from its style path and its ground and
    /// attributes from `base`, so the spans keep the ground of the row that
    /// they sit on. Return the columns painted. The rest of the line is not
    /// touched.
    pub fn spans_over<'s>(
        &mut self,
        line: geom::Line,
        base: &str,
        spans: impl IntoIterator<Item = impl Borrow<Span<'s>>>,
    ) -> Result<u32> {
        let base = self.resolve_style(base);
        let line_rect = line.rect();
        let end = line.tl.x.saturating_add(line.w);
        let mut x = line.tl.x;
        'spans: for span in spans {
            let span = span.borrow();
            let mut merged = base.clone();
            merged.fg = self.resolve_style(&span.style).fg;
            for grapheme in text::graphemes(&span.text) {
                let width = u32::try_from(text::grapheme_width(grapheme)).unwrap_or(u32::MAX);
                if x.saturating_add(width) > end {
                    break 'spans;
                }
                let point = geom::Point { x, y: line.tl.y };
                self.put_grapheme(merged.resolve_at(line_rect, point), point, grapheme)?;
                if merged.moves() && self.clip.contains_point(point) {
                    let at = point.translate(self.origin.x, self.origin.y);
                    self.mark_motion(&merged, geom::Rect::new(at.x, at.y, 1, 1), line_rect);
                }
                x = x.saturating_add(width);
            }
        }
        Ok(x - line.tl.x)
    }

    /// Write a single antialiased cell: the named style, resolved at `p`
    /// within `rect`, with a glyph coverage applied. The cell moves when the
    /// style moves.
    pub fn put_covered(
        &mut self,
        style: &str,
        rect: geom::Rect,
        p: geom::Point,
        ch: char,
        coverage: Coverage,
    ) -> Result<()> {
        if !self.clip.contains_point(p) {
            return Ok(());
        }
        let style = self.resolve_style(style);
        let at = p.translate(self.origin.x, self.origin.y);
        self.buf
            .put(at, ch, coverage.apply(style.resolve_at(rect, p)))?;
        self.mark_covered_motion(
            &style,
            geom::Rect::new(at.x, at.y, 1, 1),
            rect,
            Some(coverage),
        );
        Ok(())
    }

    /// Write a single cell with a style whose paints are not resolved yet.
    ///
    /// The paints resolve at `p` within `rect`, and the cell moves when the
    /// style moves. The effect stack does not apply here: build the style from
    /// paints of [`Self::resolve_style`], which already carry it. So one cell
    /// can combine the paints of several style paths, such as the end of one
    /// bar segment over the start of the next.
    pub fn put_styled(
        &mut self,
        style: &Style,
        rect: geom::Rect,
        p: geom::Point,
        ch: char,
    ) -> Result<()> {
        if !self.clip.contains_point(p) {
            return Ok(());
        }
        let at = p.translate(self.origin.x, self.origin.y);
        self.buf.put(at, ch, style.resolve_at(rect, p))?;
        self.mark_motion(style, geom::Rect::new(at.x, at.y, 1, 1), rect);
        Ok(())
    }

    /// Write a single cell with a resolved style.
    pub fn put_cell(&mut self, style: ResolvedStyle, p: geom::Point, ch: char) -> Result<()> {
        if self.clip.contains_point(p) {
            let adjusted = p.translate(self.origin.x, self.origin.y);
            self.buf.put(adjusted, ch, style)?;
        }
        Ok(())
    }

    /// Paint a native Kitty Unicode placeholder image into `dest` (in widget
    /// coordinates), clipped to this renderer's visible area.
    ///
    /// `tile_origin` gives the 0-based `(col, row)` inside `placement`'s
    /// virtual cell grid corresponding to `dest.tl`. Every visible cell
    /// receives `U+10EEEE` with its explicit `(row_diacritic, col_diacritic)`
    /// pair so partial redraws, scrolling, and overlapping modals clip cleanly.
    ///
    /// `bg_style` provides the cell background behind transparent pixels and
    /// letterbox margins. Active style effects apply to that background only,
    /// leaving the 24-bit RGB foreground image ID intact.
    pub fn put_image(
        &mut self,
        bg_style: &str,
        dest: geom::Rect,
        tile_origin: geom::Point,
        placement: GraphicPlacement,
    ) -> Result<()> {
        if placement.cols == 0
            || placement.rows == 0
            || placement.width == 0
            || placement.height == 0
        {
            return Ok(());
        }
        let Some(visible) = dest.intersect(self.clip) else {
            return Ok(());
        };
        let fg = placement.id.rgb();
        let bg = self.resolve_style(bg_style);
        let mut painted_any = false;

        for row in visible.tl.y..visible.bottom() {
            let tile_row = tile_origin.y.saturating_add(row - dest.tl.y);
            if tile_row >= placement.rows {
                continue;
            }
            let Some(row_diac) = index_to_diacritic(tile_row) else {
                continue;
            };
            for col in visible.tl.x..visible.right() {
                let tile_col = tile_origin.x.saturating_add(col - dest.tl.x);
                if tile_col >= placement.cols {
                    continue;
                }
                let Some(col_diac) = index_to_diacritic(tile_col) else {
                    continue;
                };
                let local = geom::Point { x: col, y: row };
                let cell_bg = bg.bg.resolve(dest, local);
                let style = ResolvedStyle::new(fg, cell_bg, AttrSet::default());
                let at = local.translate(self.origin.x, self.origin.y);
                self.buf.put_placeholder(at, row_diac, col_diac, style)?;
                painted_any = true;
            }
        }
        if painted_any {
            self.buf.register_graphic(placement);
        }
        Ok(())
    }

    /// Write a grapheme with a resolved style, including continuation cells.
    pub fn put_grapheme(
        &mut self,
        style: ResolvedStyle,
        p: geom::Point,
        grapheme: &str,
    ) -> Result<()> {
        let width = text::grapheme_width(grapheme);
        if width == 0 {
            return Ok(());
        }
        let glyph_rect = geom::Rect::new(p.x, p.y, width as u32, 1);
        if self.clip.contains_rect(glyph_rect) {
            let adjusted = p.translate(self.origin.x, self.origin.y);
            self.buf.put_grapheme(adjusted, grapheme, style)?;
        }
        Ok(())
    }
}

/// Tests for the render surface.
#[cfg(test)]
mod tests;
