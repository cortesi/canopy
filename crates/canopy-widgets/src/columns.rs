//! Panes side by side, with dividers that show their scroll positions, and
//! an optional frame that marks the pane with focus.

use canopy::{
    Context, EventOutcome, NodeId, Register, Setup, ViewContext, Widget, derive_commands,
    error::Result,
    geom::{Line, Rect},
    input::Event,
    layout::{Direction, Edges, Layout, ScrollAxis},
    render::Render,
    text::{self, Truncate},
    tree::FocusScope,
};

use crate::{
    border::BoxGlyphs,
    scrollbar::{Scrollbar, ScrollbarGlyphs, edge_track, pane_target},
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
/// Children are panes with normal child sizing. `Columns` places them in a
/// row, with a one-cell gap after each displayed pane and one trailing column.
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
/// the right end of the rule above it, such as a mark that the pane holds
/// unsaved changes. A [title](Columns::set_title) takes the rule's left end,
/// and shortens to the room that the label leaves.
///
/// `Columns` owns the scrollbars of its panes, so an enclosing frame draws none
/// for them. Dividers use `columns/divider`, thumbs `columns/thumb`, and a
/// thumb a drag holds `columns/thumb/active`.
///
/// `columns.default_bindings()` binds Tab and Shift+Tab to the next and the
/// previous pane.
pub struct Columns {
    /// Glyph set the divider and thumb below draw with.
    glyphs: ScrollbarGlyphs,
    /// Thumbs drawn in the dividers.
    scrollbar: Scrollbar,
    /// Glyphs of the frame around each pane, and of the box around the pane
    /// with focus, or `None` for a row without a frame.
    frame: Option<(BoxGlyphs, BoxGlyphs)>,
    /// Panes that stand for focus held by the columns or an ancestor.
    home: Vec<NodeId>,
    /// The label of each labelled pane: its style and its text.
    labels: Vec<(NodeId, String, String)>,
    /// The title of each titled pane.
    titles: Vec<(NodeId, Title)>,
}

/// The title of a pane, at the left end of the rule above it.
struct Title {
    /// The style it draws in.
    style: String,
    /// Its text, which `truncate` shortens to fit the rule.
    text: String,
    /// The end of `text` that gives way.
    truncate: Truncate,
}

#[derive_commands]
impl Columns {
    /// Construct columns with no panes.
    pub fn new() -> Self {
        Self {
            glyphs: ScrollbarGlyphs::THIN,
            scrollbar: Self::scrollbar(ScrollbarGlyphs::THIN, false),
            frame: None,
            home: Vec::new(),
            labels: Vec::new(),
            titles: Vec::new(),
        }
    }

    /// Build columns that box each pane in `light` and the pane with focus
    /// in `focused`.
    ///
    /// The frame takes a row above and below the panes and a column left of
    /// the first. The dividers become the boxes' shared sides, and the
    /// trailing column the last box's right side. Where two light boxes meet,
    /// the rules join in a tee; beside the focused box, the junction takes
    /// that box's corner.
    #[must_use]
    pub fn with_frame(mut self, light: BoxGlyphs, focused: BoxGlyphs) -> Self {
        self.frame = Some((light, focused));
        self.scrollbar = Self::scrollbar(self.glyphs, true);
        self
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

    /// Label `pane` with `text` in `style`, at the right end of the frame's
    /// rule above it, or take its label away with an empty `text`.
    ///
    /// The label draws with a space on each side, and a cell of the rule
    /// between it and the corner. A label too wide for the rule, and the
    /// label of a row without a frame, do not draw.
    pub fn set_label(
        &mut self,
        pane: impl Into<NodeId>,
        style: impl Into<String>,
        text: impl Into<String>,
    ) {
        let pane = pane.into();
        let text = text.into();
        self.labels.retain(|(labelled, ..)| *labelled != pane);
        if !text.is_empty() {
            self.labels.push((pane, style.into(), text));
        }
    }

    /// Return the label text of `pane`, or none.
    #[must_use]
    pub fn label(&self, pane: impl Into<NodeId>) -> Option<&str> {
        let pane = pane.into();
        self.labels
            .iter()
            .find(|(labelled, ..)| *labelled == pane)
            .map(|(_, _, text)| text.as_str())
    }

    /// Title `pane` with `text` in `style`, at the left end of the frame's
    /// rule above it, or take its title away with an empty `text`.
    ///
    /// The title draws with a space on each side, after a cell of the rule.
    /// It takes the room up to a cell of the rule before the pane's label,
    /// or before the corner, and `truncate` cuts it to that room: a path
    /// keeps its tail with [`Truncate::Start`]. A title without room for a
    /// character beside the truncation marker does not draw, nor does one in
    /// a row without a frame.
    pub fn set_title(
        &mut self,
        pane: impl Into<NodeId>,
        style: impl Into<String>,
        text: impl Into<String>,
        truncate: Truncate,
    ) {
        let pane = pane.into();
        let text = text.into();
        self.titles.retain(|(titled, _)| *titled != pane);
        if !text.is_empty() {
            let style = style.into();
            self.titles.push((
                pane,
                Title {
                    style,
                    text,
                    truncate,
                },
            ));
        }
    }

    /// Return the title text of `pane`, as it stands before truncation, or
    /// none.
    #[must_use]
    pub fn title(&self, pane: impl Into<NodeId>) -> Option<&str> {
        let pane = pane.into();
        self.titles
            .iter()
            .find(|(titled, _)| *titled == pane)
            .map(|(_, title)| title.text.as_str())
    }

    /// Build columns with replaced scrollbar glyphs.
    ///
    /// Rebuilding the thumbs drops a drag in progress, so configure glyphs
    /// before mounting.
    #[must_use]
    pub fn with_scrollbar_glyphs(mut self, glyphs: ScrollbarGlyphs) -> Self {
        self.glyphs = glyphs;
        self.scrollbar = Self::scrollbar(glyphs, self.frame.is_some());
        self
    }

    /// Build the divider thumb for a glyph set. A frame draws every divider
    /// itself, so the thumb draws no track over the focused box's sides.
    fn scrollbar(glyphs: ScrollbarGlyphs, framed: bool) -> Scrollbar {
        let scrollbar = Scrollbar::vertical("columns/thumb", glyphs.thumb_vertical)
            .with_active("columns/thumb/active");
        if framed {
            scrollbar
        } else {
            scrollbar.with_track("columns/divider", glyphs.track_vertical)
        }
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

    /// Return the divider cells after a pane, in this widget's outer
    /// coordinates.
    fn divider(ctx: &dyn ViewContext, pane: NodeId) -> Option<Rect> {
        let own = ctx.view().outer;
        let pane = ctx.view_of(pane)?.outer;
        let x = u32::try_from(pane.right() - i64::from(own.tl.x)).ok()?;
        let y = u32::try_from(i64::from(pane.tl.y) - i64::from(own.tl.y)).ok()?;
        (x < own.w && y < own.h).then(|| Rect::new(x, y, 1, pane.h.min(own.h - y)))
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
        // Each displayed pane's columns, in this widget's outer coordinates,
        // whether it holds focus, and the pane.
        let spans: Vec<(u32, u32, bool, NodeId)> = panes
            .iter()
            .filter_map(|pane| {
                let outer = ctx.view_of(*pane)?.outer;
                let x = u32::try_from(i64::from(outer.tl.x) - i64::from(own.tl.x)).ok()?;
                Some((x, outer.w, focus == Some(*pane), *pane))
            })
            .collect();
        let Some(&(last_x, last_w, ..)) = spans.last() else {
            return Ok(());
        };
        let look = |lit: bool| {
            if lit {
                ("columns/divider/focused", focused)
            } else {
                ("columns/divider", light)
            }
        };
        let bottom = own.h - 1;
        for &(x, w, lit, pane) in &spans {
            let (style, glyphs) = look(lit);
            rndr.fill(style, Rect::new(x, 0, w, 1), glyphs.horizontal)?;
            rndr.fill(style, Rect::new(x, bottom, w, 1), glyphs.horizontal)?;
            let end = self.render_label(rndr, pane, x, w)?;
            self.render_title(rndr, pane, x, end)?;
        }
        // A side lies left of each pane and right of the last, between the
        // panes on either side of it.
        for side in 0..=spans.len() {
            let left = side.checked_sub(1).map(|pane| spans[pane].2);
            let right = spans.get(side).map(|span| span.2);
            let x = match spans.get(side) {
                Some(&(x, ..)) => x.saturating_sub(1),
                None => last_x + last_w,
            };
            if x >= own.w {
                continue;
            }
            let (style, glyphs) = look(left == Some(true) || right == Some(true));
            rndr.fill(
                style,
                Rect::new(x, 1, 1, bottom.saturating_sub(1)),
                glyphs.vertical,
            )?;
            let (top, low) = junctions(glyphs, left, right);
            rndr.fill(style, Rect::new(x, 0, 1, 1), top)?;
            rndr.fill(style, Rect::new(x, bottom, 1, 1), low)?;
        }
        Ok(())
    }

    /// Draw the label of `pane` at the right end of its rule, which spans
    /// `w` cells from `x`, and return the column where the rule's free cells
    /// end: the label's start, or the rule's end.
    fn render_label(&self, rndr: &mut Render, pane: NodeId, x: u32, w: u32) -> Result<u32> {
        let end = x + w;
        let Some((_, style, label)) = self.labels.iter().find(|(labelled, ..)| *labelled == pane)
        else {
            return Ok(end);
        };
        let padded = format!(" {label} ");
        let width = text::width(&padded);
        // A cell of the rule stays on each side of the label.
        if width.saturating_add(2) > w {
            return Ok(end);
        }
        let start = end - 1 - width;
        rndr.text(style, Line::new(start, 0, width), &padded)?;
        Ok(start)
    }

    /// Draw the title of `pane` on its rule, in the cells from `x` to `end`,
    /// with a cell of the rule at each end.
    fn render_title(&self, rndr: &mut Render, pane: NodeId, x: u32, end: u32) -> Result<()> {
        let Some((_, title)) = self.titles.iter().find(|(titled, _)| *titled == pane) else {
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
        Ok(())
    }

    /// Return each divider track paired with the node it scrolls.
    fn tracks(ctx: &dyn ViewContext) -> Result<Vec<(NodeId, Rect)>> {
        let owner = ctx.node_id();
        let mut tracks = Vec::new();
        for pane in Self::panes(ctx, owner) {
            let Some(divider) = Self::divider(ctx, pane) else {
                continue;
            };
            let Some(target) = pane_target(ctx, owner, pane, ScrollAxis::Vertical)? else {
                continue;
            };
            if let Some(track) = edge_track(ctx, &target, pane, ScrollAxis::Vertical, divider) {
                tracks.push((target.node, track));
            }
        }
        Ok(tracks)
    }
}

/// Return the glyphs where a side meets the top and bottom rules. `glyphs`
/// draw the side, and `left` and `right` give whether the box on that side
/// has focus, or `None` where no pane lies.
///
/// Beside the focused box the junction takes that box's corner and drops
/// the light rule's arm, which would draw in the box's colour.
fn junctions(glyphs: BoxGlyphs, left: Option<bool>, right: Option<bool>) -> (char, char) {
    match (left, right) {
        (Some(true), Some(true)) | (Some(false), Some(false)) => ('┬', '┴'),
        (_, Some(true)) | (None, _) => (glyphs.topleft, glyphs.bottomleft),
        (Some(true) | Some(false), _) => (glyphs.topright, glyphs.bottomright),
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
        let padding = if self.frame.is_some() {
            Edges::all(1)
        } else {
            Edges::new(0, 1, 0, 0)
        };
        Layout::fill()
            .direction(Direction::Row)
            .gap(1)
            .padding(padding)
    }

    fn render(&mut self, rndr: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let panes = Self::panes(ctx, ctx.node_id());
        if let Some(frame) = self.frame {
            self.render_frame(rndr, ctx, &panes, frame)?;
        } else {
            // The last pane's divider is the trailing column, which shows
            // only a track.
            for pane in panes.iter().take(panes.len().saturating_sub(1)) {
                if let Some(divider) = Self::divider(ctx, *pane) {
                    rndr.fill("columns/divider", divider, self.glyphs.track_vertical)?;
                }
            }
        }
        let tracks = Self::tracks(ctx)?;
        self.scrollbar.render(rndr, ctx, &tracks)
    }

    fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        let Event::Mouse(mouse) = event else {
            return Ok(EventOutcome::Ignore);
        };
        let tracks = Self::tracks(ctx)?;
        self.scrollbar.handle_mouse(ctx, mouse, &tracks)
    }

    fn owns_scrollbars(&self) -> bool {
        true
    }
}
