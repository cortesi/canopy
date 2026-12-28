use std::mem;

use canopy::{
    Context,
    error::Result,
    geom::{Line, Point, Rect},
    input::key,
    render::Render,
    style::roles,
    text,
};

use super::widget::{Editor, prompt_text};
use crate::{
    paste_line,
    text_buffer::{LineChange, TextBuffer, TextPosition, TextRange},
    view_search,
};

/// One prompt action in vi mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PromptCommand {
    /// Close the prompt without applying it.
    Cancel,
    /// Delete the last character of the edited field.
    Backspace,
    /// Append one character to the edited field.
    Push(char),
    /// Advance the prompt state.
    Enter,
    /// Answer a replace confirmation.
    Confirm(char),
}

/// Search direction for navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchDirection {
    /// Forward search direction.
    Forward,
    /// Backward search direction.
    Backward,
}

/// Where the matches of a search come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Source {
    /// No search.
    None,
    /// A literal query, which an edit searches again.
    Query {
        /// The query text.
        text: String,
        /// The direction of the search.
        direction: SearchDirection,
        /// Whether matching ignores ASCII case.
        ignore_case: bool,
    },
    /// Matches that the host installed, which an edit drops.
    Installed,
}

/// Search state and cached matches.
#[derive(Debug, Clone)]
pub struct SearchState {
    /// Where the matches come from.
    source: Source,
    /// Cached match ranges.
    matches: Vec<TextRange>,
    /// Current match index.
    current: Option<usize>,
    /// Buffer revision that matches were computed for.
    revision: u64,
    /// Whether the matches include those of a replace that asks, which a
    /// search of the whole text can miss. The next edit searches it all.
    asked: bool,
    /// Where the match that was current started, once a new text dropped it.
    /// The next search takes it.
    place: Option<TextPosition>,
    /// Why the last query cannot run, until the next search.
    error: Option<String>,
}

impl SearchState {
    /// Construct an empty search state.
    pub fn new() -> Self {
        Self {
            source: Source::None,
            matches: Vec::new(),
            current: None,
            revision: 0,
            asked: false,
            place: None,
            error: None,
        }
    }

    /// Construct the state of a query that cannot run, for the reason `error`.
    pub fn failed(error: String) -> Self {
        Self {
            error: Some(error),
            ..Self::new()
        }
    }

    /// Return why the last query cannot run.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Return where the current match starts, or else where the one that a new
    /// text dropped did.
    pub fn place(&self) -> Option<TextPosition> {
        self.current_match().map(|range| range.start).or(self.place)
    }

    /// Drop the matches for another text, which the buffer holds at `revision`.
    /// The place of the current match and the error stay.
    pub fn leave_text(&mut self, revision: u64) {
        *self = Self {
            place: self.place(),
            error: self.error.take(),
            revision,
            ..Self::new()
        };
    }

    /// Return where the matches come from.
    #[cfg(test)]
    pub(super) fn source(&self) -> &Source {
        &self.source
    }

    /// Return the direction of the search: forward without a query.
    fn direction(&self) -> SearchDirection {
        match self.source {
            Source::Query { direction, .. } => direction,
            Source::None | Source::Installed => SearchDirection::Forward,
        }
    }

    /// Set the search query and compute matches.
    pub fn set_query(
        &mut self,
        buffer: &TextBuffer,
        query: impl Into<String>,
        direction: SearchDirection,
    ) {
        let source = Source::Query {
            text: query.into(),
            direction,
            ignore_case: false,
        };
        *self = Self {
            source,
            ..Self::new()
        };
        self.recompute(buffer);
        self.current = if self.matches.is_empty() {
            None
        } else if direction == SearchDirection::Forward {
            Some(0)
        } else {
            Some(self.matches.len().saturating_sub(1))
        };
    }

