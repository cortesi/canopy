//! Vi operator-pending commands (`d`, `c`, `y`, `>`, `<`) and standalone
//! normal/visual edits (`r`, `X`, `s`, `J`, `~`).

use canopy::{Context, text};

use super::{
    Entry, Motion, RepeatableEdit, Target, VisualMode,
    motion::{self, FindSpec, ObjectMatch, ParagraphMove, Vim, VisualArea},
    visual::TextObject,
};
use crate::{
    editor::widget::Editor,
    text_buffer::{TextBuffer, TextPosition, TextRange},
};

/// A vi operator that takes a motion, text object, or doubled-operator line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::editor) enum Operator {
    /// `d`: delete into the yank register.
    Delete,
    /// `c`: delete into the yank register and enter insert mode.
    Change,
    /// `y`: yank into the yank register.
    Yank,
    /// `>`: indent affected lines right by one tab stop.
    Indent,
    /// `<`: outdent affected lines left by one tab stop.
    Outdent,
}

impl Operator {
    /// Return whether this operator modifies the buffer.
    pub(super) fn edits(self) -> bool {
        !matches!(self, Self::Yank)
    }

    /// Return the character that starts and doubles this operator.
    pub(super) fn key(self) -> char {
        match self {
            Self::Delete => 'd',
            Self::Change => 'c',
            Self::Yank => 'y',
            Self::Indent => '>',
            Self::Outdent => '<',
        }
    }
}

/// What an operator acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::editor) enum OperatorTarget {
    /// Doubled operator (`dd`, `cc`, `yy`, `>>`, `<<`): current logical line.
    Line,
    /// A cursor motion (`dw`, `d$`, `dj`, `dt.`, `d}`, ...).
    Motion(Motion),
    /// A text object (`diw`, `ca"`, `yi(`, `dip`, ...), around when `true`.
    Object(TextObject, bool),
}

/// Resolved range for an operator invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResolvedTarget {
    /// A buffer span to act on. For `linewise`, the operator takes the whole
    /// lines that `range` touches. A yank and an undo put the cursor at the
    /// start of `range`, which may be in an indent.
    Range {
        /// Half-open span of text to operate on.
        range: TextRange,
        /// Whether the span represents whole logical lines.
        linewise: bool,
    },
    /// An empty inner object (`ci"`, `ci(`) or empty change position where `c`
    /// enters insert mode at `TextPosition` without deleting anything.
    EmptyInsert(TextPosition),
}

/// Toggle the Unicode case of each character in `text`.
fn flip_case(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_uppercase() {
            out.extend(ch.to_lowercase());
        } else if ch.is_lowercase() {
            out.extend(ch.to_uppercase());
        } else {
            out.push(ch);
        }
    }
    out
}

/// Resolve `object` (`include` = `true` for `a`, `false` for `i`) on `buffer`,
/// updating `area` when [`ObjectMatch::Matched`] is returned.
pub(super) fn resolve_text_object(
    buffer: &TextBuffer,
    area: &mut VisualArea,
    object: TextObject,
    include: bool,
) -> ObjectMatch {
    let mut vim = Vim::new(buffer, area.cursor);
    let matched = match object {
        TextObject::Word => vim.current_word(area, include),
        TextObject::BigWord => vim.with_bigword(true).current_word(area, include),
        TextObject::Sentence => vim.current_sent(area, include),
        TextObject::Paragraph => vim.current_par(area, include),
        TextObject::Quote(quote) => return vim.current_quote(area, quote, include),
        TextObject::Block(open, close) => return vim.current_block(area, open, close, include),
    };
    if matched {
        ObjectMatch::Matched
    } else {
        ObjectMatch::None
    }
}

impl Editor {
    /// Return a linewise range covering logical lines `first..=last` (excluding
    /// the trailing line break on `last`).
    pub(super) fn line_span(&self, first: usize, last: usize) -> TextRange {
        TextRange::new(
            TextPosition::new(first, 0),
            self.buffer.line_end_position(last, false),
        )
    }

