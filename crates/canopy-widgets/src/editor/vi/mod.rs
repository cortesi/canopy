/// Character classes of word motions.
mod class;
/// Vim's word, sentence, paragraph, find, and text-object motions.
mod motion;
/// Operator-pending commands and standalone normal/visual edits.
mod operator;
/// Clicks and drags of normal and visual modes.
mod pointer;
/// Visual mode.
mod visual;

use std::mem;

use canopy::{
    Context, ViewContext,
    error::Result,
    input::{Event, key},
    runtime::NoticePost,
};
use motion::{FindKind, FindSpec};
pub(super) use operator::{Operator, OperatorTarget};
pub(super) use pointer::Press;
pub(super) use visual::{TextObject, VisualCommand};

use super::{
    search::{PromptCommand, SearchDirection},
    widget::Editor,
};
use crate::text_buffer::{TextPosition, TextRange};

/// The notice for a paste that the mode of the editor does not take.
const PASTE_REFUSED: &str = "Not pasted: a vi editor takes text in insert mode";

/// Vi mode state for the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViMode {
    /// Normal mode.
    Normal,
    /// Insert mode.
    Insert,
    /// Visual mode.
    Visual(VisualMode),
}

/// Visual selection mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisualMode {
    /// Character-wise visual mode: the selection holds the characters at
    /// both ends and every character between them.
    Character,
    /// Line-wise visual mode: the selection holds whole lines.
    Line,
}

/// Pending multi-key command state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PendingKey {
    /// Waiting for a motion, text-object prefix, or doubled operator (`dd`,
    /// `cc`, `yy`, `>>`, `<<`).
    Operator(Operator),
    /// Operator waiting for a `g`-prefixed motion (`dgg`, `dgj`, `dg0`, `dg$`).
    OperatorG(Operator),
    /// Operator waiting for a text-object kind (`diw`, `ca"`, `yi(`, ...).
    OperatorObject(Operator, bool),
    /// Operator waiting for a find target char (`dt.`, `cf,`, ...).
    OperatorFind(Operator, FindKind),
    /// Waiting for a `g` sequence.
    G,
    /// Waiting for the target char of `f`/`F`/`t`/`T`.
    Find(FindKind),
    /// Waiting for the replacement char of `r<c>`.
    ReplaceChar,
    /// Waiting for the kind of a visual-mode text object: inner without
    /// blanks, or with them when the flag is set.
    Object(bool),
}

/// An edit that `.` repeats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RepeatableEdit {
    /// An insert session: its entry, then the keys typed after it.
    Insert {
        /// What started the session.
        entry: Entry,
        /// The keys of the session, after its last relocation.
        keys: Vec<InsertKey>,
    },
    /// Put the contents that the yank register has then, as in Vim.
    Put {
        /// Whether to insert before the cursor.
        before: bool,
    },
    /// Operator applied to a motion, text object, or line (`d`, `>`, `<`).
    Operator {
        /// The operator.
        op: Operator,
        /// The target it acted on.
        target: OperatorTarget,
    },
    /// Delete the character under the cursor (`x`).
    DeleteChar,
    /// Delete the character before the cursor (`X`).
    DeleteCharBackward,
    /// Delete to the end of the line (`D`).
    DeleteToEnd,
    /// Replace the grapheme under the cursor (`r<c>`).
    ReplaceChar(char),
    /// Join the current line with the next (`J`).
    JoinLines,
    /// Toggle case of the grapheme under the cursor (`~`).
    ToggleCase,
    /// Delete a visual selection of the extent, from the cursor.
    VisualDelete(Extent),
    /// Indent or outdent a visual selection of the extent.
    VisualIndent(Extent, bool),
    /// Toggle case of a visual selection of the extent.
    VisualToggleCase(Extent),
    /// Replace characters in a visual selection of the extent.
    VisualReplaceChar(Extent, char),
}

/// What starts an insert session, which `.` replays before the keys of
/// the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Entry {
    /// `i`: insert before the cursor. A session also starts a new segment
    /// with this entry after the cursor moves.
    Insert,
    /// `a`: insert after the cursor.
    Append,
    /// `I`: insert at the line start.
    InsertLineStart,
    /// `A`: insert at the line end.
    AppendLineEnd,
    /// `o`: open a line below.
    OpenBelow,
    /// `O`: open a line above.
    OpenAbove,
    /// `s`: substitute the grapheme under the cursor.
    SubstituteChar,
    /// `cc` or `S`: change the line.
    ChangeLine,
    /// `C`: change to the line end.
    ChangeToEnd,
    /// `c<target>`: change a motion, text object, or line.
    OperatorChange(OperatorTarget),
    /// `c` in visual mode: change a selection of the extent, from the
    /// cursor.
    VisualChange(Extent),
}

impl Entry {
    /// Whether the entry edits the text itself, so that `.` repeats it
    /// even when the session typed nothing.
    fn edits(self) -> bool {
        !matches!(
            self,
            Self::Insert | Self::Append | Self::InsertLineStart | Self::AppendLineEnd
        )
    }
}

/// The extent of a visual selection, which `.` selects again from the
/// cursor, as Vim does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Extent {
    /// A count of whole lines.
    Lines(usize),
    /// Characters of one line: the display columns from the first
    /// character to the start of the last.
    Span(usize),
    /// Characters across lines: the count of lines, and the display column
    /// of the last character.
    Rows {
        /// The count of lines.
        lines: usize,
        /// The display column of the last character.
        column: usize,
    },
    /// Characters to the end of the last of a count of lines, line break
    /// included, as `v$` selects them.
    ToLineEnd(usize),
}

impl Extent {
    /// Return the kind of visual selection of the extent.
    pub(super) fn mode(self) -> VisualMode {
        match self {
            Self::Lines(_) => VisualMode::Line,
            Self::Span(_) | Self::Rows { .. } | Self::ToLineEnd(_) => VisualMode::Character,
        }
    }
}

/// One key of an insert session that `.` replays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum InsertKey {
    /// Typed or pasted text, line breaks included.
    Text(String),
    /// Delete backward.
    Backspace,
    /// Delete forward.
    Delete,
}

