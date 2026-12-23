use std::{
    borrow::Cow,
    mem,
    ops::{Deref, DerefMut},
};

use canopy::text;
use ropey::{Rope, RopeSlice};

use super::{
    Selection, TextPosition, TextRange,
    edit::{Edit, Transaction},
    util::{next_grapheme_boundary, prev_grapheme_boundary},
};

/// Information about how an edit changed logical line counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineChange {
    /// First affected line index.
    pub start_line: usize,
    /// Number of lines replaced.
    pub old_line_count: usize,
    /// Number of lines inserted.
    pub new_line_count: usize,
}

/// Un-synced line-change state for the layout cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingChange {
    /// No un-synced edit.
    None,
    /// One incremental change since the last sync.
    One(LineChange),
    /// Two or more un-synced edits; the cache must rebuild.
    Dirty,
}

/// Rope-backed text buffer with selection and undo/redo support.
#[derive(Debug, Clone)]
pub struct TextBuffer {
    /// Rope storage for the buffer contents.
    rope: Rope,
    /// Current selection state.
    selection: Selection,
    /// Monotonic revision for cache invalidation.
    revision: u64,
    /// Latest line change since the last sync.
    pending_change: PendingChange,
    /// The line change that led to the current revision, or `None` when no
    /// single edit did.
    last_change: Option<LineChange>,
    /// Undo history.
    undo: Vec<Transaction>,
    /// Redo history.
    redo: Vec<Transaction>,
    /// Active transaction for grouped edits.
    transaction: Option<Transaction>,
}

