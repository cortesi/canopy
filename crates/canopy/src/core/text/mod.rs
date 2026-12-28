mod span;

use std::{borrow::Cow, iter::repeat_n, ops::Range};

pub use span::{Span, SpanLine};
use textwrap::{
    WordSeparator, WordSplitter, WrapAlgorithm, core::Word, word_splitters,
    wrap_algorithms::Penalties,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Return whether `s` is printable ASCII, which is one grapheme and one
/// column per byte. The check is a byte scan, so the common case avoids
/// grapheme segmentation.
#[inline]
pub fn printable_ascii(s: &str) -> bool {
    s.bytes()
        .all(|byte| byte.is_ascii_graphic() || byte == b' ')
}

/// Return whether a grapheme boundary falls between bytes `a` and `b`
/// whatever surrounds them: both are ASCII, and they are not CR LF.
fn ascii_boundary(a: u8, b: u8) -> bool {
    a.is_ascii() && b.is_ascii() && !(a == b'\r' && b == b'\n')
}

/// The extended grapheme clusters of a string, from [`graphemes`].
///
/// An ASCII byte before another ASCII byte is a cluster of its own, so only
/// the stretches around other characters go through Unicode segmentation.
pub struct Graphemes<'a> {
    /// Text after the current stretch.
    rest: &'a str,
    /// Clusters of the current stretch, which ends at a boundary.
    stretch: unicode_segmentation::Graphemes<'a>,
}

impl<'a> Iterator for Graphemes<'a> {
    type Item = &'a str;

    #[inline]
    fn next(&mut self) -> Option<&'a str> {
        if let Some(grapheme) = self.stretch.next() {
            return Some(grapheme);
        }
        let bytes = self.rest.as_bytes();
        let first = *bytes.first()?;
        let end = if bytes.get(1).is_none_or(|&next| ascii_boundary(first, next)) {
            1
        } else {
            (2..bytes.len())
                .find(|&at| ascii_boundary(bytes[at - 1], bytes[at]))
                .unwrap_or(bytes.len())
        };
        let (head, tail) = self.rest.split_at(end);
        self.rest = tail;
        if end == 1 {
            return Some(head);
        }
        self.stretch = head.graphemes(true);
        self.stretch.next()
    }
}

/// Split `s` into extended grapheme clusters, as
/// `UnicodeSegmentation::graphemes(s, true)` does, but faster for text that
/// is mostly ASCII.
pub fn graphemes(s: &str) -> Graphemes<'_> {
    Graphemes {
        rest: s,
        stretch: "".graphemes(true),
    }
}

/// Split `s` into extended grapheme clusters with their byte offsets, as
/// `UnicodeSegmentation::grapheme_indices(s, true)` does, but faster for
/// text that is mostly ASCII.
pub fn grapheme_indices(s: &str) -> impl Iterator<Item = (usize, &str)> {
    graphemes(s).map(move |grapheme| (grapheme.as_ptr() as usize - s.as_ptr() as usize, grapheme))
}

/// Return what a window of `max` display columns shows of `s`, from column
/// `start` on, and the columns that it takes.
///
/// A wide character that the start of the window cuts leaves its visible
/// column blank, so the text after it keeps its column. One that the end of
/// the window cuts is left out, so the result can be a column narrower than
/// the window.
pub fn slice_by_columns(s: &str, start: usize, max: usize) -> (Cow<'_, str>, usize) {
    let (blank, shown, width) = window(s, start, max);
    let shown = &s[shown];
    if blank == 0 {
        return (Cow::Borrowed(shown), width);
    }
    let shown = format!("{:blank$}{shown}", "");
    (Cow::Owned(shown), blank + width)
}

