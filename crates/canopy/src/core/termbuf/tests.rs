//! Tests for the terminal buffer.

use proptest::{prelude::*, test_runner::TestCaseResult};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::*;
use crate::{
    backend::crossterm::CrosstermRender,
    buf,
    core::{cursor::CursorShape, testing::model::trace_result, text::grapheme_width},
    geom::Line,
    style::{AttrSet, Color, PartialStyle},
    testing::buf::BufTest,
};

fn def_style() -> ResolvedStyle {
    ResolvedStyle {
        fg: Color::White,
        bg: Color::Black,
        attrs: AttrSet::default(),
    }
}

fn buf_from_rows(rows: &[&str]) -> TermBuf {
    let height = rows.len() as u32;
    let width = rows.first().map(|row| row.len()).unwrap_or(0) as u32;
    let style = def_style();
    let mut tb = TermBuf::new(Size::new(width, height), ' ', style)
        .expect("test render target should allocate");
    for (y, row) in rows.iter().enumerate() {
        tb.text(&style, Line::new(0, y as u32, width), row)
            .expect("test buffer mutation should succeed");
    }
    tb
}

#[test]
fn basic_fill() {
    let mut tb = TermBuf::new(Size::new(4, 2), ' ', def_style())
        .expect("test render target should allocate");
    tb.fill(&def_style(), Rect::new(1, 0, 2, 2), 'x')
        .expect("test buffer mutation should succeed");

    BufTest::new(&tb).assert_matches(buf![
        " xx "
        " xx "
    ]);
}

#[test]
fn fill_clears_wide_glyphs_at_both_edges() -> Result<()> {
    let mut buffer = TermBuf::new(Size::new(6, 1), '.', def_style())?;
    buffer.text(&def_style(), Line::new(0, 0, 6), "界ab界")?;
    let mut style = def_style();
    style.bg = Color::Red;
    // The fill starts on a continuation and ends on a wide base.
    buffer.fill(&style, Rect::new(1, 0, 4, 1), 'x')?;
    buffer.validate_canonical()?;
    assert!(buffer.get(Point { x: 0, y: 0 }).unwrap().is_empty());
    assert!(buffer.get(Point { x: 5, y: 0 }).unwrap().is_empty());
    for x in 1..5 {
        let cell = buffer.get(Point { x, y: 0 }).unwrap();
        assert_eq!(cell.ch, 'x');
        assert_eq!(cell.style, style);
    }
    Ok(())
}

#[test]
fn allocation_limits_are_checked_before_reservation() {
    let style = def_style();
    assert!(matches!(
        TermBuf::new_with_limits(Size::new(5, 1), ' ', style, RenderLimits::new(4, 4, 16),),
        Err(Error::RenderWidthLimit { .. })
    ));
    assert!(matches!(
        TermBuf::new_with_limits(Size::new(2, 5), ' ', style, RenderLimits::new(5, 4, 20),),
        Err(Error::RenderHeightLimit { .. })
    ));
    assert!(matches!(
        TermBuf::new_with_limits(Size::new(4, 4), ' ', style, RenderLimits::new(4, 4, 15),),
        Err(Error::RenderCellLimit { .. })
    ));
    assert!(matches!(
        TermBuf::new_with_limits(
            Size::new(u32::MAX, u32::MAX),
            ' ',
            style,
            RenderLimits::new(u32::MAX, u32::MAX, usize::MAX),
        ),
        Err(Error::RenderAllocation { .. } | Error::RenderCellCountOverflow { .. })
    ));
}

#[test]
fn single_cell_apis_reject_non_cell_characters() {
    let style = def_style();
    assert!(matches!(
        TermBuf::new(Size::new(1, 1), '界', style),
        Err(Error::InvalidCellCharacter { width: 2, .. })
    ));
    let mut buf = TermBuf::new(Size::new(3, 3), '\0', def_style())
        .expect("test render target should allocate");
    assert!(matches!(
        buf.fill(&style, Rect::new(0, 0, 1, 1), '界'),
        Err(Error::InvalidCellCharacter { width: 2, .. })
    ));
    assert!(matches!(
        buf.fill(&style, Rect::new(0, 0, 1, 1), '\u{0301}'),
        Err(Error::InvalidCellCharacter { width: 0, .. })
    ));
}

#[test]
fn grapheme_replacement_clears_every_touched_grapheme() -> Result<()> {
    let style = def_style();
    let mut buf = TermBuf::new(Size::new(4, 1), '.', style)?;
    assert_eq!(buf.put_grapheme(Point { x: 1, y: 0 }, "界", style)?, 2);
    buf.put(Point { x: 2, y: 0 }, 'x', style)?;
    assert!(buf.get(Point { x: 1, y: 0 }).is_some_and(Cell::is_empty));
    assert_eq!(buf.get(Point { x: 2, y: 0 }).map(|cell| cell.ch), Some('x'));

    buf.put(Point { x: 1, y: 0 }, 'a', style)?;
    buf.put(Point { x: 2, y: 0 }, 'b', style)?;
    buf.put_grapheme(Point { x: 1, y: 0 }, "界", style)?;
    assert_eq!(
        buf.get(Point { x: 1, y: 0 }).map(|cell| cell.ch),
        Some('界')
    );
    assert!(
        buf.get(Point { x: 2, y: 0 })
            .is_some_and(|cell| cell.continuation)
    );
    buf.validate_canonical()
}

#[test]
fn zero_width_and_right_clipped_graphemes_are_no_ops() -> Result<()> {
    let style = def_style();
    let mut buf = TermBuf::new(Size::new(2, 1), '.', style)?;
    assert_eq!(
        buf.put_grapheme(Point { x: 0, y: 0 }, "\u{0301}", style)?,
        0
    );
    assert_eq!(buf.screen_text(), "..");
    assert_eq!(buf.put_grapheme(Point { x: 1, y: 0 }, "界", style)?, 0);
    assert_eq!(buf.screen_text(), "..");
    buf.validate_canonical()
}

#[test]
fn cursor_overlay_styles_complete_graphemes() -> Result<()> {
    let style = def_style();
    let mut buf = TermBuf::new(Size::new(2, 1), '\0', def_style())?;
    buf.put_grapheme(Point::ZERO, "界", style)?;
    let paint = buf
        .paint_cursor(Point { x: 1, y: 0 }, CursorShape::Block, Color::Red)
        .expect("cursor paints the wide grapheme");

    let base = buf.get(Point::ZERO).expect("missing wide base");
    let continuation = buf.get(Point { x: 1, y: 0 }).expect("missing continuation");
    assert_eq!(base.ch, '界');
    assert!(continuation.continuation);
    assert_eq!(base.style, continuation.style);
    assert_eq!(base.style, paint.on);
    assert_eq!(paint.off, style);
    // Black text contrasts more with red than white does.
    assert_eq!(base.style.fg, Color::Black);
    assert_eq!(base.style.bg, Color::Red);
    buf.validate_canonical()
}

#[test]
fn rendering_rejects_noncanonical_buffers() -> Result<()> {
    let mut buf = TermBuf::new(Size::new(1, 1), '\0', def_style())?;
    buf.cells[0].set_continuation(def_style());
    let mut backend = RecBackend::new();
    assert!(matches!(buf.emit(&mut backend), Err(Error::Internal(_))));

    let mut ragged = TermBuf::new(Size::new(2, 1), '\0', def_style())?;
    ragged.cells.pop();
    assert!(matches!(ragged.emit(&mut backend), Err(Error::Internal(_))));
    Ok(())
}

#[test]
fn canonical_buffer_renders_through_crossterm_backend() -> Result<()> {
    let style = def_style();
    let mut buf = TermBuf::new(Size::new(4, 1), ' ', style)?;
    buf.text(&style, Line::new(0, 0, 4), "a界")?;
    buf.paint_cursor(Point { x: 2, y: 0 }, CursorShape::Underline, Color::Red);
    buf.emit(&mut CrosstermRender::default())
}

#[test]
fn text_write() {
    let mut tb = TermBuf::new(Size::new(5, 1), ' ', def_style())
        .expect("test render target should allocate");
    tb.text(&def_style(), Line::new(0, 0, 5), "hi")
        .expect("test buffer mutation should succeed");

    BufTest::new(&tb).assert_matches(buf!["hi   "]);
}

#[test]
fn text_paints_line_breaks_blank() {
    let mut tb = TermBuf::new(Size::new(9, 1), 'x', def_style())
        .expect("test render target should allocate");
    tb.text(&def_style(), Line::new(0, 0, 9), "a\nb\r\nc\rd\x1b")
        .expect("test buffer mutation should succeed");

    BufTest::new(&tb).assert_matches(buf!["a b c d  "]);
    for x in 0..tb.size().w {
        let cell = tb.get(Point { x, y: 0 }).expect("missing cell");
        assert!(
            !cell.ch.is_control() && !cell.suffix.chars().any(char::is_control),
            "cell {x} holds a control character: {cell:?}"
        );
    }
}

#[test]
fn text_handles_combining_and_wide_graphemes() {
    let style = def_style();
    let mut tb =
        TermBuf::new(Size::new(12, 1), ' ', style).expect("test render target should allocate");
    tb.text(&style, Line::new(0, 0, 12), "A\u{0301}界👩‍💻B")
        .expect("test buffer mutation should succeed");

    let first = tb.get(Point { x: 0, y: 0 }).expect("missing cell");
    assert!(
        first.suffix.contains('\u{0301}'),
        "expected combining mark stored with base glyph"
    );

    for x in 0..tb.size().w {
        let cell = tb.get(Point { x, y: 0 }).expect("missing cell");
        if cell.continuation || cell.is_empty() {
            continue;
        }
        let mut glyph = String::new();
        glyph.push(cell.ch);
        glyph.push_str(&cell.suffix);
        let width = grapheme_width(&glyph);
        if width == 2 {
            let next = tb
                .get(Point { x: x + 1, y: 0 })
                .expect("missing continuation cell");
            assert!(
                next.continuation,
                "expected continuation after wide glyph at column {x}"
            );
        }
    }
}

struct RecBackend {
    ops: Vec<String>,
}