/// The segment of an insert session that `.` repeats: its entry and the
/// keys after it. A relocation of the cursor ends a segment, as in Vim.
#[derive(Debug, Clone)]
struct InsertSession {
    /// What started the segment.
    entry: Entry,
    /// The keys of the segment, in order.
    keys: Vec<InsertKey>,
}

impl InsertSession {
    /// Start a segment at `entry`.
    fn new(entry: Entry) -> Self {
        Self {
            entry,
            keys: Vec::new(),
        }
    }

    /// Record one key, joining text to the text before it.
    fn push(&mut self, key: InsertKey) {
        match (self.keys.last_mut(), key) {
            (_, InsertKey::Text(text)) if text.is_empty() => {}
            (Some(InsertKey::Text(last)), InsertKey::Text(text)) => last.push_str(&text),
            (_, key) => self.keys.push(key),
        }
    }

    /// Return what `.` repeats of the segment: nothing for a segment that
    /// neither typed nor edited.
    fn record(self) -> Option<RepeatableEdit> {
        (self.entry.edits() || !self.keys.is_empty()).then_some(RepeatableEdit::Insert {
            entry: self.entry,
            keys: self.keys,
        })
    }
}

/// The vi mode, with the session of insert mode.
#[derive(Debug, Clone)]
enum State {
    /// Normal mode.
    Normal,
    /// Insert mode, and the segment that `.` would repeat.
    Insert(InsertSession),
    /// Visual mode.
    Visual(VisualMode),
}

/// A vi mode to move to, with the entry of an insert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    /// Normal mode.
    Normal,
    /// Insert mode, started by the entry.
    Insert(Entry),
    /// Visual mode.
    Visual(VisualMode),
}

/// One insert-mode vi action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InsertCommand {
    /// Leave insert mode.
    EndInsert,
    /// Insert one character.
    Insert(char),
    /// Delete backward.
    Backspace,
    /// Delete forward.
    Delete,
    /// Insert a newline.
    Newline,
    /// Move the caret.
    Move(MoveCommand),
}

impl InsertCommand {
    /// Return whether the command edits the text.
    fn edits(self) -> bool {
        !matches!(self, Self::EndInsert | Self::Move(_))
    }
}

/// A caret movement of insert mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MoveCommand {
    /// Move left.
    Left,
    /// Move right.
    Right,
    /// Move up.
    Up,
    /// Move down.
    Down,
}

/// A cursor motion of normal and visual modes, as in Vim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Motion {
    /// `h`: one grapheme left. Normal mode crosses to the line before.
    Left,
    /// `l`: one grapheme right. Normal mode crosses to the next line, and
    /// visual mode reaches the end of the line.
    Right,
    /// `gk` (and `k` in line-wise visual mode): one logical line up, at the
    /// column that vertical moves keep.
    Up,
    /// `gj` (and `j` in line-wise visual mode): one logical line down, at the
    /// column that vertical moves keep.
    Down,
    /// `0`: the start of the line.
    LineStart,
    /// `^`: the first char of the line that is not a blank.
    FirstNonBlank,
    /// `$`: the end of the line. Vertical moves then keep to line ends.
    LineEnd,
    /// `w`: the start of the next word.
    WordForward,
    /// `b`: the start of the word before.
    WordBackward,
    /// `e`: the end of the word.
    WordEnd,
    /// `W`: the start of the next WORD.
    BigWordForward,
    /// `B`: the start of the WORD before.
    BigWordBackward,
    /// `E`: the end of the WORD.
    BigWordEnd,
    /// `{`: previous paragraph boundary.
    ParagraphBackward,
    /// `}`: next paragraph boundary.
    ParagraphForward,
    /// `f`/`F`/`t`/`T` character find on the current line.
    Find(FindKind, char),
    /// `;` / `,`: repeat last character find (reversed when `true`).
    RepeatFind(bool),
    /// `gg`: the first line, at the column that vertical moves keep.
    Top,
    /// `G`: the last line, at the column that vertical moves keep.
    Bottom,
    /// `j` and `k` (in normal and character-wise visual modes): display rows
    /// down or up.
    Row(isize),
    /// `g0`: the start of the display row.
    RowStart,
    /// `g^`: the first char of the display row that is not a blank.
    RowFirstNonBlank,
    /// `g$`: the end of the display row. Display-row moves then keep to row
    /// ends.
    RowEnd,
}

/// One pending multi-key vi command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PendingCommand {
    /// Move the cursor.
    Motion(Motion),
    /// Advance to another pending prefix (e.g. `dg`, `di`, `df`).
    SetPending(PendingKey),
    /// Run an operator on a target.
    Operate(Operator, OperatorTarget),
    /// Replace the grapheme under the cursor (`r<c>`).
    ReplaceChar(char),
}

/// One normal-mode vi action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum NormalCommand {
    /// Complete a pending prefix.
    Pending(PendingCommand),
    /// Run a single-key command after clearing any unmatched prefix.
    Plain(PlainCommand),
}

/// One single-key normal-mode vi action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PlainCommand {
    /// Enter insert before the cursor.
    BeginInsert,
    /// Enter insert after the cursor.
    AppendAfter,
    /// Enter insert at the line start.
    InsertLineStart,
    /// Enter insert at the line end.
    AppendLineEnd,
    /// Open a line below and enter insert.
    OpenBelow,
    /// Open a line above and enter insert.
    OpenAbove,
    /// Enter visual mode.
    BeginVisual(VisualMode),
    /// Clear any pending prefix.
    ClearPending,
    /// Start a search prompt.
    Search(SearchDirection),
    /// Move to the next search match.
    NextMatch,
    /// Move to the previous search match.
    PrevMatch,
    /// Start the replace prompt.
    ReplaceMode,
    /// Undo the last edit.
    Undo,
    /// Redo the last undone edit.
    Redo,
    /// Repeat the last edit.
    Repeat,
    /// Move the cursor.
    Motion(Motion),
    /// Set a pending multi-key prefix.
    SetPending(PendingKey),
    /// Yank the current line.
    YankLine,
    /// Put the yank buffer, before the cursor when true.
    Put(bool),
    /// Delete the character under the cursor (`x`).
    DeleteChar,
    /// Delete the character before the cursor (`X`).
    DeleteCharBackward,
    /// Substitute the character under the cursor (`s`).
    SubstituteChar,
    /// Substitute the whole line (`S`).
    SubstituteLine,
    /// Delete to the line end (`D`).
    DeleteToEnd,
    /// Change to the line end (`C`).
    ChangeToEnd,
    /// Join the current line with the next (`J`).
    JoinLines,
    /// Toggle the case of the character under the cursor (`~`).
    ToggleCase,
}

