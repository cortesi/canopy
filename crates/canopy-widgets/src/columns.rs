//! Panes side by side, with dividers that show their scroll positions, and
//! an optional frame that marks the pane with focus.

use std::result;

use canopy::{
    Context, EventOutcome, NodeId, Register, Setup, ViewContext, Widget, derive_commands,
    error::Result,
    geom::{Line, Rect},
    input::{Event, mouse::ScrollTrack},
    layout::{Direction, Edges, FrameLayout, FrameMode, Layout, ScrollAxis},
    render::{Arms, EdgeRole, Outline, Render},
    runtime::WidgetSemantics,
    text::{self, Truncate},
    tree::FocusScope,
};

use crate::{
    Band, BoxGlyphs, Caption, FrameError, FrameSpec, Pattern, Track,
    frame_paint::BoxPaint,
    scrollbar::{Projection, Scrollbar, ScrollbarGlyphs},
};

/// Default bindings exposed through `columns.default_bindings()`.
const DEFAULT_BINDINGS: &str = r#"
canopy.keymap({
    path = "**/columns/**/",
    { key = "Tab", description = "Next column", action = command.columns.focus_column(1) },
    { key = "BackTab", description = "Previous column", action = command.columns.focus_column(-1) },
})
"#;

/// Panes side by side, each followed by a divider.
///
/// Children are panes with normal child sizing. An unframed row leaves a
/// one-cell gap after each displayed pane and one trailing column.
/// That cell holds a divider across the pane's rows. When a node in a pane
/// overflows vertically and reaches the pane's right edge, the divider beside
/// the node's visible rows becomes a track that shows and controls its
/// position; headers and footers in the pane keep plain divider lines. The
/// trailing column stays blank while the last pane fits. Horizontal overflow
/// scrolls through wheel input without a track.
///
/// A framed row also draws a rule above and below the panes and a border
/// left of the first, so each pane sits in a box that shares its sides with
/// its neighbours. The box of the [marked pane](Columns::marked_pane) draws
/// with its own glyphs and `columns/divider/focused`. A [`Pane`](crate::Pane)
/// paints the same ground inside it.
///
/// A framed row can also [label](Columns::set_label) a pane: a short text at
/// the right end of its header, such as a mark that the pane holds
/// unsaved changes. A [title](Columns::set_title) takes the header's left end,
/// and shortens to the room that the label leaves.
///
/// `Columns` owns the scrollbars of its panes, so an enclosing frame draws none
/// for them. Dividers use `columns/divider`, thumbs `columns/thumb`, and a
/// thumb a drag holds `columns/thumb/active`.
///
/// `columns.default_bindings()` binds Tab and Shift+Tab to the next and the
/// previous pane.
pub struct Columns {
    /// Thumbs drawn in the dividers.
    scrollbar: Scrollbar,
    /// Appearance of the dividers or the complete boxes.
    decoration: Decoration,
    /// The stock glyph constructor supports implicit title rows.
    stock: bool,
    /// Explicit band reservations shared by both looks.
    header: Option<bool>,
    /// Footer reservation shared by both looks.
    footer: bool,
    /// Panes that stand for focus held by the columns or an ancestor.
    home: Vec<NodeId>,
    /// The caption slots of each labelled pane.
    captions: Vec<PaneCaptions>,
}

/// Unframed rows share a single divider look. Framed rows can change
/// the appearance of the focused box.
enum Decoration {
    /// Internal rules and an optional trailing scrollbar.
    Dividers {
        /// The same rule and track for all the panes.
        spec: Box<FrameSpec>,
        /// Use glyphs when the caller supplies custom scrollbar symbols.
        custom: bool,
    },
    /// Normal and focused frames.
    Frames(Box<[FrameSpec; 2]>),
}

/// Captions belong to the pane, independently of which look is active.
struct PaneCaptions {
    /// The pane under this header.
    pane: NodeId,
    /// The full title and label.
    header: Band,
    /// A shorter spelling of the label to try in a narrow box.
    short: Option<String>,
}

/// The resolved box of a visible pane.
struct PaneBox<'a> {
    /// Child whose content fills the box.
    pane: NodeId,
    /// Geometry and style of the box.
    paint: BoxPaint<'a>,
    /// Captured before any box is filled.
    outline: Option<Outline>,
}

