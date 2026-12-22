//! Bounded scans for the matches of a query, shared by source and readable
//! projections.
use std::{iter, ops::Range};

use canopy_widgets::regex_search::CompiledQuery;

use crate::{
    document::{BlockKind, DocumentSnapshot, UnitKind},
    source_store::SourceSnapshot,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Bounds on scanned bytes and result storage.
pub struct SearchLimits {
    /// Maximum stored match records; covered matches are still counted.
    pub max_matches: usize,
    /// Maximum source or readable bytes examined in this run.
    pub max_scan_bytes: usize,
}
impl Default for SearchLimits {
    fn default() -> Self {
        Self {
            max_matches: 10_000,
            max_scan_bytes: 16 * 1024 * 1024,
        }
    }
}
/// Return the lines of `text` that a scan of at most `budget` bytes holds
/// whole.
///
/// The budget can end inside a line. Where that line ends is then unknown, and
/// a match of its start could take the end of the budget for the end of a line
/// or of a word, so the line does not count.
pub(crate) fn whole_lines(text: &str, budget: usize) -> &str {
    if text.len() <= budget {
        return text;
    }
    let end = text.as_bytes()[..budget]
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |at| at + 1);
    &text[..end]
}
#[derive(Clone, Debug, PartialEq, Eq)]
/// The readable location containing one search match.
pub enum SearchAddress {
    /// A prose reading unit.
    Unit {
        /// Identity of the associated reading unit.
        unit_id: u64,
    },
    /// A line within an atomic code card.
    CodeLine {
        /// Identity of the associated reading unit.
        unit_id: u64,
        /// Zero-based line index within the addressed payload.
        line: usize,
    },
    /// A line within a source card.
    SourceCardLine {
        /// Identity of the associated reading unit.
        unit_id: u64,
        /// Zero-based line index within the addressed payload.
        line: usize,
    },
    /// One table cell, independently searchable.
    TableCell {
        /// Identity of the associated reading unit.
        unit_id: u64,
        /// Body row identity, or None for the header.
        row_key: Option<u64>,
        /// The source-derived column identity.
        column_key: u64,
    },
}
impl SearchAddress {
    /// Identity of the reading unit containing this address.
    pub(crate) fn unit_id(&self) -> u64 {
        match self {
            Self::Unit { unit_id }
            | Self::CodeLine { unit_id, .. }
            | Self::SourceCardLine { unit_id, .. }
            | Self::TableCell { unit_id, .. } => *unit_id,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
/// A nonempty match with both UTF-8 byte and character offsets.
pub struct SearchMatch {
    /// Exact accepted-source bytes when the projection preserves raw source.
    pub source_range: Option<Range<usize>>,
    /// The unit, line, or cell containing the match.
    pub address: SearchAddress,
    /// UTF-8 byte range in the addressed readable text.
    pub range: Range<usize>,
    /// Zero-based character columns within the matched line.
    pub char_range: Range<usize>,
}
#[derive(Clone, Debug)]
/// Revision-addressed results with explicit coverage and storage bounds.
pub struct SearchResults {
    /// Source identity; replacement allocates a new epoch.
    pub epoch: u64,
    /// Monotonic accepted revision within this source epoch.
    pub revision: u64,
    /// The query generation that produced these results.
    pub generation: u64,
    /// Stored matches in reading order.
    pub matches: Vec<SearchMatch>,
    /// Total matches in the covered window, including hits beyond storage
    /// capacity.
    pub count: usize,
    /// Whether all searchable bytes were examined.
    pub coverage_complete: bool,
    /// Whether matching records exceeded the storage bound.
    pub storage_limited: bool,
    /// Bytes consumed from the configured search window.
    pub scanned_bytes: usize,
}
/// One bounded scan over a compiled query and displayed revision.
struct Run<'a> {
    /// Compiled query shared by this scan.
    query: &'a CompiledQuery,
    /// Explicit work and result-storage bounds.
    limits: &'a SearchLimits,
    /// Accumulated covered-window matches and counters.
    result: SearchResults,
}
impl<'a> Run<'a> {
    /// Start one bounded result window for the displayed source revision.
    fn new(
        source: &SourceSnapshot,
        generation: u64,
        query: &'a CompiledQuery,
        limits: &'a SearchLimits,
    ) -> Self {
        Self {
            query,
            limits,
            result: SearchResults {
                epoch: source.epoch,
                revision: source.revision,
                generation,
                matches: Vec::new(),
                count: 0,
                coverage_complete: true,
                storage_limited: false,
                scanned_bytes: 0,
            },
        }
    }
    /// Scan the lines of `text`, and charge the bytes that it takes of the
    /// budget. Return false once the budget is spent.
    fn lines(
        &mut self,
        text: &str,
        address: impl Fn(usize) -> SearchAddress,
        unit_offsets: bool,
        source_base: Option<usize>,
    ) -> bool {
        if self.query.matcher().is_none() {
            return true;
        }
        let budget = self
            .limits
            .max_scan_bytes
            .saturating_sub(self.result.scanned_bytes);
        // One cursor runs along each line, so the columns of the stored matches
        // cost one pass over it.
        let (mut line, mut byte, mut column) = (0, 0, 0);
        for found in self.query.matches(whole_lines(text, budget)) {
            self.result.count += 1;
            if self.result.matches.len() == self.limits.max_matches {
                self.result.storage_limited = true;
                continue;
            }
            if found.index != line {
                (line, byte, column) = (found.index, 0, 0);
            }
            let Range { start, end } = found.bytes;
            let first = column + found.line[byte..start].chars().count();
            let last = first + found.line[start..end].chars().count();
            (byte, column) = (end, last);
            let offset = if unit_offsets { found.start } else { 0 };
            self.result.matches.push(SearchMatch {
                source_range: source_base
                    .map(|base| base + found.start + start..base + found.start + end),
                address: address(line),
                range: offset + start..offset + end,
                char_range: first..last,
            });
        }
        self.result.scanned_bytes += text.floor_char_boundary(budget);
        self.result.coverage_complete = text.len() <= budget;
        self.result.coverage_complete
    }
}
/// Search readable units, code lines, and table cells independently.
pub fn search_document(
    document: &DocumentSnapshot,
    query: &CompiledQuery,
    generation: u64,
    limits: &SearchLimits,
) -> SearchResults {
    let mut run = Run::new(&document.source, generation, query, limits);
    'blocks: for block in &document.blocks {
        let Some(unit) = document.unit(block.unit_id) else {
            continue;
        };
        let id = unit.id;
        match &block.kind {
            BlockKind::Table(table) => {
                for (row_key, cells) in iter::once((None, &table.headers))
                    .chain(table.rows.iter().map(|r| (Some(r.key), &r.cells)))
                {
                    for cell in cells {
                        // A cell's matches address bytes of its whole text.
                        if !run.lines(
                            &cell.text,
                            |_| SearchAddress::TableCell {
                                unit_id: id,
                                row_key,
                                column_key: cell.key,
                            },
                            true,
                            None,
                        ) {
                            break 'blocks;
                        }
                    }
                }
            }
            BlockKind::Code(_) => {
                if !run.lines(
                    &unit.text,
                    |line| SearchAddress::CodeLine { unit_id: id, line },
                    false,
                    None,
                ) {
                    break;
                }
            }
            _ if unit.kind == UnitKind::Source => {
                if !run.lines(
                    &unit.text,
                    |line| SearchAddress::SourceCardLine { unit_id: id, line },
                    false,
                    Some(block.source.start),
                ) {
                    break;
                }
            }
            _ => {
                if !run.lines(
                    &unit.text,
                    |_| SearchAddress::Unit { unit_id: id },
                    true,
                    None,
                ) {
                    break;
                }
            }
        }
    }
    run.result
}

#[cfg(test)]
mod tests {
    use canopy_widgets::{
        editor::{TextPosition, TextRange},
        regex_search::{SearchCase, SearchMode, SearchQuery, match_ranges},
    };

