//! Edit units: the source lines that an editor of one block changes.
//!
//! An edit unit holds the whole source lines of one block of a
//! [`DocumentSnapshot`], so it keeps the markers of the block's quotes and
//! lists. Blocks whose lines overlap make one unit. Text with no block, such
//! as a link reference definition or a lone block id, has no unit. Units come
//! from the document alone, not from its layout.
//!
//! A unit's range starts at the start of its first line and ends at the end
//! of the text of its last line, before that line's terminator. So a splice
//! of a unit never splits a CRLF pair. The terminators inside a unit are part
//! of it.
//!
//! A [`Block`] is a unit, or a paragraph of a text that is not Markdown, in
//! the positions of an editor. [`block_at`] finds the one at a cursor, and
//! [`replace_block`] replaces its text.

/// The block of a text at a position, in the positions of an editor.
mod blocks;
/// Where a byte of a text falls in an edit of the text.
mod shift;

use std::ops::Range;

pub use blocks::{Block, block_at, paragraph, range_of, replace_block};
use canopy::ScriptEnum;
pub(crate) use shift::shift_byte;

use crate::{
    document::{BlockContainer, DocumentSnapshot, ParseLimits, line_text_end, parse_document},
    source_store::SourceStore,
};

/// The kind of block that an edit unit holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, ScriptEnum)]
pub enum EditKind {
    /// A paragraph. Its own text follows the markers of its first line.
    Paragraph,
    /// The text of a list item. Its own text follows the item's marker and
    /// any task box.
    ListItem,
    /// The text of a footnote definition. Its own text follows the label.
    Footnote,
    /// A heading of `#` marks. Its own text lies between the marks and any
    /// closing marks.
    AtxHeading,
    /// A heading over a line of `=` or `-`. Its own text is the text lines,
    /// without the underline.
    SetextHeading,
    /// A callout or alert of only its marker line. Its own text is the title.
    CalloutTitle,
    /// Code between fences. Its own text is the lines between the fences.
    FencedCode,
    /// Code indented four columns. Its own text is the code lines.
    IndentedCode,
    /// A table.
    Table,
    /// A thematic rule.
    Rule,
    /// An HTML block.
    Html,
    /// Front matter, which reads as a table when it holds simple
    /// properties.
    FrontMatter,
    /// An image alone in its paragraph.
    Image,
    /// An Obsidian `![[note]]` embed alone in its paragraph.
    Embed,
    /// Text the reader shows as source: a receiving construct, or text past
    /// a parse bound.
    Source,
    /// Blocks that share a line, as one unit.
    Merged,
}

/// The whole source lines of one block, or of blocks that share lines.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EditUnit {
    /// UTF-8 source bytes from the start of the first line to the end of
    /// the text of the last line.
    pub range: Range<usize>,
    /// The bytes that a spoken replace changes, within `range`, or `None`
    /// for a unit with no own text. [`replace_own_text`] keeps the
    /// structure around them.
    pub own: Option<Range<usize>>,
    /// The kind of block the unit holds.
    pub kind: EditKind,
    /// The indices of the unit's blocks in [`DocumentSnapshot::blocks`].
    pub blocks: Range<usize>,
}

/// A replacement of one source range.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Splice {
    /// The UTF-8 source bytes to replace.
    pub range: Range<usize>,
    /// The text that takes their place.
    pub text: String,
}

impl Splice {
    /// Return `source` with this splice applied.
    ///
    /// # Panics
    ///
    /// Panics if the range lies outside `source` or off its character
    /// boundaries.
    pub fn apply(&self, source: &str) -> String {
        let mut out = String::with_capacity(source.len() + self.text.len());
        out.push_str(&source[..self.range.start]);
        out.push_str(&self.text);
        out.push_str(&source[self.range.end..]);
        out
    }
}

/// Return the edit units of `document`, in source order.
pub fn edit_units(document: &DocumentSnapshot) -> Vec<EditUnit> {
    let text = document.source.text();
    let mut units: Vec<EditUnit> = Vec::new();
    for (index, block) in document.blocks.iter().enumerate() {
        let lines = block_lines(&text, &block.source);
        let syntax = document.syntax(index);
        if let Some(last) = units.last_mut()
            && lines.start <= last.range.end
        {
            last.range.end = last.range.end.max(lines.end);
            last.blocks.end = index + 1;
            last.kind = EditKind::Merged;
            last.own = None;
            continue;
        }
        units.push(EditUnit {
            own: syntax
                .and_then(|syntax| syntax.own.clone())
                .map(|own| inside(&text, own, &lines)),
            kind: syntax.map_or(EditKind::Source, |syntax| syntax.kind),
            range: lines,
            blocks: index..index + 1,
        });
    }
    units
}

