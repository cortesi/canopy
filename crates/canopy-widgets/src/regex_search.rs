//! One engine that finds a query in text as ripgrep does, and the ranges that
//! its matches highlight.
//!
//! A view that searches what it shows takes a [`SearchQuery`], as
//! [`view_search`](crate::view_search) describes. An application that searches
//! files compiles the same query into a [`CompiledQuery`], and runs its
//! [matcher](CompiledQuery::matcher) in `grep-searcher`, so a result list and
//! the view that shows a result match alike. [`match_ranges`] finds the matches
//! in a text of its own.

use std::{error::Error as StdError, fmt, iter, ops::Range};

use canopy::ScriptEnum;
use grep_matcher::Matcher as _;
pub use grep_regex::RegexMatcher;
use grep_regex::RegexMatcherBuilder;

use crate::{
    table::{CellRange, TableData},
    text_buffer::{TextPosition, TextRange},
};

/// How a query reads its text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ScriptEnum)]
pub enum SearchMode {
    /// Find the text as it stands.
    #[default]
    Literal,
    /// Find what the text matches as a ripgrep expression, in the syntax of
    /// `grep-regex`.
    Regex,
}

/// How a query matches the case of letters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ScriptEnum)]
pub enum SearchCase {
    /// Match case.
    #[default]
    Sensitive,
    /// Ignore case.
    Insensitive,
    /// Match case only when the query has an uppercase letter. Only literal
    /// letters count, so an escape such as `\S` leaves a lowercase expression
    /// ignoring case.
    Smart,
}

/// What to find: a text or a ripgrep expression, and how it matches case. An
/// empty text finds nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchQuery {
    /// The text or the expression.
    pub text: String,
    /// Which of the two the text is.
    pub mode: SearchMode,
    /// How the query matches case.
    pub case: SearchCase,
}

impl SearchQuery {
    /// Find `text` as it stands, with its case.
    pub fn literal(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            mode: SearchMode::Literal,
            case: SearchCase::Sensitive,
        }
    }

    /// Find the ripgrep expression `text`, and match case only if it has an
    /// uppercase letter.
    pub fn regex(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            mode: SearchMode::Regex,
            case: SearchCase::Smart,
        }
    }
}

/// The longest query, in bytes.
pub const QUERY_LIMIT: usize = 4096;

/// Why a query cannot run. It displays as the reason, in one line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchError {
    /// The text is no valid expression, for a reason such as `unclosed group`.
    Syntax(String),
    /// The text is no query that runs, whatever it says, such as one over
    /// [`QUERY_LIMIT`].
    Refused(String),
}

impl fmt::Display for SearchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(reason) | Self::Refused(reason) => f.write_str(reason),
        }
    }
}

impl StdError for SearchError {}

impl SearchError {
    /// Read the `message` of `grep-regex` about an expression that does not
    /// compile.
    ///
    /// The message of a parse error spans lines: the expression as
    /// `grep-regex` wraps it, a caret under the fault, and a last line that
    /// reads `error: <reason>`. Only the reason helps beside the field that
    /// holds the expression. Any other message, such as the one about an
    /// expression that is too large, collapses onto one line.
    fn from_message(message: &str) -> Self {
        let last = message.lines().last();
        match last.and_then(|line| line.strip_prefix("error: ")) {
            Some(reason) => Self::Syntax(reason.to_owned()),
            None => Self::Refused(message.split_whitespace().collect::<Vec<_>>().join(" ")),
        }
    }
}

/// A query, ready to run. A clone is cheap.
#[derive(Clone, Debug)]
pub struct CompiledQuery {
    /// The compiled text, or `None` for an empty one.
    matcher: Option<RegexMatcher>,
}

impl CompiledQuery {
    /// Compile `query`.
    ///
    /// This fails for an expression that does not compile, for a text over
    /// [`QUERY_LIMIT`], and for a text with a line break, as a match lies in
    /// one line.
    pub fn new(query: &SearchQuery) -> Result<Self, SearchError> {
        if query.text.len() > QUERY_LIMIT {
            return Err(SearchError::Refused(format!(
                "the query is longer than {QUERY_LIMIT} bytes"
            )));
        }
        if query.text.contains(['\n', '\r']) {
            return Err(SearchError::Refused("the query has a line break".into()));
        }
        if query.text.is_empty() {
            return Ok(Self { matcher: None });
        }
        RegexMatcherBuilder::new()
            .fixed_strings(query.mode == SearchMode::Literal)
            .case_insensitive(query.case == SearchCase::Insensitive)
            .case_smart(query.case == SearchCase::Smart)
            .build(&query.text)
            .map(|matcher| Self {
                matcher: Some(matcher),
            })
            .map_err(|error| SearchError::from_message(&error.to_string()))
    }

    /// Return the matcher, which `grep-searcher` can run over files, or `None`
    /// for an empty query.
    pub fn matcher(&self) -> Option<&RegexMatcher> {
        self.matcher.as_ref()
    }