impl PlainCommand {
    /// Whether this command changes the buffer or enters an editing mode.
    fn edits(&self) -> bool {
        match self {
            Self::BeginInsert
            | Self::AppendAfter
            | Self::InsertLineStart
            | Self::AppendLineEnd
            | Self::OpenBelow
            | Self::OpenAbove
            | Self::ReplaceMode
            | Self::Undo
            | Self::Redo
            | Self::Repeat
            | Self::Put(_)
            | Self::DeleteChar
            | Self::DeleteCharBackward
            | Self::SubstituteChar
            | Self::SubstituteLine
            | Self::DeleteToEnd
            | Self::ChangeToEnd
            | Self::JoinLines
            | Self::ToggleCase
            | Self::SetPending(PendingKey::ReplaceChar) => true,
            Self::SetPending(PendingKey::Operator(op)) => op.edits(),
            _ => false,
        }
    }
}

/// One vi-mode action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ViCommand {
    /// A prompt action.
    Prompt(PromptCommand),
    /// An insert-mode action.
    Insert(InsertCommand),
    /// A visual-mode action.
    Visual(VisualMode, VisualCommand),
    /// A normal-mode action.
    Normal(NormalCommand),
}

/// A prefix that waits for its next key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WaitingPrefix {
    /// The keys so far.
    keys: PendingKey,
    /// The highest input count at which the prefix still waits.
    until: u64,
}

/// Vi state tracking for command parsing and inserts.
///
/// [`Editor::transition`] is the one writer of the mode.
#[derive(Debug, Clone)]
pub struct ViState {
    /// The mode, with the session of insert mode.
    state: State,
    /// The prefix that waits for its next key. It can be over already, so
    /// [`ViState::waiting`] reads it.
    pub(super) pending: Option<WaitingPrefix>,
    /// Last repeatable edit.
    last_edit: Option<RepeatableEdit>,
    /// Last inline character find (`f`/`F`/`t`/`T`), repeated by `;` and `,`.
    pub(super) last_find: Option<FindSpec>,
}

impl ViState {
    /// Construct a new vi state in normal mode.
    pub fn new() -> Self {
        Self {
            state: State::Normal,
            pending: None,
            last_edit: None,
            last_find: None,
        }
    }

    /// Return the current vi mode.
    pub fn mode(&self) -> ViMode {
        match self.state {
            State::Normal => ViMode::Normal,
            State::Insert(_) => ViMode::Insert,
            State::Visual(mode) => ViMode::Visual(mode),
        }
    }

    /// Wait for the key after `keys`, the last of which `ctx` handles.
    pub(super) fn wait(&mut self, keys: PendingKey, ctx: &dyn ViewContext) {
        self.pending = Some(WaitingPrefix {
            keys,
            until: ctx.input_count().saturating_add(1),
        });
    }

    /// Return the prefix that waits for its next key, if any.
    ///
    /// A prefix waits for the next input only, as in Vim, where another
    /// command cancels it. An input that a binding, an intent, or another
    /// widget took ends the prefix, although the editor never saw it. A call
    /// of the host is no input, and ends the prefix through
    /// `Editor::end_prefix`.
    pub(super) fn waiting(&self, ctx: &dyn ViewContext) -> Option<PendingKey> {
        self.pending
            .filter(|prefix| ctx.input_count() <= prefix.until)
            .map(|prefix| prefix.keys)
    }

    /// Record `edit`, when there is one, as the last repeatable edit.
    fn record(&mut self, edit: Option<RepeatableEdit>) {
        if let Some(edit) = edit {
            self.last_edit = Some(edit);
        }
    }

    /// Record one key of the insert session, if one is open.
    fn push_key(&mut self, key: InsertKey) {
        if let State::Insert(session) = &mut self.state {
            session.push(key);
        }
    }

    /// End the segment of an open insert session at a relocation of the
    /// cursor: record it, and start a new one at the cursor.
    pub(super) fn end_segment(&mut self) {
        if let State::Insert(session) = &mut self.state {
            let ended = mem::replace(session, InsertSession::new(Entry::Insert));
            self.record(ended.record());
        }
    }

    /// Drop the segment of an open insert session whose text an undo or a
    /// redo replaced, and start a new one at the cursor.
    pub(super) fn restart_segment(&mut self) {
        if let State::Insert(session) = &mut self.state {
            *session = InsertSession::new(Entry::Insert);
        }
    }
}

impl Editor {
    /// Classify one key in vi mode, accounting for prompt state and pending
    /// prefixes, without running its effect.
    ///
    /// While a prefix waits, every key has a command, as in Vim: a key that
    /// completes nothing cancels the prefix.
    pub(super) fn vi_command(&self, key: key::Key, ctx: &dyn ViewContext) -> Option<ViCommand> {
        if self.prompt.is_some() {
            return self.prompt_command(key).map(ViCommand::Prompt);
        }
        let pending = self.vi.waiting(ctx);
        // A read-only buffer declines edit commands, so their keys reach the
        // host's bindings, as they do in text mode. The key of a waiting
        // prefix is the editor's even so, and edits nothing.
        let declines_edits = self.config.interaction.read_only() && pending.is_none();
        match self.vi.mode() {
            ViMode::Insert => self
                .insert_command(key)
                .filter(|command| !(declines_edits && command.edits()))
                .map(ViCommand::Insert),
            ViMode::Visual(mode) => self
                .visual_command(mode, key, pending)
                .filter(|command| !(declines_edits && command.edits()))
                .map(|command| ViCommand::Visual(mode, command)),
            ViMode::Normal => self.normal_command(key, pending).map(ViCommand::Normal),
        }
    }