#[derive_commands]
impl Columns {
    /// Construct columns with no panes.
    pub fn new() -> Self {
        let mut divider = FrameSpec::outline("columns/divider");
        divider.sides.left = None;
        divider.sides.top = None;
        divider.sides.bottom = None;
        divider.vertical = Track::RuleAndThumb;
        Self {
            scrollbar: Self::scrollbar(ScrollbarGlyphs::THIN),
            decoration: Decoration::Dividers {
                spec: Box::new(divider),
                custom: false,
            },
            home: Vec::new(),
            captions: Vec::new(),
            header: None,
            footer: false,
            stock: false,
        }
    }

    /// Build columns that box each pane in `light` and the pane with focus
    /// in `focused`.
    ///
    /// Adjacent panes share one column for their divider, including its
    /// track. Native rules use one fixed solid width and the corner shape
    /// of `light`. Glyph fallback keeps both sets. Captions use their own
    /// row or interrupt the top glyph rule.
    #[must_use]
    pub fn with_frame(mut self, light: BoxGlyphs, focused: BoxGlyphs) -> Self {
        self.decoration = Decoration::Frames(Box::new(pane_looks(light, focused)));
        self.stock = true;
        self.header = None;
        self.footer = false;
        self
    }

    /// Use two solid looks with the same geometry and empty caption slots.
    /// Set the title and label of each pane on the mounted row.
    pub fn with_frames(
        mut self,
        normal: FrameSpec,
        marked: FrameSpec,
    ) -> result::Result<Self, FrameError> {
        self.set_frames(normal, marked)?;
        Ok(self)
    }

    /// Replace the two looks on a mounted row. Preserve pane titles,
    /// labels, focus preferences and scrollbars. An invalid pair leaves
    /// the row unchanged.
    pub fn set_frames(
        &mut self,
        normal: FrameSpec,
        marked: FrameSpec,
    ) -> result::Result<(), FrameError> {
        for spec in [&normal, &marked] {
            if spec.pattern != Pattern::Solid {
                return Err(FrameError::PatternedColumns);
            }
            if spec.horizontal != Track::Off {
                return Err(FrameError::HorizontalTrack);
            }
            if [&spec.header, &spec.footer]
                .into_iter()
                .flatten()
                .any(|b| b.start.is_some() || b.end.is_some())
            {
                return Err(FrameError::PaneCaption);
            }
        }
        normal.validate()?;
        normal.validate_focus(&marked)?;
        self.header = Some(normal.header.is_some());
        self.footer = normal.footer.is_some();
        self.stock = false;
        self.decoration = Decoration::Frames(Box::new([normal, marked]));
        Ok(())
    }

    /// Reserve or release the row of pane titles without losing any text.
    pub fn set_header_reserved(&mut self, reserved: bool) {
        self.header = Some(reserved);
    }

    /// Reserve or release the footer row in both looks.
    pub fn set_footer_reserved(&mut self, reserved: bool) {
        self.footer = reserved;
    }

    /// Set the panes that stand for focus held by the columns or an
    /// ancestor.
    ///
    /// A host that keeps focus above its panes while one of them takes its
    /// keys names that pane here. While focus is on this widget or an
    /// ancestor, the frame marks the first displayed pane of `panes`.
    pub fn set_home(&mut self, panes: Vec<NodeId>) {
        self.home = panes;
    }

    /// Label `pane` with `text` in `style`, at the right end of its header,
    /// or take its label away with an empty `text`.
    ///
    /// Glyph frames leave a space on each side and one rule cell before
    /// the corner. Hide the label when it would overflow or the row has
    /// no frame.
    pub fn set_label(
        &mut self,
        pane: impl Into<NodeId>,
        style: impl Into<String>,
        text: impl Into<String>,
    ) {
        self.set_label_with_fallback(pane, style, text, "");
    }

    /// Try a shorter label before omitting it. Inspection keeps the full text.
    pub fn set_label_with_fallback(
        &mut self,
        pane: impl Into<NodeId>,
        style: impl Into<String>,
        text: impl Into<String>,
        fallback: impl Into<String>,
    ) {
        let pane = pane.into();
        let text = text.into();
        let fallback = fallback.into();
        let slot = self.caption_mut(pane);
        slot.header.end = (!text.is_empty()).then(|| Caption {
            text,
            style: style.into(),
            truncate: Truncate::End,
        });
        slot.short = (!fallback.is_empty() && slot.header.end.is_some()).then_some(fallback);
        self.retain_captions();
    }