/// Parse `text` as a complete document with the default parse limits, and
/// return its edit units. A text past a limit reads as one source unit.
pub fn parse_units(text: &str) -> Vec<EditUnit> {
    let store = SourceStore::complete_with_limit(text, usize::MAX).expect("no source limit");
    edit_units(&parse_document(
        &store.snapshot(),
        &ParseLimits::default(),
        None,
    ))
}

/// Return the index of the unit whose range holds `byte`, counting the end
/// of a unit's last line as inside it. With none, return the first unit
/// after `byte`, or else the last unit before it. Return `None` only when
/// `units` is empty.
pub fn unit_at(units: &[EditUnit], byte: usize) -> Option<usize> {
    let next = units.partition_point(|unit| unit.range.end < byte);
    if next < units.len() {
        Some(next)
    } else {
        units.len().checked_sub(1)
    }
}

/// Return the splice that puts `replacement` in place of the own text of
/// `unit` in `source`, keeping the structure of its block. Return `None`
/// for a unit with no own text.
///
/// Line breaks in `replacement` take the line terminator of the unit. Each
/// new line of a paragraph, list item, or footnote takes the prefix of the
/// block's continuation lines: its quote markers, and blanks in place of its
/// list marker. A heading or callout title turns line breaks into spaces.
/// Each new line of code takes the prefix of the block's code lines. Line
/// breaks at the end of `replacement` are dropped, except in code.
pub fn replace_own_text(source: &str, unit: &EditUnit, replacement: &str) -> Option<Splice> {
    let own = unit.own.clone()?;
    let term = line_terminator(source, &unit.range);
    let text = match unit.kind {
        EditKind::AtxHeading | EditKind::SetextHeading | EditKind::CalloutTitle => {
            separated(source, &own, lines(trim_breaks(replacement)).join(" "))
        }
        EditKind::FencedCode | EditKind::IndentedCode => {
            let opening = unit.range.start..line_text_end(source, unit.range.start);
            let prefix = if unit.kind == EditKind::FencedCode {
                let line = &source[opening.clone()];
                let fence = line.find(['`', '~']).unwrap_or(line.len());
                continuation(&line[..fence])
            } else {
                continuation(&source[line_start(source, own.start)..own.start])
            };
            let body = lines(replacement).join(&format!("{term}{prefix}"));
            // A fence of no lines opens its first after its opening line.
            if own.is_empty() && own.start == opening.end && unit.kind == EditKind::FencedCode {
                if body.is_empty() {
                    String::new()
                } else {
                    format!("{term}{prefix}{body}")
                }
            } else {
                body
            }
        }
        _ => {
            let prefix = continuation(&source[line_start(source, own.start)..own.start]);
            separated(
                source,
                &own,
                lines(trim_breaks(replacement)).join(&format!("{term}{prefix}")),
            )
        }
    };
    Some(Splice { range: own, text })
}

/// The place of a new block in a text, and the text around its lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NewBlock {
    /// The byte where the block goes.
    pub(crate) at: usize,
    /// The text before the block's lines: the breaks that start a block.
    pub(crate) lead: String,
    /// The text that the block's editor opens with: the marker of a new list
    /// item, or nothing.
    pub(crate) seed: String,
    /// The prefix of the block's first line.
    first: String,
    /// The prefix of each line of the block after its first: the markers of
    /// its quotes, and blanks in place of the markers of its list items.
    prefix: String,
    /// The text after the block's lines: a blank line when a line follows
    /// with no blank line between, so that line stays out of the block.
    trail: String,
    /// The line terminator of the block's lines.
    terminator: &'static str,
    /// For a new list item, the paragraph that a text with no list marker
    /// makes instead, in the containers of the item.
    paragraph: Option<Box<Self>>,
}

