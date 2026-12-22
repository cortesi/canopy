//! The block of a text at a position: what a replace or an edit with no
//! selection acts on, in the positions that an editor takes.
//!
//! In a Markdown text, the block is the edit unit whose lines hold the
//! position, and its own text is what a replace changes, so a heading stays a
//! heading. In any other text, the block is the paragraph at the position: the
//! lines between blank lines. A position on a line of no block has none.

use std::ops::Range;

use canopy_widgets::editor::{TextPosition, TextRange, offset_of_position, position_of_offset};

use super::{EditUnit, parse_units, replace_own_text, unit_at};

/// A block of a text, in the positions that an editor over the text takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    /// The whole lines of the block, without the break of the last one.
    pub unit: TextRange,
    /// The text that a replace changes, or `None` for a block with no text of
    /// its own, such as a table.
    pub own: Option<TextRange>,
}

impl Block {
    /// Return the block of `unit`, an edit unit of `text`.
    pub fn of(text: &str, unit: &EditUnit) -> Self {
        Self {
            unit: range_of(text, &unit.range),
            own: unit.own.as_ref().map(|own| range_of(text, own)),
        }
    }
}

/// Return the block of `text` at `cursor`, or `None` when the cursor is on a
/// line of no block. The end of a block's last line is in the block.
/// `markdown` says whether the text is Markdown, whose blocks are its edit
/// units, or another text, whose blocks are its paragraphs.
pub fn block_at(text: &str, cursor: TextPosition, markdown: bool) -> Option<Block> {
    let byte = offset_of_position(text, cursor);
    if !markdown {
        let range = range_of(text, &paragraph(text, byte)?);
        return Some(Block {
            unit: range,
            own: Some(range),
        });
    }
    let units = parse_units(text);
    let unit = &units[unit_at(&units, byte)?];
    // The nearest unit is the cursor's block only when its lines hold the
    // cursor.
    (unit.range.start <= byte && byte <= unit.range.end).then(|| Block::of(text, unit))
}

/// Return the range of `text` that a replace of the own text of `block`
/// changes, and the text that takes its place there, from `new`, whose blanks
/// at both ends go. In a Markdown text, [`replace_own_text`] keeps the
/// structure of the block. `markdown` is as in [`block_at`]. Return `None`
/// when a Markdown `text` no longer holds `block`, or when the block has no
/// own text.
pub fn replace_block(
    text: &str,
    block: &Block,
    markdown: bool,
    new: &str,
) -> Option<(TextRange, String)> {
    let new = new.trim();
    if !markdown {
        return Some((block.own?, new.to_owned()));
    }
    let bytes = |range: TextRange| {
        offset_of_position(text, range.start)..offset_of_position(text, range.end)
    };
    let (range, own) = (bytes(block.unit), block.own.map(bytes));
    let units = parse_units(text);
    let unit = units
        .iter()
        .find(|unit| unit.range == range && unit.own == own)?;
    let splice = replace_own_text(text, unit, new)?;
    Some((range_of(text, &splice.range), splice.text))
}

/// Return the bytes of the paragraph of `text` at `byte`: from the start of
/// its first line to the end of the text of its last line. Lines break as in
/// an editor, at LF and at CRLF. A line of only white space separates
/// paragraphs, and has none. So does the empty line after a final line break.
/// Return `None` there, inside a CRLF pair, and past the end of `text`.
pub fn paragraph(text: &str, byte: usize) -> Option<Range<usize>> {
    let mut lines = Vec::new();
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let body = line
            .strip_suffix("\r\n")
            .or_else(|| line.strip_suffix('\n'))
            .unwrap_or(line);
        lines.push(start..start + body.len());
        start += line.len();
    }
    let blank = |line: &Range<usize>| text[line.clone()].trim().is_empty();
    let at = lines
        .iter()
        .position(|line| line.contains(&byte) || line.end == byte)?;
    if blank(&lines[at]) {
        return None;
    }
    let first = lines[..at]
        .iter()
        .rposition(blank)
        .map_or(0, |line| line + 1);
    let last = lines[at..]
        .iter()
        .position(blank)
        .map_or(lines.len(), |line| at + line);
    Some(lines[first].start..lines[last - 1].end)
}