    /// Return the linewise target of logical lines `first..=last`.
    fn whole_lines(&self, first: usize, last: usize) -> ResolvedTarget {
        ResolvedTarget::Range {
            range: self.line_span(first, last),
            linewise: true,
        }
    }

    /// Resolve `(op, target)` from the current cursor.
    fn resolve_operator_target(
        &mut self,
        op: Operator,
        target: OperatorTarget,
        ctx: &dyn Context,
    ) -> Option<ResolvedTarget> {
        match target {
            OperatorTarget::Line => {
                let line = self.buffer.cursor().line;
                Some(self.whole_lines(line, line))
            }
            OperatorTarget::Object(object, include) => {
                let clamped = motion::clamp_to_char(&self.buffer, self.buffer.cursor());
                let clamped = motion::grapheme_start(&self.buffer, clamped);
                let mut area = VisualArea {
                    anchor: clamped,
                    cursor: clamped,
                    linewise: false,
                };
                match resolve_text_object(&self.buffer, &mut area, object, include) {
                    ObjectMatch::Matched => {
                        let first = area.anchor.min(area.cursor);
                        let last = area.anchor.max(area.cursor);
                        if area.linewise {
                            Some(self.whole_lines(first.line, last.line))
                        } else {
                            // A word ends in its line, so one that ends on an
                            // empty line leaves the line break. A delete of
                            // more lines with only blanks before them takes
                            // it, as Vim then deletes whole lines.
                            let word = matches!(object, TextObject::Word | TextObject::BigWord);
                            let lines = op == Operator::Delete
                                && first.line < last.line
                                && first.column
                                    <= motion::first_non_blank(&self.buffer, first.line);
                            let end = if word
                                && !lines
                                && last.column >= self.buffer.line_char_len(last.line)
                            {
                                last
                            } else {
                                self.after_char(last)
                            };
                            if op == Operator::Delete {
                                return Self::charwise(op, first, end);
                            }
                            // A yank or a change of nothing empties the
                            // register.
                            Some(ResolvedTarget::Range {
                                range: TextRange::new(first, end),
                                linewise: false,
                            })
                        }
                    }
                    ObjectMatch::EmptyAt(pos) => {
                        (op == Operator::Change).then_some(ResolvedTarget::EmptyInsert(pos))
                    }
                    ObjectMatch::None => None,
                }
            }
            OperatorTarget::Motion(motion) => self.resolve_operator_motion(op, motion, ctx),
        }
    }