impl NewBlock {
    /// Return a new block at the end of `source`, outside every container.
    pub(crate) fn at_end(source: &str) -> Self {
        let at = source.len();
        let terminator = line_terminator(source, &(at..at));
        let lead = if source.is_empty() || source.ends_with(&terminator.repeat(2)) {
            String::new()
        } else if source.ends_with(['\n', '\r']) {
            terminator.to_owned()
        } else {
            terminator.repeat(2)
        };
        Self {
            at,
            lead,
            seed: String::new(),
            first: String::new(),
            prefix: String::new(),
            trail: String::new(),
            terminator,
            paragraph: None,
        }
    }

    /// Return a new block after `unit` of `document`, in the quotes and list
    /// items of the unit's first block, with a blank line between them.
    pub(crate) fn after(document: &DocumentSnapshot, unit: &EditUnit) -> Self {
        let source = document.source.text();
        let at = unit.range.end;
        let terminator = line_terminator(&source, &unit.range);
        let prefix = block_prefix(document, unit.blocks.start);
        let blank = prefix.trim_end_matches([' ', '\t']);
        let trail = apart(&source, at, terminator, blank);
        Self {
            at,
            lead: format!("{terminator}{blank}{terminator}"),
            seed: String::new(),
            first: prefix.clone(),
            prefix,
            trail,
            terminator,
            paragraph: None,
        }
    }

    /// Return a new item after the list item that `unit` of `document` is the
    /// text of, at the same level: after the item's nested blocks, with the
    /// item's marker, the next number of an ordered list, and an open task
    /// box after a task. The block's text starts with that marker, its seed.
    /// A blank line sets it apart in a loose list. A text with no marker is a
    /// paragraph there instead, in the containers of the item: after a list
    /// that it splits, in the item that holds a nested list, or in a quote,
    /// with blank lines around it. Return `None` for a unit that is no list
    /// item's text.
    pub(crate) fn item_after(document: &DocumentSnapshot, unit: &EditUnit) -> Option<Self> {
        if unit.kind != EditKind::ListItem {
            return None;
        }
        let item = document.syntax(unit.blocks.start)?.item.clone()?;
        let source = document.source.text();
        let marker = item_marker(&source, item.range.start)?;
        let rest = &source[marker.end..];
        let seed = format!(
            "{}{}{}",
            next_marker(&source[marker.clone()]),
            marker_gap(rest),
            if task_box(rest) { "[ ] " } else { "" }
        );
        // The containers of the item: the text before its marker, with
        // blanks in place of the markers of the items it lies in.
        let first = continuation(&source[line_start(&source, marker.start)..marker.start]);
        let prefix = format!("{first}{}", " ".repeat(seed.chars().count()));
        // The item ends with the lines of its last block.
        let at = document.blocks[unit.blocks.start..]
            .iter()
            .take_while(|block| block.source.start < item.range.end)
            .map(|block| block_lines(&source, &block.source).end)
            .max()
            .unwrap_or(unit.range.end)
            .max(unit.range.end);
        let terminator = line_terminator(&source, &unit.range);
        let blank = first.trim_end_matches([' ', '\t']).to_owned();
        let apart = apart(&source, at, terminator, &blank);
        let paragraph = Self {
            at,
            lead: format!("{terminator}{blank}{terminator}"),
            seed: String::new(),
            first: first.clone(),
            prefix: first.clone(),
            trail: apart.clone(),
            terminator,
            paragraph: None,
        };
        let (lead, trail) = if item.loose {
            (format!("{terminator}{blank}{terminator}"), apart)
        } else {
            (terminator.to_owned(), String::new())
        };
        Some(Self {
            at,
            lead,
            seed,
            first,
            prefix,
            trail,
            terminator,
            paragraph: Some(Box::new(paragraph)),
        })
    }

    /// Return the paragraph that `text` makes in place of a new item, when
    /// its first line has no list marker.
    fn paragraph_of(&self, text: &str) -> Option<&Self> {
        self.paragraph
            .as_deref()
            .filter(|_| !starts_item(lines(text)[0]))
    }

    /// Return the source byte where the block of `text` starts, after its
    /// lead.
    pub(crate) fn start(&self, text: &str) -> usize {
        let block = self.paragraph_of(text).unwrap_or(self);
        block.at + block.lead.len()
    }

