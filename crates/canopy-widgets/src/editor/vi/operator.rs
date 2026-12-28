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
    /// A buffer span to act on. For `linewise`, `range` runs from column 0 of
    /// the first line to the end of the last line (before its line break).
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
    match object {
        TextObject::Word => {
            if vim.current_word(area, include) {
                ObjectMatch::Matched
            } else {
                ObjectMatch::None
            }
        }
        TextObject::BigWord => {
            let mut vim = vim.with_bigword(true);
            if vim.current_word(area, include) {
                ObjectMatch::Matched
            } else {
                ObjectMatch::None
            }
        }
        TextObject::Sentence => {
            if vim.current_sent(area, include) {
                ObjectMatch::Matched
            } else {
                ObjectMatch::None
            }
        }
        TextObject::Paragraph => {
            if vim.current_par(area, include) {
                ObjectMatch::Matched
            } else {
                ObjectMatch::None
            }
        }
        TextObject::Quote(quote) => vim.current_quote(area, quote, include),
        TextObject::Block(open, close) => vim.current_block(area, open, close, include),
    }
}

impl Editor {
    /// Return a linewise range covering logical lines `first..=last` (excluding
    /// the trailing line break on `last`).
    fn line_span(&self, first: usize, last: usize) -> TextRange {
        let (first, last) = if first <= last {
            (first, last)
        } else {
            (last, first)
        };
        TextRange::new(
            TextPosition::new(first, 0),
            self.buffer.line_end_position(last, false),
        )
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
                Some(ResolvedTarget::Range {
                    range: self.line_span(line, line),
                    linewise: true,
                })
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
                            Some(ResolvedTarget::Range {
                                range: self.line_span(first.line, last.line),
                                linewise: true,
                            })
                        } else {
                            Some(ResolvedTarget::Range {
                                range: TextRange::new(first, self.after_char(last)),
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
            Motion::Left => (cursor.column > 0).then(|| {
                let prev = TextPosition::new(line, motion::prev_column(&self.buffer, cursor));
                ResolvedTarget::Range {
                    range: TextRange::new(prev, cursor),
                    linewise: false,
                }
            }),
            Motion::Right => (cursor.column < line_len).then(|| {
                let next = TextPosition::new(line, motion::next_column(&self.buffer, cursor));
                ResolvedTarget::Range {
                    range: TextRange::new(cursor, next),
                    linewise: false,
                }
            }),
            // In operator-pending mode, vertical motions always operate on
            // whole logical lines so edits never depend on viewport wrap width.
            Motion::Down | Motion::Row(1) => (line + 1 < lines).then(|| ResolvedTarget::Range {
                range: self.line_span(line, line + 1),
                linewise: true,
            }),
            Motion::Up | Motion::Row(-1) => (line > 0).then(|| ResolvedTarget::Range {
                range: self.line_span(line - 1, line),
                linewise: true,
            }),
            Motion::Row(_) => None,
            Motion::Top => Some(ResolvedTarget::Range {
                range: self.line_span(0, line),
                linewise: true,
            }),
            Motion::Bottom => Some(ResolvedTarget::Range {
                range: self.line_span(line, lines - 1),
                linewise: true,
            }),
            Motion::LineStart => (cursor.column > 0).then(|| ResolvedTarget::Range {
                range: TextRange::new(TextPosition::new(line, 0), cursor),
                linewise: false,
            }),
            Motion::FirstNonBlank => {
                let target = TextPosition::new(line, motion::first_non_blank(&self.buffer, line));
                Self::exclusive_between(cursor, target)
            }
            Motion::LineEnd => {
                let end = TextPosition::new(line, line_len);
                if cursor == end {
                    (op == Operator::Change).then_some(ResolvedTarget::EmptyInsert(end))
                } else {
                    Some(ResolvedTarget::Range {
                        range: TextRange::new(cursor, end),
                        linewise: false,
                    })
                }
            }
            Motion::RowStart | Motion::RowFirstNonBlank | Motion::RowEnd => {
                self.resolve_row_edge_operator(op, motion, ctx)
            }
            Motion::WordForward
            | Motion::BigWordForward
            | Motion::WordEnd
            | Motion::BigWordEnd
            | Motion::WordBackward
            | Motion::BigWordBackward => self.resolve_word_operator(op, motion),
            Motion::ParagraphForward => self.resolve_paragraph_operator(true),
            Motion::ParagraphBackward => self.resolve_paragraph_operator(false),
            Motion::Find(kind, ch) => {
                self.vi.last_find = Some(FindSpec { kind, ch });
                self.resolve_find_operator(cursor, kind, ch, false)
            }
            Motion::RepeatFind(reverse) => {
                let spec = self.vi.last_find?;
                let kind = if reverse {
                    spec.kind.reversed()
                } else {
                    spec.kind
                };
                self.resolve_find_operator(cursor, kind, spec.ch, true)
            }
        }
    }

    /// Return an exclusive charwise range between two distinct positions.
    fn exclusive_between(a: TextPosition, b: TextPosition) -> Option<ResolvedTarget> {
        (a != b).then(|| ResolvedTarget::Range {
            range: TextRange::new(a.min(b), a.max(b)),
            linewise: false,
        })
    }

    /// Resolve `g0`, `g^`, or `g$` for an operator.
    fn resolve_row_edge_operator(
        &mut self,
        op: Operator,
        motion: Motion,
        ctx: &dyn Context,
    ) -> Option<ResolvedTarget> {
        let cursor = self.buffer.cursor();
        let line = cursor.line;
        let line_len = self.buffer.line_char_len(line);
        match motion {
            Motion::RowStart => {
                let target = match self.current_row_segment(ctx) {
                    Some((_, seg_line, segment)) => TextPosition::new(seg_line, segment.start_char),
                    None => TextPosition::new(line, 0),
                };
                Self::exclusive_between(cursor, target)
            }
            Motion::RowFirstNonBlank => {
                let target = match self.current_row_segment(ctx) {
                    Some((_, seg_line, segment)) => TextPosition::new(
                        seg_line,
                        motion::first_non_blank_in(
                            &self.buffer,
                            seg_line,
                            segment.start_char,
                            segment.end_char,
                        ),
                    ),
                    None => TextPosition::new(line, motion::first_non_blank(&self.buffer, line)),
                };
                Self::exclusive_between(cursor, target)
            }
            Motion::RowEnd => {
                let target = match self.current_row_segment(ctx) {
                    Some((row, _, _)) => self.layout.position_in_row(&self.buffer, row, usize::MAX),
                    None => TextPosition::new(line, line_len),
                };
                let end = if target.column < self.buffer.line_char_len(target.line) {
                    self.after_char(target)
                } else {
                    target
                };
                if cursor >= end {
                    (op == Operator::Change).then_some(ResolvedTarget::EmptyInsert(cursor))
                } else {
                    Some(ResolvedTarget::Range {
                        range: TextRange::new(cursor, end),
                        linewise: false,
                    })
                }
            }
            _ => None,
        }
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
                    return (op == Operator::Change).then_some(ResolvedTarget::EmptyInsert(cursor));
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
                (target > cursor).then(|| ResolvedTarget::Range {
                    range: TextRange::new(cursor, target),
                    linewise: false,
                })
            }
            Motion::WordEnd | Motion::BigWordEnd => {
                let start = motion::clamp_to_char(&self.buffer, cursor);
                let mut vim = Vim::new(&self.buffer, start).with_bigword(bigword);
                // With no word end left, the motion covers the rest of the
                // text, as in Vim.
                vim.end_word(false, false);
                let last = motion::clamp_to_char(&self.buffer, vim.cursor());
                Self::exclusive_between(start, self.after_char(last))
            }
            Motion::WordBackward | Motion::BigWordBackward => {
                let mut vim = Vim::new(&self.buffer, cursor).with_bigword(bigword);
                if !vim.bck_word(false) {
                    return None;
                }
                let target = vim.cursor();
                (target < cursor).then(|| ResolvedTarget::Range {
                    range: TextRange::new(target, cursor),
                    linewise: false,
                })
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
    fn resolve_paragraph_operator(&self, forward: bool) -> Option<ResolvedTarget> {
        let cursor = self.buffer.cursor();
        let mut vim = Vim::new(&self.buffer, cursor);
        let ParagraphMove { target, hit_eof } = vim.find_paragraph(forward)?;
        if forward {
            if cursor.column == 0 && !hit_eof && target.line > cursor.line {
                Some(ResolvedTarget::Range {
                    range: self.line_span(cursor.line, target.line - 1),
                    linewise: true,
                })
            } else if cursor.column == 0 && hit_eof {
                Some(ResolvedTarget::Range {
                    range: self.line_span(cursor.line, target.line),
                    linewise: true,
                })
            } else {
                let end = if hit_eof {
                    self.after_char(target)
                } else {
                    target
                };
                Some(ResolvedTarget::Range {
                    range: TextRange::new(cursor, end),
                    linewise: false,
                })
            }
        } else if cursor.column == 0 && target.line < cursor.line {
            Some(ResolvedTarget::Range {
                range: self.line_span(target.line, cursor.line - 1),
                linewise: true,
            })
        } else {
            Some(ResolvedTarget::Range {
                range: TextRange::new(target, cursor),
                linewise: false,
            })
        }
    }

    /// Resolve an inline character find (`f`/`F`/`t`/`T`/`;`/`,`) for an
    /// operator. Forward finds are inclusive; backward finds are exclusive.
    fn resolve_find_operator(
        &self,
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
        if kind.is_forward() {
            let end = self.after_char(target);
            if end <= start {
                return None;
            }
            Some(ResolvedTarget::Range {
                range: TextRange::new(start, end),
                linewise: false,
            })
        } else {
            if target >= start {
                return None;
            }
            Some(ResolvedTarget::Range {
                range: TextRange::new(target, start),
                linewise: false,
            })
        }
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
                    let yanked = if linewise {
                        self.linewise_range(range)
                    } else {
                        range
                    };
                    self.set_yank(yanked, linewise);
                    self.buffer.set_cursor(range.start);
                    self.enter_insert(Entry::OperatorChange(target));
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
                let yanked = if linewise {
                    self.linewise_range(range)
                } else {
                    range
                };
                self.set_yank(yanked, linewise);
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
        let first = range.start.line;
        let last = range.end.line;
        self.set_yank(self.linewise_range(range), true);
        let delete = if last + 1 < self.buffer.line_count() {
            TextRange::new(range.start, TextPosition::new(last + 1, 0))
        } else if first > 0 {
            TextRange::new(self.buffer.line_end_position(first - 1, false), range.end)
        } else {
            range
        };
        self.buffer.set_cursor(range.start);
        self.replace_range(delete, "");
        let line = first.min(self.buffer.line_count().saturating_sub(1));
        let col = motion::first_non_blank(&self.buffer, line);
        self.buffer.set_cursor(TextPosition::new(line, col));
        self.update_preferred_column();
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
