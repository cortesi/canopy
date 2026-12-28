//! Utilities for working with TermBufs in tests.
use crate::{
    core::termbuf::TermBuf,
    geom::{Point, Rect},
    style::{Paint, PartialStyle, ResolvedStyle},
};

/// A helper macro to create buffers for the termbuf match assertions.
#[macro_export]
macro_rules! buf {
    ($($line:literal)*) => {
        &[$($line),*]
    };
}

/// Marker character that stands for a NULL cell in an expected pattern.
const NULL_MARKER: char = 'X';

/// A buffer matcher for tests. A NULL cell renders as `X` in the compared text,
/// which lets a test pin a partial render.
pub struct BufTest<'a> {
    /// Reference to the buffer under test.
    buf: &'a TermBuf,
}

impl<'a> BufTest<'a> {
    /// Create a new BufTest with a reference to a TermBuf.
    pub fn new(buf: &'a TermBuf) -> Self {
        Self { buf }
    }

    /// Return the grapheme of each cell of row `y`, with the NULL marker for a
    /// NULL cell and for the second cell of a wide character.
    fn row_cells(&self, y: u32) -> impl Iterator<Item = String> {
        (0..self.buf.size().w)
            .filter_map(move |x| self.buf.get(Point { x, y }))
            .map(|cell| match cell.display_char() {
                '\0' => NULL_MARKER.to_string(),
                _ => cell.rendered_text(),
            })
    }

    /// Return the rows that a match compares.
    fn rows(&self) -> Vec<String> {
        (0..self.buf.size().h)
            .map(|y| self.row_cells(y).collect())
            .collect()
    }

    /// Returns true if the buffer content matches the expected lines.
    fn matches(&self, expected: &[&str]) -> bool {
        let rows = self.rows();
        rows.len() == expected.len()
            && rows
                .iter()
                .zip(expected)
                .all(|(row, line)| row.trim_end() == line.trim_end())
    }

    /// Assert that the buffer matches the expected lines with pretty printed
    /// output on failure.
    pub fn assert_matches(&self, expected: &[&str]) {
        self.assert_matches_with_context(expected, None);
    }

    /// Assert that the buffer matches the expected lines with pretty printed
    /// output on failure, with optional context information.
    pub fn assert_matches_with_context(&self, expected: &[&str], context: Option<&str>) {
        if !self.matches(expected) {
            let width = expected.first().map(|l| l.len()).unwrap_or(10).max(10);

            if let Some(ctx) = context {
                println!("\n{ctx}");
            }

            println!("\nExpected:");
            println!("┌{}┐", "─".repeat(width));
            for line in expected {
                println!("│{line:width$}│");
            }
            println!("└{}┘", "─".repeat(width));

            println!("\nActual:");
            println!("┌{}┐", "─".repeat(width));
            for line in self.rows() {
                println!("│{line:width$}│");
            }
            println!("└{}┘", "─".repeat(width));

            panic!("Buffer contents did not match expected pattern");
        }
    }

    /// Return the cells of the first `text` on the screen, by rows from the
    /// top left: one row high, and as wide as the text draws.
    ///
    /// `None` when no one row holds the text, or it is empty. A match is whole
    /// graphemes, so a base without its combining mark does not match.
    pub fn locate(&self, text: &str) -> Option<Rect> {
        self.buf.find_text(text, self.buf.rect())
    }

    /// Return the style of the first cell of the first `text`, or `None` when
    /// [`Self::locate`] does not find it.
    pub fn style_of(&self, text: &str) -> Option<ResolvedStyle> {
        let at = self.locate(text)?.tl;
        self.buf.get(at).map(|cell| cell.style)
    }

    /// Return whether one row of the screen holds `text`, as
    /// [`Self::locate`] finds it.
    pub fn contains_text(&self, text: &str) -> bool {
        self.locate(text).is_some()
    }

    /// Return whether the screen holds `txt`, as [`Self::locate`] finds it,
    /// with the given style in every cell. An animated or gradient paint
    /// matches no cell.
    pub fn contains_text_style(&self, txt: &str, style: &PartialStyle) -> bool {
        self.buf
            .text_matches(txt, self.buf.rect())
            .any(|cells| self.has_style(cells, style))
    }