    /// Return the full label text of `pane`, or none.
    #[must_use]
    pub fn label(&self, pane: impl Into<NodeId>) -> Option<&str> {
        Some(&self.caption(pane.into())?.header.end.as_ref()?.text)
    }

    /// Look up the captions for one child.
    fn caption(&self, pane: NodeId) -> Option<&PaneCaptions> {
        self.captions.iter().find(|c| c.pane == pane)
    }

    /// Open a slot the first time either caption is supplied.
    fn caption_mut(&mut self, pane: NodeId) -> &mut PaneCaptions {
        let index = self
            .captions
            .iter()
            .position(|c| c.pane == pane)
            .unwrap_or_else(|| {
                self.captions.push(PaneCaptions {
                    pane,
                    header: Band::default(),
                    short: None,
                });
                self.captions.len() - 1
            });
        &mut self.captions[index]
    }

    /// Release an implicit header as soon as the final caption disappears.
    fn retain_captions(&mut self) {
        self.captions
            .retain(|c| c.header.start.is_some() || c.header.end.is_some());
    }

    /// Title `pane` with `text` in `style`, at the left end of its header,
    /// or take its title away with an empty `text`.
    ///
    /// The title takes the space left by the label with one cell between
    /// them. Use [`Truncate::Start`] to preserve a path's tail. Glyph
    /// frames keep one cell of rule and one space on each side. Unframed
    /// panes hide their titles.
    pub fn set_title(
        &mut self,
        pane: impl Into<NodeId>,
        style: impl Into<String>,
        text: impl Into<String>,
        truncate: Truncate,
    ) {
        let text = text.into();
        self.caption_mut(pane.into()).header.start = (!text.is_empty()).then(|| Caption {
            style: style.into(),
            text,
            truncate,
        });
        self.retain_captions();
    }

    /// Return the title text of `pane`, before truncation.
    #[must_use]
    pub fn title(&self, pane: impl Into<NodeId>) -> Option<&str> {
        Some(&self.caption(pane.into())?.header.start.as_ref()?.text)
    }

    /// Build columns with replaced scrollbar glyphs.
    ///
    /// Rebuilding the thumbs drops a drag in progress, so configure glyphs
    /// before mounting.
    #[must_use]
    pub fn with_scrollbar_glyphs(mut self, glyphs: ScrollbarGlyphs) -> Self {
        if let Decoration::Dividers { spec, custom } = &mut self.decoration {
            spec.fallback.vertical = glyphs.track_vertical;
            // A custom scrollbar has no equivalent stroke.
            *custom = glyphs != ScrollbarGlyphs::THIN;
        }
        self.scrollbar = Self::scrollbar(glyphs);
        self
    }

    /// The frame or divider claims the rule. Only the thumb needs ink here.
    fn scrollbar(glyphs: ScrollbarGlyphs) -> Scrollbar {
        Scrollbar::vertical("columns/thumb", glyphs.thumb_vertical)
            .with_active("columns/thumb/active")
    }

    /// Move focus to another displayed pane by a signed offset from the
    /// [marked pane](Columns::marked_pane), or from the first when none is
    /// marked, wrapping around.
    ///
    /// Focus moves to the first node in the pane that accepts focus. A pane
    /// with none leaves focus where it is, and columns without a displayed
    /// pane do nothing.
    /// @param delta Panes to move; negative values move left.
    #[command]
    pub fn focus_column(&mut self, c: &mut dyn Context, delta: i32) -> Result<()> {
        let panes = Self::panes(c, c.node_id());
        if panes.is_empty() {
            return Ok(());
        }
        let marked = self.marked(c, c.node_id(), &panes);
        let current = panes
            .iter()
            .position(|pane| Some(*pane) == marked)
            .unwrap_or(0);
        let count = i64::try_from(panes.len()).unwrap_or(i64::MAX);
        let next = (i64::try_from(current).unwrap_or(0) + i64::from(delta)).rem_euclid(count);
        let pane = panes[usize::try_from(next).unwrap_or(0)];
        c.focus_first(FocusScope::Node(pane))?;
        Ok(())
    }