    /// Make match `index` of `asked` the current match of a search for
    /// `query`.
    ///
    /// `asked` holds the matches from the place where a replace goes on, which
    /// a search from the start of the text can miss, because it can find
    /// others that overlap them. The matches before that place stay.
    fn ask(&mut self, buffer: &TextBuffer, query: &str, asked: &[TextRange], index: usize) {
        let Some(first) = asked.first() else {
            return;
        };
        let searched = matches!(
            &self.source,
            Source::Query { text, ignore_case: false, .. } if text == query
        );
        if searched {
            self.update(buffer);
        } else {
            self.set_query(buffer, query, SearchDirection::Forward);
        }
        if !self.matches.ends_with(asked) {
            self.matches.retain(|range| range.end <= first.start);
            self.matches.extend(asked);
            self.asked = true;
        }
        self.set_current(Some(self.matches.len() - asked.len() + index));
    }

    /// Set a forward query with smart case, and make the first match at or
    /// after `from` current.
    ///
    /// A query without uppercase letters ignores ASCII case. When no match
    /// follows `from`, the search wraps to the first match.
    pub fn set_smart_query(
        &mut self,
        buffer: &TextBuffer,
        query: impl Into<String>,
        from: TextPosition,
    ) {
        let text = query.into();
        let source = Source::Query {
            ignore_case: !text.chars().any(char::is_uppercase),
            text,
            direction: SearchDirection::Forward,
        };
        *self = Self {
            source,
            ..Self::new()
        };
        self.recompute(buffer);
        self.current = self.first_at_or_after(from);
    }

    /// Install precomputed match ranges, making the first match at or after
    /// `from` current, or none without `from`.
    ///
    /// The ranges must arrive in ascending order without spanning lines, the
    /// way [`find_matches`] produces them, because the per-line renderer
    /// locates one line's slice by partition points. An edit drops installed
    /// matches, since no query can find them again. When no match follows
    /// `from`, the search wraps to the first.
    pub fn set_matches(
        &mut self,
        buffer: &TextBuffer,
        matches: Vec<TextRange>,
        from: Option<TextPosition>,
    ) {
        debug_assert!(
            matches
                .windows(2)
                .all(|pair| pair[0].start <= pair[1].start),
            "installed matches must arrive in ascending order"
        );
        *self = Self {
            source: Source::Installed,
            matches,
            revision: buffer.revision(),
            ..Self::new()
        };
        self.current = from.and_then(|from| self.first_at_or_after(from));
    }

    /// Return whether an edit of `buffer` has moved installed matches, which
    /// the next [`Self::update`] drops.
    pub fn has_moved(&self, buffer: &TextBuffer) -> bool {
        self.source == Source::Installed && self.revision != buffer.revision()
    }

    /// Return the number of matches.
    pub fn match_count(&self) -> usize {
        self.matches.len()
    }

    /// Return all match ranges in ascending order.
    pub fn matches(&self) -> &[TextRange] {
        &self.matches
    }

    /// Return the index of the current match.
    pub fn current_index(&self) -> Option<usize> {
        self.current
    }

    /// Make match `index` current, or none.
    pub fn set_current(&mut self, index: Option<usize>) {
        self.current = index.filter(|&index| index < self.matches.len());
    }

    /// Update match cache if the buffer changed: search a query again, which
    /// makes the first match at or after the current one's place current, and
    /// drop installed matches, or a place that waits, which the edit moved.
    pub fn update(&mut self, buffer: &TextBuffer) {
        if self.revision == buffer.revision() {
            return;
        }
        match self.source {
            Source::None => self.place = None,
            Source::Installed => *self = Self::new(),
            Source::Query { .. } => {
                let current = self.current_match();
                let change = buffer.change_since(self.revision);
                match change.filter(|_| !self.asked) {
                    Some(change) => self.search_change(buffer, change),
                    None => self.recompute(buffer),
                }
                self.current = current.and_then(|range| self.first_at_or_after(range.start));
            }
        }
    }

    /// Return the current match range, if any.
    pub fn current_match(&self) -> Option<TextRange> {
        self.current.and_then(|idx| self.matches.get(idx).copied())
    }