    /// Return whether every cell of `cells` has the parts of a style that
    /// `style` sets.
    fn has_style(&self, cells: Rect, style: &PartialStyle) -> bool {
        let paints = |paint: &Option<Paint>, color| {
            paint
                .as_ref()
                .is_none_or(|paint| *paint == Paint::Solid(color))
        };
        (cells.tl.x..cells.right())
            .filter_map(|x| self.buf.get(Point { x, y: cells.tl.y }))
            .all(|cell| {
                paints(&style.fg, cell.style.fg)
                    && paints(&style.bg, cell.style.bg)
                    && style.attrs.is_none_or(|attrs| attrs == cell.style.attrs)
            })
    }

    /// Return the contents of the buffer as lines of text, one character for
    /// each cell, with `X` for a NULL cell and for the second cell of a wide
    /// character.
    pub fn lines(&self) -> Vec<String> {
        (0..self.buf.size().h)
            .map(|y| {
                self.row_cells(y)
                    .filter_map(|cell| cell.chars().next())
                    .collect()
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        geom::{Line, Size},
        style::{Attr, AttrSet, Color},
    };

    #[test]
    fn buf_macro_accepts_any_line_count() {
        assert_eq!(crate::buf!("ab" "cd"), &["ab", "cd"]);
        assert_eq!(crate::buf!("test" "more" "text"), &["test", "more", "text"]);
        assert_eq!(crate::buf!("single line"), &["single line"]);
    }

    fn test_style() -> ResolvedStyle {
        ResolvedStyle::new(Color::White, Color::Black, AttrSet::default())
    }

    #[test]
    fn test_bufmatch_default() {
        let mut buf = TermBuf::new(Size::new(5, 3), '\0', test_style())
            .expect("test render target should allocate");
        buf.text(&test_style(), Line::new(0, 0, 5), "hello")
            .expect("test buffer mutation should succeed");

        let matcher = BufTest::new(&buf);
        assert!(matcher.matches(&["hello", "XXXXX", "XXXXX"]));
        assert!(!matcher.matches(&["world", "XXXXX", "XXXXX"]));
    }

    #[test]
    fn a_match_compares_whole_graphemes() {
        let mut buf = TermBuf::new(Size::new(4, 1), ' ', test_style()).unwrap();
        buf.text(&test_style(), Line::new(0, 0, 4), "e\u{301}界")
            .unwrap();
        let bt = BufTest::new(&buf);
        assert!(bt.matches(&["e\u{301}界X"]));
        assert!(!bt.matches(&["e界X"]), "the base alone is another text");
        assert_eq!(bt.lines(), ["e界X "]);
    }

    #[test]
    fn test_buftest_instance_methods() {
        let mut buf = TermBuf::new(Size::new(10, 2), ' ', test_style())
            .expect("test render target should allocate");

        let mut red_style = test_style();
        red_style.fg = Color::Red;

        buf.text(&test_style(), Line::new(0, 0, 5), "hello")
            .expect("test buffer mutation should succeed");
        buf.text(&red_style, Line::new(5, 0, 5), "world")
            .expect("test buffer mutation should succeed");

        let bt = BufTest::new(&buf);

        // Test contains_text
        assert!(bt.contains_text("hello"));
        assert!(bt.contains_text("world"));
        assert!(!bt.contains_text("goodbye"));

        // Test contains_text_style
        assert!(bt.contains_text_style("world", &PartialStyle::new().fg(Color::Red)));
        assert!(bt.contains_text_style("hello", &PartialStyle::new().fg(Color::White)));

        // Test lines
        let lines = bt.lines();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("helloworld"));
    }

    #[test]
    fn contains_text_reads_wide_characters_and_refuses_an_empty_text() {
        let mut buf = TermBuf::new(Size::new(6, 1), ' ', test_style()).unwrap();
        buf.text(&test_style(), Line::new(0, 0, 6), "a界b").unwrap();
        let bt = BufTest::new(&buf);
        assert!(bt.contains_text("a界b"));
        assert!(!bt.contains_text(""));
        assert_eq!(bt.lines(), ["a界Xb  "]);
    }

    #[test]
    fn style_of_reads_the_first_cell_of_the_first_match() {
        let red = ResolvedStyle::new(Color::Red, Color::Black, AttrSet::default());
        let blue = ResolvedStyle::new(Color::Blue, Color::Black, AttrSet::default());
        let mut buf = TermBuf::new(Size::new(6, 2), ' ', test_style()).unwrap();
        buf.text(&red, Line::new(2, 0, 2), "ab").unwrap();
        buf.text(&blue, Line::new(0, 1, 2), "ab").unwrap();
        let bt = BufTest::new(&buf);
        assert_eq!(bt.locate("ab"), Some(Rect::new(2, 0, 2, 1)));
        assert_eq!(bt.style_of("ab"), Some(red));
        assert_eq!(bt.style_of("ba"), None);
    }

    #[test]
    fn contains_text_style_matches_attributes_and_combinations() {
        let mut buf = TermBuf::new(Size::new(10, 2), ' ', test_style())
            .expect("test render target should allocate");

        let mut bold_red = test_style();
        bold_red.fg = Color::Red;
        bold_red.attrs = AttrSet::new(Attr::Bold);
        let mut italic_blue = test_style();
        italic_blue.fg = Color::Blue;
        italic_blue.attrs = AttrSet::new(Attr::Italic);

        buf.text(&bold_red, Line::new(0, 0, 4), "bold")
            .expect("test buffer mutation should succeed");
        buf.text(&italic_blue, Line::new(0, 1, 6), "italic")
            .expect("test buffer mutation should succeed");

        let bt = BufTest::new(&buf);
        assert!(
            bt.contains_text_style("bold", &PartialStyle::new().attrs(AttrSet::new(Attr::Bold)))
        );
        assert!(bt.contains_text_style(
            "italic",
            &PartialStyle::new().attrs(AttrSet::new(Attr::Italic))
        ));
        assert!(
            bt.contains_text_style("bold", &PartialStyle::new().fg(Color::Red).attr(Attr::Bold))
        );
        assert!(!bt.contains_text_style(
            "bold",
            &PartialStyle::new().fg(Color::Red).attr(Attr::Italic)
        ));
    }

    #[test]
    fn contains_text_style_matches_whole_graphemes_of_any_width() {
        let red = ResolvedStyle::new(Color::Red, Color::Black, AttrSet::default());
        let mut buf = TermBuf::new(Size::new(8, 1), ' ', test_style()).unwrap();
        buf.text(&red, Line::new(1, 0, 5), "a界e\u{301}b").unwrap();
        let bt = BufTest::new(&buf);
        let (red, white) = (
            PartialStyle::new().fg(Color::Red),
            PartialStyle::new().fg(Color::White),
        );
        assert!(bt.contains_text_style("a界e\u{301}b", &red));
        assert!(!bt.contains_text_style("界", &white));
        assert!(
            !bt.contains_text_style("e", &red),
            "the base alone is part of a grapheme"
        );
    }

    #[test]
    fn contains_text_style_requires_every_character_and_component() {
        let base = test_style();
        let red = ResolvedStyle::new(Color::Red, Color::Blue, AttrSet::new(Attr::Bold));
        let requested = PartialStyle::new()
            .fg(Color::Red)
            .bg(Color::Blue)
            .attr(Attr::Bold);
        for red_column in 0..3 {
            let mut buf = TermBuf::new((3, 1), 'x', base).unwrap();
            buf.put(
                Point {
                    x: red_column,
                    y: 0,
                },
                'x',
                red,
            )
            .unwrap();
            assert!(!BufTest::new(&buf).contains_text_style("xxx", &requested));
        }
        let mut buf = TermBuf::new((3, 1), 'x', red).unwrap();
        assert!(BufTest::new(&buf).contains_text_style("xxx", &requested));
        assert!(!BufTest::new(&buf).contains_text_style("", &requested));
        for changed in [
            ResolvedStyle::new(Color::White, red.bg, red.attrs),
            ResolvedStyle::new(red.fg, Color::Black, red.attrs),
            ResolvedStyle::new(red.fg, red.bg, AttrSet::default()),
        ] {
            buf.put(Point { x: 1, y: 0 }, 'x', changed).unwrap();
            assert!(!BufTest::new(&buf).contains_text_style("xxx", &requested));
        }
    }
}