    /// Classify one insert-mode key.
    fn insert_command(&self, key: key::Key) -> Option<InsertCommand> {
        Some(match key.key {
            key::KeyCode::Esc => InsertCommand::EndInsert,
            key::KeyCode::Char(character) if !key.mods.ctrl && !key.mods.alt => {
                InsertCommand::Insert(character)
            }
            key::KeyCode::Backspace => InsertCommand::Backspace,
            key::KeyCode::Delete => InsertCommand::Delete,
            key::KeyCode::Enter if self.enter_adds_line(key) => InsertCommand::Newline,
            key::KeyCode::Left => InsertCommand::Move(MoveCommand::Left),
            key::KeyCode::Right => InsertCommand::Move(MoveCommand::Right),
            key::KeyCode::Up => InsertCommand::Move(MoveCommand::Up),
            key::KeyCode::Down => InsertCommand::Move(MoveCommand::Down),
            _ => return None,
        })
    }

    /// Classify one normal-mode key, resolving the prefix `pending` first.
    ///
    /// A key that does not complete the prefix cancels it, Esc and every
    /// chord with Ctrl or Alt included. With nothing pending, Esc has no
    /// work, so it reaches the host's bindings, which can use it to cancel or
    /// close. With history arrows, Up and Down reach the host's bindings too,
    /// and j and k move the cursor.
    fn normal_command(&self, key: key::Key, pending: Option<PendingKey>) -> Option<NormalCommand> {
        if let Some(pending) = pending {
            let completed = if key.mods.ctrl || key.mods.alt {
                None
            } else {
                Self::pending_command(pending, key)
            };
            return Some(completed.map_or(
                NormalCommand::Plain(PlainCommand::ClearPending),
                NormalCommand::Pending,
            ));
        }
        if self.config.history_arrows && matches!(key.key, key::KeyCode::Up | key::KeyCode::Down) {
            return None;
        }
        Self::plain_command(key)
            .filter(|command| !(self.config.interaction.read_only() && command.edits()))
            .map(NormalCommand::Plain)
    }

    /// Classify one pending-prefix continuation.
    fn pending_command(pending: PendingKey, key: key::Key) -> Option<PendingCommand> {
        match pending {
            PendingKey::G => match key.key {
                key::KeyCode::Char('g') => Some(PendingCommand::Motion(Motion::Top)),
                key::KeyCode::Char('j') => Some(PendingCommand::Motion(Motion::Down)),
                key::KeyCode::Char('k') => Some(PendingCommand::Motion(Motion::Up)),
                key::KeyCode::Char('0') => Some(PendingCommand::Motion(Motion::RowStart)),
                key::KeyCode::Char('^') => Some(PendingCommand::Motion(Motion::RowFirstNonBlank)),
                key::KeyCode::Char('$') => Some(PendingCommand::Motion(Motion::RowEnd)),
                _ => None,
            },
            PendingKey::Find(kind) => match key.key {
                key::KeyCode::Char(ch) => Some(PendingCommand::Motion(Motion::Find(kind, ch))),
                _ => None,
            },
            PendingKey::ReplaceChar => match key.key {
                key::KeyCode::Char(ch) => Some(PendingCommand::ReplaceChar(ch)),
                _ => None,
            },
            PendingKey::Operator(op) => match key.key {
                key::KeyCode::Char(ch) if ch == op.key() => {
                    Some(PendingCommand::Operate(op, OperatorTarget::Line))
                }
                key::KeyCode::Char('g') => {
                    Some(PendingCommand::SetPending(PendingKey::OperatorG(op)))
                }
                key::KeyCode::Char('i') => Some(PendingCommand::SetPending(
                    PendingKey::OperatorObject(op, false),
                )),
                key::KeyCode::Char('a') => Some(PendingCommand::SetPending(
                    PendingKey::OperatorObject(op, true),
                )),
                key::KeyCode::Char('f') => Some(PendingCommand::SetPending(
                    PendingKey::OperatorFind(op, FindKind::Forward),
                )),
                key::KeyCode::Char('F') => Some(PendingCommand::SetPending(
                    PendingKey::OperatorFind(op, FindKind::Backward),
                )),
                key::KeyCode::Char('t') => Some(PendingCommand::SetPending(
                    PendingKey::OperatorFind(op, FindKind::TillForward),
                )),
                key::KeyCode::Char('T') => Some(PendingCommand::SetPending(
                    PendingKey::OperatorFind(op, FindKind::TillBackward),
                )),
                other => Self::operator_motion(other)
                    .map(|motion| PendingCommand::Operate(op, OperatorTarget::Motion(motion))),
            },
            PendingKey::OperatorG(op) => {
                let motion = match key.key {
                    key::KeyCode::Char('g') => Motion::Top,
                    key::KeyCode::Char('j') => Motion::Down,
                    key::KeyCode::Char('k') => Motion::Up,
                    key::KeyCode::Char('0') => Motion::RowStart,
                    key::KeyCode::Char('^') => Motion::RowFirstNonBlank,
                    key::KeyCode::Char('$') => Motion::RowEnd,
                    _ => return None,
                };
                Some(PendingCommand::Operate(op, OperatorTarget::Motion(motion)))
            }
            PendingKey::OperatorObject(op, include) => match key.key {
                key::KeyCode::Char(ch) => TextObject::from_char(ch)
                    .map(|obj| PendingCommand::Operate(op, OperatorTarget::Object(obj, include))),
                _ => None,
            },
            PendingKey::OperatorFind(op, kind) => match key.key {
                key::KeyCode::Char(ch) => Some(PendingCommand::Operate(
                    op,
                    OperatorTarget::Motion(Motion::Find(kind, ch)),
                )),
                _ => None,
            },
            PendingKey::Object(_) => None,
        }
    }