impl TextBuffer {
    /// Create a new buffer from an initial string.
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        let rope = Rope::from_str(&text);
        let line_count = rope.len_lines();
        let last_line = line_count.saturating_sub(1);
        let last_len = rope.line(last_line).len_chars();
        let selection = Selection::caret(TextPosition::new(last_line, last_len));
        Self {
            rope,
            selection,
            revision: 0,
            pending_change: PendingChange::None,
            last_change: None,
            undo: Vec::new(),
            redo: Vec::new(),
            transaction: None,
        }
    }

    /// Return the current buffer revision.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Continue the revisions of a buffer that this one replaces: the
    /// revision becomes one past `previous`.
    pub(crate) fn follow_revision(&mut self, previous: u64) {
        self.revision = previous.saturating_add(1);
        self.last_change = None;
    }

    /// Estimate retained rope text and tree storage for worker preparation.
    /// Rope capacity scans chunks; the factor covers tree metadata and slack.
    pub(crate) fn storage_bytes(&self) -> usize {
        self.rope.capacity().saturating_mul(2)
    }

    /// Return the current selection.
    pub fn selection(&self) -> Selection {
        self.selection
    }

    /// Replace the selection, clamping to bounds.
    pub fn set_selection(&mut self, selection: Selection) {
        let anchor = self.clamp_position(selection.anchor());
        let head = self.clamp_position(selection.head());
        self.selection = Selection::new(anchor, head);
    }

    /// Return the cursor position (selection head).
    pub fn cursor(&self) -> TextPosition {
        self.selection.head()
    }

    /// Replace the cursor and collapse the selection.
    pub fn set_cursor(&mut self, pos: TextPosition) {
        let pos = self.clamp_position(pos);
        self.selection = Selection::caret(pos);
    }

    /// Return the full buffer contents as a string.
    pub fn text(&self) -> String {
        self.rope.to_string()
    }

    /// Return the position of the character that holds UTF-8 byte
    /// `offset`. An offset past the end clamps to the end, and an offset in a
    /// line's separator clamps to the end of that line.
    pub fn position_of_offset(&self, offset: usize) -> TextPosition {
        let index = self.rope.byte_to_char(offset.min(self.rope.len_bytes()));
        let line = self.rope.char_to_line(index);
        self.clamp_position(TextPosition::new(
            line,
            index - self.rope.line_to_char(line),
        ))
    }

    /// Return the UTF-8 byte offset of `position`, clamped to the text.
    pub fn offset_of_position(&self, position: TextPosition) -> usize {
        self.rope.char_to_byte(self.position_to_char(position))
    }

    /// Return the total number of logical lines.
    pub fn line_count(&self) -> usize {
        self.rope.len_lines()
    }

    /// Return the line length in chars, excluding any trailing newline.
    pub fn line_char_len(&self, line: usize) -> usize {
        self.line_slice(line).len_chars()
    }

    /// Return a logical line without its separator. An index past the end
    /// clamps to the last line.
    fn line_slice(&self, line: usize) -> RopeSlice<'_> {
        let last = self.line_count().saturating_sub(1);
        let line = line.min(last);
        without_separator(self.rope.line(line), line == last)
    }

    /// Return the text of each logical line in order, without its
    /// separator, borrowed where the rope holds it in one piece.
    pub fn lines(&self) -> impl Iterator<Item = Cow<'_, str>> {
        let count = self.line_count();
        self.rope
            .lines()
            .enumerate()
            .map(move |(index, slice)| Cow::from(without_separator(slice, index + 1 == count)))
    }

    /// Return the text of a logical line without a trailing newline.
    pub fn line_text(&self, line: usize) -> String {
        self.line_slice(line).to_string()
    }

    /// Take the pending line change, if any.
    ///
    /// Returns `Some` only when exactly one edit has landed since the last
    /// sync. Multiple edits drain as `None` so the layout cache rebuilds.
    pub(crate) fn take_change(&mut self) -> Option<LineChange> {
        match mem::replace(&mut self.pending_change, PendingChange::None) {
            PendingChange::One(change) => Some(change),
            PendingChange::None | PendingChange::Dirty => None,
        }
    }

    /// Return the line change that led from `revision` to the current text,
    /// when exactly one edit did. An undo or a redo names no change.
    pub(crate) fn change_since(&self, revision: u64) -> Option<LineChange> {
        self.last_change
            .filter(|_| revision.checked_add(1) == Some(self.revision))
    }

    /// Begin a grouped transaction.
    pub fn begin_transaction(&mut self) {
        if self.transaction.is_none() {
            self.transaction = Some(Transaction::new(self.selection));
        }
    }

    /// Commit the active transaction, if any.
    pub fn commit_transaction(&mut self) {
        let Some(mut transaction) = self.transaction.take() else {
            return;
        };
        if transaction.edits.is_empty() {
            return;
        }
        transaction.after = self.selection;
        self.undo.push(transaction);
        self.redo.clear();
    }

    /// Begin a grouped transaction that commits when the guard is dropped.
    pub fn transaction(&mut self) -> TextTransaction<'_> {
        self.begin_transaction();
        TextTransaction { buffer: self }
    }

    /// Undo the most recent transaction. An open transaction commits first,
    /// so its edits are the ones that go.
    pub fn undo(&mut self) -> bool {
        self.commit_transaction();
        let Some(transaction) = self.undo.pop() else {
            return false;
        };
        for edit in transaction.edits.iter().rev() {
            self.apply_edit(edit, EditDirection::Undo);
        }
        self.selection = transaction.before;
        self.redo.push(transaction);
        true
    }

    /// Redo the most recently undone transaction. An open transaction
    /// commits first: one with edits starts a new history, which has
    /// nothing to redo.
    pub fn redo(&mut self) -> bool {
        self.commit_transaction();
        let Some(transaction) = self.redo.pop() else {
            return false;
        };
        for edit in &transaction.edits {
            self.apply_edit(edit, EditDirection::Redo);
        }
        self.selection = transaction.after;
        self.undo.push(transaction);
        true
    }

    /// Insert text at the cursor, replacing any selection.
    pub fn insert_text(&mut self, text: &str) {
        self.replace_range(self.selection.range(), text);
    }

    /// Replace a range with the provided text, and put the cursor after it.
    ///
    /// A column past the end of its line clamps to that end, and a line past
    /// the last one clamps to the end of the text.
    pub fn replace_range(&mut self, range: TextRange, text: &str) {
        let before = self.selection;
        let range = self.normalize_range(range);
        let start_char = self.position_to_char(range.start);
        let end_char = self.position_to_char(range.end);
        let deleted = self.rope.slice(start_char..end_char).to_string();

        self.rope.remove(start_char..end_char);
        self.rope.insert(start_char, text);

        let edit = Edit::new(start_char, deleted, text.to_string());
        let new_cursor = self.char_to_position(start_char.saturating_add(text.chars().count()));
        self.selection = Selection::caret(new_cursor);
        self.record_edit(edit, before);
        self.bump_revision(range, text);
    }

    /// Delete the selection or the grapheme before the cursor.
    pub fn delete_backward(&mut self, allow_line_wrap: bool) -> bool {
        if !self.selection.is_empty() {
            let range = self.selection.range();
            self.replace_range(range, "");
            return true;
        }

        let cursor = self.selection.head();
        let Some(start) = self.step_left(cursor, allow_line_wrap) else {
            return false;
        };
        self.replace_range(TextRange::new(start, cursor), "");
        true
    }

    /// Return the range a forward delete at `from` would remove.
    ///
    /// At the end of a line the range joins the next line when
    /// `allow_line_wrap` is set. Returns `None` when there is nothing after
    /// the position to delete.
    pub fn forward_delete_range(
        &self,
        from: TextPosition,
        allow_line_wrap: bool,
    ) -> Option<TextRange> {
        self.step_right(from, allow_line_wrap)
            .map(|end| TextRange::new(from, end))
    }

    /// Delete the selection or the grapheme after the cursor.
    pub fn delete_forward(&mut self, allow_line_wrap: bool) -> bool {
        if !self.selection.is_empty() {
            let range = self.selection.range();
            self.replace_range(range, "");
            return true;
        }

        let Some(range) = self.forward_delete_range(self.selection.head(), allow_line_wrap) else {
            return false;
        };
        self.replace_range(range, "");
        true
    }

    /// Move the cursor left by one grapheme.
    pub fn move_left(&mut self, allow_line_wrap: bool) -> bool {
        self.move_to(self.step_left(self.selection.head(), allow_line_wrap))
    }

    /// Move the cursor right by one grapheme.
    pub fn move_right(&mut self, allow_line_wrap: bool) -> bool {
        self.move_to(self.step_right(self.selection.head(), allow_line_wrap))
    }

    /// Put a caret at `position`, when there is one, and return whether the
    /// cursor moved.
    fn move_to(&mut self, position: Option<TextPosition>) -> bool {
        let Some(position) = position else {
            return false;
        };
        self.selection = Selection::caret(position);
        true
    }

    /// Return the position one grapheme before `from`, or the end of the line
    /// before when `allow_line_wrap` is set, or `None` at the start.
    fn step_left(&self, from: TextPosition, allow_line_wrap: bool) -> Option<TextPosition> {
        if from.column == 0 {
            if !allow_line_wrap || from.line == 0 {
                return None;
            }
            let line = from.line - 1;
            return Some(TextPosition::new(line, self.line_char_len(line)));
        }
        let column = prev_grapheme_boundary(&self.line_text(from.line), from.column);
        Some(TextPosition::new(from.line, column))
    }

    /// Return the position one grapheme after `from`, or the start of the
    /// next line when `allow_line_wrap` is set, or `None` at the end.
    fn step_right(&self, from: TextPosition, allow_line_wrap: bool) -> Option<TextPosition> {
        if from.column >= self.line_char_len(from.line) {
            if !allow_line_wrap || from.line + 1 >= self.line_count() {
                return None;
            }
            return Some(TextPosition::new(from.line + 1, 0));
        }
        let column = next_grapheme_boundary(&self.line_text(from.line), from.column);
        Some(TextPosition::new(from.line, column))
    }

    /// Move the cursor to the start of the current line.
    pub fn move_line_start(&mut self) {
        let cursor = self.selection.head();
        self.selection = Selection::caret(TextPosition::new(cursor.line, 0));
    }

    /// Move the cursor to the end of the current line.
    pub fn move_line_end(&mut self) {
        let cursor = self.selection.head();
        let line_len = self.line_char_len(cursor.line);
        self.selection = Selection::caret(TextPosition::new(cursor.line, line_len));
    }

    /// Return the display column for a position.
    pub fn column_for_position(&self, pos: TextPosition, tab_stop: usize) -> usize {
        let line_text = self.line_text(pos.line);
        column_for_char(&line_text, pos.column, tab_stop)
    }

    /// Return the closest position for a display column within a line.
    pub fn position_for_column(&self, line: usize, column: usize, tab_stop: usize) -> TextPosition {
        // `char_for_column` already stops at the end of the line, so no
        // pre-clamp is needed.
        let char_index = char_for_column(&self.line_text(line), column, tab_stop);
        TextPosition::new(line, char_index)
    }

    /// Return the end position for a line, optionally including the newline.
    pub fn line_end_position(&self, line: usize, include_newline: bool) -> TextPosition {
        let line_len = self.line_char_len(line);

        if include_newline && line + 1 < self.line_count() {
            TextPosition::new(line + 1, 0)
        } else {
            TextPosition::new(line, line_len)
        }
    }

    /// Return the text in a range, which clamps as in [`Self::replace_range`].
    pub fn range_text(&self, range: TextRange) -> String {
        let range = self.normalize_range(range);
        let start_char = self.position_to_char(range.start);
        let end_char = self.position_to_char(range.end);
        self.rope.slice(start_char..end_char).to_string()
    }

    /// Record an edit into the active transaction or history.
    fn record_edit(&mut self, edit: Edit, before: Selection) {
        if let Some(transaction) = self.transaction.as_mut() {
            transaction.edits.push(edit);
        } else {
            let mut transaction = Transaction::new(before);
            transaction.edits.push(edit);
            transaction.after = self.selection;
            self.undo.push(transaction);
            self.redo.clear();
        }
    }

    /// Normalize a range and clamp it to the buffer. A line past the last one
    /// is the end of the text, whatever the column, so the ends keep their
    /// order.
    fn normalize_range(&self, range: TextRange) -> TextRange {
        let range = range.normalized();
        let clamp = |position: TextPosition| {
            let past = position.line >= self.line_count();
            let column = if past { usize::MAX } else { position.column };
            self.clamp_position(TextPosition::new(position.line, column))
        };
        TextRange::new(clamp(range.start), clamp(range.end))
    }

    /// Clamp a position to valid buffer bounds.
    fn clamp_position(&self, pos: TextPosition) -> TextPosition {
        let line = pos.line.min(self.line_count().saturating_sub(1));
        let column = pos.column.min(self.line_char_len(line));
        TextPosition::new(line, column)
    }

    /// Convert a rope char index to a text position. An index inside the
    /// break of a line, as between the two chars of a CRLF pair, maps to the
    /// end of the line.
    fn char_to_position(&self, char: usize) -> TextPosition {
        let char = char.min(self.rope.len_chars());
        let line = self.rope.char_to_line(char);
        let column = char - self.rope.line_to_char(line);
        TextPosition::new(line, column.min(self.line_char_len(line)))
    }

    /// Convert a text position to a rope char index.
    fn position_to_char(&self, pos: TextPosition) -> usize {
        let pos = self.clamp_position(pos);
        let line_start = self.rope.line_to_char(pos.line);
        line_start.saturating_add(pos.column)
    }

    /// Update revision tracking and pending line-change metadata.
    fn bump_revision(&mut self, range: TextRange, inserted: &str) {
        self.revision = self.revision.saturating_add(1);
        let range = range.normalized();
        let start_line = range.start.line;
        let end_line = range.end.line;
        let old_line_count = end_line.saturating_sub(start_line).saturating_add(1);
        let new_line_count = inserted.matches('\n').count().saturating_add(1);
        let change = LineChange {
            start_line,
            old_line_count,
            new_line_count,
        };
        self.last_change = Some(change);
        self.pending_change = match self.pending_change {
            PendingChange::None => PendingChange::One(change),
            PendingChange::One(_) | PendingChange::Dirty => PendingChange::Dirty,
        };
    }

    /// Apply an edit in the specified direction.
    fn apply_edit(&mut self, edit: &Edit, direction: EditDirection) {
        let (remove_text, insert_text) = match direction {
            EditDirection::Undo => (edit.inserted.as_str(), edit.deleted.as_str()),
            EditDirection::Redo => (edit.deleted.as_str(), edit.inserted.as_str()),
        };

        let start_char = edit.start;
        let end_char = start_char.saturating_add(remove_text.chars().count());
        self.rope.remove(start_char..end_char);
        self.rope.insert(start_char, insert_text);
        self.revision = self.revision.saturating_add(1);
        self.pending_change = PendingChange::Dirty;
        self.last_change = None;
    }
}