    /// Return match ranges for a line.
    ///
    /// Matches are stored in ascending order, so the slice for one line is
    /// located with two partition points and borrowed without allocating.
    pub fn matches_for_line(&self, line: usize) -> &[TextRange] {
        let start = self
            .matches
            .partition_point(|range| range.start.line < line);
        let end = self
            .matches
            .partition_point(|range| range.start.line <= line);
        &self.matches[start..end]
    }

    /// Make the next match from `from` current and return it, as Vim's `n`
    /// finds it: the first match that starts after `from` in the direction
    /// of the search, or the opposite direction with `reverse`. The search
    /// wraps around the ends of the text.
    pub fn next_from(
        &mut self,
        buffer: &TextBuffer,
        from: TextPosition,
        reverse: bool,
    ) -> Option<TextRange> {
        self.update(buffer);
        let count = self.matches.len();
        if count == 0 {
            return None;
        }
        let forward = (self.direction() == SearchDirection::Forward) != reverse;
        let index = if forward {
            let after = self.matches.partition_point(|range| range.start <= from);
            if after < count { after } else { 0 }
        } else {
            self.matches
                .partition_point(|range| range.start < from)
                .checked_sub(1)
                .unwrap_or(count - 1)
        };
        self.current = Some(index);
        self.matches.get(index).copied()
    }

    /// Return the index of the first match at or after `from`, wrapping to
    /// the first match when none follows.
    fn first_at_or_after(&self, from: TextPosition) -> Option<usize> {
        view_search::first_at_or_after(self.matches.iter().map(|range| range.start), &from)
    }

    /// Recompute match cache for the current query.
    fn recompute(&mut self, buffer: &TextBuffer) {
        if let Source::Query {
            text, ignore_case, ..
        } = &self.source
        {
            self.matches = find_matches_in(buffer, text, TextPosition::new(0, 0), *ignore_case);
        }
        self.revision = buffer.revision();
        self.asked = false;
    }

    /// Search only the lines of one edit again, so that a key in a large text
    /// does not wait for a search of it all. The matches before those lines
    /// stay, and the matches after them move with their lines.
    fn search_change(&mut self, buffer: &TextBuffer, change: LineChange) {
        let Source::Query {
            text, ignore_case, ..
        } = &self.source
        else {
            return;
        };
        let start = change.start_line;
        let old_end = start + change.old_line_count;
        let new_end = start + change.new_line_count;
        let from = TextPosition::new(start, 0);
        let found = find_matches_between(buffer, text, from, new_end, *ignore_case);
        let first = self
            .matches
            .partition_point(|range| range.start.line < start);
        let last = self
            .matches
            .partition_point(|range| range.start.line < old_end);
        if new_end != old_end {
            for range in &mut self.matches[last..] {
                range.start.line = range.start.line - old_end + new_end;
                range.end.line = range.end.line - old_end + new_end;
            }
        }
        self.matches.splice(first..last, found);
        self.revision = buffer.revision();
    }
}

/// Find text matches for a query within the buffer.
pub fn find_matches(buffer: &TextBuffer, query: &str) -> Vec<TextRange> {
    find_matches_in(buffer, query, TextPosition::new(0, 0), false)
}

/// Find matches entirely within the suffix beginning at a character
/// position, optionally ignoring ASCII case.
///
/// ASCII case folding keeps every byte offset, so match columns index the
/// original text. A match starts and ends on grapheme boundaries, as in Vim,
/// so `e` does not match the `e` of an `e` with a combining accent.
fn find_matches_in(
    buffer: &TextBuffer,
    query: &str,
    start: TextPosition,
    ignore_case: bool,
) -> Vec<TextRange> {
    find_matches_between(buffer, query, start, buffer.line_count(), ignore_case)
}