/// Return the bytes of the characters that lie whole in a window of `max`
/// display columns of `s` from column `start` on, and their width. Before them
/// comes the number of blank columns that a wide character cut by the start
/// leaves in the window.
///
/// A character of no width at an edge of the window is outside it, so the
/// bytes need not reach the start or the end of `s`.
fn window(s: &str, start: usize, max: usize) -> (usize, Range<usize>, usize) {
    if printable_ascii(s) {
        let start = start.min(s.len());
        let end = start.saturating_add(max).min(s.len());
        return (0, start..end, end - start);
    }

    let mut graphemes = grapheme_indices(s).peekable();
    let mut column = 0;
    // A grapheme that ends at or before the start column is out of the
    // window, and so is one that straddles it.
    while let Some((_, grapheme)) = graphemes.peek() {
        let end = column + grapheme_width(grapheme);
        if column >= start && end > start {
            break;
        }
        column = end;
        graphemes.next();
    }
    let blank = column.saturating_sub(start).min(max);
    let first = graphemes.peek().map_or(s.len(), |(at, _)| *at);
    let (mut last, mut width) = (first, 0);
    for (at, grapheme) in graphemes {
        let next = width + grapheme_width(grapheme);
        if blank + width == max || blank + next > max {
            break;
        }
        (last, width) = (at + grapheme.len(), next);
    }
    (blank, first..last, width)
}

/// Return the display width of a grapheme cluster, capped at terminal cell
/// widths.
#[inline]
pub fn grapheme_width(grapheme: &str) -> usize {
    if let [byte] = grapheme.as_bytes()
        && (byte.is_ascii_graphic() || *byte == b' ')
    {
        return 1;
    }
    unicode_grapheme_width(grapheme)
}

/// Return the display width of a grapheme that is not one printable ASCII
/// character.
fn unicode_grapheme_width(grapheme: &str) -> usize {
    if grapheme.is_empty() {
        return 0;
    }
    UnicodeWidthStr::width(grapheme).min(2)
}

/// Expand tabs into spaces using the configured tab stop.
pub fn expand_tabs(s: &str, tab_stop: usize) -> Cow<'_, str> {
    if !s.contains('\t') {
        return Cow::Borrowed(s);
    }
    let mut out = String::new();
    let mut col = 0usize;
    for grapheme in s.graphemes(true) {
        if grapheme == "\t" {
            let width = tab_width(col, tab_stop);
            out.extend(repeat_n(' ', width));
            col = col.saturating_add(width);
            continue;
        }
        if grapheme == "\n" || grapheme == "\r" || grapheme == "\r\n" {
            out.push_str(grapheme);
            col = 0;
            continue;
        }
        out.push_str(grapheme);
        col = col.saturating_add(grapheme_width(grapheme));
    }
    Cow::Owned(out)
}

/// Compute the width of the next tab from the provided column.
pub fn tab_width(column: usize, tab_stop: usize) -> usize {
    let tab_stop = tab_stop.max(1);
    tab_stop - column % tab_stop
}

/// Return the terminal cells `s` occupies, saturating at `u32::MAX`.
///
/// This is the one width measure: layout, measurement, and painting agree on
/// it because it counts grapheme widths as rendering does.
pub fn width(s: &str) -> u32 {
    u32::try_from(cells(s)).unwrap_or(u32::MAX)
}

/// Return the cells one grapheme occupies at `column`, expanding a tab to the
/// next multiple of `tab_stop`.
pub fn cell_width(grapheme: &str, column: usize, tab_stop: usize) -> usize {
    if grapheme == "\t" {
        tab_width(column, tab_stop)
    } else {
        grapheme_width(grapheme)
    }
}

/// Return the terminal cells `s` occupies.
fn cells(s: &str) -> usize {
    if printable_ascii(s) {
        return s.len();
    }
    graphemes(s).map(grapheme_width).sum()
}

/// Which end of a string a truncation drops when it does not fit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Truncate {
    /// Drop the tail, which is how ordinary text reads.
    #[default]
    End,
    /// Drop the head, which keeps the last components of a path visible.
    Start,
}

impl Truncate {
    /// Return `s` cut to `budget` columns at this end.
    pub fn apply(self, s: &str, budget: usize) -> Cow<'_, str> {
        match self {
            Self::End => truncate_end(s, budget),
            Self::Start => truncate_start(s, budget),
        }
    }
}

/// Marker standing in for the text a truncation removed.
const ELLIPSIS: &str = "…";

/// Marker before a kept tail. `…` has ambiguous East Asian width, so a
/// terminal may give it two cells, and many fonts draw its glyph past its one
/// cell. A blank cell between it and the kept text takes that overflow, so no
/// character is drawn over.
const START_MARKER: &str = "… ";
/// Marker after a kept head, with the same blank cell between them.
const END_MARKER: &str = " …";