    /// Return the pane that the columns at `columns` mark, as their frame
    /// does: the displayed pane on the focus path, or the first displayed home
    /// pane while focus is on the columns or an ancestor.
    ///
    /// Return `None` when no pane is marked, or when `columns` is not a
    /// `Columns`.
    pub fn marked_pane(ctx: &dyn ViewContext, columns: impl Into<NodeId>) -> Option<NodeId> {
        let columns = columns.into();
        ctx.with_widget(columns, |row: &Self| {
            Ok(row.marked(ctx, columns, &Self::panes(ctx, columns)))
        })
        .ok()
        .flatten()
    }

    /// Return the displayed panes of the columns at `columns` in order.
    fn panes(ctx: &dyn ViewContext, columns: NodeId) -> Vec<NodeId> {
        ctx.children_of(columns)
            .into_iter()
            .filter(|pane| ctx.view_of(*pane).is_some_and(|view| !view.is_empty()))
            .collect()
    }

    /// Project the gap after each pane onto a single rule cell. A host can
    /// remove the trailing column or the gap, in which case omit that rule.
    fn dividers<'a>(
        ctx: &dyn ViewContext,
        panes: &[NodeId],
        spec: &'a FrameSpec,
        custom: bool,
    ) -> Vec<PaneBox<'a>> {
        let own = ctx.view().outer;
        let mode = if custom {
            FrameMode::Glyphs
        } else {
            ctx.frame_mode()
        };
        panes
            .iter()
            .enumerate()
            .filter_map(|(i, &pane)| {
                let body = ctx.view_of(pane)?.outer;
                let next = panes.get(i + 1).and_then(|id| ctx.view_of(*id));
                if next
                    .as_ref()
                    .is_some_and(|next| body.right() >= next.outer.left())
                {
                    return None;
                }
                let x = u32::try_from(body.right() - own.left()).ok()?;
                let y = u32::try_from(body.top() - own.top()).ok()?;
                if x >= own.w || y >= own.h {
                    return None;
                }
                let divider = Rect::new(x, y, 1, body.h.min(own.h - y));
                let layout = FrameLayout {
                    mode,
                    outer: divider,
                    vertical: divider,
                    right: next.is_some(),
                    ..FrameLayout::default()
                };
                let mut paint = BoxPaint::new(spec, layout);
                paint.shared[1] = next.is_some();
                Some(PaneBox {
                    pane,
                    paint,
                    outline: None,
                })
            })
            .collect()
    }

    /// Return the marked pane of `panes`, the displayed panes of these
    /// columns at `columns`.
    fn marked(&self, ctx: &dyn ViewContext, columns: NodeId, panes: &[NodeId]) -> Option<NodeId> {
        if let Some(pane) = panes.iter().find(|pane| ctx.is_on_focus_path(**pane)) {
            return Some(*pane);
        }
        let focused = ctx.focused_node()?;
        if !ctx.is_within(columns, focused) {
            return None;
        }
        self.home.iter().find(|pane| panes.contains(pane)).copied()
    }

    /// Resolve mounted panes in the same coordinate space as frame paint.
    fn boxes(&self, ctx: &dyn ViewContext, panes: &[NodeId]) -> Vec<PaneBox<'_>> {
        let looks = match &self.decoration {
            Decoration::Dividers { spec, custom } => {
                return Self::dividers(ctx, panes, spec, *custom);
            }
            Decoration::Frames(looks) => looks,
        };
        let Some(row) = ctx.view().frame else {
            return Vec::new();
        };
        let marked = self.marked(ctx, ctx.node_id(), panes);
        let own = ctx.view().outer;
        let mut boxes: Vec<_> = panes
            .iter()
            .filter_map(|&pane| {
                let body = ctx.view_of(pane)?.outer;
                let x = u32::try_from(body.left() - own.left()).ok()?;
                let y = u32::try_from(body.top() - own.top()).ok()?;
                let layout = row.pane(Rect::new(x, y, body.w, body.h));
                if layout.outer.is_empty() {
                    return None;
                }
                let focused = marked == Some(pane);
                let mut paint =
                    BoxPaint::new(&looks[usize::from(focused)], layout).focused(focused);
                if let Some(caption) = self.caption(pane) {
                    paint = paint.pane(&caption.header, caption.short.as_deref());
                }
                Some(PaneBox {
                    pane,
                    paint,
                    outline: None,
                })
            })
            .collect();
        // Only a one-cell overlap is a common divider. An explicit host
        // gap gives each pane an independent outside edge.
        for i in 1..boxes.len() {
            let left = boxes[i - 1].paint.layout;
            let right = boxes[i].paint.layout;
            if left.outer.right() == right.outer.tl.x + 1 {
                boxes[i - 1].paint.shared[1] = true;
                boxes[i].paint.shared[0] = true;
            }
        }
        boxes
    }

    /// Only the pane on the left owns a shared vertical track.
    fn projections(ctx: &dyn ViewContext, boxes: &[PaneBox<'_>]) -> Result<Vec<Projection>> {
        let mut tracks = Vec::new();
        for pane in boxes {
            let paint = &pane.paint;
            if let Some(mut track) = Projection::resolve(
                ctx,
                paint.spec,
                paint.layout,
                Some(pane.pane),
                ScrollAxis::Vertical,
            )? {
                track.outline = pane.outline;
                tracks.push(track);
            }
        }
        Ok(tracks)
    }

    /// Paint the boxes before their children. The stock glyph helper applies
    /// only when all four sides and the one-cell shared gaps survived.
    fn render_adaptive(
        &self,
        render: &mut Render,
        ctx: &dyn ViewContext,
        panes: &[NodeId],
    ) -> Result<Vec<Projection>> {
        let mut boxes = self.boxes(ctx, panes);
        if let Decoration::Frames(looks) = &self.decoration
            && self.stock
            && let Some(row) = ctx.view().frame
            && row.mode == FrameMode::Glyphs
            && row.padding == Edges::all(1)
            && row.gap == 1
            && boxes.len() == panes.len()
            && (self.captions.is_empty() || !row.header.is_empty())
        {
            for pane in &boxes {
                render.frame_panel(pane.paint.layout.outer, FrameMode::Glyphs);
                pane.paint.ground(render)?;
            }
            self.render_frame(render, ctx, panes, (looks[0].fallback, looks[1].fallback))?;
        } else {
            for pane in &mut boxes {
                pane.outline = pane.paint.sample(render);
                if let Some(outline) = pane.outline {
                    render.frame_target(outline, pane.pane);
                }
            }
            for pane in &boxes {
                pane.paint.paint_sampled(render, pane.outline)?;
            }
        }
        if matches!(self.decoration, Decoration::Frames(_))
            && ctx
                .view()
                .frame
                .is_some_and(|row| row.mode == FrameMode::Glyphs)
        {
            for pair in boxes.windows(2) {
                join_boxes(render, &pair[0].paint, &pair[1].paint)?;
            }
        }
        Self::projections(ctx, &boxes)
    }

    /// Draw the boxes around `panes` in `light`, and around the pane with
    /// focus in `focused`.
    fn render_frame(
        &self,
        rndr: &mut Render,
        ctx: &dyn ViewContext,
        panes: &[NodeId],
        (light, focused): (BoxGlyphs, BoxGlyphs),
    ) -> Result<()> {
        let own = ctx.view().outer;
        if own.h < 2 {
            return Ok(());
        }
        let focus = self.marked(ctx, ctx.node_id(), panes);
        let spans: Vec<_> = panes
            .iter()
            .filter_map(|&pane| {
                let outer = ctx.view_of(pane)?.outer;
                let x = u32::try_from(i64::from(outer.tl.x) - i64::from(own.tl.x)).ok()?;
                Some((Rect::new(x, 1, outer.w, own.h - 2), pane))
            })
            .collect();
        Self::draw_frame(
            rndr,
            ctx.view().outer_rect_local(),
            spans
                .iter()
                .map(|&(rect, pane)| (rect, focus == Some(pane))),
            light,
            focused,
        )?;
        for (rect, pane) in spans {
            let end = self.render_label(rndr, pane, rect.tl.x, rect.w)?;
            self.render_title(rndr, pane, rect.tl.x, end)?;
        }
        Ok(())
    }

    /// Draw the shared glyph borders of [`Self::with_frame`] for panes
    /// a host lays out and paints itself. Pass the outer frame and each
    /// visible interior with its focus flag, in order from left to right.
    /// Leave one cell around the interiors and one cell between them.
    /// The pane with focus owns both shared edges.
    pub fn draw_frame(
        rndr: &mut Render,
        area: Rect,
        panes: impl IntoIterator<Item = (Rect, bool)>,
        light: BoxGlyphs,
        focused: BoxGlyphs,
    ) -> Result<()> {
        if area.h < 2 || area.w == 0 {
            return Ok(());
        }
        let look = |lit| {
            if lit {
                ("columns/divider/focused", focused)
            } else {
                ("columns/divider", light)
            }
        };
        let top = area.tl.y;
        let bottom = area.bottom() - 1;
        let side = |r: &mut Render, x, left, right| -> Result<()> {
            if x < area.tl.x || x >= area.right() {
                return Ok(());
            }
            let (style, glyphs) = look(left == Some(true) || right == Some(true));
            let vertical = Rect::new(x, top + 1, 1, area.h - 2);
            r.fill(style, vertical, glyphs.vertical)?;
            r.frame_glyphs(vertical, Arms::UP_DOWN, EdgeRole::Frame);
            let (high, low) = junctions(glyphs, left, right);
            let (upper, lower) = match (left, right) {
                (None, _) => (Arms::RIGHT_DOWN, Arms::RIGHT_UP),
                (_, None) => (Arms::LEFT_DOWN, Arms::LEFT_UP),
                _ => (Arms::LEFT_RIGHT_DOWN, Arms::LEFT_RIGHT_UP),
            };
            for (row, glyph, arms) in [(top, high, upper), (bottom, low, lower)] {
                let cell = Rect::new(x, row, 1, 1);
                r.fill(style, cell, glyph)?;
                r.frame_glyphs(cell, arms, EdgeRole::Frame);
            }
            Ok(())
        };
        let mut previous = None;
        let mut end = area.tl.x;
        for (pane, lit) in panes {
            let (style, glyphs) = look(lit);
            for y in [top, bottom] {
                let strip = Rect::new(pane.tl.x, y, pane.w, 1);
                rndr.fill(style, strip, glyphs.horizontal)?;
                rndr.frame_glyphs(strip, Arms::LEFT_RIGHT, EdgeRole::Frame);
            }
            side(rndr, pane.tl.x.saturating_sub(1), previous, Some(lit))?;
            previous = Some(lit);
            end = pane.right();
        }
        if previous.is_some() {
            side(rndr, end, previous, None)?;
        }
        Ok(())
    }

    /// Draw the label of `pane` at the right end of its rule, which spans
    /// `w` cells from `x`, and return the column where the rule's free cells
    /// end: the label's start, or the rule's end.
    fn render_label(&self, rndr: &mut Render, pane: NodeId, x: u32, w: u32) -> Result<u32> {
        let end = x + w;
        let Some(captions) = self.caption(pane) else {
            return Ok(end);
        };
        let Some(label) = &captions.header.end else {
            return Ok(end);
        };
        let style = &label.style;
        let text = if text::width(&label.text).saturating_add(4) <= w {
            label.text.as_str()
        } else if let Some(short) = &captions.short {
            short
        } else {
            return Ok(end);
        };
        let padded = format!(" {text} ");
        let width = text::width(&padded);
        // A cell of the rule stays on each side of the label.
        if width.saturating_add(2) > w {
            return Ok(end);
        }
        let start = end - 1 - width;
        rndr.text(style, Line::new(start, 0, width), &padded)?;
        rndr.frame_caption(
            Rect::new(start + 1, 0, width - 2, 1),
            Some(Rect::new(start, 0, width, 1)),
            "inline",
            "inline",
        );
        Ok(start)
    }

    /// Draw the title of `pane` on its rule, in the cells from `x` to `end`,
    /// with a cell of the rule at each end.
    fn render_title(&self, rndr: &mut Render, pane: NodeId, x: u32, end: u32) -> Result<()> {
        let Some(title) = self.caption(pane).and_then(|c| c.header.start.as_ref()) else {
            return Ok(());
        };
        // Two cells of the rule and the title's two spaces.
        let room = end.saturating_sub(x).saturating_sub(4);
        // The truncation marker takes two cells, and needs a character after.
        if room < 3 && text::width(&title.text) > room {
            return Ok(());
        }
        let room = usize::try_from(room).unwrap_or(usize::MAX);
        let padded = format!(" {} ", title.truncate.apply(&title.text, room));
        let width = text::width(&padded);
        rndr.text(&title.style, Line::new(x + 1, 0, width), &padded)?;
        rndr.frame_caption(
            Rect::new(x + 2, 0, width - 2, 1),
            Some(Rect::new(x + 1, 0, width, 1)),
            "inline",
            "inline",
        );
        Ok(())
    }
}