    /// Return the byte of [`Self::text`] of `text` that byte `byte` of `text`
    /// becomes: past the lead and the prefixes of the lines before it and
    /// its own. A byte in a line break, or past the last line, becomes the
    /// end of its line, and a byte of a blank line its end.
    pub(crate) fn offset(&self, text: &str, byte: usize) -> usize {
        if let Some(paragraph) = self.paragraph_of(text) {
            return paragraph.offset(text, byte);
        }
        let body = text.strip_prefix(self.seed.as_str()).unwrap_or(text);
        if body.trim().is_empty() {
            return 0;
        }
        let trimmed = trim_breaks(text);
        let mut out = self.lead.len();
        let mut start = 0;
        let lines = lines(trimmed);
        let count = lines.len();
        for (index, line) in lines.into_iter().enumerate() {
            let prefix = if index == 0 {
                &self.first
            } else {
                &self.prefix
            };
            let end = start + line.len();
            let next = if trimmed[end..].starts_with("\r\n") {
                end + 2
            } else {
                end + 1
            };
            if line.trim().is_empty() {
                let shown = prefix.trim_end_matches([' ', '\t']).len();
                if byte < next || index + 1 == count {
                    return out + shown;
                }
                out += shown;
            } else {
                if byte < next || index + 1 == count {
                    return out + prefix.len() + byte.clamp(start, end) - start;
                }
                out += prefix.len() + line.len();
            }
            out += self.terminator.len();
            start = next;
        }
        out
    }

    /// Return the source text that puts a block of `text` here, or an empty
    /// text when `text` holds nothing past the seed. The first line takes the
    /// first prefix and each other line the prefix, and a blank line takes
    /// it without its trailing blanks. Line breaks at the end of `text` are
    /// dropped.
    pub(crate) fn text(&self, text: &str) -> String {
        if let Some(paragraph) = self.paragraph_of(text) {
            return paragraph.text(text);
        }
        let body = text.strip_prefix(self.seed.as_str()).unwrap_or(text);
        if body.trim().is_empty() {
            return String::new();
        }
        let lines: Vec<String> = lines(trim_breaks(text))
            .into_iter()
            .enumerate()
            .map(|(index, line)| {
                let prefix = if index == 0 {
                    &self.first
                } else {
                    &self.prefix
                };
                if line.trim().is_empty() {
                    prefix.trim_end_matches([' ', '\t']).to_owned()
                } else {
                    format!("{prefix}{line}")
                }
            })
            .collect();
        format!("{}{}{}", self.lead, lines.join(self.terminator), self.trail)
    }
}

/// Return the width of the list marker at the start of `text`: a bullet of
/// `-`, `*`, or `+`, or up to nine digits with a `.` or `)`.
fn marker_width(text: &str) -> Option<usize> {
    if text.starts_with(['-', '*', '+']) {
        return Some(1);
    }
    let digits = text.len() - text.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    ((1..=9).contains(&digits) && text[digits..].starts_with(['.', ')'])).then_some(digits + 1)
}

/// Return the bytes of the marker of the list item whose range starts at
/// `start`: after the marker's indent, or, for a task whose box ends its line,
/// before the box.
fn item_marker(text: &str, start: usize) -> Option<Range<usize>> {
    let (before, rest) = text.split_at_checked(start)?;
    let at = text.len() - rest.trim_start_matches([' ', '\t']).len();
    if let Some(width) = marker_width(&text[at..]) {
        return Some(at..at + width);
    }
    let task = before.strip_suffix(']')?;
    let marker = task[..task.rfind('[')?].trim_end_matches([' ', '\t']);
    let number = marker.strip_suffix(['-', '*', '+', '.', ')'])?;
    let number = number.trim_end_matches(|c: char| c.is_ascii_digit());
    Some(number.len()..marker.len())
}

/// Return whether `line` starts with a list marker after its indent: a
/// marker with a blank or nothing after it.
fn starts_item(line: &str) -> bool {
    let line = line.trim_start_matches([' ', '\t']);
    marker_width(line).is_some_and(|width| {
        let rest = &line[width..];
        rest.is_empty() || rest.starts_with([' ', '\t'])
    })
}

/// Return the marker of the item after one with `marker`: the same bullet,
/// or the next number with the same delimiter.
fn next_marker(marker: &str) -> String {
    let (number, delimiter) = marker.split_at(marker.len() - 1);
    match number.parse::<u64>() {
        Ok(number) => format!("{}{delimiter}", number.saturating_add(1)),
        Err(_) => marker.to_owned(),
    }
}