    /// Resolve a motion target for `op`.
    fn resolve_operator_motion(
        &mut self,
        op: Operator,
        motion: Motion,
        ctx: &dyn Context,
    ) -> Option<ResolvedTarget> {
        let cursor = self.buffer.cursor();
        let line = cursor.line;
        let line_len = self.buffer.line_char_len(line);
        let lines = self.buffer.line_count().max(1);

        match motion {
            Motion::Left => {
                let prev = TextPosition::new(line, motion::prev_column(&self.buffer, cursor));
                Self::charwise(op, prev, cursor)
            }
            Motion::Right => {
                let next = TextPosition::new(line, motion::next_column(&self.buffer, cursor));
                Self::charwise(op, cursor, next)
            }
            // In operator-pending mode, vertical motions always operate on
            // whole logical lines so edits never depend on viewport wrap width.
            Motion::Down => (line + 1 < lines).then(|| self.whole_lines(line, line + 1)),
            Motion::Up => (line > 0).then(|| self.whole_lines(line - 1, line)),
            // `j` and `k` after an operator are the line motions above.
            Motion::Row(_) => None,
            Motion::Top => Some(self.whole_lines(0, line)),
            Motion::Bottom => Some(self.whole_lines(line, lines - 1)),
            Motion::LineStart => Self::charwise(op, TextPosition::new(line, 0), cursor),
            Motion::FirstNonBlank => {
                let target = TextPosition::new(line, motion::first_non_blank(&self.buffer, line));
                Self::charwise(op, cursor, target)
            }
            Motion::LineEnd => Self::charwise(op, cursor, TextPosition::new(line, line_len)),
            Motion::RowStart | Motion::RowFirstNonBlank | Motion::RowEnd => {
                self.resolve_row_edge_operator(op, motion, ctx)
            }
            Motion::WordForward
            | Motion::BigWordForward
            | Motion::WordEnd
            | Motion::BigWordEnd
            | Motion::WordBackward
            | Motion::BigWordBackward => self.resolve_word_operator(op, motion),
            Motion::ParagraphForward => self.resolve_paragraph_operator(op, true),
            Motion::ParagraphBackward => self.resolve_paragraph_operator(op, false),
            Motion::Find(kind, ch) => {
                self.vi.last_find = Some(FindSpec { kind, ch });
                self.resolve_find_operator(op, cursor, kind, ch, false)
            }
            Motion::RepeatFind(reverse) => {
                let spec = self.vi.last_find?;
                let kind = if reverse {
                    spec.kind.reversed()
                } else {
                    spec.kind
                };
                self.resolve_find_operator(op, cursor, kind, spec.ch, true)
            }
        }
    }

    /// Return the charwise target of `op` between two positions, in any order.
    /// Where they are the same, a change inserts text there, as in Vim, and
    /// the other operators do nothing. Vim still shifts the line for `>` and
    /// `<`.
    fn charwise(op: Operator, a: TextPosition, b: TextPosition) -> Option<ResolvedTarget> {
        if a == b {
            return (op == Operator::Change).then_some(ResolvedTarget::EmptyInsert(a));
        }
        Some(ResolvedTarget::Range {
            range: TextRange::new(a.min(b), a.max(b)),
            linewise: false,
        })
    }

    /// Return what an operator covers with an exclusive motion between `start`
    /// and a later `end`.
    ///
    /// As in Vim, an `end` at the start of a line moves back to the end of the
    /// line before it, so the operator keeps that line break. If `start` is
    /// then at or before the first non-blank of its line, the operator takes
    /// whole lines.
    fn exclusive_range(
        &self,
        op: Operator,
        start: TextPosition,
        end: TextPosition,
    ) -> Option<ResolvedTarget> {
        if end.column > 0 || end.line <= start.line {
            return Self::charwise(op, start, end);
        }
        let end = self.buffer.line_end_position(end.line - 1, false);
        if start.column <= motion::first_non_blank(&self.buffer, start.line) {
            return Some(ResolvedTarget::Range {
                range: TextRange::new(start, end),
                linewise: true,
            });
        }
        Self::charwise(op, start, end)
    }

    /// Resolve `g0`, `g^`, or `g$` for an operator.
    fn resolve_row_edge_operator(
        &mut self,
        op: Operator,
        motion: Motion,
        ctx: &dyn Context,
    ) -> Option<ResolvedTarget> {
        let cursor = self.buffer.cursor();
        let target = self.row_edge(motion, ctx)?;
        if motion != Motion::RowEnd {
            return Self::charwise(op, cursor, target);
        }
        let end = if target.column < self.buffer.line_char_len(target.line) {
            self.after_char(target)
        } else {
            target
        };
        Self::charwise(op, cursor, end.max(cursor))
    }