    /// Map a single key to a motion accepted directly after an operator.
    fn operator_motion(code: key::KeyCode) -> Option<Motion> {
        Some(match code {
            key::KeyCode::Left | key::KeyCode::Char('h') => Motion::Left,
            key::KeyCode::Right | key::KeyCode::Char('l') => Motion::Right,
            key::KeyCode::Up | key::KeyCode::Char('k') => Motion::Up,
            key::KeyCode::Down | key::KeyCode::Char('j') => Motion::Down,
            key::KeyCode::Char('0') => Motion::LineStart,
            key::KeyCode::Char('^') => Motion::FirstNonBlank,
            key::KeyCode::Char('$') => Motion::LineEnd,
            key::KeyCode::Char('w') => Motion::WordForward,
            key::KeyCode::Char('b') => Motion::WordBackward,
            key::KeyCode::Char('e') => Motion::WordEnd,
            key::KeyCode::Char('W') => Motion::BigWordForward,
            key::KeyCode::Char('B') => Motion::BigWordBackward,
            key::KeyCode::Char('E') => Motion::BigWordEnd,
            key::KeyCode::Char('{') => Motion::ParagraphBackward,
            key::KeyCode::Char('}') => Motion::ParagraphForward,
            key::KeyCode::Char(';') => Motion::RepeatFind(false),
            key::KeyCode::Char(',') => Motion::RepeatFind(true),
            key::KeyCode::Char('G') => Motion::Bottom,
            _ => return None,
        })
    }

    /// Classify one single-key normal-mode command.
    fn plain_command(key: key::Key) -> Option<PlainCommand> {
        if (key.mods.ctrl || key.mods.alt)
            && !(key.mods.ctrl && matches!(key.key, key::KeyCode::Char('r')))
        {
            return None;
        }
        Some(match key.key {
            key::KeyCode::Left => PlainCommand::Motion(Motion::Left),
            key::KeyCode::Right => PlainCommand::Motion(Motion::Right),
            key::KeyCode::Up => PlainCommand::Motion(Motion::Row(-1)),
            key::KeyCode::Down => PlainCommand::Motion(Motion::Row(1)),
            key::KeyCode::Char('i') => PlainCommand::BeginInsert,
            key::KeyCode::Char('a') => PlainCommand::AppendAfter,
            key::KeyCode::Char('I') => PlainCommand::InsertLineStart,
            key::KeyCode::Char('A') => PlainCommand::AppendLineEnd,
            key::KeyCode::Char('o') => PlainCommand::OpenBelow,
            key::KeyCode::Char('O') => PlainCommand::OpenAbove,
            key::KeyCode::Char('s') => PlainCommand::SubstituteChar,
            key::KeyCode::Char('S') => PlainCommand::SubstituteLine,
            key::KeyCode::Char('v') => PlainCommand::BeginVisual(VisualMode::Character),
            key::KeyCode::Char('V') => PlainCommand::BeginVisual(VisualMode::Line),
            key::KeyCode::Char('/') => PlainCommand::Search(SearchDirection::Forward),
            key::KeyCode::Char('?') => PlainCommand::Search(SearchDirection::Backward),
            key::KeyCode::Char('n') => PlainCommand::NextMatch,
            key::KeyCode::Char('N') => PlainCommand::PrevMatch,
            key::KeyCode::Char('R') => PlainCommand::ReplaceMode,
            key::KeyCode::Char('u') => PlainCommand::Undo,
            key::KeyCode::Char('r') if key.mods.ctrl => PlainCommand::Redo,
            key::KeyCode::Char('r') => PlainCommand::SetPending(PendingKey::ReplaceChar),
            key::KeyCode::Char('.') => PlainCommand::Repeat,
            key::KeyCode::Char('h') => PlainCommand::Motion(Motion::Left),
            key::KeyCode::Char('l') => PlainCommand::Motion(Motion::Right),
            key::KeyCode::Char('j') => PlainCommand::Motion(Motion::Row(1)),
            key::KeyCode::Char('k') => PlainCommand::Motion(Motion::Row(-1)),
            key::KeyCode::Char('0') => PlainCommand::Motion(Motion::LineStart),
            key::KeyCode::Char('$') => PlainCommand::Motion(Motion::LineEnd),
            key::KeyCode::Char('^') => PlainCommand::Motion(Motion::FirstNonBlank),
            key::KeyCode::Char('w') => PlainCommand::Motion(Motion::WordForward),
            key::KeyCode::Char('b') => PlainCommand::Motion(Motion::WordBackward),
            key::KeyCode::Char('e') => PlainCommand::Motion(Motion::WordEnd),
            key::KeyCode::Char('W') => PlainCommand::Motion(Motion::BigWordForward),
            key::KeyCode::Char('B') => PlainCommand::Motion(Motion::BigWordBackward),
            key::KeyCode::Char('E') => PlainCommand::Motion(Motion::BigWordEnd),
            key::KeyCode::Char('{') => PlainCommand::Motion(Motion::ParagraphBackward),
            key::KeyCode::Char('}') => PlainCommand::Motion(Motion::ParagraphForward),
            key::KeyCode::Char('f') => {
                PlainCommand::SetPending(PendingKey::Find(FindKind::Forward))
            }
            key::KeyCode::Char('F') => {
                PlainCommand::SetPending(PendingKey::Find(FindKind::Backward))
            }
            key::KeyCode::Char('t') => {
                PlainCommand::SetPending(PendingKey::Find(FindKind::TillForward))
            }
            key::KeyCode::Char('T') => {
                PlainCommand::SetPending(PendingKey::Find(FindKind::TillBackward))
            }
            key::KeyCode::Char(';') => PlainCommand::Motion(Motion::RepeatFind(false)),
            key::KeyCode::Char(',') => PlainCommand::Motion(Motion::RepeatFind(true)),
            key::KeyCode::Char('g') => PlainCommand::SetPending(PendingKey::G),
            key::KeyCode::Char('d') => {
                PlainCommand::SetPending(PendingKey::Operator(Operator::Delete))
            }
            key::KeyCode::Char('c') => {
                PlainCommand::SetPending(PendingKey::Operator(Operator::Change))
            }
            key::KeyCode::Char('y') => {
                PlainCommand::SetPending(PendingKey::Operator(Operator::Yank))
            }
            key::KeyCode::Char('>') => {
                PlainCommand::SetPending(PendingKey::Operator(Operator::Indent))
            }
            key::KeyCode::Char('<') => {
                PlainCommand::SetPending(PendingKey::Operator(Operator::Outdent))
            }
            key::KeyCode::Char('Y') => PlainCommand::YankLine,
            key::KeyCode::Char('p') => PlainCommand::Put(false),
            key::KeyCode::Char('P') => PlainCommand::Put(true),
            key::KeyCode::Char('x') => PlainCommand::DeleteChar,
            key::KeyCode::Char('X') => PlainCommand::DeleteCharBackward,
            key::KeyCode::Char('D') => PlainCommand::DeleteToEnd,
            key::KeyCode::Char('C') => PlainCommand::ChangeToEnd,
            key::KeyCode::Char('J') => PlainCommand::JoinLines,
            key::KeyCode::Char('~') => PlainCommand::ToggleCase,
            key::KeyCode::Char('G') => PlainCommand::Motion(Motion::Bottom),
            _ => return None,
        })
    }