/// Find the matches that [`find_matches_in`] does, up to the line `end`, which
/// is not searched.
fn find_matches_between(
    buffer: &TextBuffer,
    query: &str,
    start: TextPosition,
    end: usize,
    ignore_case: bool,
) -> Vec<TextRange> {
    if query.is_empty() || query.contains('\n') {
        return Vec::new();
    }
    let folded_query;
    let query = if ignore_case {
        folded_query = query.to_ascii_lowercase();
        folded_query.as_str()
    } else {
        query
    };

    let mut out = Vec::new();
    for line_idx in start.line..end {
        let mut line = buffer.line_text(line_idx);
        if ignore_case {
            line.make_ascii_lowercase();
        }
        let mut offset = if line_idx == start.line {
            line.char_indices()
                .nth(start.column)
                .map_or(line.len(), |(offset, _)| offset)
        } else {
            0
        };
        let boundaries = grapheme_boundaries(&line);
        let on_boundary = |byte: usize| {
            boundaries
                .as_ref()
                .is_none_or(|bytes| bytes.binary_search(&byte).is_ok())
        };
        // One cursor runs along the line, so its columns cost one pass.
        let (mut byte, mut column) = (0, 0);
        while let Some(found) = line[offset..].find(query) {
            let byte_start = offset.saturating_add(found);
            let byte_end = byte_start.saturating_add(query.len());
            if !(on_boundary(byte_start) && on_boundary(byte_end)) {
                // The match splits a grapheme: look again from the next char.
                offset = byte_start + line[byte_start..].chars().next().map_or(1, char::len_utf8);
                continue;
            }
            let first = column + line[byte..byte_start].chars().count();
            let last = first + line[byte_start..byte_end].chars().count();
            (byte, column) = (byte_end, last);
            out.push(TextRange::new(
                TextPosition::new(line_idx, first),
                TextPosition::new(line_idx, last),
            ));
            offset = byte_end;
        }
    }
    out
}

/// Return the byte offsets of the grapheme boundaries of `line`, both ends
/// included, or `None` for ASCII, where every byte is a boundary.
fn grapheme_boundaries(line: &str) -> Option<Vec<usize>> {
    if line.is_ascii() {
        return None;
    }
    let mut bytes: Vec<usize> = text::grapheme_indices(line).map(|(byte, _)| byte).collect();
    bytes.push(line.len());
    Some(bytes)
}

/// Prompt modes for search and replace interactions.
#[derive(Debug, Clone)]
pub(super) enum PromptState {
    /// Search query input.
    Search {
        /// Search direction.
        direction: SearchDirection,
        /// Current query text.
        query: String,
    },
    /// Replace query input.
    ReplaceQuery {
        /// Current query text.
        query: String,
    },
    /// Replace replacement input.
    ReplaceWith {
        /// Query text.
        query: String,
        /// Replacement text.
        replacement: String,
    },
    /// Confirm replacements one by one.
    ReplaceConfirm {
        /// Query text.
        query: String,
        /// Replacement text.
        replacement: String,
        /// Match list.
        matches: Vec<TextRange>,
        /// Current match index.
        index: usize,
    },
}

impl Editor {
    /// Start a search prompt in the specified direction.
    pub(super) fn start_search_prompt(&mut self, direction: SearchDirection) {
        self.prompt = Some(PromptState::Search {
            direction,
            query: String::new(),
        });
    }

    /// Start a replace prompt.
    pub(super) fn start_replace_prompt(&mut self) {
        self.prompt = Some(PromptState::ReplaceQuery {
            query: String::new(),
        });
    }

    /// Return the string field the current prompt is editing, if any.
    fn prompt_edit_field(prompt: &mut PromptState) -> Option<&mut String> {
        match prompt {
            PromptState::Search { query, .. } | PromptState::ReplaceQuery { query } => Some(query),
            PromptState::ReplaceWith { replacement, .. } => Some(replacement),
            PromptState::ReplaceConfirm { .. } => None,
        }
    }