/// Return the blanks between a marker and the item's text, from `text`
/// after the marker: the item's own, from one to four, or one space.
fn marker_gap(text: &str) -> String {
    let gap: String = text.chars().take_while(|c| *c == ' ').take(4).collect();
    let rest = &text[gap.len()..];
    if gap.is_empty() || rest.is_empty() || rest.starts_with(['\n', '\r']) {
        " ".to_owned()
    } else {
        gap
    }
}

/// Return whether `text` after a marker starts with a task box.
fn task_box(text: &str) -> bool {
    let rest = text.trim_start_matches([' ', '\t']);
    ["[ ]", "[x]", "[X]"].iter().any(|box_| {
        rest.strip_prefix(box_)
            .is_some_and(|after| after.is_empty() || after.starts_with([' ', '\t', '\n', '\r']))
    })
}

/// Return the splice that deletes `unit` of `document`, with the blank lines
/// that set it apart on one side, so the blocks around it stay apart. With
/// blank lines on both sides, the side with fewer quote markers stays, as it
/// sets apart more blocks. A blank line on one side alone stays. With text on
/// both sides, a blank line of the unit's quotes takes its place, except for
/// a list item right after another, as the next line then has a marker of
/// its own. The first unit of a text goes with the blank lines after it, and
/// the last with those before it. A line of only quote markers is blank. A
/// blank line inside the unit before stays. [`delete_after_fence`] deletes a
/// unit that alone sets a fence that nothing closes apart from the next text.
///
/// `units` are the units of `document`, and `index` the unit's place in them.
pub(crate) fn delete_unit(
    document: &DocumentSnapshot,
    units: &[EditUnit],
    index: usize,
) -> Option<Splice> {
    let unit = units.get(index)?;
    let source = document.source.text();
    let Range { start, end } = unit.range;
    let following = next_text_start(&source, end);
    let previous = previous_text_end(&source, start);
    let unit_before = index.checked_sub(1).and_then(|before| units.get(before));
    if let Some(splice) = unit_before
        .filter(|before| open_fence(before))
        .and_then(|fence| delete_after_fence(document, fence, unit, following))
    {
        return Some(splice);
    }
    // Where the text and the units before end.
    let kept = |previous: usize| unit_before.map_or(previous, |unit| previous.max(unit.range.end));
    let range = match previous {
        None => start..following,
        Some(previous) if following == source.len() => kept(previous)..end,
        Some(previous) => match (
            blank_run(&source, previous, start),
            blank_run(&source, end, following),
        ) {
            (Some(before), Some(after)) if before <= after => start..following,
            (Some(_), Some(_)) => kept(previous)..end,
            (None, None)
                if !(unit.kind == EditKind::ListItem
                    && unit_before.is_some_and(|before| {
                        before.kind == EditKind::ListItem && before.range.end == previous
                    })) =>
            {
                let prefix = block_prefix(document, unit.blocks.start);
                return Some(Splice {
                    range: start..end,
                    text: prefix.trim_end_matches([' ', '\t']).to_owned(),
                });
            }
            _ => start..end + terminator_at(&source, end),
        },
    };
    Some(Splice {
        range,
        text: String::new(),
    })
}