/// Preserve both fallback glyph sets while keeping native geometry fixed.
fn pane_looks(light: BoxGlyphs, focused: BoxGlyphs) -> [FrameSpec; 2] {
    let normal = FrameSpec::pane(light, false);
    let mut marked = FrameSpec::pane(focused, true);
    marked.corners = normal.corners;
    [normal, marked]
}

/// Reconnect the shared rule after individual glyph boxes have drawn.
/// The winning side supplies the ink. Both arms run into its elbow.
fn join_boxes(render: &mut Render, left: &BoxPaint<'_>, right: &BoxPaint<'_>) -> Result<()> {
    let l = left.layout;
    let r = right.layout;
    let x = r.outer.tl.x;
    if l.outer.right() != x.saturating_add(1) {
        return Ok(());
    }
    let candidates = [
        (left, left.spec.sides.right.as_ref().filter(|_| l.right)),
        (right, right.spec.sides.left.as_ref().filter(|_| r.left)),
    ];
    let Some((owner, style)) = candidates
        .into_iter()
        .filter_map(|(paint, side)| Some((paint, side?)))
        .max_by_key(|(paint, _)| paint.focused)
    else {
        return Ok(());
    };
    let spec = owner.spec;
    render.fill(
        style,
        Rect::new(x, r.outer.tl.y, 1, r.outer.h),
        spec.fallback.vertical,
    )?;
    render.frame_glyphs(
        Rect::new(x, r.outer.tl.y, 1, r.outer.h),
        Arms::UP_DOWN,
        EdgeRole::Frame,
    );
    let (top, bottom) = if let Some(g) = spec.junctions {
        (g.tee_down, g.tee_up)
    } else {
        mixed_tee(left.spec.fallback, right.spec.fallback, spec.fallback)
    };
    if l.top && r.top {
        let cell = Rect::new(x, r.outer.tl.y, 1, 1);
        render.fill(style, cell, top)?;
        render.frame_glyphs(cell, Arms::LEFT_RIGHT_DOWN, EdgeRole::Frame);
    }
    if l.bottom && r.bottom {
        let cell = Rect::new(x, r.outer.bottom() - 1, 1, 1);
        render.fill(style, cell, bottom)?;
        render.frame_glyphs(cell, Arms::LEFT_RIGHT_UP, EdgeRole::Frame);
    }
    Ok(())
}