    use super::*;
    use crate::{
        document::parse_document, source_store::SourceStore, source_view::MarkdownSource,
        units::range_of,
    };

    /// Compile `query`, which must run.
    fn compiled(query: &SearchQuery) -> CompiledQuery {
        CompiledQuery::new(query).unwrap()
    }
    /// The Rendered matches of `query` in `text`.
    fn rendered(query: &CompiledQuery, text: &str, limits: &SearchLimits) -> SearchResults {
        let source = SourceStore::complete(text).unwrap().snapshot();
        search_document(
            &parse_document(&source, &Default::default(), None),
            query,
            7,
            limits,
        )
    }
    fn results(pattern: &str, mode: SearchMode, case: SearchCase, text: &str) -> SearchResults {
        let query = compiled(&SearchQuery {
            text: pattern.into(),
            mode,
            case,
        });
        rendered(&query, text, &SearchLimits::default())
    }
    /// Raw-source ranges found by the Source projection's matcher.
    fn source_ranges(source: &SourceSnapshot, text: &str) -> Vec<Range<usize>> {
        MarkdownSource::find_matches(
            source.epoch,
            source.revision,
            &source.text(),
            &compiled(&SearchQuery::literal(text)),
            &SearchLimits::default(),
        )
        .ranges
    }

    #[test]
    fn both_views_match_as_text_does() {
        let cased = "needle Needle NEEDLE";
        for (query, text) in [
            (SearchQuery::default(), "abc"),
            (SearchQuery::literal("a.b"), "a.b axb"),
            (SearchQuery::regex("a.b"), "a.b axb"),
            (SearchQuery::literal("needle"), cased),
            (SearchQuery::regex("needle"), cased),
            (SearchQuery::regex("Needle"), cased),
            (
                SearchQuery {
                    case: SearchCase::Insensitive,
                    ..SearchQuery::literal("needle")
                },
                cased,
            ),
            (SearchQuery::regex("x$"), "x\r\nax\r\nxa"),
            (SearchQuery::regex("x*"), "axx終x\nab"),
            (SearchQuery::regex("é+"), "終éé é"),
            (SearchQuery::literal("e\u{301}"), "e e\u{301}"),
        ] {
            let compiled = compiled(&query);
            let expected = match_ranges(&compiled, text);
            assert_eq!(expected.is_empty(), query.text.is_empty(), "{query:?}");
            let limits = SearchLimits::default();
            let source = MarkdownSource::find_matches(1, 1, text, &compiled, &limits)
                .ranges
                .iter()
                .map(|bytes| range_of(text, bytes))
                .collect::<Vec<_>>();
            assert_eq!(source, expected, "{query:?} in the source");
            // A code card shows the lines of the text as they are.
            let card = rendered(&compiled, &format!("```\n{text}\n```\n"), &limits)
                .matches
                .into_iter()
                .map(|found| {
                    let SearchAddress::CodeLine { line, .. } = found.address else {
                        panic!("a match outside the code: {found:?}");
                    };
                    let at = |column| TextPosition::new(line, column);
                    TextRange::new(at(found.char_range.start), at(found.char_range.end))
                })
                .collect::<Vec<_>>();
            assert_eq!(card, expected, "{query:?} in a code card");
        }
    }