/// Return the splice that deletes `unit`, the one after `fence`, which nothing
/// closes, or `None` when a blank line before the unit ends the fence too. The
/// next text starts at `following`.
///
/// A blank line in the containers of the fence joins its code, and sets nothing
/// apart. So the blank lines after the unit go with it, up to one that ends the
/// container of the fence that the unit ended. Without such a line, a blank
/// line of the unit's quotes takes the unit's place when it ends that
/// container, and the next text would go on with it. When no blank line can end
/// that container, as when the unit's text ended a list item, the same goes for
/// the innermost one.
fn delete_after_fence(
    document: &DocumentSnapshot,
    fence: &EditUnit,
    unit: &EditUnit,
    following: usize,
) -> Option<Splice> {
    let source = document.source.text();
    let open = &document.syntax(fence.blocks.start)?.containers;
    let outer = &document.syntax(unit.blocks.start)?.containers;
    let shared = open.iter().zip(outer).take_while(|(a, b)| a == b).count();
    let Range { start, end } = unit.range;
    // The first line from byte `at` up to `to` that does not go on with the
    // containers of `prefix`.
    let ending = |prefix: &str, mut at: usize, to: usize| {
        while at < to {
            let end = line_text_end(&source, at);
            if !continues(prefix, &source[at..end]) {
                return Some(at);
            }
            at = end + terminator_at(&source, end);
        }
        None
    };
    let removed = |range, text: &str| {
        Some(Splice {
            range,
            text: text.to_owned(),
        })
    };
    // The quotes that go on from the line before the unit.
    let line = &source[start..end];
    let quotes = &line[..line.len() - line.trim_start_matches(['>', ' ', '\t']).len()];
    let after = |at| at + terminator_at(&source, at);
    let ended = least_prefix(&source, open.get(..=shared).unwrap_or(open));
    if ending(&ended, after(fence.range.end), start).is_some() {
        return None;
    }
    for prefix in [ended, least_prefix(&source, open)] {
        if let Some(at) = ending(&prefix, after(end), following) {
            return removed(start..at, "");
        }
        if following == source.len() {
            let last = following - terminator_before(&source, following);
            return removed(fence.range.end..last, "");
        }
        if !continues(
            &prefix,
            &source[following..line_text_end(&source, following)],
        ) {
            break;
        }
        if !continues(&prefix, quotes) {
            // A blank line after the unit that ends its quotes stays too, so
            // they take in no quote of the next text.
            let rest = ending(quotes, after(end), following).unwrap_or(following);
            let rest = rest - terminator_before(&source, rest);
            return removed(start..rest, quotes.trim_end_matches([' ', '\t']));
        }
    }
    removed(start..following, "")
}

/// Return whether `line` goes on with every container of a block whose lines
/// start at least with `prefix`: it has their quote markers, each after the
/// indent before it in `prefix`, and past them the indent of the innermost one,
/// or nothing.
fn continues(prefix: &str, line: &str) -> bool {
    // The end of the blanks from byte `at` of `text`, and their columns.
    let indent = |text: &str, at: usize| {
        let end = text.len() - text[at..].trim_start_matches([' ', '\t']).len();
        (end, column(&text[..end]) - column(&text[..at]))
    };
    let (mut wanted, mut found) = (0, 0);
    // The blank right after a quote marker is the marker's own.
    let mut own = 0;
    loop {
        let (prefix_end, least) = indent(prefix, wanted);
        let (line_end, columns) = indent(line, found);
        let indented = columns.saturating_sub(own) >= least.saturating_sub(own);
        if !prefix[prefix_end..].starts_with('>') {
            return indented || line_end == line.len();
        }
        if !indented || !line[line_end..].starts_with('>') {
            return false;
        }
        (wanted, found, own) = (prefix_end + 1, line_end + 1, 1);
    }
}

/// Return the column after `text`, the start of a line.
fn column(text: &str) -> usize {
    text.chars().fold(0, next_column)
}

/// Return the column after `c` at `column`. A tab ends at the next multiple of
/// four.
fn next_column(column: usize, c: char) -> usize {
    if c == '\t' {
        column / 4 * 4 + 4
    } else {
        column + 1
    }
}

/// Return whether `unit` is a fence that nothing closes, whose code runs to its
/// end.
fn open_fence(unit: &EditUnit) -> bool {
    unit.kind == EditKind::FencedCode
        && unit
            .own
            .as_ref()
            .is_some_and(|own| own.end == unit.range.end)
}

/// Return the fewest quote markers on a blank line between the line whose
/// text ends at `from` and the line that starts at `to`, or `None` with no
/// line between them.
fn blank_run(source: &str, from: usize, to: usize) -> Option<usize> {
    let first = from + terminator_at(source, from);
    let last = to.checked_sub(terminator_before(source, to))?;
    (first <= last).then(|| {
        lines(&source[first..last])
            .iter()
            .map(|line| line.matches('>').count())
            .min()
            .unwrap_or(0)
    })
}

/// Return the text that sets a new block at `at` apart from the line after
/// it: a blank line in the containers `blank` when a line that is not blank
/// follows, so the line stays out of the block's paragraph, and apart from
/// an item of a loose list.
fn apart(source: &str, at: usize, terminator: &str, blank: &str) -> String {
    let next = source[at..]
        .strip_prefix(terminator)
        .map(|rest| &rest[..line_text_end(rest, 0)]);
    match next {
        Some(line) if !is_blank(line) => format!("{terminator}{blank}"),
        _ => String::new(),
    }
}

