//! A short Markdown text at its natural height.

use std::{cell::RefCell, sync::Arc};

use canopy::{
    Register, Setup, ViewContext, Widget,
    error::Result,
    geom::Size,
    layout::{CanvasContext, MeasureConstraints, Measurement},
    render::{Glyphs, Render},
};
use canopy_widgets::mosaic::tier_for;

use crate::{
    PreparedDocument,
    presentation::{GeometryKey, PaintOverlays, PresentationSnapshot},
    source_store::{SourceSnapshot, SourceStore},
};

/// A short Markdown text at its natural height, such as a note in a dialog.
///
/// It is as wide as its parent offers, up to the width of a prose column where
/// the parent sets no bound, and as high as its last line. An empty text has no
/// rows. It takes no focus and no keys, so its links, images, and tables only
/// show. It parses and lays out in place, so a long document belongs in a
/// [`Markdown`](crate::Markdown) reader.
pub struct MarkdownText {
    /// The text, complete.
    source: SourceSnapshot,
    /// The parse and the last layout, which measuring and painting share.
    prepared: RefCell<PreparedDocument>,
}

impl MarkdownText {
    /// Show `text`.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            source: complete(&text.into()),
            prepared: RefCell::default(),
        }
    }

    /// Show `text` in place of the current text.
    pub fn set_text(&mut self, text: impl Into<String>) {
        let text = text.into();
        if *self.source.text() != *text {
            self.source = complete(&text);
        }
    }

    /// Lay the text out for `width`, with the symbols that `glyphs` allow.
    fn lay_out(&self, width: u32, glyphs: Glyphs) -> Arc<PresentationSnapshot> {
        let geometry = GeometryKey {
            width,
            mosaic: tier_for(glyphs),
            ..GeometryKey::default()
        };
        self.prepared.borrow_mut().prepare(&self.source, geometry)
    }
}

/// Return `text` as a source that takes no more.
fn complete(text: &str) -> SourceSnapshot {
    SourceStore::complete_with_limit(text, usize::MAX)
        .expect("no text is over the largest limit")
        .snapshot()
}

impl Widget for MarkdownText {
    fn measure(&self, c: MeasureConstraints) -> Measurement {
        let width = c
            .width
            .limit()
            .unwrap_or_else(|| GeometryKey::default().full_width());
        let height = self.lay_out(width, c.glyphs).content_height();
        c.clamp(Size::new(width, height))
    }

    fn canvas(&self, content: Size, ctx: &CanvasContext) -> Size {
        let height = self.lay_out(content.w, ctx.glyphs()).content_height();
        Size::new(content.w, height)
    }

    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let view = ctx.view();
        self.lay_out(view.content.w, render.glyphs()).paint(
            render,
            view.view_rect(),
            &PaintOverlays::default(),
        )?;
        Ok(())
    }
}

impl Register for MarkdownText {
    fn register(setup: &mut Setup) -> Result<()> {
        crate::register_styles(setup);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use canopy::{
        Context,
        layout::{Constraint, Layout, LayoutOverride, Sizing},
        testing::harness::Harness,
    };

    use super::*;

    /// Measure `text` for `width`, with no bound on the height.
    fn measure(text: &MarkdownText, width: Constraint, glyphs: Glyphs) -> Size {
        let constraints = MeasureConstraints {
            glyphs,
            ..MeasureConstraints::new(width, Constraint::Unbounded)
        };
        match text.measure(constraints) {
            Measurement::Fixed(size) => size,
            Measurement::Wrap => panic!("a text has a size of its own"),
        }
    }

    /// Two texts in a column.
    struct Notes([&'static str; 2]);

    impl Widget for Notes {
        fn layout(&self) -> Layout {
            Layout::fill()
        }
        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            for (name, text) in ["first", "second"].into_iter().zip(self.0) {
                let note = ctx.add_child(ctx.node_id(), MarkdownText::new(text).named(name))?;
                ctx.set_layout_override(
                    note,
                    LayoutOverride::new()
                        .flex_horizontal(1)
                        .height(Sizing::Measure),
                )?;
            }
            Ok(())
        }
    }

    fn notes(first: &'static str, second: &'static str) -> Harness {
        let mut harness = Harness::builder(Notes([first, second]))
            .register::<MarkdownText>()
            .size(40, 12)
            .build()
            .unwrap();
        harness.render().unwrap();
        harness
    }

    /// Return the row that shows `text`.
    fn row(harness: &Harness, text: &str) -> u32 {
        let at = harness
            .locate(text)
            .unwrap_or_else(|| panic!("{text:?} does not show in\n{}", harness.screen()));
        at.tl.y
    }

    #[test]
    fn a_text_is_as_high_as_its_lines_at_the_width_it_gets() {
        let text = MarkdownText::new("alpha beta gamma delta");
        for (width, height) in [(40, 1), (16, 2), (9, 4)] {
            for constraint in [Constraint::Exact(width), Constraint::AtMost(width)] {
                assert_eq!(
                    measure(&text, constraint, Glyphs::Full),
                    Size::new(width, height)
                );
            }
        }
        let text = MarkdownText::new("One.\n\n- two\n- three\n");
        assert_eq!(
            measure(&text, Constraint::Exact(40), Glyphs::Full).h,
            5,
            "spacing goes between the blocks, and not after the last"
        );
        let words = "word ".repeat(40);
        let text = MarkdownText::new(words.as_str());
        let free = measure(&text, Constraint::Unbounded, Glyphs::Full);
        assert_eq!(free, Size::new(91, 3), "88 columns of prose in their frame");
        for width in 0..6 {
            measure(&text, Constraint::Exact(width), Glyphs::Full);
        }
    }

    #[test]
    fn an_empty_text_has_no_rows() {
        for text in ["", "\n", "  \n\n"] {
            let text = MarkdownText::new(text);
            assert_eq!(measure(&text, Constraint::Exact(40), Glyphs::Full).h, 0);
        }
        let harness = notes("", "after");
        assert_eq!(row(&harness, "after"), 0);
    }

    #[test]
    fn a_new_text_takes_its_own_height() {
        let mut harness = notes("before", "after");
        assert_eq!(row(&harness, "after"), 1);
        let first = harness.find_nodes("**/first").unwrap()[0];
        harness.with_widget(first, |note: &mut MarkdownText| {
            note.set_text("**one**\n\ntwo\n\nthree");
        });
        harness.render().unwrap();
        assert_eq!(row(&harness, "one"), 0);
        assert_eq!(row(&harness, "after"), 5);
        assert!(!harness.tbuf().contains_text("before"));
    }

    #[test]
    fn a_heading_measures_with_the_symbols_it_paints_with() {
        let text = MarkdownText::new("# Title");
        let heights =
            [Glyphs::Blocks, Glyphs::Full].map(|g| measure(&text, Constraint::Exact(60), g).h);
        assert!(
            heights[0] > heights[1],
            "big text is higher in half blocks: {heights:?}"
        );
        let mut harness = notes("# Title", "after");
        assert_eq!(row(&harness, "after"), heights[1]);
        harness.canopy.set_glyphs(Glyphs::Blocks);
        harness.render().unwrap();
        assert_eq!(row(&harness, "after"), heights[0]);
    }
}