    #[test]
    fn a_budget_holds_whole_lines() {
        for (budget, whole) in [
            (0, ""),
            (2, ""),
            (3, ""),
            (4, "foo\n"),
            (6, "foo\n"),
            (8, "foo\n"),
            (9, "foo\né終"),
            (99, "foo\né終"),
        ] {
            assert_eq!(whole_lines("foo\né終", budget), whole, "{budget}");
        }
    }

    #[test]
    fn literal_regex_and_smart_case_share_line_matching() {
        assert_eq!(
            results("a.b", SearchMode::Literal, SearchCase::Sensitive, "a.b axb").count,
            1
        );
        assert_eq!(
            results("a.b", SearchMode::Regex, SearchCase::Sensitive, "a.b axb").count,
            2
        );
        assert_eq!(
            results(
                "needle",
                SearchMode::Regex,
                SearchCase::Smart,
                "needle Needle NEEDLE"
            )
            .count,
            3
        );
        assert_eq!(
            results(
                "Needle",
                SearchMode::Regex,
                SearchCase::Smart,
                "needle Needle NEEDLE"
            )
            .count,
            1
        );
        assert_eq!(
            results("x*", SearchMode::Regex, SearchCase::Sensitive, "é終").count,
            0
        );
        assert_eq!(
            results("é+", SearchMode::Regex, SearchCase::Sensitive, "aéé").matches[0].char_range,
            1..3
        );
        let columns = results("é", SearchMode::Literal, SearchCase::Sensitive, "aé終é b é")
            .matches
            .into_iter()
            .map(|found| found.char_range)
            .collect::<Vec<_>>();
        assert_eq!(columns, vec![1..2, 3..4, 7..8]);
    }
    #[test]
    fn a_spent_budget_and_a_full_store_are_explicit() {
        let limits = SearchLimits {
            max_matches: 1,
            max_scan_bytes: 5,
        };
        let query = compiled(&SearchQuery::literal("a"));
        // The second paragraph is cut by the scan budget.
        let result = rendered(&query, "aaaa\n\nxy", &limits);
        assert_eq!(result.count, 4);
        assert_eq!(result.matches.len(), 1);
        assert!(!result.coverage_complete);
        assert!(result.storage_limited);
    }