    /// Yield the matches in `text` in order, one line at a time.
    ///
    /// No match spans lines. A match that is empty, or that cuts a character,
    /// is skipped: it marks a position rather than text worth highlighting.
    pub fn matches<'a>(&'a self, text: &'a str) -> impl Iterator<Item = LineMatch<'a>> + 'a {
        self.matcher.iter().flat_map(move |matcher| {
            let mut next = 0;
            text.split_inclusive('\n')
                .enumerate()
                .flat_map(move |(index, raw)| {
                    let start = next;
                    next += raw.len();
                    let line = raw
                        .strip_suffix("\r\n")
                        .or_else(|| raw.strip_suffix('\n'))
                        .unwrap_or(raw);
                    line_matches(matcher, line).map(move |bytes| LineMatch {
                        index,
                        start,
                        line,
                        bytes,
                    })
                })
        })
    }
}

/// Yield the bytes of each match of `matcher` in `line`, as
/// [`CompiledQuery::matches`] says.
fn line_matches<'a>(
    matcher: &'a RegexMatcher,
    line: &'a str,
) -> impl Iterator<Item = Range<usize>> + 'a {
    let mut at = 0;
    iter::from_fn(move || {
        while at < line.len() {
            let found = matcher.find_at(line.as_bytes(), at).ok().flatten()?;
            let (start, end) = (found.start(), found.end());
            if start < end && line.is_char_boundary(start) && line.is_char_boundary(end) {
                at = end;
                return Some(start..end);
            }
            at = line.ceil_char_boundary(start + 1);
        }
        None
    })
}

/// A match in one line of a text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineMatch<'a> {
    /// The index of the line.
    pub index: usize,
    /// The byte of the text where the line starts.
    pub start: usize,
    /// The line, without its `\n` or `\r\n`.
    pub line: &'a str,
    /// The bytes of the match in the line.
    pub bytes: Range<usize>,
}

/// Return the ranges of the matches in `text`, in character columns, in
/// ascending order.
pub fn match_ranges(query: &CompiledQuery, text: &str) -> Vec<TextRange> {
    // One cursor runs along each line, so the columns of a line cost one pass
    // over it.
    let (mut line, mut byte, mut column) = (0, 0, 0);
    query
        .matches(text)
        .map(|found| {
            if found.index != line {
                (line, byte, column) = (found.index, 0, 0);
            }
            let Range { start, end } = found.bytes;
            let first = column + found.line[byte..start].chars().count();
            let last = first + found.line[start..end].chars().count();
            (byte, column) = (end, last);
            TextRange::new(
                TextPosition::new(line, first),
                TextPosition::new(line, last),
            )
        })
        .collect()
}

