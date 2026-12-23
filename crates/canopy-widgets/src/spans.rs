//! One line of text in several styles: spans at the left, spans at the right,
//! and an optional fill between them, such as a rule.

use std::iter;

use canopy::{
    ViewContext, Widget,
    error::Result,
    geom::{Line, Size},
    layout::{Layout, MeasureConstraints, Measurement},
    render::Render,
    text::SpanLine,
};

/// One line of spans: spans from the left edge, spans that end at the right
/// edge, and an optional glyph that fills the space between them.
///
/// `Spans` pushes the `spans` layer and paints each span in the style path it
/// names, and the fill in its own path, such as `rule`. The right spans give
/// way when the line is too narrow for them, or for both sides with a cell
/// between them, and the left spans clip at the right edge. The fill keeps one
/// cell clear on each side.
///
/// The default is a blank line.
#[derive(Default)]
pub struct Spans {
    /// The spans from the left edge.
    left: SpanLine<'static>,
    /// The spans that end at the right edge.
    right: SpanLine<'static>,
    /// The glyph and the style path that fill the space between the sides.
    fill: Option<(char, String)>,
}

impl Spans {
    /// Constructs a line of `left`.
    pub fn new(left: impl Into<SpanLine<'static>>) -> Self {
        Self {
            left: left.into(),
            right: SpanLine::new(),
            fill: None,
        }
    }

    /// Puts `right` at the right edge.
    #[must_use]
    pub fn with_right(mut self, right: impl Into<SpanLine<'static>>) -> Self {
        self.right = right.into();
        self
    }

    /// Fills the space between the sides with `glyph` in the style `style`.
    #[must_use]
    pub fn with_fill(mut self, glyph: char, style: impl Into<String>) -> Self {
        self.fill = Some((glyph, style.into()));
        self
    }

    /// Replaces the spans from the left edge.
    pub fn set_left(&mut self, left: impl Into<SpanLine<'static>>) {
        self.left = left.into();
    }

    /// Replaces the spans at the right edge.
    pub fn set_right(&mut self, right: impl Into<SpanLine<'static>>) {
        self.right = right.into();
    }
}

impl Widget for Spans {
    fn layout(&self) -> Layout {
        Layout::row().flex_horizontal(1).fixed_height(1)
    }

    fn measure(&self, c: MeasureConstraints) -> Measurement {
        let gap = u32::from(!self.left.is_empty() && !self.right.is_empty());
        let wide = self
            .left
            .width()
            .saturating_add(gap)
            .saturating_add(self.right.width());
        c.clamp(Size::new(wide, 1))
    }