    #[test]
    fn scan_cutoff_does_not_invent_regex_line_or_word_endings() {
        for pattern in ["foo$", r"foo\b"] {
            let limits = SearchLimits {
                max_scan_bytes: 3,
                ..Default::default()
            };
            let query = compiled(&SearchQuery::regex(pattern));
            let result = rendered(&query, "foobar", &limits);
            assert_eq!(result.count, 0);
            assert!(result.matches.is_empty());
            assert!(!result.coverage_complete);
            assert_eq!(result.scanned_bytes, 3);
        }
    }
    #[test]
    fn rendered_search_is_cell_and_line_addressed_and_source_finds_destinations() {
        let source = SourceStore::complete(
            "[label](https://secret.invalid)\n\nA | B\n- | -\nx | y\n\n```\nx\nx\n```\n",
        )
        .unwrap()
        .snapshot();
        let doc = parse_document(&source, &Default::default(), None);
        let limits = SearchLimits::default();
        let query = compiled(&SearchQuery::literal("x"));
        let result = search_document(&doc, &query, 9, &limits);
        assert_eq!(result.count, 3);
        assert!(matches!(
            result.matches[0].address,
            SearchAddress::TableCell {
                row_key: Some(_),
                ..
            }
        ));
        assert!(matches!(
            result.matches[1].address,
            SearchAddress::CodeLine { line: 0, .. }
        ));
        assert!(matches!(
            result.matches[2].address,
            SearchAddress::CodeLine { line: 1, .. }
        ));
        let query = compiled(&SearchQuery::literal("secret"));
        assert_eq!(search_document(&doc, &query, 9, &limits).count, 0);
        assert_eq!(source_ranges(&source, "secret").len(), 1);
    }
    #[test]
    fn source_card_matches_carry_exact_original_byte_ranges() {
        let source = SourceStore::complete("prefix\n\n<div>\r\nneedle\r\n")
            .unwrap()
            .snapshot();
        let document = parse_document(&source, &Default::default(), None);
        let limits = SearchLimits::default();
        let query = compiled(&SearchQuery::literal("needle"));
        let result = search_document(&document, &query, 1, &limits);
        assert_eq!(result.matches.len(), 1);
        assert_eq!(result.matches[0].source_range, Some(15..21));
        assert!(matches!(
            result.matches[0].address,
            SearchAddress::SourceCardLine { line: 1, .. }
        ));
        assert_eq!(source_ranges(&source, "needle"), vec![15..21]);
    }
}