    /// Add a paste to the field of the open prompt, as one line. Returns
    /// whether a prompt with a field is open.
    pub(super) fn paste_in_prompt(&mut self, text: &str) -> bool {
        let Some(field) = self.prompt.as_mut().and_then(Self::prompt_edit_field) else {
            return false;
        };
        field.push_str(&paste_line(text));
        true
    }

    /// Clear the field of the open prompt, if it has one. Returns whether a
    /// prompt is open.
    pub(super) fn clear_prompt(&mut self) -> bool {
        let Some(prompt) = self.prompt.as_mut() else {
            return false;
        };
        if let Some(field) = Self::prompt_edit_field(prompt) {
            field.clear();
        }
        true
    }

    /// Classify one key while a prompt is open.
    ///
    /// Esc cancels every prompt. Editable prompts take backspace, plain text,
    /// and enter; a replace confirmation takes the characters it answers. A
    /// chord with Ctrl or Alt is the host's.
    pub(super) fn prompt_command(&self, key: key::Key) -> Option<PromptCommand> {
        let prompt = self.prompt.as_ref()?;
        if matches!(key.key, key::KeyCode::Esc) {
            return Some(PromptCommand::Cancel);
        }
        match prompt {
            PromptState::ReplaceConfirm { .. } => match key.key {
                key::KeyCode::Char(character) if !key.mods.ctrl && !key.mods.alt => {
                    Some(PromptCommand::Confirm(character))
                }
                _ => None,
            },
            _ => match key.key {
                key::KeyCode::Backspace => Some(PromptCommand::Backspace),
                key::KeyCode::Char(character) if !key.mods.ctrl && !key.mods.alt => {
                    Some(PromptCommand::Push(character))
                }
                key::KeyCode::Enter => Some(PromptCommand::Enter),
                _ => None,
            },
        }
    }

    /// Run one classified prompt command.
    pub(super) fn execute_prompt(&mut self, command: PromptCommand, ctx: &mut dyn Context) {
        match command {
            PromptCommand::Cancel => self.close_prompt(),
            PromptCommand::Backspace => {
                if let Some(field) = self.prompt.as_mut().and_then(Self::prompt_edit_field) {
                    let last = text::grapheme_indices(field).last();
                    let end = last.map_or(0, |(start, _)| start);
                    field.truncate(end);
                }
            }
            PromptCommand::Push(character) => {
                if let Some(field) = self.prompt.as_mut().and_then(Self::prompt_edit_field) {
                    field.push(character);
                }
            }
            PromptCommand::Enter => self.handle_prompt_enter(ctx),
            PromptCommand::Confirm(character) => self.handle_replace_confirm(character, ctx),
        }
    }

    /// Advance a search or replace prompt on Enter.
    fn handle_prompt_enter(&mut self, ctx: &mut dyn Context) {
        let Some(prompt) = self.prompt.take() else {
            return;
        };
        match prompt {
            // An empty query clears the search, as `Editor::search` does.
            PromptState::Search { query, .. } if query.is_empty() => {
                self.search = SearchState::new();
            }
            PromptState::Search { direction, query } => {
                self.search.set_query(&self.buffer, query, direction);
                self.jump_to_match(ctx, false);
            }
            PromptState::ReplaceQuery { query } => {
                self.prompt = Some(PromptState::ReplaceWith {
                    query,
                    replacement: String::new(),
                });
            }
            PromptState::ReplaceWith { query, replacement } => {
                let matches = find_matches(&self.buffer, &query);
                self.prompt = Some(PromptState::ReplaceConfirm {
                    query,
                    replacement,
                    matches,
                    index: 0,
                });
                self.ask_replace(ctx);
            }
            prompt => self.prompt = Some(prompt),
        }
    }

    /// Make the match that the open replace confirmation asks about the
    /// current search match, with the cursor on it, and scroll it into view.
    /// With no match left to ask about, the prompt closes.
    fn ask_replace(&mut self, ctx: &mut dyn Context) {
        let Some(PromptState::ReplaceConfirm {
            query,
            matches,
            index,
            ..
        }) = &self.prompt
        else {
            return;
        };
        let Some(range) = matches.get(*index).copied() else {
            self.close_prompt();
            return;
        };
        self.search.ask(&self.buffer, query, matches, *index);
        self.place_cursor(range.start);
        self.update_preferred_column();
        ctx.reveal_anchor(view_search::REVEAL);
    }

