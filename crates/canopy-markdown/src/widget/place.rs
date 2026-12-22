//! What the reader keeps of its place when another text replaces its own.

use std::sync::Arc;

use canopy::{ViewContext, error::Result};

use super::{Markdown, ReaderPosition};
use crate::{
    options::{Follow, Mode},
    surface::PendingMark,
    units::shift_byte,
};

/// Where a Rendered search match lies, so the same match can become current
/// again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MatchPlace {
    /// The source byte that the match maps to. Matches in a block without exact
    /// source offsets, such as a table's cells, share the block's start.
    pub(super) source_byte: usize,
    /// How many earlier matches map to the same byte.
    pub(super) rank: usize,
}

/// The place of a reader in its text: the view, the unit that the block cursor
/// marks, and the current match. Each is with the text that its byte addresses:
/// the accepted text for a place that still waits for its text to show, or else
/// the text that shows.
pub(super) struct Place {
    /// Whether the reader follows its tail.
    follow: Follow,
    /// Where the view is, or has yet to go. A reader that follows its tail, or
    /// that has shown no text, has no position to keep.
    position: Option<(ReaderPosition, Arc<str>)>,
    /// The marked unit, in the block cursor, or the mark that waits.
    mark: Option<(PendingMark, Arc<str>)>,
    /// The current Rendered match, or the one that the next matches make
    /// current.
    found: Option<(MatchPlace, Arc<str>)>,
}

impl Place {
    /// Return the place of `reader`.
    pub(super) fn of(reader: &Markdown, ctx: &dyn ViewContext) -> Result<Self> {
        let accepted = || reader.accepted_source();
        let follow = reader.follow_state();
        let position = if follow == Follow::Following {
            None
        } else if let Some(arrival) = reader.arrival(ctx) {
            Some((arrival, accepted()))
        } else if let Some(shown) = &reader.doc.displayed {
            Some((reader.position(ctx)?, shown.text()))
        } else {
            None
        };
        let laid_out = || {
            let state = reader.shared.borrow();
            Some(state.presentation.as_ref()?.document.source.text())
        };
        let waiting = reader.shared.borrow().pending().mark().copied();
        let mark = match waiting {
            Some(mark) => Some((mark, accepted())),
            None => reader.selected_block().and_then(|unit| {
                let mark = PendingMark {
                    epoch: reader.epoch(),
                    byte: unit.range.start,
                    row: None,
                    mode: Mode::Interact,
                };
                Some((mark, laid_out()?))
            }),
        };
        let found = match reader.matches.kept() {
            Some(place) => Some((place, accepted())),
            None => reader.search_place().zip(laid_out()),
        };
        Ok(Self {
            follow,
            position,
            mark,
            found,
        })
    }

    /// Whether the reader goes on following its tail.
    pub(super) fn follow(&self) -> Follow {
        self.follow
    }

    /// Give the place to `reader`, which holds a new text and nothing of the
    /// text before. Each byte moves to where its text is in the new one, and
    /// waits for it to show.
    pub(super) fn keep(self, reader: &mut Markdown) {
        let (epoch, text) = (reader.epoch(), reader.accepted_source());
        if let Some((mark, old)) = self.mark {
            reader.shared.borrow_mut().ask_mark(PendingMark {
                epoch,
                byte: shift_byte(&old, &text, mark.byte),
                ..mark
            });
        }
        if let Some((position, old)) = self.position {
            reader.await_position(ReaderPosition {
                epoch,
                source_byte: shift_byte(&old, &text, position.source_byte),
                reading: None,
                ..position
            });
        }
        if let Some((place, old)) = self.found {
            reader.keep_match(Some(MatchPlace {
                source_byte: shift_byte(&old, &text, place.source_byte),
                ..place
            }));
        }
    }
}