/// Return the matches in the cells of `data`, in reading order: the header's
/// cells, then each row's, from left to right.
///
/// A value matches one line at a time, as text does. Each match names its cell
/// and its bytes in the cell's value.
pub(crate) fn cell_matches(query: &CompiledQuery, data: &TableData) -> Vec<CellRange> {
    let header = (
        None,
        data.columns().iter().map(|column| &column.label).collect(),
    );
    let rows = data
        .rows()
        .iter()
        .enumerate()
        .map(|(index, row)| (Some(index), row.cells.iter().collect::<Vec<_>>()));
    let mut out = Vec::new();
    for (row, cells) in iter::once(header).chain(rows) {
        for (column, cell) in cells.into_iter().enumerate() {
            out.extend(query.matches(cell.text()).map(|found| CellRange {
                row,
                column,
                bytes: found.start + found.bytes.start..found.start + found.bytes.end,
            }));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Compile `query`, which must run.
    fn compiled(query: &SearchQuery) -> CompiledQuery {
        CompiledQuery::new(query).expect("a query that runs")
    }

    /// The ranges of `query` in `text`, as line, first column, and end column.
    fn ranges(query: &SearchQuery, text: &str) -> Vec<(usize, usize, usize)> {
        match_ranges(&compiled(query), text)
            .into_iter()
            .map(|range| {
                assert_eq!(range.start.line, range.end.line);
                (range.start.line, range.start.column, range.end.column)
            })
            .collect()
    }

    /// A query with each choice named.
    fn query(text: &str, mode: SearchMode, case: SearchCase) -> SearchQuery {
        SearchQuery {
            text: text.into(),
            mode,
            case,
        }
    }

    #[test]
    fn text_and_cells_match_alike() {
        use SearchCase::{Insensitive, Sensitive, Smart};
        use SearchMode::{Literal, Regex};

        let cased = "needle Needle NEEDLE";
        let whole = [(0, 0, 6), (0, 7, 13), (0, 14, 20)];
        let table = [
            (query("", Regex, Smart), "abc", vec![]),
            (query("a.b", Literal, Sensitive), "a.b axb", vec![(0, 0, 3)]),
            (query("a.b", Literal, Smart), "A.B axb", vec![(0, 0, 3)]),
            (
                query("a.b", Regex, Sensitive),
                "a.b axb",
                vec![(0, 0, 3), (0, 4, 7)],
            ),
            (query("needle", Regex, Sensitive), cased, whole[..1].into()),
            (query("needle", Regex, Insensitive), cased, whole.into()),
            (query("NEEDLE", Literal, Insensitive), cased, whole.into()),
            (query("needle", Regex, Smart), cased, whole.into()),
            (query("Needle", Regex, Smart), cased, whole[1..2].into()),
            // An escape is not an uppercase letter.
            (query(r"\Seedle", Regex, Smart), cased, whole.into()),
            // A line ends before its line break, whichever that is.
            (
                query("x$", Regex, Smart),
                "x\r\nax\nx",
                vec![(0, 0, 1), (1, 1, 2), (2, 0, 1)],
            ),
            (query(r"b\s+c", Regex, Smart), "b\nc b  c", vec![(1, 2, 6)]),
            // An empty match is no match, and hides none after it.
            (query("x*", Regex, Smart), "ab", vec![]),
            (
                query("x*", Regex, Smart),
                "axx終x",
                vec![(0, 1, 3), (0, 4, 5)],
            ),
            // Columns count characters, not cells or bytes.
            (
                query("é+", Regex, Smart),
                "終éé é",
                vec![(0, 1, 3), (0, 4, 5)],
            ),
            (
                query("e\u{301}", Literal, Sensitive),
                "e e\u{301}",
                vec![(0, 2, 4)],
            ),
            // The first byte of a character alone is no text.
            (query(r"(?-u:\xC3)", Regex, Smart), "éa", vec![]),
        ];
        for (query, text, expected) in table {
            assert_eq!(ranges(&query, text), expected, "{query:?} in {text:?}");
            let data = TableData::builder("t", 1, ["a"])
                .row("r", [text])
                .build()
                .unwrap();
            let cells = cell_matches(&compiled(&query), &data)
                .into_iter()
                .filter(|found| found.row.is_some())
                .map(|found| text[found.bytes].to_owned())
                .collect::<Vec<_>>();
            let lines = text.lines().collect::<Vec<_>>();
            let texts = expected
                .into_iter()
                .map(|(line, start, end)| {
                    lines[line]
                        .chars()
                        .skip(start)
                        .take(end - start)
                        .collect::<String>()
                })
                .collect::<Vec<_>>();
            assert_eq!(cells, texts, "{query:?} in a cell with {text:?}");
        }
    }

    #[test]
    fn a_match_names_its_line_and_where_the_line_starts() {
        let query = compiled(&SearchQuery::literal("b"));
        let found = query.matches("ab\r\n\nb").collect::<Vec<_>>();
        let expected =
            [(0, 0, "ab", 1..2), (2, 5, "b", 0..1)].map(|(index, start, line, bytes)| LineMatch {
                index,
                start,
                line,
                bytes,
            });
        assert_eq!(found, expected);
    }

    #[test]
    fn a_query_that_cannot_run_says_why_in_one_line() {
        let error = |query: SearchQuery| CompiledQuery::new(&query).unwrap_err();
        // The parser's report spans lines; the reason is its last.
        for (text, reason) in [
            ("(", "unclosed group"),
            (r"\p{Nope}", "Unicode property not found"),
        ] {
            let syntax = SearchError::Syntax(reason.into());
            assert_eq!(syntax.to_string(), reason);
            assert_eq!(error(SearchQuery::regex(text)), syntax);
        }
        // An expression that is too large is valid all the same.
        let large = error(SearchQuery::regex("(((a{1000}){1000}){1000}){1000}"));
        assert!(matches!(large, SearchError::Refused(_)), "{large:?}");
        let large = large.to_string();
        assert!(!large.is_empty() && !large.contains('\n'), "{large:?}");
        for broken in ["a\nb", "a\r"] {
            assert_eq!(
                error(SearchQuery::literal(broken)),
                SearchError::Refused("the query has a line break".into())
            );
        }
        assert_eq!(
            error(SearchQuery::literal("a".repeat(QUERY_LIMIT + 1))),
            SearchError::Refused("the query is longer than 4096 bytes".into())
        );
        assert!(CompiledQuery::new(&SearchQuery::literal("a".repeat(QUERY_LIMIT))).is_ok());
        assert!(CompiledQuery::new(&SearchQuery::literal("(")).is_ok());
    }

    #[test]
    fn an_empty_query_has_no_matcher() {
        assert!(compiled(&SearchQuery::default()).matcher().is_none());
        assert!(compiled(&SearchQuery::literal("a")).matcher().is_some());
    }

    #[test]
    fn cell_matches_name_their_cells_in_reading_order() {
        let data = TableData::builder("t", 1, ["ab", "x"])
            .row("r0", ["b", "ab\nab"])
            .row("r1", ["", "b"])
            .build()
            .unwrap();
        let found = cell_matches(&compiled(&SearchQuery::regex("b")), &data);
        let cells = found
            .iter()
            .map(|m| (m.row, m.column, m.bytes.clone()))
            .collect::<Vec<_>>();
        assert_eq!(
            cells,
            [
                (None, 0, 1..2),
                (Some(0), 0, 0..1),
                (Some(0), 1, 1..2),
                (Some(0), 1, 4..5),
                (Some(1), 1, 0..1),
            ]
        );
    }
}