/// Return whether `line` is blank: it holds nothing but quote markers and
/// blanks.
fn is_blank(line: &str) -> bool {
    line.trim_start_matches(['>', ' ', '\t']).is_empty()
}

/// Return the length of the line terminator at byte `at` of `source`, or 0
/// where none starts.
fn terminator_at(source: &str, at: usize) -> usize {
    let rest = &source[at..];
    if rest.starts_with("\r\n") {
        2
    } else {
        usize::from(rest.starts_with(['\n', '\r']))
    }
}

/// Return the length of the line terminator that ends just before byte `at`
/// of `source`, a line start, or 0 at the start of the text.
fn terminator_before(source: &str, at: usize) -> usize {
    let before = &source[..at];
    if before.ends_with("\r\n") {
        2
    } else {
        usize::from(before.ends_with(['\n', '\r']))
    }
}

/// Return the end of the text of the last line before the line that starts
/// at `at` that is not blank, or `None` when every line before it is blank.
fn previous_text_end(source: &str, mut at: usize) -> Option<usize> {
    while at > 0 {
        let end = at - terminator_before(source, at);
        let start = line_start(source, end);
        if !is_blank(&source[start..end]) {
            return Some(end);
        }
        at = start;
    }
    None
}

/// Return the start of the first line after the line that ends at `at` that
/// is not blank, or the end of the text.
fn next_text_start(source: &str, mut at: usize) -> usize {
    loop {
        let width = terminator_at(source, at);
        if width == 0 {
            return source.len();
        }
        let start = at + width;
        let end = line_text_end(source, start);
        if !is_blank(&source[start..end]) {
            return start;
        }
        at = end;
    }
}

/// The indent of the lines of a footnote's body after its first.
const FOOTNOTE_INDENT: &str = "    ";

/// Return the prefix of the lines of a new block in the containers of block
/// `index`.
///
/// The lines of the block itself do not tell it. Text right under the marker
/// line of a callout or under a link definition goes on with a paragraph, so it
/// can have any indent, and can leave out the quote markers.
fn block_prefix(document: &DocumentSnapshot, index: usize) -> String {
    (document.syntax(index)).map_or_else(String::new, |syntax| {
        container_prefix(&document.source.text(), &syntax.containers)
    })
}

/// Return the prefix of the lines in `containers`: what the line where the
/// innermost one starts has before it, with blanks in place of list markers and
/// footnote labels, and then a quote marker, the indent of a list item's text,
/// or the indent of a footnote's body.
fn container_prefix(text: &str, containers: &[BlockContainer]) -> String {
    let Some((innermost, outer)) = containers.split_last() else {
        return String::new();
    };
    match *innermost {
        BlockContainer::Quote(start) => prefix_before(text, outer, start) + "> ",
        // A footnote ends one before it, whose indent its label can have.
        BlockContainer::Footnote(_) => container_prefix(text, outer) + FOOTNOTE_INDENT,
        BlockContainer::Item(start) => {
            let Some(marker) = item_marker(text, start) else {
                return container_prefix(text, outer);
            };
            let mut prefix = prefix_before(text, outer, marker.start);
            // The blank right after a quote marker is the marker's own.
            if prefix.ends_with('>') {
                prefix.push(' ');
            }
            prefix.push_str(&" ".repeat(marker.len()));
            let gap = item_gap(column(&prefix), &text[marker.end..]);
            prefix + gap
        }
    }
}

/// Return the text before byte `at` on its line, with blanks in place of list
/// markers and footnote labels. A quote or a list item in `containers` starts
/// at `at`.
fn prefix_before(text: &str, containers: &[BlockContainer], at: usize) -> String {
    let line = line_start(text, at);
    let footnote = containers.iter().rposition(
        |container| matches!(container, BlockContainer::Footnote(start) if *start >= line),
    );
    match footnote {
        // The text of a footnote starts after the blanks past its label.
        Some(footnote) => {
            let start = containers.get(footnote + 1).map_or(at, |next| next.start());
            container_prefix(text, &containers[..=footnote]) + &continuation(&text[start..at])
        }
        None => continuation(&text[line..at]),
    }
}