    /// Resolve `w`/`W`, `e`/`E`, or `b`/`B` for an operator, including Vim's
    /// `cw`/`cW` word-end rule.
    fn resolve_word_operator(&self, op: Operator, motion: Motion) -> Option<ResolvedTarget> {
        let cursor = self.buffer.cursor();
        let line = cursor.line;
        let line_len = self.buffer.line_char_len(line);
        let bigword = matches!(
            motion,
            Motion::BigWordForward | Motion::BigWordEnd | Motion::BigWordBackward
        );
        match motion {
            Motion::WordForward | Motion::BigWordForward => {
                if cursor.column >= line_len {
                    return Self::charwise(op, cursor, cursor);
                }
                if op == Operator::Change {
                    return self.resolve_change_word(cursor, line, line_len, bigword);
                }
                // On the last character of the text the motion fails, but it
                // still covers that character, as in Vim.
                let mut vim = Vim::new(&self.buffer, cursor).with_bigword(bigword);
                vim.fwd_word(true);
                let target = if vim.cursor().line > line {
                    TextPosition::new(line, line_len)
                } else {
                    vim.cursor()
                };
                Self::charwise(op, cursor, target)
            }
            Motion::WordEnd | Motion::BigWordEnd => {
                let start = motion::clamp_to_char(&self.buffer, cursor);
                let mut vim = Vim::new(&self.buffer, start).with_bigword(bigword);
                // With no word end left, the motion covers the rest of the
                // text, as in Vim.
                vim.end_word(false, false);
                let last = motion::clamp_to_char(&self.buffer, vim.cursor());
                Self::charwise(op, start, self.after_char(last))
            }
            Motion::WordBackward | Motion::BigWordBackward => {
                let mut vim = Vim::new(&self.buffer, cursor).with_bigword(bigword);
                if !vim.bck_word(false) {
                    return None;
                }
                self.exclusive_range(op, vim.cursor(), cursor)
            }
            _ => None,
        }
    }

    /// Resolve Vim's `cw`/`cW`: on a non-blank character, change through the
    /// end of the word, leaving trailing blanks intact.
    fn resolve_change_word(
        &self,
        cursor: TextPosition,
        line: usize,
        line_len: usize,
        bigword: bool,
    ) -> Option<ResolvedTarget> {
        let line_text = self.buffer.line_text(line);
        let at_blank = line_text
            .chars()
            .nth(cursor.column)
            .is_some_and(|ch| matches!(ch, ' ' | '\t'));
        let mut vim = Vim::new(&self.buffer, cursor).with_bigword(bigword);
        let end = if !at_blank {
            vim.end_word(true, true);
            let end_pos = vim.cursor();
            if end_pos.line == line {
                self.after_char(end_pos)
            } else {
                TextPosition::new(line, line_len)
            }
        } else {
            vim.fwd_word(true);
            if vim.cursor().line > line {
                TextPosition::new(line, line_len)
            } else {
                vim.cursor()
            }
        };
        Some(ResolvedTarget::Range {
            range: TextRange::new(cursor, end),
            linewise: false,
        })
    }

    /// Resolve `{` or `}` for an operator.
    fn resolve_paragraph_operator(&self, op: Operator, forward: bool) -> Option<ResolvedTarget> {
        let cursor = self.buffer.cursor();
        let mut vim = Vim::new(&self.buffer, cursor);
        let Some(ParagraphMove { target, hit_eof }) = vim.find_paragraph(forward) else {
            // `}` at the end of the text still covers the last character, and
            // `{` at the start covers nothing.
            let last = motion::clamp_to_char(&self.buffer, cursor);
            let end = if forward { self.after_char(last) } else { last };
            return Self::charwise(op, last, end);
        };
        if !forward {
            return self.exclusive_range(op, target, cursor);
        }
        if !hit_eof {
            return self.exclusive_range(op, cursor, target);
        }
        if cursor.column == 0 {
            return Some(self.whole_lines(cursor.line, target.line));
        }
        Self::charwise(op, cursor, self.after_char(target))
    }