    /// Handle an event that is not a key in vi mode, and return whether the
    /// editor took it.
    ///
    /// An open prompt takes a paste into its field. Otherwise a read-only
    /// editor ignores a paste, so the application sees it, and insert mode
    /// inserts it. Normal and visual mode, and a prompt that waits for an
    /// answer, take no text: a notice says so.
    pub(super) fn handle_vi_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<bool> {
        let Event::Paste(content) = event else {
            return Ok(false);
        };
        if self.paste_in_prompt(content) {
            return Ok(true);
        }
        if self.config.interaction.read_only() {
            return Ok(false);
        }
        if self.prompt.is_none() && self.vi.mode() == ViMode::Insert {
            self.insert_key(InsertKey::Text(content.clone()));
            self.ensure_cursor_visible(ctx);
        } else {
            ctx.notify(NoticePost::info(PASTE_REFUSED))?;
        }
        Ok(true)
    }

    /// Run one classified vi command.
    pub(super) fn execute_vi_command(&mut self, command: ViCommand, ctx: &mut dyn Context) {
        match command {
            ViCommand::Prompt(command) => self.execute_prompt(command, ctx),
            ViCommand::Insert(command) => self.execute_insert(command, ctx),
            ViCommand::Visual(mode, command) => self.execute_visual(mode, command, ctx),
            ViCommand::Normal(command) => self.execute_normal(command, ctx),
        }
    }

    /// Run one normal-mode command.
    fn execute_normal(&mut self, command: NormalCommand, ctx: &mut dyn Context) {
        let plain = match command {
            NormalCommand::Pending(command) => {
                self.execute_pending(command, ctx);
                return;
            }
            NormalCommand::Plain(plain) => plain,
        };
        self.vi.pending = None;
        match plain {
            PlainCommand::BeginInsert => self.insert_at(Entry::Insert, ctx),
            PlainCommand::AppendAfter => self.insert_at(Entry::Append, ctx),
            PlainCommand::InsertLineStart => self.insert_at(Entry::InsertLineStart, ctx),
            PlainCommand::AppendLineEnd => self.insert_at(Entry::AppendLineEnd, ctx),
            PlainCommand::OpenBelow => self.insert_at(Entry::OpenBelow, ctx),
            PlainCommand::OpenAbove => self.insert_at(Entry::OpenAbove, ctx),
            PlainCommand::SubstituteChar => self.insert_at(Entry::SubstituteChar, ctx),
            PlainCommand::SubstituteLine => self.insert_at(Entry::ChangeLine, ctx),
            PlainCommand::BeginVisual(mode) => {
                self.enter_visual(mode);
            }
            PlainCommand::ClearPending => {}
            PlainCommand::Search(direction) => {
                self.start_search_prompt(direction);
            }
            PlainCommand::NextMatch => self.jump_to_match(ctx, false),
            PlainCommand::PrevMatch => self.jump_to_match(ctx, true),
            PlainCommand::ReplaceMode => {
                self.start_replace_prompt();
            }
            PlainCommand::Undo => {
                if !self.config.interaction.read_only() {
                    self.undo_edit();
                    self.update_preferred_column();
                    self.ensure_cursor_visible(ctx);
                }
            }
            PlainCommand::Redo => {
                if !self.config.interaction.read_only() {
                    self.redo_edit();
                    self.update_preferred_column();
                    self.ensure_cursor_visible(ctx);
                }
            }
            PlainCommand::Repeat => {
                self.repeat_last_edit(ctx);
                self.ensure_cursor_visible(ctx);
            }
            PlainCommand::Motion(motion) => self.apply_motion(motion, ctx),
            PlainCommand::SetPending(pending) => {
                self.vi.wait(pending, ctx);
            }
            PlainCommand::YankLine => {
                self.run_operator(Operator::Yank, OperatorTarget::Line, false, ctx);
            }
            PlainCommand::Put(before) => {
                self.record_and_apply(RepeatableEdit::Put { before }, ctx);
                self.ensure_cursor_visible(ctx);
            }
            PlainCommand::DeleteChar => {
                if self.record_and_apply(RepeatableEdit::DeleteChar, ctx) {
                    self.ensure_cursor_visible(ctx);
                }
            }
            PlainCommand::DeleteCharBackward => {
                if self.record_and_apply(RepeatableEdit::DeleteCharBackward, ctx) {
                    self.ensure_cursor_visible(ctx);
                }
            }
            PlainCommand::DeleteToEnd => {
                self.record_and_apply(RepeatableEdit::DeleteToEnd, ctx);
                self.ensure_cursor_visible(ctx);
            }
            PlainCommand::ChangeToEnd => self.insert_at(Entry::ChangeToEnd, ctx),
            PlainCommand::JoinLines => {
                if self.record_and_apply(RepeatableEdit::JoinLines, ctx) {
                    self.ensure_cursor_visible(ctx);
                }
            }
            PlainCommand::ToggleCase => {
                if self.record_and_apply(RepeatableEdit::ToggleCase, ctx) {
                    self.ensure_cursor_visible(ctx);
                }
            }
        }
    }