/// Scoped text edit transaction.
pub struct TextTransaction<'a> {
    /// Buffer being edited.
    buffer: &'a mut TextBuffer,
}

impl Deref for TextTransaction<'_> {
    type Target = TextBuffer;

    fn deref(&self) -> &Self::Target {
        self.buffer
    }
}

impl DerefMut for TextTransaction<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.buffer
    }
}

impl Drop for TextTransaction<'_> {
    fn drop(&mut self) {
        self.buffer.commit_transaction();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Direction to apply an edit for undo/redo.
enum EditDirection {
    /// Apply edits in the undo direction.
    Undo,
    /// Apply edits in the redo direction.
    Redo,
}

/// Return a rope line without its separator: none on the `last` line, CRLF
/// where the line ends with it, and one char otherwise.
fn without_separator(slice: RopeSlice<'_>, last: bool) -> RopeSlice<'_> {
    let len = slice.len_chars();
    let separator = if last {
        0
    } else if len >= 2 && slice.char(len - 2) == '\r' && slice.char(len - 1) == '\n' {
        2
    } else {
        1
    };
    slice.slice(..len - separator.min(len))
}

/// Convert a char index to a display column.
fn column_for_char(line: &str, column: usize, tab_stop: usize) -> usize {
    let mut col = 0usize;
    let mut consumed = 0usize;
    for grapheme in text::graphemes(line) {
        let grapheme_chars = grapheme.chars().count();
        if consumed >= column {
            break;
        }
        let width = text::cell_width(grapheme, col, tab_stop);
        col = col.saturating_add(width);
        consumed = consumed.saturating_add(grapheme_chars);
    }
    col
}

/// Convert a display column to a char index.
fn char_for_column(line: &str, column: usize, tab_stop: usize) -> usize {
    let mut col = 0usize;
    let mut chars = 0usize;
    for grapheme in text::graphemes(line) {
        let width = text::cell_width(grapheme, col, tab_stop);
        if col + width > column {
            break;
        }
        col = col.saturating_add(width);
        chars = chars.saturating_add(grapheme.chars().count());
    }
    chars
}

#[cfg(test)]
mod tests {
    use proptest::{char, prelude::*};

    use super::*;
    use crate::text_buffer::{lines, offset_of_position, position_of_offset};

    #[test]
    fn lines_match_each_line_text() {
        for text in ["", "a", "a\n", "a\r\nb\n\nc", "\r\n\r\n", "x\ry\nz"] {
            let buf = TextBuffer::new(text);
            let lines: Vec<String> = buf.lines().map(String::from).collect();
            let each: Vec<String> = (0..buf.line_count())
                .map(|line| buf.line_text(line))
                .collect();
            assert_eq!(lines, each, "{text:?}");
        }
    }

    #[test]
    fn insert_and_delete_roundtrip() {
        let mut buf = TextBuffer::new("hello");
        buf.insert_text("!");
        assert_eq!(buf.text(), "hello!");
        buf.delete_backward(true);
        assert_eq!(buf.text(), "hello");
    }

    #[test]
    fn grapheme_navigation_handles_emoji() {
        let mut buf = TextBuffer::new("a👩‍💻b");
        buf.set_cursor(TextPosition::new(0, 1));
        buf.move_right(true);
        assert_eq!(buf.cursor(), TextPosition::new(0, 4));
        buf.move_left(true);
        assert_eq!(buf.cursor(), TextPosition::new(0, 1));
    }

    #[test]
    fn column_mapping_respects_tabs() {
        let buf = TextBuffer::new("a\tb");
        let col = buf.column_for_position(TextPosition::new(0, 2), 4);
        assert_eq!(col, 4);
        let pos = buf.position_for_column(0, 4, 4);
        assert_eq!(pos.column, 2);
    }

    #[test]
    fn replace_range_updates_selection() {
        let mut buf = TextBuffer::new("hello");
        let start = TextPosition::new(0, 1);
        let end = TextPosition::new(0, 4);
        buf.replace_range(TextRange::new(start, end), "X");
        assert_eq!(buf.text(), "hXo");
        assert_eq!(buf.cursor(), TextPosition::new(0, 2));
    }

    #[test]
    fn a_range_past_the_last_line_ends_at_the_end_of_the_text() {
        // Regression: (1, 0) clamped to the start of the last line, before
        // (0, 1), and the reversed range panicked.
        for (text, start, end, covered) in [
            ("A", (0, 1), (1, 0), ""),
            ("hello", (0, 2), (1, 0), "llo"),
            ("hello", (0, 0), (1, 0), "hello"),
            ("hello", (0, 2), (0, 99), "llo"),
            ("a\nbc", (0, 1), (2, 0), "\nbc"),
            ("a\nbc", (2, 0), (3, 0), ""),
        ] {
            let [start, end] = [start, end].map(|(line, column)| TextPosition::new(line, column));
            for range in [TextRange::new(start, end), TextRange::new(end, start)] {
                let mut buffer = TextBuffer::new(text);
                assert_eq!(buffer.range_text(range), covered, "{text:?} {range:?}");
                buffer.replace_range(range, "X");
                let kept = text.strip_suffix(covered).expect("a range to the end");
                assert_eq!(buffer.text(), format!("{kept}X"), "{text:?} {range:?}");
                assert!(buffer.undo());
                assert_eq!(buffer.text(), text, "{range:?}");
            }
        }
    }

    #[test]
    fn delete_backward_merges_lines() {
        let mut buf = TextBuffer::new("a\nb");
        buf.set_cursor(TextPosition::new(1, 0));
        let deleted = buf.delete_backward(true);
        assert!(deleted);
        assert_eq!(buf.text(), "ab");
        assert_eq!(buf.cursor(), TextPosition::new(0, 1));
    }

    #[test]
    fn undo_redo_roundtrip() {
        let mut buf = TextBuffer::new("abc");
        buf.insert_text("d");
        assert_eq!(buf.text(), "abcd");
        assert!(buf.undo());
        assert_eq!(buf.text(), "abc");
        assert!(buf.redo());
        assert_eq!(buf.text(), "abcd");
    }

    #[test]
    fn undo_commits_an_open_transaction_first() {
        // Regression: undo popped an older step while newer edits stayed
        // open, and replayed it by char offset on the wrong text.
        let mut buf = TextBuffer::new("");
        buf.insert_text("abc");
        buf.begin_transaction();
        for _ in 0..3 {
            buf.delete_backward(true);
        }
        assert!(buf.undo());
        assert_eq!(buf.text(), "abc");
        assert!(buf.undo());
        assert_eq!(buf.text(), "");
        assert!(buf.redo());
        assert_eq!(buf.text(), "abc");
        buf.begin_transaction();
        buf.insert_text("d");
        assert!(!buf.redo(), "new edits start a new history");
        assert_eq!(buf.text(), "abcd");
    }

    #[test]
    fn transaction_guard_groups_edits_until_drop() {
        let mut buf = TextBuffer::new("a");
        {
            let mut transaction = buf.transaction();
            transaction.insert_text("b");
            transaction.insert_text("c");
        }

        assert_eq!(buf.text(), "abc");
        assert!(buf.undo());
        assert_eq!(buf.text(), "a");
    }

    #[test]
    fn standalone_history_restores_both_selections() {
        for (text, selection, inserted, expected, after) in [
            (
                "abc",
                Selection::caret(TextPosition::new(0, 3)),
                "d",
                "abcd",
                TextPosition::new(0, 4),
            ),
            (
                "abc",
                Selection::new(TextPosition::new(0, 1), TextPosition::new(0, 3)),
                "X",
                "aX",
                TextPosition::new(0, 2),
            ),
            (
                "abc",
                Selection::new(TextPosition::new(0, 1), TextPosition::new(0, 3)),
                "",
                "a",
                TextPosition::new(0, 1),
            ),
            (
                "a\nb\nc",
                Selection::new(TextPosition::new(0, 1), TextPosition::new(2, 1)),
                "",
                "a",
                TextPosition::new(0, 1),
            ),
        ] {
            let mut buffer = TextBuffer::new(text);
            buffer.set_selection(selection);
            buffer.insert_text(inserted);
            assert_eq!(buffer.text(), expected);
            assert_eq!(buffer.selection(), Selection::caret(after));
            assert!(buffer.undo());
            assert_eq!(buffer.text(), text);
            assert_eq!(buffer.selection(), selection);
            assert!(buffer.redo());
            assert_eq!(buffer.text(), expected);
            assert_eq!(buffer.selection(), Selection::caret(after));
        }
    }

    #[test]
    fn byte_offsets_and_positions_convert_both_ways() {
        let buffer = TextBuffer::new("aé\r\nb🙂c\nd");
        let cases = [
            (0, TextPosition::new(0, 0)),
            (1, TextPosition::new(0, 1)),
            (3, TextPosition::new(0, 2)),
            (5, TextPosition::new(1, 0)),
            (6, TextPosition::new(1, 1)),
            (10, TextPosition::new(1, 2)),
            (12, TextPosition::new(2, 0)),
        ];
        for (offset, position) in cases {
            assert_eq!(buffer.position_of_offset(offset), position, "{offset}");
            assert_eq!(buffer.offset_of_position(position), offset, "{position:?}");
        }
        // A byte inside a character, a separator, or past the end clamps.
        assert_eq!(buffer.position_of_offset(2), TextPosition::new(0, 1));
        assert_eq!(buffer.position_of_offset(4), TextPosition::new(0, 2));
        assert_eq!(buffer.position_of_offset(99), TextPosition::new(2, 1));
        assert_eq!(buffer.offset_of_position(TextPosition::new(0, 9)), 3);
        assert_eq!(buffer.offset_of_position(TextPosition::new(9, 0)), 12);
        assert_eq!(buffer.offset_of_position(TextPosition::new(9, 9)), 13);
    }

    #[test]
    fn crlf_lines_exclude_both_separator_characters() {
        let mut buffer = TextBuffer::new("a\r\nb");
        assert_eq!(buffer.line_text(0), "a");
        assert_eq!(buffer.line_char_len(0), 1);
        buffer.set_cursor(TextPosition::new(0, 1));
        assert!(buffer.move_right(true));
        assert_eq!(buffer.cursor(), TextPosition::new(1, 0));
        assert!(buffer.delete_backward(true));
        assert_eq!(buffer.text(), "ab");
        assert_eq!(buffer.cursor(), TextPosition::new(0, 1));
        assert!(buffer.undo());
        assert_eq!(buffer.text(), "a\r\nb");
        assert_eq!(buffer.cursor(), TextPosition::new(1, 0));
        assert!(buffer.redo());
        assert_eq!(buffer.text(), "ab");
        assert_eq!(buffer.cursor(), TextPosition::new(0, 1));
        assert_eq!(TextBuffer::new("\r\n").line_text(0), "");
    }

    #[test]
    fn undo_restores_a_carriage_return_that_a_line_break_joined() {
        // Found by the `vi_keys` fuzz target: a line break after a final
        // carriage return makes a CRLF pair, and undo at the old line and
        // column removed the carriage return too.
        let mut buffer = TextBuffer::new("ab\r");
        buffer.set_cursor(TextPosition::new(0, 3));
        buffer.insert_text("\nx");
        assert_eq!(buffer.text(), "ab\r\nx");
        assert_eq!(buffer.line_text(0), "ab");
        assert!(buffer.undo());
        assert_eq!(buffer.text(), "ab\r");
        assert!(buffer.redo());
        assert_eq!(buffer.text(), "ab\r\nx");
    }

    #[test]
    fn a_delete_that_makes_a_crlf_pair_leaves_the_cursor_in_the_line() {
        // Found by the `vi_keys` fuzz target: deleting the char between a
        // carriage return and a line break left the cursor between the two.
        let mut buffer = TextBuffer::new("ab\rx\ny");
        buffer.set_cursor(TextPosition::new(0, 4));
        assert!(buffer.delete_backward(true));
        assert_eq!(buffer.text(), "ab\r\ny");
        assert_eq!(buffer.line_text(0), "ab");
        assert_eq!(buffer.cursor(), TextPosition::new(0, 2));
        assert!(buffer.undo());
        assert_eq!(buffer.text(), "ab\rx\ny");
    }

    #[test]
    fn only_lf_and_crlf_break_lines() {
        // A form feed typed in a vi editor once started a line in the rope
        // that the buffer's positions did not count.
        let text = "a\u{c}b\u{b}c\u{85}d\u{2028}e\u{2029}f\rg";
        let mut buffer = TextBuffer::new(text);
        assert_eq!(buffer.line_count(), 1);
        assert_eq!(buffer.line_text(0), text);
        buffer.set_cursor(TextPosition::new(0, 2));
        buffer.insert_text("x\u{c}\ry");
        assert_eq!(buffer.cursor(), TextPosition::new(0, 6));
        assert_eq!(buffer.line_count(), 1);
        assert!(buffer.undo());
        assert_eq!(buffer.text(), text);
        let crlf = TextBuffer::new("a\r\nb\nc");
        assert_eq!(crlf.line_count(), 3);
        assert_eq!(crlf.line_text(0), "a");
    }

    #[test]
    fn text_positions_agree_with_the_buffer_over_crlf() {
        let text = "ab\r\nc界\nd\re\r\n";
        let buffer = TextBuffer::new(text);
        // Bytes: `ab` 0-1, CRLF 2-3, `c` 4, `界` 5-7, LF 8, `d` 9, a lone CR
        // 10, `e` 11, CRLF 12-13.
        let expect = [
            (0, TextPosition::new(0, 0)),
            (2, TextPosition::new(0, 2)),
            (3, TextPosition::new(0, 2)),
            (4, TextPosition::new(1, 0)),
            (5, TextPosition::new(1, 1)),
            (7, TextPosition::new(1, 1)),
            (8, TextPosition::new(1, 2)),
            (10, TextPosition::new(2, 1)),
            (12, TextPosition::new(2, 3)),
            (13, TextPosition::new(2, 3)),
            (99, TextPosition::new(3, 0)),
        ];
        for (offset, position) in expect {
            assert_eq!(
                position_of_offset(text, offset),
                position,
                "offset {offset}"
            );
            assert_eq!(
                buffer.position_of_offset(offset),
                position,
                "offset {offset}"
            );
        }
        let offsets = [
            (TextPosition::new(0, 9), 2),
            (TextPosition::new(1, 2), 8),
            (TextPosition::new(2, 1), 10),
            (TextPosition::new(2, 9), 12),
            (TextPosition::new(9, 0), text.len()),
        ];
        for (position, offset) in offsets {
            assert_eq!(offset_of_position(text, position), offset, "{position:?}");
            assert_eq!(buffer.offset_of_position(position), offset, "{position:?}");
        }
        assert_eq!(lines(text).collect::<Vec<_>>(), ["ab", "c界", "d\re", ""]);
        assert_eq!(lines("").collect::<Vec<_>>(), [""]);
    }

    proptest! {
        #[test]
        fn text_positions_match_the_buffer(
            text in crlf_text_strategy(),
            offset in 0usize..=60,
            line in 0usize..8,
            column in 0usize..12,
        ) {
            let buffer = TextBuffer::new(text.as_str());
            prop_assert_eq!(
                lines(&text).collect::<Vec<_>>(),
                buffer.lines().collect::<Vec<_>>()
            );
            prop_assert_eq!(position_of_offset(&text, offset), buffer.position_of_offset(offset));
            let position = TextPosition::new(line, column);
            prop_assert_eq!(
                offset_of_position(&text, position),
                buffer.offset_of_position(position)
            );
        }

        #[test]
        fn replace_range_matches_string(
            text in text_strategy(),
            insert in text_strategy(),
            start in 0usize..=100,
            end in 0usize..=100,
        ) {
            let char_len = text.chars().count();
            let start = start.min(char_len);
            let end = end.min(char_len);
            let range_start = start.min(end);
            let range_end = start.max(end);

            let original = text.clone();
            let mut buf = TextBuffer::new(text.clone());
            let start_pos = position_for_char(&text, range_start);
            let end_pos = position_for_char(&text, range_end);
            buf.replace_range(TextRange::new(start_pos, end_pos), &insert);

            let mut expected = text;
            let start_byte = byte_index_for_char(&expected, range_start);
            let end_byte = byte_index_for_char(&expected, range_end);
            expected.replace_range(start_byte..end_byte, &insert);

            prop_assert_eq!(buf.text(), expected);
            prop_assert!(buf.undo());
            prop_assert_eq!(buf.text(), original);
        }
    }

    /// Text with LF and CRLF breaks, lone CRs, and wide chars.
    fn crlf_text_strategy() -> impl Strategy<Value = String> {
        let pieces = prop_oneof![
            Just("\n"),
            Just("\r\n"),
            Just("\r"),
            Just("é"),
            Just("界"),
            Just("a"),
            Just("b"),
        ];
        prop::collection::vec(pieces, 0..30).prop_map(|items| items.concat())
    }

    fn text_strategy() -> impl Strategy<Value = String> {
        let chars = prop_oneof![
            Just('\n'),
            Just('é'),
            Just('界'),
            Just(' '),
            char::range('a', 'z'),
            char::range('A', 'Z'),
        ];
        prop::collection::vec(chars, 0..40).prop_map(|items| items.into_iter().collect::<String>())
    }

    fn position_for_char(text: &str, char_index: usize) -> TextPosition {
        let mut line = 0usize;
        let mut column = 0usize;
        let mut count = 0usize;
        for ch in text.chars() {
            if count >= char_index {
                break;
            }
            if ch == '\n' {
                line = line.saturating_add(1);
                column = 0;
            } else {
                column = column.saturating_add(1);
            }
            count = count.saturating_add(1);
        }
        TextPosition::new(line, column)
    }

    fn byte_index_for_char(text: &str, char_index: usize) -> usize {
        if char_index == 0 {
            return 0;
        }
        if char_index >= text.chars().count() {
            return text.len();
        }
        text.char_indices()
            .nth(char_index)
            .map(|(idx, _)| idx)
            .unwrap_or(text.len())
    }
}