/// Return the range of `text` that its UTF-8 `bytes` hold, as an editor over
/// `text` counts it.
pub fn range_of(text: &str, bytes: &Range<usize>) -> TextRange {
    TextRange::new(
        position_of_offset(text, bytes.start),
        position_of_offset(text, bytes.end),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Return the block of `text` at `line` and `column`, as the text of its
    /// unit and its own text.
    fn found(text: &str, line: usize, column: usize, markdown: bool) -> Option<(String, String)> {
        let block = block_at(text, TextPosition::new(line, column), markdown)?;
        let slice = |range: TextRange| {
            text[offset_of_position(text, range.start)..offset_of_position(text, range.end)]
                .to_owned()
        };
        Some((slice(block.unit), block.own.map_or_default(slice)))
    }

    /// Return `text` after a replace of the block at `line` with `new`.
    fn replaced(text: &str, line: usize, markdown: bool, new: &str) -> Option<String> {
        let block = block_at(text, TextPosition::new(line, 0), markdown)?;
        let (range, new) = replace_block(text, &block, markdown, new)?;
        let start = offset_of_position(text, range.start);
        let end = offset_of_position(text, range.end);
        Some(format!("{}{new}{}", &text[..start], &text[end..]))
    }

    #[test]
    fn a_markdown_block_holds_its_markers_and_owns_its_text() {
        let text = "# Title\n\n- item one\n  more\n\n> quoted\n";
        assert_eq!(
            found(text, 0, 3, true),
            Some(("# Title".into(), "Title".into()))
        );
        assert_eq!(
            found(text, 3, 0, true),
            Some(("- item one\n  more".into(), "item one\n  more".into()))
        );
        assert_eq!(
            found(text, 5, 4, true),
            Some(("> quoted".into(), "quoted".into()))
        );
    }

    #[test]
    fn a_cursor_between_blocks_has_no_block() {
        let text = "one\n\ntwo\n";
        assert_eq!(found(text, 1, 0, true), None);
        assert_eq!(found(text, 3, 0, true), None);
        assert_eq!(found(text, 1, 0, false), None);
        assert_eq!(found("", 0, 0, true), None);
        assert_eq!(found("", 0, 0, false), None);
    }

    #[test]
    fn a_table_is_a_block_with_no_own_text() {
        let text = "| a |\n| - |\n| 1 |\n";
        assert_eq!(
            found(text, 2, 1, true),
            Some(("| a |\n| - |\n| 1 |".into(), String::new()))
        );
        assert_eq!(replaced(text, 2, true, "words"), None);
    }

    #[test]
    fn the_cursor_at_the_end_of_a_line_is_in_its_block() {
        assert_eq!(
            found("one\ntwo\n", 1, 3, false),
            Some(("one\ntwo".into(), "one\ntwo".into()))
        );
        assert_eq!(
            found("one two", 0, 7, true),
            Some(("one two".into(), "one two".into()))
        );
    }

    #[test]
    fn a_plain_paragraph_runs_between_blank_lines() {
        let text = "# not a heading\nsame\n  \nnext\r\nline\r\n";
        assert_eq!(
            found(text, 1, 0, false),
            Some((
                "# not a heading\nsame".into(),
                "# not a heading\nsame".into()
            ))
        );
        assert_eq!(found(text, 2, 1, false), None);
        assert_eq!(
            found(text, 4, 2, false),
            Some(("next\r\nline".into(), "next\r\nline".into()))
        );
    }

    #[test]
    fn a_lone_carriage_return_is_text_of_its_plain_line() {
        assert_eq!(
            found("one\r", 0, 4, false),
            Some(("one\r".into(), "one\r".into()))
        );
        assert_eq!(
            found("one\r\r\ntwo", 0, 4, false),
            Some(("one\r\r\ntwo".into(), "one\r\r\ntwo".into()))
        );
    }

    #[test]
    fn a_byte_that_is_on_no_line_has_no_paragraph() {
        let text = "one\r\ntwo\n";
        assert_eq!(paragraph(text, 3), Some(0..8));
        // Inside the CRLF pair, on the empty last line, and past the end.
        for byte in [4, text.len(), text.len() + 1, usize::MAX] {
            assert_eq!(paragraph(text, byte), None, "{byte}");
        }
    }

    #[test]
    fn a_replace_keeps_the_structure_of_its_block() {
        let text = "# Old title\n\n- [ ] old task\n";
        assert_eq!(
            replaced(text, 0, true, " New title "),
            Some("# New title\n\n- [ ] old task\n".into())
        );
        assert_eq!(
            replaced(text, 2, true, "Buy milk."),
            Some("# Old title\n\n- [ ] Buy milk.\n".into())
        );
    }

    #[test]
    fn a_replace_keeps_the_terminators_of_a_crlf_document() {
        let text = "one\r\ntwo\r\n\r\nthree\r\n";
        assert_eq!(
            replaced(text, 1, true, "new"),
            Some("new\r\n\r\nthree\r\n".into())
        );
        assert_eq!(
            replaced(text, 0, false, "new"),
            Some("new\r\n\r\nthree\r\n".into())
        );
    }

    #[test]
    fn a_replace_of_a_block_that_changed_finds_nothing() {
        let block = block_at("# Title\n", TextPosition::new(0, 0), true).expect("a block");
        assert_eq!(replace_block("Title\n", &block, true, "new"), None);
    }
}