    /// Run one pending-prefix command.
    fn execute_pending(&mut self, command: PendingCommand, ctx: &mut dyn Context) {
        self.vi.pending = None;
        match command {
            PendingCommand::Motion(motion) => self.apply_motion(motion, ctx),
            PendingCommand::SetPending(pending) => {
                self.vi.wait(pending, ctx);
            }
            PendingCommand::Operate(op, target) => {
                if self.run_operator(op, target, true, ctx) {
                    self.ensure_cursor_visible(ctx);
                }
            }
            PendingCommand::ReplaceChar(ch) => {
                if self.record_and_apply(RepeatableEdit::ReplaceChar(ch), ctx) {
                    self.ensure_cursor_visible(ctx);
                }
            }
        }
    }

    /// Run one insert-mode command.
    fn execute_insert(&mut self, command: InsertCommand, ctx: &mut dyn Context) {
        let key = match command {
            InsertCommand::EndInsert => {
                self.transition(Target::Normal);
                self.ensure_cursor_visible(ctx);
                return;
            }
            InsertCommand::Move(direction) => {
                let cursor = self.buffer.cursor();
                match direction {
                    MoveCommand::Left | MoveCommand::Right => {
                        let multiline = self.config.multiline;
                        let moved = if direction == MoveCommand::Left {
                            self.buffer.move_left(multiline)
                        } else {
                            self.buffer.move_right(multiline)
                        };
                        if moved {
                            self.update_preferred_column();
                        }
                    }
                    MoveCommand::Up => self.move_row(-1, ctx),
                    MoveCommand::Down => self.move_row(1, ctx),
                }
                if self.buffer.cursor() != cursor {
                    // Text typed after a move goes elsewhere: it starts a
                    // new undo step, and `.` repeats only the typing after
                    // it.
                    self.end_entry();
                    self.ensure_cursor_visible(ctx);
                }
                return;
            }
            InsertCommand::Insert(character) => {
                InsertKey::Text(character.encode_utf8(&mut [0; 4]).to_string())
            }
            InsertCommand::Newline => InsertKey::Text("\n".to_string()),
            InsertCommand::Backspace => InsertKey::Backspace,
            InsertCommand::Delete => InsertKey::Delete,
        };
        if self.insert_key(key) {
            self.ensure_cursor_visible(ctx);
        }
    }

    /// Run one key of insert mode, and record it for `.`. The first edit
    /// after an undo or a relocation opens the undo group again. Returns
    /// whether the key changed the text.
    pub(super) fn insert_key(&mut self, key: InsertKey) -> bool {
        self.buffer.begin_transaction();
        let (changed, key) = match key {
            InsertKey::Text(text) => {
                let inserted = self.handle_insert_text(&text);
                (!inserted.is_empty(), InsertKey::Text(inserted))
            }
            InsertKey::Backspace => (self.handle_delete_backward(), key),
            InsertKey::Delete => (self.handle_delete_forward(), key),
        };
        // As in Vim, `.` repeats no backspace that deleted nothing, but
        // repeats a forward delete that deleted nothing.
        if changed || key == InsertKey::Delete {
            self.vi.push_key(key);
        }
        changed
    }

    /// Move the vi mode to `to`: the one writer of the mode. Leaving insert
    /// mode commits the undo group of the session, records the session for
    /// `.`, and collapses a range that the pointer selected in it. Entering it
    /// opens an undo group, which the edits of the entry join. Every transition
    /// ends a pointer drag.
    pub(super) fn transition(&mut self, to: Target) {
        self.mouse.end_drag();
        let state = match to {
            Target::Normal => State::Normal,
            Target::Visual(mode) => State::Visual(mode),
            Target::Insert(entry) => State::Insert(InsertSession::new(entry)),
        };
        self.vi.pending = None;
        if let State::Insert(ended) = mem::replace(&mut self.vi.state, state) {
            self.buffer.commit_transaction();
            self.vi.record(ended.record());
            self.buffer.set_cursor(self.buffer.cursor());
        }
        if let Target::Insert(_) = to {
            self.buffer.begin_transaction();
        }
    }

    /// Enter insert mode at `entry`, as its key does, and scroll the caret
    /// into view.
    fn insert_at(&mut self, entry: Entry, ctx: &mut dyn Context) {
        self.enter_insert(entry);
        self.ensure_cursor_visible(ctx);
    }

    /// Enter insert mode at `entry`, and run the edits of the entry in the
    /// session's undo group. Visual and operator changes delete their targets
    /// themselves.
    pub(super) fn enter_insert(&mut self, entry: Entry) {
        self.transition(Target::Insert(entry));
        match entry {
            Entry::Insert | Entry::VisualChange(_) | Entry::OperatorChange(_) => return,
            Entry::Append => {
                let _ = self.buffer.move_right(false);
            }
            Entry::InsertLineStart => self.buffer.move_line_start(),
            Entry::AppendLineEnd => self.buffer.move_line_end(),
            Entry::OpenBelow => {
                if self.config.multiline {
                    let cursor = self.buffer.cursor();
                    let end = self.buffer.line_end_position(cursor.line, false);
                    self.buffer.set_cursor(end);
                    self.handle_insert_text("\n");
                }
            }
            Entry::OpenAbove => {
                if self.config.multiline {
                    let cursor = self.buffer.cursor();
                    let start = TextPosition::new(cursor.line, 0);
                    self.buffer.set_cursor(start);
                    self.handle_insert_text("\n");
                    let _ = self.buffer.move_left(true);
                }
            }
            Entry::SubstituteChar => self.substitute_char_in_insert(),
            Entry::ChangeLine => self.clear_line(),
            Entry::ChangeToEnd => self.delete_to_line_end(),
        }
        self.update_preferred_column();
    }

    /// Expand a range to full line boundaries, including trailing newline.
    pub(super) fn linewise_range(&self, range: TextRange) -> TextRange {
        let range = range.normalized();
        let start = TextPosition::new(range.start.line, 0);
        let end = self.buffer.line_end_position(range.end.line, true);
        TextRange::new(start, end)
    }