/// Return the marker and the kept tail that shorten `s` to `budget` display
/// columns by dropping its head.
///
/// The tail borrows from `s`, so a caller can tell where it starts, as a row
/// that highlights characters of the whole text needs. Text that fits keeps
/// no marker. A budget of one or two columns holds the marker alone, because
/// a character beside it could be drawn over.
#[must_use]
pub fn split_start(s: &str, budget: usize) -> (&'static str, &str) {
    let width = cells(s);
    if width <= budget {
        return ("", s);
    }
    let marker = match budget {
        0 => return ("", &s[s.len()..]),
        1 | 2 => return (ELLIPSIS, &s[s.len()..]),
        _ => START_MARKER,
    };
    // A tail that would start inside a wide grapheme drops it, so the result
    // can be one column narrower than the budget, never wider.
    let tail = budget - cells(marker);
    (marker, &s[window(s, width - tail, tail).1.start..])
}

/// Shorten `s` to `budget` display columns, marking a dropped head.
///
/// Text that already fits is returned as it is, so a caller pays nothing for
/// the common case. The marker keeps the tail visible, which is what a long
/// filesystem path needs: its last components identify it, and its leading
/// ones repeat. See [`split_start`] for the marker.
pub fn truncate_start(s: &str, budget: usize) -> Cow<'_, str> {
    match split_start(s, budget) {
        ("", kept) => Cow::Borrowed(kept),
        (marker, kept) => Cow::Owned(format!("{marker}{kept}")),
    }
}

/// Return the kept head and the marker that shorten `s` to `budget` display
/// columns by dropping its tail.
///
/// The head borrows from `s`, so a caller can tell where it ends, as a cut
/// [`SpanLine`] needs. Text that fits keeps no marker. A budget of
/// one or two columns holds the marker alone, as [`split_start`] describes.
#[must_use]
pub fn split_end(s: &str, budget: usize) -> (&str, &'static str) {
    let width = cells(s);
    if width <= budget {
        return (s, "");
    }
    let marker = match budget {
        0 => return (&s[..0], ""),
        1 | 2 => return (&s[..0], ELLIPSIS),
        _ => END_MARKER,
    };
    let head = budget - cells(marker);
    (&s[..window(s, 0, head).1.end], marker)
}

/// Shorten `s` to `budget` display columns, marking a dropped tail.
///
/// Text that already fits is returned as it is. This is the ordinary
/// direction, for text whose opening identifies it. A blank cell separates
/// the marker from the kept head, as [`split_start`] describes.
pub fn truncate_end(s: &str, budget: usize) -> Cow<'_, str> {
    match split_end(s, budget) {
        (kept, "") => Cow::Borrowed(kept),
        (kept, marker) => Cow::Owned(format!("{kept}{marker}")),
    }
}

/// How [`wrap_with`] breaks text into lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WrapOptions {
    /// Break a word at its hyphens, as `textwrap` does by default.
    pub break_hyphens: bool,
    /// Wrap each line of the text as its own paragraph, so a line break
    /// always starts a new line, and a blank line gives an empty line.
    pub paragraphs: bool,
    /// At most this many lines. The last line of a text that does not fit
    /// ends with ` …`.
    pub max_lines: Option<usize>,
}

impl WrapOptions {
    /// Paragraphs, no hyphen breaks, and no line limit: the form of prose in
    /// a view.
    pub const PROSE: Self = Self {
        break_hyphens: false,
        paragraphs: true,
        max_lines: None,
    };

    /// Hyphen breaks, no paragraphs, and no line limit: the defaults of
    /// `textwrap`.
    pub const PLAIN: Self = Self {
        break_hyphens: true,
        paragraphs: false,
        max_lines: None,
    };
}