/// Match the weight of the left arm, right arm and stem independently.
fn mixed_tee(left: BoxGlyphs, right: BoxGlyphs, stem: BoxGlyphs) -> (char, char) {
    match (left.horizontal, right.horizontal, stem.vertical) {
        ('-', '-', '|') => ('+', '+'),
        ('═', '═', '║') => ('╦', '╩'),
        ('═', '═', _) => ('╤', '╧'),
        (_, _, '║') => ('╥', '╨'),
        ('━', '━', '┃') => ('┳', '┻'),
        ('━', '━', _) => ('┯', '┷'),
        ('━', _, '┃') => ('┱', '┹'),
        (_, '━', '┃') => ('┲', '┺'),
        ('━', _, _) => ('┭', '┵'),
        (_, '━', _) => ('┮', '┶'),
        (_, _, '┃') => ('┰', '┸'),
        _ => ('┬', '┴'),
    }
}

/// Return the glyphs where a side meets the top and bottom rules. `glyphs`
/// draw the side, and `left` and `right` give whether the box on that side
/// has focus, or `None` where no pane lies.
///
/// Preserve both horizontal arms beside a focused side.
fn junctions(glyphs: BoxGlyphs, left: Option<bool>, right: Option<bool>) -> (char, char) {
    match (left, right) {
        (Some(false), Some(true)) => mixed_tee(BoxGlyphs::SINGLE, glyphs, glyphs),
        (Some(true), Some(false)) => mixed_tee(glyphs, BoxGlyphs::SINGLE, glyphs),
        (Some(_), Some(_)) => mixed_tee(glyphs, glyphs, glyphs),
        (None, _) => (glyphs.topleft, glyphs.bottomleft),
        (Some(_), None) => (glyphs.topright, glyphs.bottomright),
    }
}