    /// Handle y/n/a/q during replace confirmation.
    fn handle_replace_confirm(&mut self, c: char, ctx: &mut dyn Context) {
        if self.config.interaction.read_only()
            && matches!(self.prompt, Some(PromptState::ReplaceConfirm { .. }))
        {
            self.close_prompt();
            return;
        }
        let Some(PromptState::ReplaceConfirm {
            query,
            replacement,
            matches,
            index,
        }) = self.prompt.as_mut()
        else {
            return;
        };

        match c {
            'y' => {
                if let Some(range) = matches.get(*index).copied() {
                    let query = query.clone();
                    let replacement = replacement.clone();
                    let new_matches = self.replace_match(&query, &replacement, range, ctx);
                    if let Some(PromptState::ReplaceConfirm { matches, index, .. }) =
                        self.prompt.as_mut()
                    {
                        *matches = new_matches;
                        *index = 0;
                    }
                }
            }
            'n' => {
                *index = index.saturating_add(1);
            }
            'a' => {
                let matches = mem::take(matches);
                let replacement = mem::take(replacement);
                let index = *index;
                self.close_prompt();
                self.replace_matches(matches.get(index..).unwrap_or_default(), &replacement, ctx);
                return;
            }
            'q' => {
                self.close_prompt();
                return;
            }
            _ => return,
        }
        self.ask_replace(ctx);
    }

    /// Replace a match range and return the remaining matches from the cursor.
    pub(super) fn replace_match(
        &mut self,
        query: &str,
        replacement: &str,
        range: TextRange,
        ctx: &mut dyn Context,
    ) -> Vec<TextRange> {
        let replacement = self.normalize_insert_text(replacement);
        self.replace_range(range, &replacement);
        self.update_preferred_column();
        self.ensure_cursor_visible(ctx);
        find_matches_in(&self.buffer, query, self.buffer.cursor(), false)
    }

    /// Replace the text of every range of `matches`, which ascend without an
    /// overlap, as one edit, and put the cursor after the last one.
    fn replace_matches(&mut self, matches: &[TextRange], replacement: &str, ctx: &mut dyn Context) {
        let (Some(first), Some(last)) = (matches.first(), matches.last()) else {
            return;
        };
        let replacement = self.normalize_insert_text(replacement);
        let mut text = String::new();
        let mut at = first.start;
        for range in matches {
            text.push_str(&self.buffer.range_text(TextRange::new(at, range.start)));
            text.push_str(&replacement);
            at = range.end;
        }
        self.replace_range(TextRange::new(first.start, last.end), &text);
        self.update_preferred_column();
        self.ensure_cursor_visible(ctx);
    }