    /// Resolve an inline character find (`f`/`F`/`t`/`T`/`;`/`,`) for an
    /// operator. Forward finds are inclusive; backward finds are exclusive.
    fn resolve_find_operator(
        &self,
        op: Operator,
        cursor: TextPosition,
        kind: motion::FindKind,
        ch: char,
        repeat: bool,
    ) -> Option<ResolvedTarget> {
        let start = if kind.is_forward() {
            motion::clamp_to_char(&self.buffer, cursor)
        } else {
            cursor
        };
        let target = motion::find_char(&self.buffer, start, kind, ch, repeat)?;
        let end = if kind.is_forward() {
            self.after_char(target)
        } else {
            target
        };
        Self::charwise(op, start, end)
    }

    /// Run `op` on `target`, recording it for `.` when `record` is true.
    /// Returns whether the operator ran.
    pub(super) fn run_operator(
        &mut self,
        op: Operator,
        target: OperatorTarget,
        record: bool,
        ctx: &dyn Context,
    ) -> bool {
        if op.edits() && self.config.interaction.read_only() {
            return false;
        }
        let Some(resolved) = self.resolve_operator_target(op, target, ctx) else {
            return false;
        };
        match op {
            Operator::Delete => {
                let ResolvedTarget::Range { range, linewise } = resolved else {
                    return false;
                };
                self.delete_resolved(range, linewise);
                if record {
                    self.vi.last_edit = Some(RepeatableEdit::Operator { op, target });
                }
            }
            Operator::Change => match resolved {
                ResolvedTarget::EmptyInsert(pos) => {
                    self.buffer.set_cursor(pos);
                    self.enter_insert(Entry::OperatorChange(target));
                    self.update_preferred_column();
                }
                ResolvedTarget::Range { range, linewise } => {
                    self.set_yank(range, linewise);
                    self.buffer.set_cursor(range.start);
                    self.enter_insert(Entry::OperatorChange(target));
                    let range = if linewise {
                        self.line_span(range.start.line, range.end.line)
                    } else {
                        range
                    };
                    if !range.is_empty() {
                        self.replace_range(range, "");
                    }
                    self.update_preferred_column();
                }
            },
            Operator::Yank => {
                let ResolvedTarget::Range { range, linewise } = resolved else {
                    return false;
                };
                self.set_yank(range, linewise);
                if target != OperatorTarget::Line {
                    let landing = motion::clamp_to_char(&self.buffer, range.start);
                    self.buffer.set_cursor(landing);
                    self.update_preferred_column();
                }
            }
            Operator::Indent | Operator::Outdent => {
                let ResolvedTarget::Range { range, .. } = resolved else {
                    return false;
                };
                if !self.config.multiline {
                    return false;
                }
                self.indent_lines(range.start.line, range.end.line, op == Operator::Indent);
                let cursor = TextPosition::new(
                    range.start.line,
                    motion::first_non_blank(&self.buffer, range.start.line),
                );
                self.buffer.set_cursor(cursor);
                self.update_preferred_column();
                if record {
                    self.vi.last_edit = Some(RepeatableEdit::Operator { op, target });
                }
            }
        }
        true
    }

    /// Delete a resolved charwise or linewise range into the yank register.
    fn delete_resolved(&mut self, range: TextRange, linewise: bool) {
        if !linewise {
            self.set_yank(range, false);
            self.buffer.set_cursor(range.start);
            if !range.is_empty() {
                self.replace_range(range, "");
            }
            let cursor = motion::clamp_to_char(&self.buffer, range.start);
            self.buffer.set_cursor(cursor);
            self.update_preferred_column();
            return;
        }
        let line = self.delete_lines(range);
        let col = motion::first_non_blank(&self.buffer, line);
        self.buffer.set_cursor(TextPosition::new(line, col));
        self.update_preferred_column();
    }