    /// Yank the current line, and delete its text but not the line.
    fn clear_line(&mut self) {
        if self.config.interaction.read_only() {
            return;
        }
        let line = self.buffer.cursor().line;
        let start = TextPosition::new(line, 0);
        self.set_yank(
            TextRange::new(start, self.buffer.line_end_position(line, true)),
            true,
        );
        let end = self.buffer.line_end_position(line, false);
        self.replace_range(TextRange::new(start, end), "");
        self.update_preferred_column();
    }

    /// Delete from the cursor to the line end and update yank register.
    pub(super) fn delete_to_line_end(&mut self) {
        if self.config.interaction.read_only() {
            return;
        }
        let cursor = self.buffer.cursor();
        let end = self.buffer.line_end_position(cursor.line, false);
        let range = TextRange::new(cursor, end);
        if range.is_empty() {
            return;
        }
        self.set_yank(range, false);
        self.replace_range(range, "");
        self.update_preferred_column();
    }

    /// Update the yank register with a range.
    pub(super) fn set_yank(&mut self, range: TextRange, linewise: bool) {
        self.yank = self.buffer.range_text(range);
        self.yank_linewise = linewise;
    }

    /// Put the yank register contents before or after the cursor.
    ///
    /// The cursor lands on the new text as in Vim, so a repeated put adds a
    /// copy next to it: on the first non-blank of whole lines, at the start of
    /// other text with a line break, and else on the last character.
    pub(super) fn put_yank(&mut self, before: bool) {
        if self.config.interaction.read_only() || self.yank.is_empty() {
            return;
        }
        let mut content = self.normalize_insert_text(&self.yank);
        let multiline = self.config.multiline;
        let linewise = self.yank_linewise;
        {
            let mut transaction = self.buffer.transaction();
            if linewise {
                let cursor = transaction.cursor();
                if multiline {
                    if !before && cursor.line + 1 == transaction.line_count() {
                        if transaction.line_char_len(cursor.line) > 0 {
                            content.insert(0, '\n');
                        }
                    } else if !content.ends_with('\n') {
                        content.push('\n');
                    }
                }
                let target = if before {
                    TextPosition::new(cursor.line, 0)
                } else {
                    transaction.line_end_position(cursor.line, true)
                };
                transaction.set_cursor(target);
            } else if !before {
                let _ = transaction.move_right(false);
            }
            let start = transaction.cursor();
            transaction.insert_text(&content);
            if linewise && multiline {
                // Lines put after the last line start below its end.
                let line = start.line + usize::from(start.column > 0);
                let column = motion::first_non_blank(&transaction, line);
                transaction.set_cursor(TextPosition::new(line, column));
            } else if content.contains('\n') {
                transaction.set_cursor(start);
            } else {
                let _ = transaction.move_left(false);
            }
        }
        self.update_preferred_column();
    }

    /// Apply a repeatable edit using normal-mode key semantics.
    ///
    /// Returns whether the edit had something to act on, and so becomes the
    /// last edit. A deletion to the end of the line and an edit of a selection
    /// always do.
    fn apply_edit(&mut self, edit: &RepeatableEdit, ctx: &dyn Context) -> bool {
        match edit {
            RepeatableEdit::Insert { entry, keys } => {
                match *entry {
                    Entry::VisualChange(extent) => {
                        self.select_extent(extent);
                        self.visual_change(extent.mode());
                    }
                    Entry::OperatorChange(target) => {
                        if !self.run_operator(Operator::Change, target, false, ctx) {
                            return false;
                        }
                    }
                    entry => self.enter_insert(entry),
                }
                // An entry that typed nothing stays in insert mode, as its
                // key did.
                if !keys.is_empty() {
                    for key in keys {
                        self.insert_key(key.clone());
                    }
                    self.transition(Target::Normal);
                }
                true
            }
            RepeatableEdit::Put { before } => {
                self.put_yank(*before);
                !self.yank.is_empty()
            }
            RepeatableEdit::Operator { op, target } => self.run_operator(*op, *target, false, ctx),
            RepeatableEdit::DeleteChar => self.delete_char_forward(),
            RepeatableEdit::DeleteCharBackward => self.delete_char_backward(),
            RepeatableEdit::DeleteToEnd => {
                self.delete_to_line_end();
                true
            }
            RepeatableEdit::ReplaceChar(ch) => self.replace_char(*ch),
            RepeatableEdit::JoinLines => self.join_lines(),
            RepeatableEdit::ToggleCase => self.toggle_case_char(),
            RepeatableEdit::VisualDelete(extent) => {
                self.select_extent(*extent);
                self.visual_delete(extent.mode());
                true
            }
            RepeatableEdit::VisualIndent(extent, right) => {
                self.select_extent(*extent);
                self.visual_indent(extent.mode(), *right);
                true
            }
            RepeatableEdit::VisualToggleCase(extent) => {
                self.select_extent(*extent);
                self.visual_toggle_case(extent.mode());
                true
            }
            RepeatableEdit::VisualReplaceChar(extent, ch) => {
                self.select_extent(*extent);
                self.visual_replace_char(extent.mode(), *ch);
                true
            }
        }
    }

    /// Apply an edit and record it as the last repeatable edit.
    ///
    /// Returns what [`Self::apply_edit`] returns.
    fn record_and_apply(&mut self, edit: RepeatableEdit, ctx: &dyn Context) -> bool {
        let applied = self.apply_edit(&edit, ctx);
        if applied {
            self.vi.last_edit = Some(edit);
        }
        applied
    }

    /// Repeat the last recorded vi edit.
    pub(super) fn repeat_last_edit(&mut self, ctx: &dyn Context) {
        if self.config.interaction.read_only() {
            return;
        }
        let Some(edit) = self.vi.last_edit.clone() else {
            return;
        };
        self.apply_edit(&edit, ctx);
        // The replay records itself as it runs, with the extent clamped to
        // this place; the next `.` repeats the original edit.
        self.vi.last_edit = Some(edit);
    }
}