    /// Render the search/replace prompt overlay.
    pub(super) fn render_prompt(
        &self,
        r: &mut Render,
        view_rect: Rect,
        origin: Point,
    ) -> Result<()> {
        let Some(prompt) = &self.prompt else {
            return Ok(());
        };
        let bottom = view_rect.h.saturating_sub(1);
        // A question stays off the match that it asks about.
        let covers = matches!(prompt, PromptState::ReplaceConfirm { .. })
            && self
                .cursor_view_point
                .is_some_and(|point| point.y == bottom);
        let y = origin.y.saturating_add(if covers { 0 } else { bottom });
        let line = Line::new(origin.x, y, view_rect.w);
        r.text(roles::PROMPT, line, &prompt_text(prompt))
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::text_buffer::Selection;

    #[test]
    fn a_match_never_splits_a_grapheme() {
        let buffer = TextBuffer::new("e\u{301}x ex e");
        let starts: Vec<usize> = find_matches(&buffer, "e")
            .iter()
            .map(|range| range.start.column)
            .collect();
        assert_eq!(starts, [4, 7]);
        assert_eq!(find_matches(&buffer, "e\u{301}").len(), 1);
        assert!(find_matches(&buffer, "\u{301}").is_empty());
        assert_eq!(find_matches(&buffer, "x").len(), 2);
    }

    #[test]
    fn search_finds_matches() {
        let buffer = TextBuffer::new("hello\nworld hello");
        let matches = find_matches(&buffer, "hello");
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].start.line, 0);
        assert_eq!(matches[1].start.line, 1);
    }

    #[test]
    fn next_from_finds_the_match_after_a_position_and_wraps() {
        let buffer = TextBuffer::new("ab ab\nab");
        let at = |line, column| TextPosition::new(line, column);
        let mut state = SearchState::new();
        state.set_query(&buffer, "ab", SearchDirection::Forward);
        let start = |state: &mut SearchState, from, reverse| {
            state
                .next_from(&buffer, from, reverse)
                .map(|range| range.start)
        };
        assert_eq!(start(&mut state, at(0, 0), false), Some(at(0, 3)));
        assert_eq!(state.current_index(), Some(1));
        assert_eq!(start(&mut state, at(0, 1), false), Some(at(0, 3)));
        assert_eq!(start(&mut state, at(1, 0), false), Some(at(0, 0)));
        assert_eq!(start(&mut state, at(0, 3), true), Some(at(0, 0)));
        assert_eq!(start(&mut state, at(0, 0), true), Some(at(1, 0)));
        assert_eq!(start(&mut state, at(0, 4), true), Some(at(0, 3)));

        state.set_query(&buffer, "ab", SearchDirection::Backward);
        assert_eq!(start(&mut state, at(0, 3), false), Some(at(0, 0)));
        assert_eq!(start(&mut state, at(0, 3), true), Some(at(1, 0)));

        state.set_query(&buffer, "zz", SearchDirection::Forward);
        assert_eq!(start(&mut state, at(0, 0), false), None);
    }

    #[test]
    fn installed_matches_make_the_first_match_at_or_after_from_current() {
        let buffer = TextBuffer::new("one two one");
        let ranges = find_matches(&buffer, "one");
        assert_eq!(ranges.len(), 2);
        let mut state = SearchState::new();
        state.set_matches(&buffer, ranges.clone(), Some(TextPosition::new(0, 4)));
        assert_eq!(state.match_count(), 2);
        assert_eq!(state.current_index(), Some(1));
        assert_eq!(state.current_match(), Some(ranges[1]));
    }

    #[test]
    fn installed_matches_wrap() {
        let buffer = TextBuffer::new("one two one");
        let ranges = find_matches(&buffer, "one");
        let mut state = SearchState::new();
        state.set_matches(&buffer, ranges.clone(), Some(TextPosition::new(0, 99)));
        assert_eq!(state.current_match(), Some(ranges[0]));
    }

    #[test]
    fn an_edit_drops_installed_matches_and_ends_the_search() {
        let mut buffer = TextBuffer::new("one two one");
        let ranges = find_matches(&buffer, "one");
        let mut state = SearchState::new();
        state.set_matches(&buffer, ranges, Some(TextPosition::new(0, 0)));
        assert_eq!(state.source(), &Source::Installed);
        state.update(&buffer);
        assert_eq!(state.match_count(), 2, "an unchanged text keeps them");
        buffer.insert_text("x");
        state.update(&buffer);
        assert_eq!(state.match_count(), 0);
        assert_eq!(state.current_match(), None);
        assert_eq!(state.source(), &Source::None);
    }

    #[test]
    fn an_edit_searches_a_query_again() {
        let mut buffer = TextBuffer::new("ONE two");
        let mut state = SearchState::new();
        state.set_smart_query(&buffer, "ONE", TextPosition::new(0, 0));
        assert_eq!(state.match_count(), 1);
        buffer.insert_text(" one ONE");
        state.update(&buffer);
        assert_eq!(state.match_count(), 2, "an uppercase query keeps case");
        assert!(matches!(
            state.source(),
            Source::Query {
                ignore_case: false,
                ..
            }
        ));
    }

    #[test]
    fn an_edit_before_the_current_match_keeps_the_place() {
        // Regression: the first match of the text became current.
        let mut buffer = TextBuffer::new("one one one");
        let mut state = SearchState::new();
        state.set_smart_query(&buffer, "one", TextPosition::new(0, 4));
        assert_eq!(state.current_index(), Some(1));
        buffer.set_cursor(TextPosition::new(0, 0));
        buffer.insert_text("x ");
        state.update(&buffer);
        assert_eq!(state.current_index(), Some(1));
    }

    #[test]
    fn an_edit_searches_the_whole_text_after_a_question() {
        // The search finds the first two characters of `aaa`, and a replace
        // that goes on from the second character asks about the last two.
        let mut buffer = TextBuffer::new("aaa\naa");
        let mut state = SearchState::new();
        state.set_query(&buffer, "aa", SearchDirection::Forward);
        let asked = find_matches_in(&buffer, "aa", TextPosition::new(0, 1), false);
        state.ask(&buffer, "aa", &asked, 0);
        assert_eq!(state.matches(), asked);
        buffer.set_cursor(TextPosition::new(1, 0));
        buffer.insert_text("x");
        state.update(&buffer);
        assert_eq!(state.matches(), find_matches(&buffer, "aa"));
    }

    proptest! {
        #[test]
        fn an_edit_leaves_the_matches_that_a_new_search_finds(
            text in "[aAb\n\r\u{301}]{0,24}",
            edits in prop::collection::vec(
                (0usize..6, 0usize..8, 0usize..6, 0usize..8, "[aAb\n]{0,4}", 0u8..6),
                1..8,
            ),
            query in "[aA]{1,2}",
        ) {
            let mut buffer = TextBuffer::new(text);
            let mut state = SearchState::new();
            state.set_smart_query(&buffer, query.clone(), TextPosition::new(1, 0));
            for (line, column, end_line, end_column, insert, then) in edits {
                buffer.set_selection(Selection::new(
                    TextPosition::new(line, column),
                    TextPosition::new(end_line, end_column),
                ));
                buffer.insert_text(&insert);
                match then {
                    0 => {
                        buffer.undo();
                    }
                    // Two edits come before the next search.
                    1 => continue,
                    _ => {}
                }
                let place = state.current_match().map(|range| range.start);
                state.update(&buffer);
                let mut fresh = SearchState::new();
                fresh.set_smart_query(&buffer, query.clone(), place.unwrap_or(TextPosition::new(0, 0)));
                prop_assert_eq!(state.matches(), fresh.matches());
                if place.is_some() {
                    prop_assert_eq!(state.current_index(), fresh.current_index());
                }
            }
        }
    }

    #[test]
    fn suffix_search_starts_before_nonoverlapping_match_collection() {
        let buffer = TextBuffer::new("ééé");
        assert_eq!(
            find_matches_in(&buffer, "éé", TextPosition::new(0, 1), false),
            [TextRange::new(
                TextPosition::new(0, 1),
                TextPosition::new(0, 3)
            )]
        );
        assert!(find_matches_in(&buffer, "é", TextPosition::new(0, 99), false).is_empty());
        assert!(find_matches_in(&buffer, "é", TextPosition::new(1, 0), false).is_empty());
        assert!(find_matches(&buffer, "").is_empty());
    }

    #[test]
    fn crlf_and_lf_have_equivalent_search_matches() {
        let lf = TextBuffer::new("ab\nab\n");
        let crlf = TextBuffer::new("ab\r\nab\r\n");
        assert_eq!(find_matches(&lf, "ab"), find_matches(&crlf, "ab"));
        assert!(find_matches(&crlf, "\r").is_empty());
    }
}