impl Default for Columns {
    fn default() -> Self {
        Self::new()
    }
}

impl Register for Columns {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        setup.register_default_bindings("columns", DEFAULT_BINDINGS)
    }
}

impl Widget for Columns {
    fn layout(&self) -> Layout {
        let layout = Layout::fill().direction(Direction::Row);
        let Decoration::Frames(looks) = &self.decoration else {
            return layout.gap(1).padding(Edges::new(0, 1, 0, 0));
        };
        let mut insets = looks[0].insets();
        insets.columns = true;
        insets.header = self.header.unwrap_or(!self.captions.is_empty());
        insets.footer = self.footer;
        insets.force_glyphs |= self.stock && looks.iter().any(|look| look.fallback.custom());
        layout.gap(0).padding(looks[0].padding).frame(insets)
    }

    fn semantics(&self, ctx: &dyn ViewContext) -> Result<WidgetSemantics> {
        if matches!(self.decoration, Decoration::Dividers { .. }) {
            return Ok(WidgetSemantics::default());
        }
        let panes = Self::panes(ctx, ctx.node_id());
        let frames = self
            .boxes(ctx, &panes)
            .into_iter()
            .map(|p| p.paint.info(Some(p.pane)))
            .collect();
        Ok(WidgetSemantics {
            frames,
            ..WidgetSemantics::default()
        })
    }