/// Wrap `s` at word boundaries to lines of at most `width` columns, as
/// `options` says.
///
/// A `width` of zero counts as one. A word wider than `width` breaks across
/// lines, between graphemes. Widths are those of [`width`], so a grapheme
/// cluster such as an emoji sequence counts as rendering shows it. An empty
/// text gives one empty line, and a trailing line break adds no line. The
/// function does not expand tabs.
#[must_use]
pub fn wrap_with(s: &str, width: u32, options: WrapOptions) -> Vec<String> {
    let width = usize::try_from(width.max(1)).unwrap_or(usize::MAX);
    let splitter = if options.break_hyphens {
        WordSplitter::HyphenSplitter
    } else {
        WordSplitter::NoHyphenation
    };
    let wrap = |text: &str| -> Vec<String> {
        let mut lines = Vec::new();
        for line in text.split('\n') {
            wrap_line(line, width, &splitter, &mut lines);
        }
        lines
    };
    let mut lines: Vec<String> = if options.paragraphs {
        s.lines()
            .flat_map(|line| -> Vec<String> {
                if line.trim().is_empty() {
                    vec![String::new()]
                } else {
                    wrap(line)
                }
            })
            .collect()
    } else {
        // Splitting at line breaks reads a trailing break as the start of an
        // empty line.
        wrap(s.strip_suffix('\n').unwrap_or(s))
    };
    if lines.is_empty() {
        lines.push(String::new());
    }
    if let Some(max) = options.max_lines
        && lines.len() > max
    {
        lines.truncate(max);
        if let Some(last) = lines.last_mut() {
            *last = mark_cut(last, width);
        }
    }
    lines
}

/// Wrap one line without breaks to lines of at most `width` columns, and
/// push them to `out`.
///
/// `textwrap` finds the words, splits them at hyphens, and fits them to lines
/// as `textwrap::wrap` does, but it measures and breaks a word by `char`.
/// Each word here takes its width from [`width`], and a word wider than a
/// line breaks between graphemes.
fn wrap_line(line: &str, width: usize, splitter: &WordSplitter, out: &mut Vec<String>) {
    // A line of fewer bytes than columns fits.
    if line.len() < width {
        out.push(line.trim_end_matches(' ').to_owned());
        return;
    }
    let found = WordSeparator::new().find_words(line);
    let mut words = Vec::new();
    for word in word_splitters::split_words(found, splitter) {
        break_word(word, width, &mut words);
    }
    let algorithm = WrapAlgorithm::OptimalFit(penalties(words.len(), width));
    let mut at = 0;
    for fitted in algorithm.wrap(&words, &[width]) {
        let Some(last) = fitted.last() else {
            out.push(String::new());
            continue;
        };
        // The words lie end to end in `line`.
        let len: usize = fitted
            .iter()
            .map(|word| word.word.len() + word.whitespace.len())
            .sum();
        let mut text = line[at..at + len - last.whitespace.len()].to_owned();
        text.push_str(last.penalty);
        out.push(text);
        at += len;
    }
}

/// Return the penalties of `textwrap`, but with one for overflow that keeps
/// `words` words, each at most `width` columns wide, within the width.
///
/// `textwrap` looks for the lines of the least total cost. A line costs
/// `nline_penalty`, and the square of the gap at its end or, where it is too
/// wide, `overflow_penalty` for each column past the width. By default a column
/// costs 2500, so where a first line would leave a gap of 39 columns or more,
/// the text overflows instead. A terminal cuts off what overflows.
///
/// One word to a line never overflows. It costs at most `nline_penalty` and
/// `width²` for each word, and `short_last_line_penalty` once, which the
/// default overflow penalty exceeds. With that bound added to the default, a
/// single column of overflow costs more than those lines in all, so the lines
/// of the least cost have none. The cost of lines that fit is unchanged, so a
/// text that did not overflow before keeps its lines.
///
/// The one exception is a character wider than the whole width, which takes a
/// line of its own. The sums stay finite, because the penalty saturates.
fn penalties(words: usize, width: usize) -> Penalties {
    let default = Penalties::new();
    let line = width
        .saturating_mul(width)
        .saturating_add(default.nline_penalty);
    Penalties {
        overflow_penalty: line
            .saturating_mul(words)
            .saturating_add(default.overflow_penalty),
        ..default
    }
}

/// Push `word` to `words` with its width in cells, broken between graphemes
/// into pieces of at most `width` columns when it is wider. The last piece
/// keeps the word's whitespace and penalty.
fn break_word<'a>(word: Word<'a>, width: usize, words: &mut Vec<Word<'a>>) {
    let piece = |text: &'a str, cells| Word {
        word: text,
        whitespace: "",
        penalty: "",
        width: cells,
    };
    let mut start = 0;
    let mut used = 0;
    for (at, grapheme) in grapheme_indices(word.word) {
        let cells = grapheme_width(grapheme);
        if used > 0 && used + cells > width {
            words.push(piece(&word.word[start..at], used));
            start = at;
            used = 0;
        }
        used += cells;
    }
    words.push(Word {
        whitespace: word.whitespace,
        penalty: word.penalty,
        ..piece(&word.word[start..], used)
    });
}