/// Return the shortest prefix of a line in `containers`. Outside lists and
/// footnotes, a quote marker needs no indent.
fn least_prefix(text: &str, containers: &[BlockContainer]) -> String {
    // The text after the last quote marker.
    let indent = |depth: usize| {
        let mut prefix = container_prefix(text, &containers[..depth]);
        prefix.split_off(prefix.rfind('>').map_or(0, |at| at + 1))
    };
    let mut prefix = String::new();
    for (depth, container) in containers.iter().enumerate() {
        if matches!(container, BlockContainer::Quote(_)) {
            prefix += &indent(depth);
            prefix.push('>');
        }
    }
    prefix + &indent(containers.len())
}

/// Return the blanks between a list marker that ends at `column` and the item's
/// text that the later lines of the item have too, from `text` after the
/// marker: the item's own, or one space for an item that starts with a blank
/// line or with code.
fn item_gap(column: usize, text: &str) -> &str {
    let rest = text.trim_start_matches([' ', '\t']);
    let gap = &text[..text.len() - rest.len()];
    let width = gap.chars().fold(column, next_column) - column;
    if (1..=4).contains(&width) && !rest.is_empty() && !rest.starts_with(['\n', '\r']) {
        gap
    } else {
        " "
    }
}

/// Return the bytes of the whole lines that hold `source`, from the start of
/// its first line to the end of the text of its last.
fn block_lines(text: &str, source: &Range<usize>) -> Range<usize> {
    let start = source.start.min(text.len());
    let mut end = source.end.clamp(start, text.len());
    // The block's terminator ends its last line, which holds the byte before.
    while end > start && matches!(text.as_bytes()[end - 1], b'\n' | b'\r') {
        end -= 1;
    }
    line_start(text, start)..line_text_end(text, end)
}

/// Return `own` moved inside `lines` and onto character boundaries.
fn inside(text: &str, own: Range<usize>, lines: &Range<usize>) -> Range<usize> {
    let clamp = |at: usize| {
        let mut at = at.clamp(lines.start, lines.end);
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        at
    };
    let start = clamp(own.start);
    start..clamp(own.end).max(start)
}

/// Return the start of the line that holds byte `at`: the byte after the
/// last line terminator before it, or the start of `text`.
fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind(['\n', '\r']).map_or(0, |found| found + 1)
}

/// Return the line terminator of the text in `range`: the first one in it,
/// or else the one after it, or else the first in `source`, or else LF.
pub(crate) fn line_terminator(source: &str, range: &Range<usize>) -> &'static str {
    let found = source[range.clone()]
        .find(['\n', '\r'])
        .map(|offset| range.start + offset)
        .or_else(|| (range.end < source.len()).then_some(range.end))
        .or_else(|| source.find(['\n', '\r']));
    match found.map(|at| &source.as_bytes()[at..]) {
        Some([b'\r', b'\n', ..]) => "\r\n",
        Some([b'\r', ..]) => "\r",
        _ => "\n",
    }
}

/// Split `text` into lines at CRLF, LF, and CR.
fn lines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(['\n', '\r']) {
        out.push(&rest[..at]);
        rest = &rest[at + terminator_at(rest, at)..];
    }
    out.push(rest);
    out
}

/// Return `text` without line terminators at its end.
fn trim_breaks(text: &str) -> &str {
    text.trim_end_matches(['\n', '\r'])
}

/// Return the prefix of a block's continuation lines from the text before
/// the own text on its first line. Quote markers and blanks stay, and every
/// other character, such as a list marker, a task box, or a footnote label,
/// becomes one space, so each column stays where it was.
fn continuation(prefix: &str) -> String {
    let mut bracket = false;
    prefix
        .chars()
        .map(|c| {
            let out = match c {
                '>' if !bracket => '>',
                ' ' | '\t' => c,
                _ => ' ',
            };
            match c {
                '[' => bracket = true,
                ']' => bracket = false,
                _ => {}
            }
            out
        })
        .collect()
}

/// Separate a non-empty `text` that replaces an empty own text from the
/// marks around it: a blank after a `#` or `]` before it, and before a
/// closing `#` after it.
fn separated(source: &str, own: &Range<usize>, mut text: String) -> String {
    if !own.is_empty() || text.is_empty() {
        return text;
    }
    if source[..own.start]
        .chars()
        .next_back()
        .is_some_and(|c| !matches!(c, ' ' | '\t' | '\n' | '\r'))
    {
        text.insert(0, ' ');
    }
    if source[own.end..].starts_with('#') {
        text.push(' ');
    }
    text
}

#[cfg(test)]
mod tests;