    fn scroll_tracks(&self, ctx: &dyn ViewContext) -> Result<Vec<ScrollTrack>> {
        let panes = Self::panes(ctx, ctx.node_id());
        let tracks = Self::projections(ctx, &self.boxes(ctx, &panes))?;
        Ok(tracks.into_iter().map(|p| p.region).collect())
    }

    fn render(&mut self, rndr: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let panes = Self::panes(ctx, ctx.node_id());
        let tracks = self.render_adaptive(rndr, ctx, &panes)?;
        self.scrollbar.paint_tracks(rndr, ctx, &tracks)
    }

    fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        let Event::Mouse(mouse) = event else {
            return Ok(EventOutcome::Ignore);
        };
        let panes = Self::panes(ctx, ctx.node_id());
        let tracks = Self::projections(ctx, &self.boxes(ctx, &panes))?;
        self.scrollbar.handle_tracks(ctx, mouse, &tracks)
    }

    fn owns_scrollbars(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use canopy::testing::harness::Harness;
    use itty_protocol::Style;

    use super::*;
    use crate::Container;

    #[test]
    fn double_and_round_glyphs_share_one_fixed_native_geometry() -> Result<()> {
        let row = Columns::new().with_frame(BoxGlyphs::DOUBLE, BoxGlyphs::ROUND);
        let mut harness = Harness::builder(row).size(17, 6).build()?;
        let panes = harness.canopy.with_root_context(|ctx| {
            let root = ctx.node_id();
            Ok([
                ctx.add_child(root, Container::column().with_focusable(true))?,
                ctx.add_child(root, Container::column().with_focusable(true))?,
            ])
        })?;
        for (pane, first, last) in [(panes[0], '╭', '╗'), (panes[1], '╔', '╮')] {
            harness
                .canopy
                .with_root_context(|ctx| ctx.set_focus(pane))?;
            harness.canopy.set_frame_mode(FrameMode::Precise);
            harness.render()?;
            let rules = harness.buf().borders();
            assert_eq!(rules.iter().map(|r| r.len).sum::<u32>(), 46);
            for run in rules {
                let rule = run.junction;
                assert_eq!((rule.width, rule.style, rule.radius), (24, Style::Solid, 0));
            }
            harness.canopy.set_frame_mode(FrameMode::Glyphs);
            harness.render()?;
            assert!(harness.buf().borders().is_empty());
            let top = &harness.tbuf().lines()[0];
            assert!(top.starts_with(first) && top.ends_with(last), "{top}");
        }
        Ok(())
    }
}