/// Wrap `s` with [`WrapOptions::PROSE`].
#[must_use]
pub fn wrap(s: &str, width: u32) -> Vec<String> {
    wrap_with(s, width, WrapOptions::PROSE)
}

/// End `line` with ` …` within `width` columns. A line too narrow for the
/// mark shows as much of `…` as fits.
fn mark_cut(line: &str, width: usize) -> String {
    let mark = cells(END_MARKER);
    if width < mark {
        return ELLIPSIS.to_owned();
    }
    let (_, head, _) = window(line, 0, width - mark);
    format!("{}{END_MARKER}", &line[head])
}

#[cfg(test)]
mod tests {
    use std::str;

    use proptest::prelude::*;

    use super::*;

    #[test]
    fn grapheme_width_matches_unicode_width() {
        for byte in 0..=127u8 {
            let encoded = [byte];
            let text = str::from_utf8(&encoded).unwrap();
            assert_eq!(grapheme_width(text), UnicodeWidthStr::width(text).min(2));
        }
        for text in ["", "ab", "界", "e\u{301}", "\u{301}", "👩‍💻", "\r\n"] {
            assert_eq!(grapheme_width(text), UnicodeWidthStr::width(text).min(2));
        }
    }

    #[test]
    fn graphemes_split_as_unicode_segmentation_does() {
        let pieces = [
            "a",
            " ",
            "\r",
            "\n",
            "\t",
            "e\u{301}",
            "\u{301}",
            "界",
            "👩\u{200d}💻",
            "🇦🇺",
            "🇳🇿",
            "\u{600}",
            "\u{1100}\u{1161}",
            "\u{200d}",
            "#\u{fe0f}\u{20e3}",
            "\u{903}",
        ];
        // Every string of up to three pieces, so each pair meets at each side.
        for a in pieces {
            for b in pieces {
                for c in pieces {
                    let text = format!("x{a}{b}{c}y{a}");
                    let fast: Vec<_> = graphemes(&text).collect();
                    let slow: Vec<_> = text.graphemes(true).collect();
                    assert_eq!(fast, slow, "{text:?}");
                }
            }
        }
    }

    #[test]
    fn display_width_matches_the_slow_path() {
        for text in ["", "plain ascii", "a界b", "A👩‍💻B", "café", "line\r"] {
            let slow: usize = text.graphemes(true).map(grapheme_width).sum();
            assert_eq!(cells(text), slow, "{text:?}");
        }
    }

    #[test]
    fn a_slice_shows_the_columns_of_its_window() {
        for (text, start, max, shown) in [
            ("abcdef", 2, 3, "cde"),
            ("abc", 5, 3, ""),
            ("abc", 1, 0, ""),
            ("", 0, 3, ""),
            ("a界b", 0, 3, "a界"),
            ("a界b", 1, 2, "界"),
            ("a界b", 3, 2, "b"),
            // The end cuts the wide character, which goes.
            ("a界b", 0, 2, "a"),
            // The start cuts it, and its visible column is blank.
            ("a界b", 2, 1, " "),
            ("a界b", 2, 2, " b"),
            ("a界", 2, 4, " "),
            ("界界x", 1, 2, " "),
            ("界界x", 1, 3, " 界"),
            ("界", 1, 0, ""),
            ("界", 2, 4, ""),
            // One grapheme of several characters is one unit.
            ("A👩\u{200d}💻B", 0, 3, "A👩\u{200d}💻"),
            ("A👩\u{200d}💻B", 1, 2, "👩\u{200d}💻"),
            ("A👩\u{200d}💻B", 2, 2, " B"),
            // A combining mark stays with its character.
            ("e\u{301}xy", 0, 1, "e\u{301}"),
            ("e\u{301}xy", 1, 1, "x"),
        ] {
            let expected = (Cow::Borrowed(shown), cells(shown));
            assert_eq!(
                slice_by_columns(text, start, max),
                expected,
                "{text:?} {start} {max}"
            );
        }
    }

    #[test]
    fn expand_tabs_respects_default_width() {
        assert_eq!(expand_tabs("a\tb", 4), "a   b");
        assert_eq!(expand_tabs("\t", 4), "    ");
    }

