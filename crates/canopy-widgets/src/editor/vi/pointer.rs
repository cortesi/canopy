//! The pointer in normal and visual modes, as in Vim: a click moves the
//! cursor, and a drag, a double click, or a triple click selects.

use canopy::geom::Point;

use super::{Target, ViMode, VisualMode, motion};
use crate::{
    editor::widget::Editor,
    text_buffer::{Selection, TextPosition},
};

/// The press that a drag in normal or visual mode goes on from.
#[derive(Clone, Copy, Debug)]
pub(in crate::editor) struct Press {
    /// The character under the pointer.
    at: TextPosition,
    /// The cell under the pointer, in content coordinates.
    cell: Point,
    /// Whether the drag selects whole words, as after a double click.
    words: bool,
}

impl Editor {
    /// Return whether the pointer moves and selects as in Vim. In insert mode
    /// it selects plain ranges and leaves the mode, as in a text editor.
    pub(in crate::editor) fn pointer_is_vi(&self) -> bool {
        matches!(self.vi_mode(), Some(ViMode::Normal | ViMode::Visual(_)))
    }

    /// Take click `count` of a sequence on `cell`, which shows `position`.
    ///
    /// One click ends visual mode and moves the cursor, which rests on a
    /// character, also from past the end of a line. Two select a word, and
    /// three a line.
    pub(in crate::editor) fn press_vi(
        &mut self,
        position: TextPosition,
        cell: Point,
        count: u8,
    ) -> Press {
        let at = motion::clamp_to_char(&self.buffer, position);
        let at = motion::grapheme_start(&self.buffer, at);
        match count {
            2 => {
                let (first, last) = motion::pointer_word(&self.buffer, at);
                self.select_vi(VisualMode::Character, first, last);
            }
            3.. => self.select_vi(VisualMode::Line, at, at),
            _ => {
                if self.visual_mode().is_some() {
                    self.transition(Target::Normal);
                }
                self.buffer.set_cursor(at);
            }
        }
        Press {
            at,
            cell,
            words: count == 2,
        }
    }

    /// Extend the selection of `press` to `cell`, which shows `position`.
    ///
    /// A drag inside the cell of its press selects nothing, until it has left
    /// that cell once.
    pub(in crate::editor) fn drag_vi(&mut self, press: Press, position: TextPosition, cell: Point) {
        let mode = match self.visual_mode() {
            None if cell == press.cell => return,
            mode => mode.unwrap_or(VisualMode::Character),
        };
        let head = motion::grapheme_start(&self.buffer, position);
        let (anchor, head) = if press.words {
            let (first, last) = motion::pointer_word(&self.buffer, press.at);
            let (start, end) = motion::pointer_word(&self.buffer, head);
            if head < press.at {
                (last, start)
            } else {
                (first, end)
            }
        } else {
            (press.at, head)
        };
        self.select_vi(mode, anchor, head);
    }

    /// Select from `anchor` to `head`, both inclusive, in visual mode of kind
    /// `mode`.
    fn select_vi(&mut self, mode: VisualMode, anchor: TextPosition, head: TextPosition) {
        if self.visual_mode() != Some(mode) {
            self.transition(Target::Visual(mode));
        }
        self.buffer.set_selection(Selection::new(anchor, head));
    }
}