    fn render(&mut self, render: &mut Render<'_>, ctx: &dyn ViewContext) -> Result<()> {
        render.push_layer("spans");
        let area = ctx.view().view_rect_local();
        if area.w == 0 || area.h == 0 {
            return Ok(());
        }
        render.fill("", area, ' ')?;
        let edge = area.right();
        // The cells from column `start` to column `end`.
        let cells = |start: u32, end: u32| Line::new(start, area.tl.y, end - start);
        let left_end = area.tl.x + render.spans(area.line(0), &self.left)?;
        let right_width = self.right.width();
        // The fill and the right side start a cell past a left side.
        let free = left_end + u32::from(!self.left.is_empty());
        let right_start = edge.saturating_sub(right_width);
        let right_fits = right_width > 0 && right_width <= area.w && right_start >= free;
        if right_fits {
            render.spans(cells(right_start, edge), &self.right)?;
        }
        if let Some((glyph, style)) = &self.fill {
            let end = if right_fits {
                right_start.saturating_sub(1)
            } else {
                edge
            };
            if end > free {
                let rule: String = iter::repeat_n(*glyph, (end - free) as usize).collect();
                render.text(style, cells(free, end), &rule)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use canopy::{
        geom::Point, layout::Constraint, style::Color, testing::harness::Harness, text::Span,
    };

    use super::*;

    /// Renders `spans` on a screen `width` cells wide and returns the harness.
    fn painted(spans: Spans, width: u32) -> Harness {
        let mut harness = Harness::builder(spans)
            .size(width, 1)
            .configure(|setup| {
                setup.widget_styles(|_palette, rules| {
                    rules
                        .fg("spans/name", Color::Blue)
                        .fg("spans/rule", Color::Red)
                        .apply();
                });
                Ok(())
            })
            .build()
            .expect("harness");
        harness.render().expect("render");
        harness
    }

    /// Returns the foreground of one cell.
    fn fg(harness: &Harness, x: u32) -> Color {
        harness.buf().get(Point { x, y: 0 }).expect("cell").style.fg
    }

    #[test]
    fn spans_take_their_styles_and_the_right_side_ends_at_the_edge() {
        let spans = Spans::new([Span::new("name", "ab"), Span::new("other", "cd")])
            .with_right([Span::new("other", "xy")]);
        let harness = painted(spans, 10);
        assert_eq!(harness.tbuf().lines()[0], "abcd    xy");
        assert_eq!(fg(&harness, 0), Color::Blue);
        assert_ne!(fg(&harness, 2), Color::Blue);
    }

    #[test]
    fn the_default_is_a_blank_line() {
        assert_eq!(painted(Spans::default(), 4).tbuf().lines()[0], "    ");
        let any = MeasureConstraints::new(Constraint::Unbounded, Constraint::Unbounded);
        assert_eq!(Spans::default().measure(any), any.clamp(Size::new(0, 1)));
    }

    #[test]
    fn a_fill_keeps_a_cell_clear_on_each_side() {
        let spans = Spans::new([Span::new("name", "ab")])
            .with_right([Span::new("name", "z")])
            .with_fill('─', "rule");
        let harness = painted(spans, 10);
        assert_eq!(harness.tbuf().lines()[0], "ab ───── z");
        assert_eq!(fg(&harness, 3), Color::Red);
        // With no spans at the right, the fill goes to the edge.
        let rule = Spans::new([Span::new("name", "ab")]).with_fill('─', "rule");
        assert_eq!(painted(rule, 6).tbuf().lines()[0], "ab ───");
    }

    #[test]
    fn a_side_whose_spans_hold_no_text_is_empty() {
        let blank = || Span::new("name", "");
        let spans = Spans::new(blank())
            .with_right(blank())
            .with_fill('─', "rule");
        assert_eq!(painted(spans, 6).tbuf().lines()[0], "──────");

        let any = MeasureConstraints::new(Constraint::Unbounded, Constraint::Unbounded);
        let one_side = Spans::new(Span::new("name", "ab")).with_right(blank());
        assert_eq!(one_side.measure(any), any.clamp(Size::new(2, 1)));
    }

    #[test]
    fn an_empty_span_leaves_the_spans_after_it() {
        let spans = Spans::new([Span::new("name", ""), Span::new("name", "abc")]);
        assert_eq!(painted(spans, 6).tbuf().lines()[0], "abc   ");
    }

    #[test]
    fn a_right_side_alone_can_take_the_whole_line() {
        let right = || Spans::default().with_right([Span::new("name", "xyz")]);
        assert_eq!(painted(right(), 3).tbuf().lines()[0], "xyz");
        assert_eq!(
            painted(right().with_fill('─', "rule"), 3).tbuf().lines()[0],
            "xyz"
        );
        assert_eq!(
            painted(right().with_fill('─', "rule"), 5).tbuf().lines()[0],
            "─ xyz"
        );
        assert_eq!(
            painted(right(), 2).tbuf().lines()[0],
            "  ",
            "it never clips"
        );
    }

    #[test]
    fn the_right_side_gives_way_when_narrow() {
        let spans =
            Spans::new([Span::new("name", "abcdef")]).with_right([Span::new("name", "xyz")]);
        assert_eq!(painted(spans, 8).tbuf().lines()[0], "abcdef  ");
        let clipped = Spans::new([Span::new("name", "abcdefgh")]);
        assert_eq!(painted(clipped, 4).tbuf().lines()[0], "abcd");
    }
}