    /// Delete the lines that `range` touches, with their line break, into the
    /// yank register. Return the line that takes their place, or the last line.
    pub(super) fn delete_lines(&mut self, range: TextRange) -> usize {
        let (first, last) = (range.start.line, range.end.line);
        self.set_yank(range, true);
        let lines = self.line_span(first, last);
        let delete = if last + 1 < self.buffer.line_count() {
            TextRange::new(lines.start, TextPosition::new(last + 1, 0))
        } else if first > 0 {
            TextRange::new(self.buffer.line_end_position(first - 1, false), lines.end)
        } else {
            lines
        };
        // A caret at the start is what undo restores.
        self.buffer.set_cursor(range.start);
        self.replace_range(delete, "");
        first.min(self.buffer.line_count().saturating_sub(1))
    }

    /// Indent (`right`) or outdent logical lines `first..=last` by one tab stop
    /// in a single undo transaction.
    pub(super) fn indent_lines(&mut self, first: usize, last: usize, right: bool) {
        let tab_stop = self.config.tab_stop.max(1);
        let tab = " ".repeat(tab_stop);
        let mut transaction = self.buffer.transaction();
        for line in first..=last {
            let line_start = TextPosition::new(line, 0);
            let text = transaction.line_text(line);
            if right {
                if !text.is_empty() {
                    transaction.replace_range(TextRange::new(line_start, line_start), &tab);
                }
            } else {
                let remove = text
                    .chars()
                    .take(tab_stop)
                    .take_while(|c| *c == ' ')
                    .count();
                if remove > 0 {
                    let end = TextPosition::new(line, remove);
                    transaction.replace_range(TextRange::new(line_start, end), "");
                }
            }
        }
    }

    /// Return the range of the grapheme under the cursor, which is the last one
    /// of the line from the end of a line, or `None` on an empty line.
    fn char_under_cursor(&self) -> Option<TextRange> {
        let cursor = motion::clamp_to_char(&self.buffer, self.buffer.cursor());
        if cursor.column >= self.buffer.line_char_len(cursor.line) {
            return None;
        }
        let start = motion::grapheme_start(&self.buffer, cursor);
        let end = TextPosition::new(start.line, motion::next_column(&self.buffer, start));
        Some(TextRange::new(start, end))
    }

    /// `x`: delete the grapheme under the cursor.
    pub(super) fn delete_char_forward(&mut self) -> bool {
        if self.config.interaction.read_only() {
            return false;
        }
        let Some(range) = self.char_under_cursor() else {
            return false;
        };
        self.set_yank(range, false);
        self.replace_range(range, "");
        let cursor = motion::clamp_to_char(&self.buffer, range.start);
        self.buffer.set_cursor(cursor);
        self.update_preferred_column();
        true
    }

    /// `X`: delete the grapheme before the cursor on the current line.
    pub(super) fn delete_char_backward(&mut self) -> bool {
        if self.config.interaction.read_only() {
            return false;
        }
        let cursor = self.buffer.cursor();
        if cursor.column == 0 {
            return false;
        }
        let prev = TextPosition::new(cursor.line, motion::prev_column(&self.buffer, cursor));
        let range = TextRange::new(prev, cursor);
        self.set_yank(range, false);
        self.replace_range(range, "");
        self.buffer.set_cursor(prev);
        self.update_preferred_column();
        true
    }

    /// `r<ch>`: replace the grapheme under the cursor with `ch`.
    pub(super) fn replace_char(&mut self, ch: char) -> bool {
        if self.config.interaction.read_only() {
            return false;
        }
        let Some(range) = self.char_under_cursor() else {
            return false;
        };
        let mut buf = [0u8; 4];
        let replacement = ch.encode_utf8(&mut buf);
        self.replace_range(range, replacement);
        self.buffer.set_cursor(range.start);
        self.update_preferred_column();
        true
    }