    #[test]
    fn expand_tabs_resets_column_on_newlines() {
        assert_eq!(expand_tabs("a\tb\nc\td", 4), "a   b\nc   d");
        assert_eq!(expand_tabs("a\tb\r\nc\td", 4), "a   b\r\nc   d");
    }

    #[test]
    fn expand_tabs_handles_wide_graphemes() {
        assert_eq!(expand_tabs("界\tb", 4), "界  b");
    }

    #[test]
    fn standalone_zero_width_graphemes_remain_zero_width() {
        assert_eq!(grapheme_width("\u{0301}"), 0);
    }

    #[test]
    fn truncation_keeps_text_that_already_fits() {
        for budget in [4, 5, 99] {
            assert_eq!(truncate_start("abcd", budget), "abcd");
            assert_eq!(truncate_end("abcd", budget), "abcd");
        }
        // An exact fit must not gain a marker.
        assert_eq!(truncate_start("界界", 4), "界界");
        assert_eq!(truncate_end("界界", 4), "界界");
    }

    #[test]
    fn truncation_marks_the_end_it_dropped() {
        assert_eq!(truncate_start("/usr/local/bin", 6), "… /bin");
        assert_eq!(truncate_end("/usr/local/bin", 6), "/usr …");
        assert_eq!(
            split_start("/usr/local/bin", 6),
            ("… ", "/bin"),
            "the kept tail borrows from the text"
        );
        // A blank cell always separates the marker from kept text, so one or
        // two columns hold the marker alone, and none hold nothing.
        for budget in [1, 2] {
            assert_eq!(truncate_start("abcd", budget), "…");
            assert_eq!(truncate_end("abcd", budget), "…");
        }
        assert_eq!(truncate_start("abcd", 0), "");
        assert_eq!(truncate_end("abcd", 0), "");
    }

    #[test]
    fn truncation_never_exceeds_its_budget_on_wide_graphemes() {
        // A budget that splits a wide grapheme drops it rather than overrun.
        for budget in 1..=8 {
            for text in ["a界b界c", "A👩‍💻B", "界界界"] {
                assert!(
                    cells(&truncate_start(text, budget)) <= budget,
                    "truncate_start({text:?}, {budget}) overran its budget"
                );
                assert!(
                    cells(&truncate_end(text, budget)) <= budget,
                    "truncate_end({text:?}, {budget}) overran its budget"
                );
            }
        }
        // "a界b界c" is seven columns, so a budget of four leaves two for the
        // tail after the marker and its blank. Those two columns start inside
        // the last wide grapheme, which is dropped rather than split, so the
        // result spends one column less than it was given. Keeping the
        // grapheme would fit here, but only by measuring back from the end,
        // and a result narrower than its budget is what the budget promises.
        assert_eq!(truncate_start("a界b界c", 4), "… c");
        assert_eq!(truncate_end("a界b界c", 4), "a …");
    }

    /// A caller finds the cut from the length of the kept text, so the text
    /// reaches the end of the whole, whatever stands there.
    #[test]
    fn a_kept_end_holds_its_characters_of_no_width() {
        assert_eq!(
            split_start("abcdef\u{200b}", 4),
            ("… ", "ef\u{200b}"),
            "a zero width space ends the text"
        );
        assert_eq!(
            split_end("\u{feff}abcdef", 4),
            ("\u{feff}ab", " …"),
            "a byte order mark starts the text"
        );
    }