impl RecBackend {
    fn new() -> Self {
        Self { ops: Vec::new() }
    }
}

impl RenderBackend for RecBackend {
    fn style(&mut self, s: &ResolvedStyle) -> Result<()> {
        self.ops.push(format!("style {s:?}"));
        Ok(())
    }

    fn text(&mut self, loc: Point, txt: &str) -> Result<()> {
        self.ops.push(format!("text {} {} {}", loc.x, loc.y, txt));
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct RegionShiftBackend {
    shift: Option<(u32, u32, i32)>,
    text_ops: usize,
    style_ops: usize,
    flush_ops: usize,
}

impl RenderBackend for RegionShiftBackend {
    fn style(&mut self, _style: &ResolvedStyle) -> Result<()> {
        self.style_ops += 1;
        Ok(())
    }

    fn text(&mut self, _loc: Point, _txt: &str) -> Result<()> {
        self.text_ops += 1;
        Ok(())
    }

    fn supports_line_shift(&self) -> bool {
        true
    }

    fn shift_lines(&mut self, top: u32, bottom: u32, count: i32) -> Result<()> {
        self.shift = Some((top, bottom, count));
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        self.flush_ops += 1;
        Ok(())
    }
}

struct ReplayBackend {
    rows: Vec<Vec<char>>,
}

impl ReplayBackend {
    fn blank(size: Size) -> Self {
        Self {
            rows: vec![vec![' '; size.w as usize]; size.h as usize],
        }
    }

    fn screen_text(&self) -> String {
        self.rows
            .iter()
            .map(|row| row.iter().collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl RenderBackend for ReplayBackend {
    fn style(&mut self, _style: &ResolvedStyle) -> Result<()> {
        Ok(())
    }

    fn text(&mut self, loc: Point, txt: &str) -> Result<()> {
        let y = loc.y as usize;
        if y >= self.rows.len() {
            return Ok(());
        }
        let mut x = loc.x as usize;
        for grapheme in txt.graphemes(true) {
            if x < self.rows[y].len() {
                let ch = grapheme.chars().next().unwrap_or(' ');
                self.rows[y][x] = ch;
            }
            x = x.saturating_add(1);
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
struct ModelCell {
    grapheme: Option<String>,
    style: ResolvedStyle,
    continuation: bool,
}

impl ModelCell {
    fn space(style: ResolvedStyle) -> Self {
        Self {
            grapheme: Some(" ".into()),
            style,
            continuation: false,
        }
    }

    fn empty(style: ResolvedStyle) -> Self {
        Self {
            grapheme: None,
            style,
            continuation: false,
        }
    }

    fn displayed(&self) -> &str {
        if self.continuation {
            ""
        } else {
            self.grapheme.as_deref().unwrap_or(" ")
        }
    }
}

#[derive(Clone, Debug)]
struct ModelBuffer {
    size: Size,
    cells: Vec<ModelCell>,
}

impl ModelBuffer {
    fn new(size: Size, style: ResolvedStyle) -> Self {
        let count = usize::try_from(size.w)
            .ok()
            .and_then(|width| {
                usize::try_from(size.h)
                    .ok()
                    .and_then(|height| width.checked_mul(height))
            })
            .expect("generated model dimensions should fit");
        Self {
            size,
            cells: vec![ModelCell::space(style); count],
        }
    }

    fn width(grapheme: &str) -> usize {
        UnicodeWidthStr::width(grapheme).min(2)
    }

    fn index(&self, point: Point) -> Option<usize> {
        if point.x >= self.size.w || point.y >= self.size.h {
            return None;
        }
        let width = usize::try_from(self.size.w).ok()?;
        usize::try_from(point.y)
            .ok()?
            .checked_mul(width)?
            .checked_add(usize::try_from(point.x).ok()?)
    }

    fn grapheme_range(&self, index: usize) -> (usize, usize) {
        let width = usize::try_from(self.size.w).expect("generated width should fit");
        let row_start = index / width * width;
        let row_end = row_start.saturating_add(width).min(self.cells.len());
        let mut start = index;
        while start > row_start && self.cells[start].continuation {
            start -= 1;
        }
        let mut end = start.saturating_add(1);
        while end < row_end && self.cells[end].continuation {
            end += 1;
        }
        (start, end)
    }

    fn clear_at(&mut self, index: usize, style: ResolvedStyle) {
        let (start, end) = self.grapheme_range(index);
        self.cells[start..end].fill(ModelCell::empty(style));
    }

    fn put_grapheme(&mut self, point: Point, grapheme: &str, style: ResolvedStyle) {
        let width = Self::width(grapheme);
        if width == 0 {
            return;
        }
        let Some(index) = self.index(point) else {
            return;
        };
        let available = usize::try_from(self.size.w.saturating_sub(point.x)).unwrap_or(0);
        if width > available {
            return;
        }
        for offset in 0..width {
            self.clear_at(index + offset, style);
        }
        self.cells[index] = ModelCell {
            grapheme: Some(grapheme.into()),
            style,
            continuation: false,
        };
        for offset in 1..width {
            self.cells[index + offset] = ModelCell {
                grapheme: None,
                style,
                continuation: true,
            };
        }
    }

    fn fill(&mut self, rect: Rect, ch: char, style: ResolvedStyle) {
        let Some(rect) = self.size.rect().intersect(rect) else {
            return;
        };
        for y in rect.tl.y..rect.bottom() {
            for x in rect.tl.x..rect.right() {
                self.put_grapheme(Point { x, y }, &ch.to_string(), style);
            }
        }
    }

    fn text(&mut self, line: Line, text: &str, style: ResolvedStyle) {
        let Some(line) = self.size.rect().intersect(line.rect()) else {
            return;
        };
        let mut x = line.tl.x;
        let mut used = 0usize;
        let available = usize::try_from(line.w).unwrap_or(usize::MAX);
        for grapheme in text.graphemes(true) {
            let width = Self::width(grapheme);
            if width == 0 {
                continue;
            }
            if used.saturating_add(width) > available {
                break;
            }
            self.put_grapheme(Point { x, y: line.tl.y }, grapheme, style);
            x = x.saturating_add(u32::try_from(width).unwrap_or(u32::MAX));
            used = used.saturating_add(width);
        }
        for offset in used..usize::try_from(line.w).unwrap_or(usize::MAX) {
            self.put_grapheme(
                Point {
                    x: line
                        .tl
                        .x
                        .saturating_add(u32::try_from(offset).unwrap_or(u32::MAX)),
                    y: line.tl.y,
                },
                " ",
                style,
            );
        }
    }

    fn paint_cursor(&mut self, point: Point, shape: CursorShape, color: Color) {
        let Some(index) = self.index(point) else {
            return;
        };
        if self.cells[index].grapheme.is_none() && !self.cells[index].continuation {
            self.cells[index].grapheme = Some(" ".into());
        }
        let (start, end) = self.grapheme_range(index);
        let on = motion::cursor_style(self.cells[start].style, shape, color);
        for cell in &mut self.cells[start..end] {
            cell.style = on;
        }
    }

    /// Shift one row's cells horizontally, blank-filling the vacated columns.
    fn shift_chars(&mut self, location: Point, count: i32, style: ResolvedStyle) {
        let (Ok(width), Ok(row)) = (usize::try_from(self.size.w), usize::try_from(location.y))
        else {
            return;
        };
        if location.y >= self.size.h || width == 0 {
            return;
        }
        let start = usize::try_from(location.x).unwrap_or(width).min(width);
        let row_start = row * width;
        let gap = count.unsigned_abs() as usize;
        let blank = ModelCell::space(style);
        let mut row_cells = self.cells[row_start..row_start + width].to_vec();
        if count > 0 {
            for x in (start..width).rev() {
                row_cells[x] = x
                    .checked_sub(gap)
                    .filter(|source| *source >= start)
                    .map_or_else(|| blank.clone(), |source| row_cells[source].clone());
            }
        } else if count < 0 {
            for x in start..width {
                row_cells[x] = row_cells
                    .get(x.saturating_add(gap))
                    .cloned()
                    .unwrap_or_else(|| blank.clone());
            }
        }
        self.cells[row_start..row_start + width].clone_from_slice(&row_cells);
    }

    /// Shift rows within `top..=bottom`, blank-filling the vacated rows.
    fn shift_lines(&mut self, top: u32, bottom: u32, count: i32, style: ResolvedStyle) {
        let Ok(width) = usize::try_from(self.size.w) else {
            return;
        };
        let top = usize::try_from(top).unwrap_or(0);
        let bottom = usize::try_from(bottom.min(self.size.h.saturating_sub(1))).unwrap_or(0);
        if top > bottom || count == 0 || width == 0 {
            return;
        }
        let gap = count.unsigned_abs() as usize;
        let blank_row = vec![ModelCell::space(style); width];
        let original = self.cells.clone();
        let row = |index: usize| &original[index * width..(index + 1) * width];
        if count > 0 {
            for y in (top..=bottom).rev() {
                let source = y
                    .checked_sub(gap)
                    .filter(|source| *source >= top)
                    .map(row)
                    .unwrap_or(&blank_row);
                self.cells[y * width..(y + 1) * width].clone_from_slice(source);
            }
        } else {
            for y in top..=bottom {
                let source = y
                    .checked_add(gap)
                    .filter(|source| *source <= bottom)
                    .map(row)
                    .unwrap_or(&blank_row);
                self.cells[y * width..(y + 1) * width].clone_from_slice(source);
            }
        }
    }

    fn assert_matches(&self, actual: &TermBuf) -> TestCaseResult {
        prop_assert_eq!(actual.size(), self.size);
        prop_assert_eq!(actual.cells.len(), self.cells.len());
        for (actual, expected) in actual.cells.iter().zip(&self.cells) {
            prop_assert_eq!(actual.rendered_text(), expected.displayed());
            prop_assert_eq!(actual.style, expected.style);
            prop_assert_eq!(actual.continuation, expected.continuation);
        }
        Ok(())
    }
}

struct ModelBackend {
    model: ModelBuffer,
    style: ResolvedStyle,
}

impl RenderBackend for ModelBackend {
    fn style(&mut self, style: &ResolvedStyle) -> Result<()> {
        self.style = *style;
        Ok(())
    }

    fn text(&mut self, location: Point, text: &str) -> Result<()> {
        let mut x = location.x;
        for grapheme in text.graphemes(true) {
            let width = ModelBuffer::width(grapheme);
            self.model
                .put_grapheme(Point { x, y: location.y }, grapheme, self.style);
            x = x.saturating_add(u32::try_from(width).unwrap_or(u32::MAX));
        }
        Ok(())
    }

    fn supports_char_shift(&self) -> bool {
        true
    }

    fn shift_chars(&mut self, location: Point, count: i32) -> Result<()> {
        self.model.shift_chars(location, count, self.style);
        Ok(())
    }

    fn supports_line_shift(&self) -> bool {
        true
    }

    fn shift_lines(&mut self, top: u32, bottom: u32, count: i32) -> Result<()> {
        self.model.shift_lines(top, bottom, count, self.style);
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }

    fn reset(&mut self) -> Result<()> {
        self.model = ModelBuffer::new(self.model.size, self.style);
        Ok(())
    }
}

#[derive(Clone, Debug)]
enum BufferOperation {
    Grapheme {
        x: u32,
        y: u32,
        grapheme: &'static str,
        alternate_style: bool,
    },
    Fill {
        rect: Rect,
        ch: char,
        alternate_style: bool,
    },
    Text {
        line: Line,
        text: &'static str,
        alternate_style: bool,
    },
    Cursor {
        x: u32,
        y: u32,
        shape: CursorShape,
    },
    Resize {
        width: u32,
        height: u32,
    },
}

fn buffer_operation_strategy() -> impl Strategy<Value = BufferOperation> {
    prop_oneof![
        (
            0u32..8,
            0u32..5,
            prop::sample::select(vec!["a", "界", "👩‍💻", "A\u{0301}", "\u{0301}", " "]),
            any::<bool>(),
        )
            .prop_map(|(x, y, grapheme, alternate_style)| {
                BufferOperation::Grapheme {
                    x,
                    y,
                    grapheme,
                    alternate_style,
                }
            }),
        (
            0u32..8,
            0u32..5,
            0u32..8,
            0u32..5,
            prop::sample::select(vec![' ', '.', 'x']),
            any::<bool>(),
        )
            .prop_map(|(x, y, width, height, ch, alternate_style)| {
                BufferOperation::Fill {
                    rect: Rect::new(x, y, width, height),
                    ch,
                    alternate_style,
                }
            }),
        (
            0u32..8,
            0u32..5,
            0u32..8,
            prop::sample::select(vec!["", "a界", "👩‍💻b", "A\u{0301}", "界界", "\u{0301}a"]),
            any::<bool>(),
        )
            .prop_map(|(x, y, width, text, alternate_style)| {
                BufferOperation::Text {
                    line: Line::new(x, y, width),
                    text,
                    alternate_style,
                }
            }),
        (
            0u32..8,
            0u32..5,
            prop::sample::select(vec![CursorShape::Block, CursorShape::Underline]),
        )
            .prop_map(|(x, y, shape)| BufferOperation::Cursor { x, y, shape }),
        (0u32..7, 0u32..5).prop_map(|(width, height)| BufferOperation::Resize { width, height }),
    ]
}

fn apply_buffer_operation(
    actual: &mut TermBuf,
    model: &mut ModelBuffer,
    operation: &BufferOperation,
    styles: [ResolvedStyle; 2],
) -> Result<()> {
    let style_for = |alternate| styles[usize::from(alternate)];
    match operation {
        BufferOperation::Grapheme {
            x,
            y,
            grapheme,
            alternate_style,
        } => {
            let style = style_for(*alternate_style);
            actual.put_grapheme(Point { x: *x, y: *y }, grapheme, style)?;
            model.put_grapheme(Point { x: *x, y: *y }, grapheme, style);
        }
        BufferOperation::Fill {
            rect,
            ch,
            alternate_style,
        } => {
            let style = style_for(*alternate_style);
            actual.fill(&style, *rect, *ch)?;
            model.fill(*rect, *ch, style);
        }
        BufferOperation::Text {
            line,
            text,
            alternate_style,
        } => {
            let style = style_for(*alternate_style);
            actual.text(&style, *line, text)?;
            model.text(*line, text, style);
        }
        BufferOperation::Cursor { x, y, shape } => {
            let point = Point { x: *x, y: *y };
            actual.paint_cursor(point, *shape, Color::Red);
            model.paint_cursor(point, *shape, Color::Red);
        }
        BufferOperation::Resize { width, height } => {
            let size = Size::new(*width, *height);
            *actual = TermBuf::new(size, ' ', styles[0])?;
            *model = ModelBuffer::new(size, styles[0]);
        }
    }
    Ok(())
}

#[test]
fn diff_no_change() {
    let style = def_style();
    let tb1 =
        TermBuf::new(Size::new(3, 1), ' ', style).expect("test render target should allocate");
    let tb2 =
        TermBuf::new(Size::new(3, 1), ' ', style).expect("test render target should allocate");
    let mut be = RecBackend::new();
    tb2.emit_diff(&tb1, &mut be).unwrap();
    assert!(be.ops.is_empty());
}

proptest! {
    #[test]
    fn generated_grapheme_operations_remain_canonical_and_replayable(
        operations in prop::collection::vec(buffer_operation_strategy(), 0..48),
    ) {
        let base_style = def_style();
        let mut alternate_style = base_style;
        alternate_style.fg = Color::Red;
        alternate_style.bg = Color::Blue;
        let styles = [base_style, alternate_style];
        let initial_size = Size::new(4, 2);
        let mut actual = TermBuf::new(initial_size, ' ', base_style)?;
        let mut model = ModelBuffer::new(initial_size, base_style);

        for (index, operation) in operations.iter().enumerate() {
            let result = (|| {
                let previous_actual = actual.clone();
                let previous_model = model.clone();
                apply_buffer_operation(&mut actual, &mut model, operation, styles)?;
                actual.validate_canonical()?;
                model.assert_matches(&actual)?;

                let replay_model = if previous_actual.size() == actual.size() {
                    previous_model
                } else {
                    ModelBuffer::new(actual.size(), base_style)
                };
                let mut backend = ModelBackend {
                    model: replay_model,
                    style: base_style,
                };
                actual.emit_diff(&previous_actual, &mut backend)?;
                backend.model.assert_matches(&actual)
            })();
            trace_result(result, &operations, index)?;
        }
    }
}

#[test]
fn diff_vertical_shift_uses_scroll() {
    let prev = buf_from_rows(&["aaa", "bbb", "ccc"]);
    let cur = buf_from_rows(&["xxx", "aaa", "bbb"]);
    let mut be = RegionShiftBackend::default();
    cur.emit_diff(&prev, &mut be).unwrap();
    assert_eq!(be.shift, Some((0, 2, 1)));
    assert_eq!(be.text_ops, 1);
}

#[test]
fn diff_vertical_shift_uses_scroll_interior() {
    let prev = buf_from_rows(&["#####", "#abc#", "#def#", "#ghi#", "#####"]);
    let cur = buf_from_rows(&["#####", "#xxx#", "#abc#", "#def#", "#####"]);
    let mut be = RegionShiftBackend::default();
    cur.emit_diff(&prev, &mut be).unwrap();
    assert_eq!(be.shift, Some((1, 3, 1)));
    assert_eq!(be.text_ops, 1);
}

#[test]
fn diff_interior_shift_replays_to_the_full_repaint() {
    let style = def_style();
    let prev = buf_from_rows(&["#####", "#abc#", "#def#", "#ghi#", "#####"]);
    let cur = buf_from_rows(&["#####", "#xxx#", "#abc#", "#def#", "#####"]);
    let mut backend = ModelBackend {
        model: ModelBuffer::new(Size::new(5, 5), style),
        style,
    };
    prev.emit(&mut backend).unwrap();
    cur.emit_diff(&prev, &mut backend).unwrap();
    backend.model.assert_matches(&cur).unwrap();
}

proptest! {
    #[test]
    fn scrolled_frames_replay_to_the_full_repaint(
        rows in prop::collection::vec("[ab界]{0,4}", 8),
        top in 0u32..8,
        len in 1u32..9,
        shift in -4i32..=4,
        edits in prop::collection::vec((0u32..6, 0u32..8, "[c界]"), 0..4),
    ) {
        let style = def_style();
        let mut alternate = style;
        alternate.fg = Color::Red;
        let size = Size::new(6, 8);
        let paint = |text: &dyn Fn(u32) -> String| -> Result<TermBuf> {
            let mut buf = TermBuf::new(size, ' ', style)?;
            for y in 0..8 {
                let row = text(y);
                let row_style = if row.starts_with('a') { alternate } else { style };
                buf.text(&row_style, Line::new(0, y, 6), &row)?;
            }
            Ok(buf)
        };
        let prev = paint(&|y| rows[y as usize].clone())?;
        // The rows of a region move by `shift`, and new rows fill the gap.
        let bottom = (top + len).min(8);
        let mut cur = paint(&|y| {
            let source = i64::from(y) - i64::from(shift);
            if !(top..bottom).contains(&y) {
                rows[y as usize].clone()
            } else if (i64::from(top)..i64::from(bottom)).contains(&source) {
                rows[source as usize].clone()
            } else {
                "new".into()
            }
        })?;
        for (x, y, grapheme) in &edits {
            cur.put_grapheme(Point { x: *x, y: *y }, grapheme, alternate)?;
        }
        let mut backend = ModelBackend {
            model: ModelBuffer::new(size, style),
            style,
        };
        prev.emit(&mut backend)?;
        cur.emit_diff(&prev, &mut backend)?;
        backend.model.assert_matches(&cur)?;
    }
}

#[test]
fn diff_skips_the_interior_shift_when_a_side_column_varies() {
    let style = def_style();
    let prev = buf_from_rows(&["#####", "1abc#", "2def#", "3ghi#", "#####"]);
    let cur = buf_from_rows(&["#####", "1xxx#", "2abc#", "3def#", "#####"]);
    let mut backend = ModelBackend {
        model: ModelBuffer::new(Size::new(5, 5), style),
        style,
    };
    prev.emit(&mut backend).unwrap();
    cur.emit_diff(&prev, &mut backend).unwrap();
    backend.model.assert_matches(&cur).unwrap();
}

#[test]
fn diff_single_run() {
    let style = def_style();
    let prev =
        TermBuf::new(Size::new(3, 1), ' ', style).expect("test render target should allocate");
    let mut cur =
        TermBuf::new(Size::new(3, 1), ' ', style).expect("test render target should allocate");
    cur.text(&style, Line::new(0, 0, 3), "ab")
        .expect("test buffer mutation should succeed");
    let mut be = RecBackend::new();
    cur.emit_diff(&prev, &mut be).unwrap();
    assert_eq!(be.ops.len(), 2);
    assert_eq!(be.ops[0], format!("style {style:?}"));
    assert_eq!(be.ops[1], "text 0 0 ab");
}

#[test]
fn diff_style_changes() {
    let style1 = def_style();
    let mut style2 = style1;
    style2.fg = Color::Red;

    let prev =
        TermBuf::new(Size::new(2, 1), ' ', style1).expect("test render target should allocate");
    let mut cur =
        TermBuf::new(Size::new(2, 1), ' ', style1).expect("test render target should allocate");
    cur.fill(&style2, Rect::new(0, 0, 1, 1), 'a')
        .expect("test buffer mutation should succeed");
    cur.fill(&style1, Rect::new(1, 0, 1, 1), 'b')
        .expect("test buffer mutation should succeed");

    let mut be = RecBackend::new();
    cur.emit_diff(&prev, &mut be).unwrap();

    assert_eq!(be.ops.len(), 4);
    assert_eq!(be.ops[0], format!("style {style2:?}"));
    assert_eq!(be.ops[1], "text 0 0 a");
    assert_eq!(be.ops[2], format!("style {style1:?}"));
    assert_eq!(be.ops[3], "text 1 0 b");
}

#[test]
fn diff_multi_line() {
    let style = def_style();
    let prev =
        TermBuf::new(Size::new(3, 2), ' ', style).expect("test render target should allocate");
    let mut cur =
        TermBuf::new(Size::new(3, 2), ' ', style).expect("test render target should allocate");
    cur.fill(&style, Rect::new(0, 1, 2, 1), 'x')
        .expect("test buffer mutation should succeed");
    let mut be = RecBackend::new();
    cur.emit_diff(&prev, &mut be).unwrap();
    assert_eq!(be.ops.len(), 2);
    assert_eq!(be.ops[0], format!("style {style:?}"));
    assert_eq!(be.ops[1], "text 0 1 xx");
}

#[test]
fn render_whole_buffer() {
    let style = def_style();
    let mut tb =
        TermBuf::new(Size::new(3, 1), ' ', style).expect("test render target should allocate");
    tb.text(&style, Line::new(0, 0, 3), "ab")
        .expect("test buffer mutation should succeed");
    let mut be = RecBackend::new();
    tb.emit(&mut be).unwrap();
    assert_eq!(
        be.ops,
        vec![format!("style {style:?}"), "text 0 0 ab ".to_string(),]
    );
}

#[test]
fn render_repositions_after_wide_graphemes() {
    let style = def_style();
    let mut tb =
        TermBuf::new(Size::new(8, 1), ' ', style).expect("test render target should allocate");
    tb.text(&style, Line::new(0, 0, 7), "a界bc")
        .expect("test buffer mutation should succeed");
    tb.fill(&style, Rect::new(7, 0, 1, 1), '|')
        .expect("test buffer mutation should succeed");

    let mut backend = ReplayBackend::blank(Size::new(8, 1));
    tb.emit(&mut backend).unwrap();

    assert_eq!(backend.screen_text(), "a界 bc  |");
}

#[test]
fn text_overwrites_stale_wide_continuation_cells() {
    let style = def_style();
    let mut tb =
        TermBuf::new(Size::new(3, 1), ' ', style).expect("test render target should allocate");
    tb.text(&style, Line::new(0, 0, 3), "界a")
        .expect("test buffer mutation should succeed");
    BufTest::new(&tb).assert_matches(buf!["界Xa"]);

    tb.text(&style, Line::new(0, 0, 3), "b")
        .expect("test buffer mutation should succeed");
    BufTest::new(&tb).assert_matches(buf!["b  "]);
}

#[test]
fn text_clips_wide_grapheme_without_partial_cell() {
    let style = def_style();
    let mut tb = TermBuf::new(Size::new(1, 1), '\0', def_style())
        .expect("test render target should allocate");
    tb.text(&style, Line::new(0, 0, 1), "界")
        .expect("test buffer mutation should succeed");

    let cell = tb.get(Point { x: 0, y: 0 }).expect("missing cell");
    assert_eq!(cell.ch, ' ');
    assert!(!cell.continuation);
}

#[test]
fn diff_size_change_rerender() {
    let style = def_style();
    let prev =
        TermBuf::new(Size::new(2, 1), ' ', style).expect("test render target should allocate");
    let mut cur =
        TermBuf::new(Size::new(3, 1), ' ', style).expect("test render target should allocate");
    cur.text(&style, Line::new(0, 0, 3), "abc")
        .expect("test buffer mutation should succeed");
    let mut be = RecBackend::new();
    cur.emit_diff(&prev, &mut be).unwrap();
    assert_eq!(
        be.ops,
        vec![format!("style {style:?}"), "text 0 0 abc".to_string(),]
    );
}

#[test]
fn contains_text_style() {
    let mut tb = TermBuf::new(Size::new(10, 3), ' ', def_style())
        .expect("test render target should allocate");

    // Add text with different styles
    let mut red_style = def_style();
    red_style.fg = Color::Red;

    let mut blue_style = def_style();
    blue_style.fg = Color::Blue;

    tb.text(&red_style, Line::new(0, 0, 5), "hello")
        .expect("test buffer mutation should succeed");
    tb.text(&blue_style, Line::new(5, 0, 5), "world")
        .expect("test buffer mutation should succeed");
    tb.text(&def_style(), Line::new(0, 1, 10), "test line")
        .expect("test buffer mutation should succeed");

    // Test with foreground color partial style
    assert!(BufTest::new(&tb).contains_text_style("hello", &PartialStyle::new().fg(Color::Red)));
    assert!(!BufTest::new(&tb).contains_text_style("world", &PartialStyle::new().fg(Color::Red)));

    assert!(BufTest::new(&tb).contains_text_style("world", &PartialStyle::new().fg(Color::Blue)));
    assert!(!BufTest::new(&tb).contains_text_style("hello", &PartialStyle::new().fg(Color::Blue)));

    // Test with empty partial style (matches any style)
    let partial_any = PartialStyle::default();
    assert!(BufTest::new(&tb).contains_text_style("hello", &partial_any));
    assert!(BufTest::new(&tb).contains_text_style("world", &partial_any));
    assert!(BufTest::new(&tb).contains_text_style("test", &partial_any));

    // Test with multiple style attributes
    let partial_white_bg = PartialStyle::new().fg(Color::White).bg(Color::Black);
    assert!(BufTest::new(&tb).contains_text_style("test", &partial_white_bg));
}

#[test]
fn empty_constructor_uses_canonical_empty_cells() {
    let empty = TermBuf::new(Size::new(5, 3), '\0', def_style())
        .expect("test render target should allocate");
    assert_eq!(empty.size(), Size::new(5, 3));
    BufTest::new(&empty).assert_matches(buf![
        "XXXXX"
        "XXXXX"
        "XXXXX"
    ]);
}

#[test]
fn identical_multirow_buffers_emit_no_operations() -> Result<()> {
    for rows in [["   ", "   ", "   "], ["abc", "abc", "abc"]] {
        let current = buf_from_rows(&rows);
        let previous = current.clone();
        let mut backend = RegionShiftBackend::default();
        current.emit_diff(&previous, &mut backend)?;
        assert_eq!(backend.shift, None);
        assert_eq!(backend.text_ops, 0);
        assert_eq!(backend.style_ops, 0);
        assert_eq!(backend.flush_ops, 0);
    }
    let mut invalid = buf_from_rows(&["abc", "abc", "abc"]);
    invalid.cells[0].set_continuation(def_style());
    assert!(
        invalid
            .emit_diff(&invalid, &mut RegionShiftBackend::default())
            .is_err()
    );
    Ok(())
}

/// Return a blank buffer of `width` columns with each row of `rows` drawn at
/// its left edge.
fn drawn(width: u32, rows: &[&str]) -> TermBuf {
    let mut buf = TermBuf::new(Size::new(width, rows.len() as u32), ' ', def_style())
        .expect("test render target should allocate");
    for (y, row) in rows.iter().enumerate() {
        buf.text(&def_style(), Line::new(0, y as u32, width), row)
            .expect("test buffer mutation should succeed");
    }
    buf
}

#[test]
fn find_text_counts_wide_characters_as_two_columns() {
    let buf = drawn(10, &["界a界b"]);
    let find = |text| buf.find_text(text, buf.rect());
    assert_eq!(find("a"), Some(Rect::new(2, 0, 1, 1)));
    assert_eq!(find("a界b"), Some(Rect::new(2, 0, 4, 1)));
    assert_eq!(find("界"), Some(Rect::new(0, 0, 2, 1)));
    assert_eq!(find("界b"), Some(Rect::new(3, 0, 3, 1)));
}

#[test]
fn find_text_matches_whole_graphemes() {
    let buf = drawn(10, &["ae\u{301}b"]);
    let find = |text| buf.find_text(text, buf.rect());
    assert_eq!(find("e\u{301}"), Some(Rect::new(1, 0, 1, 1)));
    assert_eq!(find("ae\u{301}b"), Some(Rect::new(0, 0, 3, 1)));
    assert_eq!(find("e"), None, "the base alone is part of a grapheme");
    assert_eq!(find("ae"), None);
    assert_eq!(find("\u{301}"), None);
}

#[test]
fn find_text_takes_the_first_match_by_rows() {
    let buf = drawn(8, &["   ab ab", "ab"]);
    assert_eq!(buf.find_text("ab", buf.rect()), Some(Rect::new(3, 0, 2, 1)));
    assert_eq!(
        buf.find_text("ab", Rect::new(4, 0, 4, 2)),
        Some(Rect::new(6, 0, 2, 1))
    );
}

#[test]
fn find_text_stays_in_one_row_and_within_its_bounds() {
    let buf = drawn(4, &["abcd", "ef界"]);
    assert_eq!(buf.find_text("cdef", buf.rect()), None, "across two rows");
    assert_eq!(buf.find_text("cd\nef", buf.rect()), None);
    assert_eq!(buf.find_text("", buf.rect()), None);
    assert_eq!(buf.find_text("bcd", Rect::new(0, 0, 3, 2)), None);
    assert_eq!(buf.find_text("ab", Rect::new(1, 0, 3, 2)), None);
    // The bounds cut the wide character on one side, then the other.
    assert_eq!(buf.find_text("界", Rect::new(0, 0, 3, 2)), None);
    assert_eq!(buf.find_text("界", Rect::new(3, 0, 1, 2)), None);
    // The bounds reach past the screen.
    assert_eq!(
        buf.find_text("界", Rect::new(2, 1, 9, 9)),
        Some(Rect::new(2, 1, 2, 1))
    );
    assert_eq!(buf.find_text("a", Rect::new(4, 2, 1, 1)), None);
}

#[test]
fn find_text_reads_an_empty_cell_as_a_space() {
    let mut buf = TermBuf::new(Size::new(4, 1), NULL, def_style())
        .expect("test render target should allocate");
    buf.put(Point { x: 1, y: 0 }, 'a', def_style())
        .expect("test buffer mutation should succeed");
    assert_eq!(
        buf.find_text(" a ", buf.rect()),
        Some(Rect::new(0, 0, 3, 1))
    );
}

/// A receiving grid that applies a blank pen to printed graphemes. Shift
/// lines here by copying whole rows, independently of the prediction code.
struct BorderReceiver {
    width: usize,
    cells: Vec<itty_protocol::BorderSet>,
    commands: Vec<(Point, itty_protocol::Change, u16, u16)>,
    text_runs: Vec<String>,
    shifts: usize,
    repaints: usize,
}

impl BorderReceiver {
    fn new(buf: &TermBuf) -> Self {
        Self {
            width: buf.size.w as usize,
            cells: vec![Default::default(); buf.cells.len()],
            commands: vec![],
            text_runs: vec![],
            shifts: 0,
            repaints: 0,
        }
    }

    fn verify(&self, buf: &TermBuf) -> Result<()> {
        let mut clean = Self::new(buf);
        buf.emit(&mut clean)?;
        assert_eq!(clean.repaints, 1);
        assert_eq!(self.cells, clean.cells);
        for (index, actual) in self.cells.iter().enumerate() {
            assert_eq!(
                *actual,
                buf.borders.get(&index).copied().unwrap_or_default()
            );
        }
        Ok(())
    }

    fn clear_log(&mut self) {
        self.commands.clear();
        self.text_runs.clear();
    }
}

impl RenderBackend for BorderReceiver {
    fn begin_repaint(&mut self) -> Result<()> {
        self.repaints += 1;
        Ok(())
    }

    fn style(&mut self, _: &ResolvedStyle) -> Result<()> {
        Ok(())
    }

    fn text(&mut self, at: Point, text: &str) -> Result<()> {
        self.text_runs.push(text.to_owned());
        let start = at.y as usize * self.width + at.x as usize;
        let count: usize = text.graphemes(true).map(grapheme_width).sum();
        self.cells[start..start + count].fill(Default::default());
        Ok(())
    }

    fn border(
        &mut self,
        at: Point,
        change: itty_protocol::Change,
        rows: u16,
        cols: u16,
    ) -> Result<()> {
        self.commands.push((at, change, rows, cols));
        for row in 0..usize::from(rows) {
            let start = (at.y as usize + row) * self.width + at.x as usize;
            for cell in &mut self.cells[start..start + usize::from(cols)] {
                cell.apply(change);
            }
        }
        Ok(())
    }

    fn supports_line_shift(&self) -> bool {
        true
    }

    fn shift_lines(&mut self, top: u32, bottom: u32, count: i32) -> Result<()> {
        self.shifts += 1;
        let rows = &mut self.cells[top as usize * self.width..(bottom as usize + 1) * self.width];
        let gap = count.unsigned_abs() as usize * self.width;
        let split = rows.len() - gap;
        if count > 0 {
            rows.rotate_right(gap);
            rows[..gap].fill(Default::default());
        } else {
            rows.rotate_left(gap);
            rows[split..].fill(Default::default());
        }
        Ok(())
    }

    fn supports_char_shift(&self) -> bool {
        true
    }

    fn shift_chars(&mut self, _: Point, _: i32) -> Result<()> {
        panic!("a decorated row cannot shift individual characters")
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

fn decorate(buf: &mut TermBuf) {
    let stroke = itty_protocol::Stroke {
        color: itty_protocol::Color::Palette(7),
        width: 24,
        placement: itty_protocol::Placement::Inside,
        layer: itty_protocol::Layer::Above,
        priority: 0,
        style: itty_protocol::Style::Solid,
        offset: 0,
    };
    for y in 0..buf.size.h {
        for x in 0..buf.size.w {
            let index = buf.idx(Point::new(x, y)).unwrap();
            let mut set = itty_protocol::BorderSet::default();
            if y == 0 {
                set.segments[..2].fill(Some(stroke));
            }
            if y + 1 == buf.size.h {
                set.segments[4..6].fill(Some(stroke));
            }
            if x == 0 {
                set.segments[6..8].fill(Some(stroke));
            }
            if x + 1 == buf.size.w {
                set.segments[2..4].fill(Some(stroke));
            }
            if !set.is_empty() {
                buf.borders.insert(index, set);
            }
        }
    }
}

#[test]
fn border_repairs_cover_wide_replacements_combining_text_and_blanks() -> Result<()> {
    let mut old = buf_from_rows(&["abcdef", "ghijkl"]);
    decorate(&mut old);
    let mut grid = BorderReceiver::new(&old);
    old.emit(&mut grid)?;
    for text in [
        "abXdef",
        "ab界ef",
        "ab字ef",
        "a界def",
        "abz\u{301}def",
        "Zabz\u{301}de",
        "      ",
    ] {
        let mut new = old.clone();
        new.text(&def_style(), Line::new(0, 0, 6), text)?;
        grid.clear_log();
        new.emit_diff(&old, &mut grid)?;
        assert!(!grid.commands.is_empty());
        if text == "abXdef" {
            assert_eq!(grid.commands.len(), 1);
            assert_eq!(grid.commands[0].0, Point::new(2, 0));
            assert_eq!(grid.commands[0].3, 1);
        }
        grid.verify(&new)?;
        old = new;
    }
    assert_eq!(grid.repaints, 1);
    Ok(())
}

#[test]
fn border_only_changes_form_strips_and_idle_sends_nothing() -> Result<()> {
    let mut old = buf_from_rows(&["abcdef"; 8]);
    decorate(&mut old);
    let mut grid = BorderReceiver::new(&old);
    old.emit(&mut grid)?;
    grid.clear_log();
    let mut new = old.clone();
    for y in 2..6 {
        for slot in &mut new.borders.get_mut(&(y * 6)).unwrap().segments[6..8] {
            slot.as_mut().unwrap().width = 64;
        }
    }
    new.emit_diff(&old, &mut grid)?;
    grid.verify(&new)?;
    assert!(grid.text_runs.is_empty());
    assert_eq!(grid.commands.len(), 1);
    let (at, _, rows, cols) = grid.commands[0];
    assert_eq!((at, rows, cols), (Point::new(0, 2), 4, 1));
    grid.clear_log();
    new.emit_diff(&new, &mut grid)?;
    assert!(grid.text_runs.is_empty() && grid.commands.is_empty());
    let mut bare = new.clone();
    bare.borders.clear();
    bare.emit_diff(&new, &mut grid)?;
    grid.verify(&bare)?;
    assert!(grid.text_runs.is_empty());
    assert!(
        grid.commands.iter().all(|(_, cmd, _, _)| matches!(
            cmd,
            itty_protocol::Change::Segments { stroke: None, .. }
        ))
    );
    Ok(())
}

#[test]
fn displaced_border_strips_preserve_square_exterior_and_legacy_captures() -> Result<()> {
    use itty_protocol::{Change, Outside};

    let bare = buf_from_rows(&["abcdef"]);
    let mut frame = bare.clone();
    decorate(&mut frame);
    let exterior = Some(Outside::Rgb(16, 24, 32));
    for set in frame.borders.values_mut() {
        set.segments[2..].fill(None);
        for stroke in set.segments.iter_mut().flatten() {
            stroke.offset = 197;
        }
        set.outside = exterior;
    }
    let mut grid = BorderReceiver::new(&bare);
    frame.emit_diff(&bare, &mut grid)?;
    grid.verify(&frame)?;
    assert!(grid.text_runs.is_empty());
    assert_eq!(grid.commands.len(), 2);
    assert_eq!(
        grid.commands[1],
        (
            Point::ZERO,
            Change::Joints {
                mask: 15,
                round: false,
                radius: None,
                outside: exterior
            },
            1,
            6
        )
    );
    let capture = frame.capture();
    assert_eq!(capture.borders.len(), 1);
    let mut json = serde_json::to_value(&capture).unwrap();
    let run = &mut json["borders"][0];
    assert_eq!(run["stroke"]["offset"], 197);
    assert!(run.get("junction").is_none());
    run["stroke"].as_object_mut().unwrap().remove("offset");
    let legacy: ScreenCapture = serde_json::from_value(json).unwrap();
    assert_eq!(legacy.borders[0].stroke.offset, 0);
    assert_eq!(legacy.borders[0].outside, exterior);
    Ok(())
}

/// A divider between unfilled and explicitly filled regions.
fn divider() -> itty_protocol::BorderSet {
    use itty_protocol::{BorderSet, Color, Junction, Layer, Outside};

    let east = Some(Outside::Rgb(32, 42, 52));
    BorderSet {
        junction: Some(Junction {
            arms: 3072,
            overlay_fills: false,
            gap: None,
            arm_colors: [None, None, Some(Color::Palette(7)), None],
            x: 128,
            y: 128,
            width: 30,
            color: Color::Palette(3),
            layer: Layer::Below,
            radius: 0,
            fills: [None, east, east, None],
        }),
        ..BorderSet::default()
    }
}

#[test]
fn junction_strips_replace_rounded_edges_and_clear_atomically() -> Result<()> {
    use itty_protocol::{Change, Outside};

    let bare = buf_from_rows(&["  "; 6]);
    let mut ordinary = bare.clone();
    decorate(&mut ordinary);
    ordinary.borders.retain(|index, _| index % 2 == 0);
    let corner = ordinary.borders.get_mut(&0).unwrap();
    corner.joints = 1;
    corner.radius = Some(128);
    corner.outside = Some(Outside::Palette(4));

    let mut grid = BorderReceiver::new(&bare);
    ordinary.emit(&mut grid)?;
    grid.clear_log();
    let mut joined = ordinary.clone();
    for set in joined.borders.values_mut() {
        *set = divider();
    }
    joined.emit_diff(&ordinary, &mut grid)?;
    grid.verify(&joined)?;
    let node = divider().junction.unwrap();
    assert_eq!(grid.commands, [(Point::ZERO, Change::Junction(node), 6, 1)]);
    grid.clear_log();
    joined.emit_diff(&joined, &mut grid)?;
    assert!(grid.commands.is_empty());

    let capture = joined.capture();
    let json = serde_json::to_value(&capture).unwrap();
    let point = &json["borders"][0]["junction"];
    assert!(point.get("overlay_fills").is_none());
    assert_eq!(point["top"]["Palette"], 7);
    assert!(point.get("bottom").is_none());
    assert!(point.get("nw").is_none());
    assert_eq!(point["se"]["Rgb"], serde_json::json!([32, 42, 52]));
    let decoded = serde_json::from_value::<ScreenCapture>(json).unwrap();
    assert_eq!(decoded, capture);
    assert_eq!(decoded.borders.len(), 1);
    let run = decoded.borders[0];
    assert_eq!(
        (run.vertical, run.len, run.junction()),
        (true, 6, Some(node))
    );

    let mut recolored = joined.clone();
    recolored
        .borders
        .get_mut(&4)
        .unwrap()
        .junction
        .as_mut()
        .unwrap()
        .arm_colors[2] = None;
    recolored.emit_diff(&joined, &mut grid)?;
    grid.verify(&recolored)?;
    assert_eq!(grid.commands.len(), 1);
    assert!(grid.text_runs.is_empty());
    joined.emit_diff(&recolored, &mut grid)?;
    grid.clear_log();

    let mut moved = joined.clone();
    moved
        .borders
        .get_mut(&4)
        .unwrap()
        .junction
        .as_mut()
        .unwrap()
        .x = 129;
    moved.emit_diff(&joined, &mut grid)?;
    grid.verify(&moved)?;
    assert_eq!(grid.commands.len(), 1);
    assert_eq!(grid.commands[0].0, Point::new(0, 2));
    assert!(grid.text_runs.is_empty());
    ordinary.emit_diff(&moved, &mut grid)?;
    grid.verify(&ordinary)?;
    joined.emit_diff(&ordinary, &mut grid)?;
    grid.verify(&joined)?;
    assert!(grid.text_runs.is_empty());
    grid.clear_log();
    bare.emit_diff(&joined, &mut grid)?;
    grid.verify(&bare)?;
    assert_eq!(
        grid.commands,
        [(
            Point::ZERO,
            Change::Segments {
                mask: 4095,
                stroke: None
            },
            6,
            1
        )]
    );
    assert!(grid.text_runs.is_empty());
    Ok(())
}

#[test]
fn overlay_fills_survive_capture_and_image_id_replacement() -> Result<()> {
    let tile = |id| {
        ResolvedStyle::new(
            Color::Rgb { r: 0, g: 0, b: id },
            Color::Black,
            AttrSet::default(),
        )
    };
    let mut previous = buf_from_rows(&[" "]);
    previous.put_placeholder(Point::ZERO, '\u{305}', '\u{30d}', tile(42))?;
    let mut set = divider();
    let node = set.junction.as_mut().unwrap();
    node.layer = itty_protocol::Layer::Above;
    node.overlay_fills = true;
    previous.borders.insert(0, set);

    let mut next = previous.clone();
    next.put_placeholder(Point::ZERO, '\u{305}', '\u{30d}', tile(43))?;
    let captured = serde_json::to_value(next.capture()).unwrap();
    assert_eq!(captured["borders"][0]["junction"]["overlay_fills"], true);
    let decoded: ScreenCapture = serde_json::from_value(captured).unwrap();
    assert_eq!(decoded.borders[0].junction(), set.junction);

    // Printing a new image ID resets the border, even if its geometry and
    // colors stay identical. Repair it inside the same synchronized update.
    let mut backend = CrosstermRender::capturing();
    next.emit_diff(&previous, &mut backend)?;
    RenderBackend::flush(&mut backend)?;
    let wire = str::from_utf8(&backend.capture().bytes).unwrap();
    let (before, after) = wire.split_once("\u{10eeee}\u{305}\u{30d}").unwrap();
    assert!(before.starts_with("\x1b[?2026h"));
    assert!(after.contains("cell-border;junction;3072;"));
    assert!(after.ends_with(";fills=over\x1b\\\x1b[?2026l"));
    Ok(())
}

#[test]
fn border_joint_reset_reprints_the_owning_wide_grapheme() -> Result<()> {
    let mut new = buf_from_rows(&["ab"]);
    new.text(&def_style(), Line::new(0, 0, 2), "界")?;
    decorate(&mut new);
    // Resetting the tail also erases the unchanged node on the lead cell.
    new.borders.insert(0, divider());
    let mut old = new.clone();
    let corner = old.borders.get_mut(&1).unwrap();
    corner.joints = 2;
    corner.radius = Some(96);
    corner.outside = Some(itty_protocol::Outside::Palette(2));
    let mut grid = BorderReceiver::new(&old);
    old.emit(&mut grid)?;
    grid.clear_log();
    new.emit_diff(&old, &mut grid)?;
    grid.verify(&new)?;
    assert_eq!(grid.text_runs, ["界"]);
    assert_eq!(
        grid.commands[0].1,
        itty_protocol::Change::Junction(divider().junction.unwrap())
    );
    let capture = old.capture();
    assert_eq!(capture.borders[1].joints, 2);
    let json = serde_json::to_value(&capture).unwrap();
    assert_eq!(
        serde_json::from_value::<ScreenCapture>(json).unwrap(),
        capture
    );
    Ok(())
}

#[test]
fn border_scroll_moves_predictions_and_bounds_repairs() -> Result<()> {
    let view = |offset: u32| -> Result<TermBuf> {
        let mut frame = TermBuf::new(Size::new(200, 60), ' ', def_style())?;
        for y in 0..frame.size.h {
            frame.text(
                &def_style(),
                Line::new(0, y, 200),
                &format!("row {}", y + offset),
            )?;
        }
        decorate(&mut frame);
        for row in 0..60 {
            frame.borders.insert(row * 200 + 100, divider());
        }
        Ok(frame)
    };
    let mut old = view(0)?;
    let mut grid = BorderReceiver::new(&old);
    old.emit(&mut grid)?;
    for offset in [1, 0] {
        let new = view(offset)?;
        grid.clear_log();
        new.emit_diff(&old, &mut grid)?;
        grid.verify(&new)?;
        assert!(grid.commands.len() <= 10);
        let mut repairs = grid.commands.iter().filter_map(|(at, change, rows, cols)| {
            matches!(change, itty_protocol::Change::Junction(_)).then_some((*at, *rows, *cols))
        });
        let exposed = if offset == 1 { 59 } else { 0 };
        assert_eq!(repairs.next(), Some((Point::new(100, exposed), 1, 1)));
        assert_eq!(repairs.next(), None);
        assert_eq!(grid.text_runs.len(), 1);
        old = new;
    }
    assert_eq!(grid.shifts, 2);
    Ok(())
}

/// Physical geometry, independent of any particular stock widget.
mod outlines {
    use std::time::{Duration, Instant};

    use itty_protocol::{Color as Ink, Layer, Outside, Placement};

    use super::*;
    use crate::{
        core::id::NodeArena,
        render::{EdgeStroke, Outline, Pattern, Render, Side},
        style::{
            Animation, GradientSpec, GradientStop, MotionClocks, Paint, StyleManager, StyleMap,
        },
    };

    const BASIC: EdgeStroke<'static> = EdgeStroke {
        style: "line",
        width: 24,
        pattern: Pattern::Solid,
        priority: 0,
        gutter: false,
    };
    const FOCUS: EdgeStroke<'static> = EdgeStroke {
        style: "focus",
        width: 48,
        priority: 8,
        ..BASIC
    };

    fn paint(buf: &mut TermBuf, body: impl FnOnce(&mut Render<'_>)) {
        let mut styles = StyleMap::new();
        styles
            .rules()
            .fg("line", Color::Blue)
            .fg("focus", Color::Yellow)
            .apply();
        let clip = buf.rect();
        body(&mut Render::new(
            &styles,
            &mut StyleManager::new(),
            buf,
            clip,
            Point::ZERO,
        ));
    }

    fn sides(r: &mut Render<'_>, outline: Outline, rect: Rect, ink: EdgeStroke<'_>, gutter: bool) {
        for side in [Side::Top, Side::Bottom] {
            r.edge(outline, side, rect.tl.x..rect.right(), ink);
        }
        r.edge(outline, Side::Left, rect.tl.y..rect.bottom(), ink);
        r.edge(
            outline,
            Side::Right,
            rect.tl.y..rect.bottom(),
            EdgeStroke { gutter, ..ink },
        );
    }

    fn draw(r: &mut Render<'_>, rect: Rect, ink: EdgeStroke<'_>, gutter: bool) -> Outline {
        let outline = r.outline(rect, [Some(96); 4]);
        sides(r, outline, rect, ink, gutter);
        outline
    }

    fn panes(order: [u32; 3], focus: u32, gutter: bool) -> TermBuf {
        let mut buf = buf_from_rows(&["........."; 4]);
        paint(&mut buf, |r| {
            for i in order {
                let rect = Rect::new(i * 3, 0, 3, 4);
                draw(r, rect, if focus == i { FOCUS } else { BASIC }, gutter);
            }
        });
        buf.compose_borders(Default::default(), |_, _| false);
        buf
    }

    #[test]
    fn border_dividers_hold_position_and_preserve_each_focused_arm() {
        for gutter in [false, true] {
            for focus in 0..3 {
                let buf = panes([0, 1, 2], focus, gutter);
                assert_eq!(buf, panes([2, 1, 0], focus, gutter));
                assert_eq!(
                    buf.screen_text(),
                    ".........\n.........\n.........\n........."
                );
                for divider in [3, 6] {
                    let (owner, segment, other) = if gutter {
                        (divider - 1, 2, divider)
                    } else {
                        (divider, 6, divider - 1)
                    };
                    let focused = [divider / 3 - 1, divider / 3].contains(&focus);
                    for y in 0..4 {
                        let set = &buf.borders[&(y * 9 + owner as usize)];
                        let stroke = set.segments[segment].unwrap();
                        assert_eq!(stroke.width, if focused { 48 } else { 24 });
                        assert_eq!(
                            stroke.color,
                            if focused {
                                Ink::Palette(11)
                            } else {
                                Ink::Palette(12)
                            }
                        );
                        assert_eq!(stroke.placement, Placement::Inside);
                        assert_eq!(set.joints, 0);
                        assert!(
                            buf.borders
                                .get(&(y * 9 + other as usize))
                                .is_none_or(|set| set.segments[8 - segment].is_none())
                        );
                    }
                }
                for x in 0..9 {
                    let top = buf.borders[&x].segments[0].unwrap();
                    assert_eq!(top.width, if x / 3 == focus as usize { 48 } else { 24 });
                }
                assert_eq!(buf.borders[&0].joints, 1);
                assert_eq!(buf.borders[&35].joints, 4);
            }
        }
    }

    #[test]
    fn border_free_components_are_centered_and_four_way_branches_are_square() {
        let mut buf = buf_from_rows(&[".........."; 10]);
        paint(&mut buf, |r| {
            for (x, y) in [(1, 1), (5, 1), (1, 5), (5, 5)] {
                draw(
                    r,
                    Rect::new(x, y, 4, 4),
                    if x == 1 && y == 1 { FOCUS } else { BASIC },
                    false,
                );
            }
        });
        buf.compose_borders(Default::default(), |_, _| false);
        for index in [44, 45, 54, 55] {
            assert!(buf.borders.get(&index).is_none_or(|set| set.joints == 0));
        }
        let win = buf.borders[&44];
        assert_eq!(win.segments[3].unwrap().width, 48);
        assert_eq!(win.segments[5].unwrap().width, 48);
        let other = buf.borders[&55];
        assert_eq!(other.segments[0].unwrap().width, 24);
        assert_eq!(other.segments[6].unwrap().width, 24);
        assert!(
            buf.borders
                .values()
                .flat_map(|set| set.segments.iter().flatten())
                .all(|stroke| stroke.placement == Placement::Centered)
        );
    }

    #[test]
    fn border_clip_never_invents_an_edge_and_scopes_translate_samples() {
        let mut buf = buf_from_rows(&["........"; 6]);
        let styles = StyleMap::new();
        let mut manager = StyleManager::new();
        let mut r = Render::new(
            &styles,
            &mut manager,
            &mut buf,
            Rect::new(5, 4, 6, 4),
            Point::new(1, 1),
        );
        r.with_origin(Point::new(2, 1), |r| {
            draw(r, Rect::new(1, 2, 5, 4), BASIC, false);
            draw(r, Rect::new(u32::MAX - 1, u32::MAX - 1, 4, 4), BASIC, false);
        });
        buf.compose_borders(Default::default(), |_, _| false);
        // The left and top were cut off. Original bottom right is at (3,3).
        assert_eq!(buf.borders.len(), 5);
        assert_eq!(buf.borders[&27].joints, 4);
        assert!(
            buf.borders
                .values()
                .all(|set| set.segments[0].is_none() && set.segments[6].is_none())
        );
        assert!(buf.borders.values().all(|set| {
            set.segments
                .iter()
                .flatten()
                .all(|stroke| stroke.placement == Placement::Centered)
        }));
    }

    #[test]
    fn border_opaque_modal_masks_both_sides_but_keeps_a_transparent_gap() -> Result<()> {
        let mut arena = NodeArena::new();
        let pane = arena.insert(());
        let child = arena.insert(());
        let overlay = arena.insert(());
        let mut buf = buf_from_rows(&["........"; 6]);
        buf.begin_node(pane, false);
        paint(&mut buf, |r| {
            draw(r, Rect::new(0, 0, 4, 6), FOCUS, false);
            draw(r, Rect::new(4, 0, 4, 6), BASIC, false);
        });
        buf.begin_node(child, false);
        buf.fill(&def_style(), Rect::new(0, 0, 8, 6), 'c')?;
        buf.begin_node(overlay, true);
        buf.fill(&def_style(), Rect::new(4, 1, 3, 1), ' ')?;
        buf.fill(&def_style(), Rect::new(3, 3, 3, 1), ' ')?;
        buf.compose_borders(Default::default(), |a, b| a == pane && b == child);
        assert!(buf.borders.contains_key(&4));
        for y in [1, 3] {
            assert!(!buf.borders.contains_key(&(8 * y + 3)));
            assert!(!buf.borders.contains_key(&(8 * y + 4)));
        }
        // The isolated segment no longer connects to the viewport rim.
        let exposed = buf.borders[&19].segments[2].unwrap();
        assert_eq!(exposed.width, 48);
        assert_eq!(exposed.placement, Placement::Centered);
        Ok(())
    }

    #[test]
    fn border_half_priority_controls_neither_move_nor_round_the_neighbor() {
        let mut buf = buf_from_rows(&["........"; 5]);
        paint(&mut buf, |r| {
            let left = draw(r, Rect::new(0, 0, 4, 5), BASIC, true);
            draw(r, Rect::new(4, 0, 4, 5), FOCUS, false);
            r.edge_half(
                left,
                Side::Right,
                2,
                true,
                EdgeStroke {
                    width: 64,
                    priority: 13,
                    ..BASIC
                },
            );
            r.edge_half(
                left,
                Side::Right,
                2,
                true,
                EdgeStroke {
                    width: 40,
                    priority: 12,
                    ..FOCUS
                },
            );
            r.mask_edge_half(left, Side::Right, 3, true);
        });
        buf.compose_borders(Default::default(), |_, _| false);
        let set = buf.borders[&19];
        assert_eq!(set.segments[2].unwrap().width, 48);
        assert_eq!(set.segments[3].unwrap().width, 64);
        assert!(buf.borders[&27].segments[3].is_none());
        assert!(!buf.borders.contains_key(&28));
    }

    #[test]
    fn border_cutouts_keep_four_backgrounds_and_motion_over_a_wide_continuation() -> Result<()> {
        let mut buf = buf_from_rows(&["......."; 5]);
        let rect = Rect::new(2, 1, 4, 3);
        let ground = |bg| ResolvedStyle::new(Color::White, bg, AttrSet::default());
        buf.put_grapheme(Point::new(1, 1), "界", ground(Color::Red))?;
        let tick = Duration::from_millis(100);
        buf.set_motion(Rect::new(1, 1, 2, 1), |point| MotionStyle::Paint {
            fg: Paint::Solid(Color::White),
            bg: Paint::animated(Animation::blink(Color::Red, Color::Blue, tick, tick)),
            attrs: AttrSet::default(),
            rect,
            point,
            coverage: None,
        });
        buf.put(Point::new(5, 1), 'a', ground(Color::AnsiValue(71)))?;
        buf.put(
            Point::new(5, 3),
            'b',
            ground(Color::Rgb {
                r: 32,
                g: 48,
                b: 64,
            }),
        )?;
        buf.put(Point::new(2, 3), 'c', ground(Color::Magenta))?;
        paint(&mut buf, |r| {
            let outline = r.outline(rect, [Some(96); 4]);
            r.fill("", rect, ' ').unwrap();
            sides(r, outline, rect, FOCUS, false);
        });
        buf.compose_borders(Default::default(), |_, _| false);
        assert_eq!(buf.borders[&9].outside, Some(Outside::Palette(9)));
        assert_eq!(buf.borders[&12].outside, Some(Outside::Palette(71)));
        assert_eq!(buf.borders[&26].outside, Some(Outside::Rgb(32, 48, 64)));
        assert_eq!(buf.borders[&23].outside, Some(Outside::Palette(13)));
        assert!(buf.motion.is_empty() && buf.has_motion());
        let start = MotionClocks::at(Instant::now());
        let later = MotionClocks {
            now: start.now + tick,
            ..start
        };
        let mut emitted = buf.clone();
        emitted.apply_motion(&start);
        assert_eq!(buf.next_motion_change(&start, tick), Some(later.now));
        assert!(buf.motion_differs(&emitted, &later));
        let mut grid = BorderReceiver::new(&buf);
        emitted.emit(&mut grid)?;
        grid.clear_log();
        buf.apply_motion(&later);
        assert!(!buf.motion_differs(&buf, &later));
        assert_eq!(buf.borders[&9].outside, Some(Outside::Palette(12)));
        buf.emit_diff(&emitted, &mut grid)?;
        grid.verify(&buf)?;
        assert!(grid.text_runs.is_empty());
        assert_eq!(grid.commands.len(), 1);
        assert_eq!(grid.commands[0].0, Point::new(2, 1));
        let size = buf.size;
        let spare =
            TermBuf::reuse_with_limits(Some(buf), size, ' ', def_style(), RenderLimits::default())?;
        assert!(!spare.has_motion() && spare.borders.is_empty());
        Ok(())
    }

    #[test]
    fn border_image_cutout_squares_only_its_own_corner_and_preserves_the_id() -> Result<()> {
        let mut buf = buf_from_rows(&["....."; 4]);
        let placeholder = ResolvedStyle::new(
            Color::Rgb {
                r: 11,
                g: 22,
                b: 33,
            },
            Color::Black,
            AttrSet::default(),
        );
        buf.put_placeholder(Point::ZERO, '\u{305}', '\u{305}', placeholder)?;
        let saved = buf.cells.clone();
        paint(&mut buf, |r| {
            draw(r, Rect::new(0, 0, 5, 4), BASIC, false);
        });
        buf.compose_borders(Default::default(), |_, _| false);
        assert_eq!(buf.cells, saved);
        for (index, joint) in [(0, 0), (4, 2), (19, 4), (15, 8)] {
            assert_eq!(buf.borders[&index].joints, joint);
        }
        assert_eq!(buf.borders[&0].outside, None);
        assert_eq!(buf.borders[&0].segments[0].unwrap().layer, Layer::Above);
        assert_eq!(buf.borders[&1].segments[0].unwrap().layer, Layer::Below);
        Ok(())
    }

    #[test]
    fn centered_arcs_keep_their_image_side_visible_on_all_four_corners() -> Result<()> {
        for (x, y, index, mask, segment) in [
            (0, 1, 6, 1, 0),
            (4, 1, 8, 2, 1),
            (4, 3, 18, 4, 5),
            (0, 3, 16, 8, 4),
        ] {
            let mut buf = buf_from_rows(&["....."; 5]);
            paint(&mut buf, |r| {
                draw(r, Rect::new(1, 1, 3, 3), BASIC, false);
            });
            buf.put_placeholder(Point::new(x, y), '\u{305}', '\u{305}', def_style())?;
            buf.compose_borders(Default::default(), |_, _| false);
            let set = &buf.borders[&index];
            assert_eq!(set.joints, mask);
            assert_eq!(set.segments[segment].unwrap().layer, Layer::Above);
            assert_eq!(set.segments[segment ^ 1].unwrap().layer, Layer::Below);
        }
        Ok(())
    }

    #[test]
    fn border_controls_and_shared_edges_above_images_preserve_the_text_layer_elsewhere()
    -> Result<()> {
        let mut buf = buf_from_rows(&["........"; 5]);
        paint(&mut buf, |r| {
            draw(r, Rect::new(1, 1, 3, 3), FOCUS, false);
            draw(r, Rect::new(4, 1, 3, 3), BASIC, false);
        });
        // The focused winner stays on the left, but a child paints a
        // placeholder on its right after both outlines have been declared.
        buf.put_placeholder(Point::new(4, 2), '\u{305}', '\u{305}', def_style())?;
        buf.compose_borders(Default::default(), |_, _| false);
        let divider = buf.borders[&19].segments[2].unwrap();
        assert_eq!(divider.placement, Placement::Centered);
        assert_eq!(divider.layer, Layer::Above);
        assert_eq!(buf.borders[&11].segments[2].unwrap().layer, Layer::Below);
        let gutters = panes([0, 1, 2], 1, true);
        assert_eq!(
            gutters.borders[&11].segments[2].unwrap().layer,
            Layer::Above
        );
        assert_eq!(gutters.borders[&1].segments[0].unwrap().layer, Layer::Below);
        Ok(())
    }

    #[test]
    fn border_tiny_boxes_share_radius_and_conflicting_samples_cancel() {
        let mut buf = buf_from_rows(&["."]);
        let rect = buf.rect();
        paint(&mut buf, |r| {
            let outline = r.outline(rect, [Some(96), Some(80), Some(128), Some(192)]);
            sides(r, outline, rect, BASIC, false);
        });
        buf.compose_borders(Default::default(), |_, _| false);
        assert_eq!(buf.borders[&0].radius, Some(80));
        assert_eq!(buf.borders[&0].joints, 15);

        let mut mixed = buf_from_rows(&["."]);
        paint(&mut mixed, |r| {
            let first = r.outline(rect, [Some(96); 4]);
            r.edge(first, Side::Top, 0..1, BASIC);
            r.edge(first, Side::Left, 0..1, BASIC);
            r.put_cell(
                ResolvedStyle::new(Color::White, Color::Red, AttrSet::default()),
                Point::ZERO,
                ' ',
            )
            .unwrap();
            let second = r.outline(rect, [Some(96); 4]);
            r.edge(second, Side::Right, 0..1, BASIC);
            r.edge(second, Side::Bottom, 0..1, BASIC);
        });
        mixed.compose_borders(Default::default(), |_, _| false);
        assert_eq!(mixed.borders[&0].joints, 0);
        assert!(mixed.borders[&0].outside.is_none());
    }

    #[test]
    fn border_ink_resolves_a_gradient_per_cell_and_animates_independently() {
        let mut buf = buf_from_rows(&["......"; 2]);
        let mut styles = StyleMap::new();
        let tick = Duration::from_millis(100);
        let gradient: Paint = GradientSpec::with_stops(
            0.0,
            vec![
                GradientStop::new(0.0, Color::Red),
                GradientStop::new(1.0, Color::Blue),
            ],
        )
        .into();
        styles
            .rules()
            .fg("line", gradient)
            .fg(
                "focus",
                Paint::animated(Animation::blink(Color::Blue, Color::Red, tick, tick)),
            )
            .apply();
        let rect = buf.rect();
        let mut manager = StyleManager::new();
        let mut r = Render::new(&styles, &mut manager, &mut buf, rect, Point::ZERO);
        let outline = r.outline(rect, [None; 4]);
        r.edge(outline, Side::Top, 0..6, BASIC);
        r.edge(outline, Side::Bottom, 0..6, FOCUS);
        buf.compose_borders(Default::default(), |_, _| false);
        assert_ne!(
            buf.borders[&0].segments[0].unwrap().color,
            buf.borders[&5].segments[0].unwrap().color
        );
        assert!(buf.has_motion());
        let start = MotionClocks::at(Instant::now());
        let later = MotionClocks {
            now: start.now + tick,
            ..start
        };
        buf.apply_motion(&start);
        let first = buf.clone();
        assert!(buf.motion_differs(&first, &later));
        buf.apply_motion(&later);
        assert_ne!(buf.borders[&6], first.borders[&6]);
        assert_eq!(buf.cells, first.cells);
    }

    #[test]
    fn border_blank_preserves_an_inherited_moving_ground_while_removing_text() -> Result<()> {
        let mut buf = buf_from_rows(&["abcde"]);
        let ground = ResolvedStyle::new(Color::White, Color::Yellow, AttrSet::default());
        buf.put_grapheme(Point::new(1, 0), "界", ground)?;
        let tick = Duration::from_millis(100);
        let rect = Rect::new(1, 0, 2, 1);
        buf.set_motion(rect, |point| MotionStyle::Paint {
            fg: Paint::Solid(Color::White),
            bg: Paint::animated(Animation::blink(Color::Yellow, Color::Blue, tick, tick)),
            attrs: AttrSet::default(),
            rect,
            point,
            coverage: None,
        });
        paint(&mut buf, |r| r.blank(rect).unwrap());
        assert_eq!(buf.screen_text(), "a  de");
        assert_eq!(buf.cells[2].style.bg, Color::Yellow);
        let start = MotionClocks::at(Instant::now());
        buf.apply_motion(&MotionClocks {
            now: start.now + tick,
            ..start
        });
        assert_eq!(buf.cells[1].style.bg, Color::Blue);
        assert_eq!(buf.cells[2].style.bg, Color::Blue);
        buf.validate_canonical()
    }

    #[test]
    fn border_capture_and_motion_follow_the_negotiated_features() {
        use crate::input::mouse::FrameFeatures;

        let mut scene = buf_from_rows(&["......"; 4]);
        let mut styles = StyleMap::new();
        let tick = Duration::from_millis(100);
        let animated = Paint::animated(Animation::blink(Color::Blue, Color::Yellow, tick, tick));
        styles
            .rules()
            .fg("focus", animated.clone())
            .bg("moving", animated)
            .apply();
        let area = scene.rect();
        let mut manager = StyleManager::new();
        let mut r = Render::new(&styles, &mut manager, &mut scene, area, Point::ZERO);
        r.fill("moving", area, 'x').unwrap();
        let first = Rect::new(0, 0, 3, 4);
        let second = Rect::new(3, 0, 3, 4);
        let left = r.outline(first, [Some(96); 4]);
        let right = r.outline(second, [Some(96); 4]);
        r.fill("", area, ' ').unwrap();
        sides(
            &mut r,
            left,
            first,
            EdgeStroke {
                pattern: Pattern::Dotted,
                ..FOCUS
            },
            false,
        );
        sides(
            &mut r,
            right,
            second,
            EdgeStroke { width: 64, ..BASIC },
            false,
        );
        let limited = FrameFeatures {
            color: false,
            style: false,
            priority: false,
            radius: false,
            ..Default::default()
        };
        let mut mono = scene.clone();
        mono.compose_borders(limited, |_, _| false);
        assert!(!mono.has_motion());
        let divider = mono.borders[&9].segments[6].unwrap();
        assert_eq!(divider.width, 48);
        for run in mono.capture().borders {
            assert_eq!(run.stroke.color, Ink::Foreground);
            assert_eq!(run.stroke.style, itty_protocol::Style::Solid);
            assert_eq!(run.stroke.priority, 0);
            assert_eq!(run.radius, None);
            if run.joints != 0 {
                assert_eq!(run.outside, Some(Outside::Default));
            }
        }
        assert_eq!(mono.borders[&0].joints, 1);
        for features in [
            FrameFeatures {
                outside: false,
                ..limited
            },
            FrameFeatures {
                round: false,
                ..limited
            },
        ] {
            let mut square = scene.clone();
            square.compose_borders(features, |_, _| false);
            assert!(
                square
                    .borders
                    .values()
                    .all(|set| set.joints == 0 && set.outside.is_none() && set.radius.is_none())
            );
            assert!(!square.has_motion());
        }
        scene.compose_borders(Default::default(), |_, _| false);
        assert!(scene.has_motion());
    }
}