    /// `r<ch>` in visual mode: replace every non-newline character in the
    /// selection with `ch`, and leave visual mode at the selection start.
    pub(super) fn visual_replace_char(&mut self, mode: VisualMode, ch: char) {
        if self.config.interaction.read_only() {
            self.exit_visual();
            return;
        }
        let range = self.visual_range(mode);
        let extent = self.visual_extent(mode);
        let original = self.buffer.range_text(range);
        let mut replacement = String::with_capacity(original.len());
        for grapheme in text::graphemes(&original) {
            if matches!(grapheme, "\n" | "\r\n" | "\r") {
                replacement.push_str(grapheme);
            } else {
                replacement.push(ch);
            }
        }
        self.transition(Target::Normal);
        self.buffer.set_cursor(range.start);
        if !range.is_empty() {
            self.replace_range(range, &replacement);
        }
        let cursor = motion::clamp_to_char(&self.buffer, range.start);
        self.buffer.set_cursor(cursor);
        self.update_preferred_column();
        self.vi.last_edit = Some(RepeatableEdit::VisualReplaceChar(extent, ch));
    }

    /// `J`: join the current line with the next line.
    pub(super) fn join_lines(&mut self) -> bool {
        if self.config.interaction.read_only() || !self.config.multiline {
            return false;
        }
        let line = self.buffer.cursor().line;
        if line + 1 >= self.buffer.line_count() {
            return false;
        }
        let current = self.buffer.line_text(line);
        let next = self.buffer.line_text(line + 1);
        let current_len = current.chars().count();
        let leading_blanks = next.chars().take_while(|c| matches!(c, ' ' | '\t')).count();
        let next_empty = leading_blanks == next.chars().count();
        let sep = if current.is_empty()
            || next_empty
            || current.ends_with(' ')
            || current.ends_with('\t')
        {
            ""
        } else {
            " "
        };
        let range = TextRange::new(
            TextPosition::new(line, current_len),
            TextPosition::new(line + 1, leading_blanks),
        );
        self.replace_range(range, sep);
        let landing = motion::clamp_to_char(&self.buffer, TextPosition::new(line, current_len));
        self.buffer.set_cursor(landing);
        self.update_preferred_column();
        true
    }

    /// `~`: toggle the case of the grapheme under the cursor and advance right.
    pub(super) fn toggle_case_char(&mut self) -> bool {
        if self.config.interaction.read_only() {
            return false;
        }
        let Some(range) = self.char_under_cursor() else {
            return false;
        };
        let start = range.start;
        let toggled = flip_case(&self.buffer.range_text(range));
        let delta = toggled.chars().count();
        self.replace_range(range, &toggled);
        let new_len = self.buffer.line_char_len(start.line);
        let next_col = start.column.saturating_add(delta);
        let landing = if next_col < new_len {
            TextPosition::new(start.line, next_col)
        } else {
            motion::clamp_to_char(&self.buffer, TextPosition::new(start.line, new_len))
        };
        self.buffer.set_cursor(landing);
        self.update_preferred_column();
        true
    }

    /// `~` in visual mode: toggle case of the selected text and exit visual.
    pub(super) fn visual_toggle_case(&mut self, mode: VisualMode) {
        if self.config.interaction.read_only() {
            self.exit_visual();
            return;
        }
        let range = self.visual_range(mode);
        let extent = self.visual_extent(mode);
        let toggled = flip_case(&self.buffer.range_text(range));
        self.transition(Target::Normal);
        self.buffer.set_cursor(range.start);
        if !range.is_empty() {
            self.replace_range(range, &toggled);
        }
        let cursor = motion::clamp_to_char(&self.buffer, range.start);
        self.buffer.set_cursor(cursor);
        self.update_preferred_column();
        self.vi.last_edit = Some(RepeatableEdit::VisualToggleCase(extent));
    }

    /// `s`: delete the grapheme under the cursor on the current line (called
    /// inside an open insert transaction).
    pub(super) fn substitute_char_in_insert(&mut self) {
        let Some(range) = self.char_under_cursor() else {
            return;
        };
        self.set_yank(range, false);
        self.buffer.set_cursor(range.start);
        self.replace_range(range, "");
    }
}