    #[test]
    fn prose_wraps_at_words_and_keeps_its_paragraphs() {
        assert_eq!(
            wrap("the store needs a reset\n\nreset it", 12),
            ["the store", "needs a", "reset", "", "reset it"]
        );
        // A path breaks after a slash, and a word wider than the width
        // breaks inside the word.
        assert_eq!(wrap("/a/very/long/path", 8), ["/a/very/", "long/", "path"]);
        assert_eq!(wrap("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        // A hyphen is no break point unless the word is too wide.
        assert_eq!(
            wrap("verber-store.v31 is old", 18),
            ["verber-store.v31", "is old"]
        );
        assert_eq!(wrap("", 10), [""]);
    }

    #[test]
    fn a_line_limit_ends_a_cut_text_with_a_mark() {
        let limit = |max| WrapOptions {
            max_lines: Some(max),
            ..WrapOptions::PROSE
        };
        assert_eq!(wrap_with("short", 10, limit(3)), ["short"]);
        assert_eq!(
            wrap_with("one two three four", 9, limit(3)),
            ["one two", "three", "four"]
        );
        assert_eq!(
            wrap_with("one two three four five six", 9, limit(2)),
            ["one two", "three …"]
        );
        assert_eq!(
            wrap_with("abcdefghijkl", 5, limit(3)),
            ["abcde", "fghij", "kl"]
        );
        assert_eq!(wrap_with("", 5, limit(3)), [""]);
        assert_eq!(wrap_with("one two", 5, limit(0)), [] as [String; 0]);
        // A full last line gives up its tail to the mark.
        assert_eq!(wrap_with("abcdefghij", 5, limit(1)), ["abc …"]);
        // A line too narrow for the mark shows the ellipsis alone.
        assert_eq!(wrap_with("abc", 1, limit(1)), ["…"]);
    }

    #[test]
    fn edge_widths_and_line_breaks() {
        assert_eq!(wrap("ab", 0), ["a", "b"], "a zero width counts as one");
        assert_eq!(wrap("one\n", 10), ["one"], "a trailing break adds no line");
        assert_eq!(wrap("one\n\n", 10), ["one", ""]);
        assert_eq!(wrap("one\n  \ntwo", 10), ["one", "", "two"]);
        let text = WrapOptions::PLAIN;
        assert_eq!(wrap_with("one\n", 10, text), ["one"]);
        assert_eq!(wrap_with("one\n\n", 10, text), ["one", ""]);
        assert_eq!(wrap_with("", 10, text), [""]);
        assert_eq!(wrap_with("well-known", 6, text), ["well-", "known"]);
    }

    #[test]
    fn wide_characters_wrap_by_cells() {
        assert_eq!(wrap("日本語 です", 6), ["日本語", "です"]);
        assert_eq!(wrap("日本語", 4), ["日本", "語"]);
        let limit = WrapOptions {
            max_lines: Some(1),
            ..WrapOptions::PROSE
        };
        assert_eq!(wrap_with("日本語 です", 6, limit), ["日本 …"]);
    }

    #[test]
    fn a_character_wider_than_the_line_takes_a_line_of_its_own() {
        assert_eq!(wrap("中文", 1), ["中", "文"]);
        assert_eq!(wrap("a 中b", 2), ["a", "中", "b"]);
    }

    #[test]
    fn a_grapheme_cluster_wraps_whole_at_its_rendered_width() {
        let coder = "\u{1f469}\u{200d}\u{1f4bb}";
        assert_eq!(
            wrap(&format!("a{coder}b"), 3),
            [format!("a{coder}"), "b".into()]
        );
        assert_eq!(
            wrap(&format!("{coder} {coder}"), 5),
            [format!("{coder} {coder}")]
        );
        assert_eq!(
            wrap("e\u{301}e\u{301}e\u{301}", 2),
            ["e\u{301}e\u{301}", "e\u{301}"]
        );
    }

    /// Wrap `s` without a line limit as [`wrap_with`] does, but under the
    /// default penalties of `textwrap`, which let a line overflow by a few
    /// columns before they leave one almost empty.
    fn default_wrap(s: &str, width: u32, options: WrapOptions) -> Vec<String> {
        let width = width as usize;
        let splitter = if options.break_hyphens {
            WordSplitter::HyphenSplitter
        } else {
            WordSplitter::NoHyphenation
        };
        let mut lines = Vec::new();
        for line in s.strip_suffix('\n').unwrap_or(s).split('\n') {
            if options.paragraphs && line.trim().is_empty() {
                lines.push(String::new());
                continue;
            }
            let found = WordSeparator::new().find_words(line);
            let mut words = Vec::new();
            for word in word_splitters::split_words(found, &splitter) {
                break_word(word, width, &mut words);
            }
            for fitted in WrapAlgorithm::new().wrap(&words, &[width]) {
                let mut text: String = fitted
                    .iter()
                    .flat_map(|word| [word.word, word.whitespace])
                    .collect();
                let blanks = fitted.last().map_or(0, |word| word.whitespace.len());
                text.truncate(text.len() - blanks);
                lines.push(text);
            }
        }
        lines
    }

    /// Return whether `line` fits `width` columns, or is one character that no
    /// line of that width can hold.
    fn fits(line: &str, width: u32) -> bool {
        let shown = || graphemes(line).filter(|grapheme| grapheme_width(grapheme) > 0);
        super::width(line) <= width || (width == 1 && shown().count() == 1)
    }

    #[test]
    fn a_line_never_overflows_to_save_an_almost_empty_one() {
        // Opening brackets take two columns each and make one word.
        let (x, wide) = (|n| "x".repeat(n), |n| "「".repeat(n));
        // By default `textwrap` puts each text in one line, which is too wide
        // by one column to four: a gap of 39 columns costs as much as one, of
        // 64 as two, of 81 as three, and of 95 as four.
        for (first, long, width) in [
            (" ", x(39), 39),
            ("a ", x(39), 40),
            ("a ", x(40), 41),
            ("  ", x(64), 64),
            ("a ", x(65), 65),
            ("   ", x(81), 81),
            ("a  ", x(82), 82),
            ("a   ", x(96), 96),
            ("  ", wide(19), 39),
            ("a ", wide(20), 41),
            ("a  ", wide(32), 65),
            ("a  ", wide(41), 82),
        ] {
            let text = format!("{first}{long}");
            for options in [WrapOptions::PROSE, WrapOptions::PLAIN] {
                let lines = wrap_with(&text, width, options);
                assert_eq!(lines, [first.trim_end(), &long], "width {width}: {text:?}");
                assert!(lines.iter().all(|line| super::width(line) <= width));
            }
        }
        // A hyphen is such a break too.
        assert_eq!(
            wrap_with(&format!("a-{}", x(40)), 41, WrapOptions::PLAIN),
            ["a-".to_owned(), x(40)]
        );
    }

    /// Texts and the width to wrap them to. Their words take a few columns or
    /// nearly a whole line.
    fn wrap_cases() -> impl Strategy<Value = (String, u32)> {
        (1u32..=130).prop_flat_map(|columns| {
            let long = columns.saturating_sub(4).max(1)..=columns + 3;
            let unit = prop::sample::select(vec!["x", "界", "「", "e\u{301}", "ab-", "x\u{200b}"]);
            let word = (prop_oneof![2 => 1..=8u32, 1 => long], unit)
                .prop_map(|(cells, unit)| unit.repeat(cells.div_ceil(super::width(unit)) as usize));
            let gap = prop::sample::select(vec![" ", " ", " ", "  ", "    ", "-", "\n", "\n \n"]);
            (prop::collection::vec((gap.clone(), word), 0..12), gap).prop_map(
                move |(words, end)| {
                    let text = words.iter().flat_map(|(gap, word)| [*gap, word]);
                    (text.chain([end]).collect(), columns)
                },
            )
        })
    }

    proptest! {
        #[test]
        fn wrapped_lines_fit_and_keep_the_text(
            (text, columns) in wrap_cases(),
            max in 0usize..6,
        ) {
            for options in [WrapOptions::PROSE, WrapOptions::PLAIN] {
                let lines = wrap_with(&text, columns, options);
                let mut rest = text.as_str();
                for line in &lines {
                    prop_assert!(fits(line, columns), "{line:?}");
                    // Only the blanks and breaks between two lines go.
                    let at = rest.find(line.as_str());
                    let (gap, found) = rest.split_at(at.unwrap_or(rest.len()));
                    prop_assert!(at.is_some() && gap.trim_matches([' ', '\n']).is_empty());
                    rest = &found[line.len()..];
                }
                prop_assert!(rest.trim_matches([' ', '\n']).is_empty(), "{rest:?}");

                // Lines that fit under the default penalties stay as they are.
                let before = default_wrap(&text, columns, options);
                if before.iter().all(|line| fits(line, columns)) {
                    prop_assert_eq!(&lines, &before);
                }

                let limit = WrapOptions { max_lines: Some(max), ..options };
                let cut = wrap_with(&text, columns, limit);
                prop_assert!(cut.iter().all(|line| fits(line, columns)), "{cut:?}");
                prop_assert_eq!(cut.len(), lines.len().min(max));
                let whole = if lines.len() > max { max.saturating_sub(1) } else { max };
                prop_assert!(cut.iter().take(whole).eq(lines.iter().take(whole)));
            }
        }
    }
}
