//! An owner's record of the one modal it opens.
//!
//! The runtime holds the state of a modal, and [`ModalSession`] reads it
//! there. The record only names the scope and says what the modal is for.
//!
//! | State | The runtime says | A request to open gives |
//! |---|---|---|
//! | Closed | the scope is gone, or there was none | [`Opened::Now`] |
//! | Open | `ViewContext::modal_is_open` | [`Opened::Already`] |
//! | Closing | neither open nor `ViewContext::modal_retired` | [`Opened::Closing`] |
//!
//! A close is queued, so a modal is closing from the call that closes it until
//! the dispatch ends. A dispatch that fails discards the close, and the session
//! then reads open again. A modal that ends by another route, such as the close
//! of a modal below it or the removal of its owner, reads closed. The owner has
//! nothing to reconcile.

use crate::{
    Context, ViewContext,
    error::{Error, Result},
    input::{ModalOptions, ModalToken},
};

/// An owner's record of the one modal it opens, with what the modal is for.
///
/// The runtime holds the state: this record only names the scope. So a close
/// that a failure discards reads open again, and a modal that ended by another
/// route reads closed, with nothing to reconcile.
#[derive(Clone, Debug)]
pub struct ModalSession<K = ()> {
    /// The last modal that the owner opened, and what it is for.
    modal: Option<(ModalToken, K)>,
}

/// What a request to open a modal did.
#[must_use]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opened {
    /// The modal opened, and the session records it.
    Now,
    /// The session's modal was open already. Nothing changed.
    Already,
    /// A queued close must commit first. Nothing changed. Try again in a later
    /// dispatch.
    Closing,
}

impl<K> Default for ModalSession<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K> ModalSession<K> {
    /// A session with no modal.
    pub const fn new() -> Self {
        Self { modal: None }
    }

    /// The record of a modal that just opened, for a widget whose own `open`
    /// function opened it.
    pub const fn opened(token: ModalToken, kind: K) -> Self {
        Self {
            modal: Some((token, kind)),
        }
    }

    /// Open a modal and record it.
    pub fn open(
        &mut self,
        ctx: &mut dyn Context,
        options: ModalOptions,
        kind: K,
    ) -> Result<Opened> {
        self.open_with(ctx, kind, |ctx| ctx.open_modal(options))
    }

    /// Open a modal through `open`, such as `Confirm::open`, and record the
    /// token that it returns.
    ///
    /// While the session's modal is open or closing, `open` does not run. An
    /// `open` that fails with [`Error::ModalClosing`], because another modal
    /// that closes still holds the input, gives [`Opened::Closing`]. Any other
    /// failure passes through.
    pub fn open_with(
        &mut self,
        ctx: &mut dyn Context,
        kind: K,
        open: impl FnOnce(&mut dyn Context) -> Result<ModalToken>,
    ) -> Result<Opened> {
        if self.is_open(ctx) {
            return Ok(Opened::Already);
        }
        if !self.can_open(ctx) {
            return Ok(Opened::Closing);
        }
        match open(ctx) {
            Ok(token) => {
                *self = Self::opened(token, kind);
                Ok(Opened::Now)
            }
            Err(Error::ModalClosing) => Ok(Opened::Closing),
            Err(error) => Err(error),
        }
    }

    /// Whether the modal is open. A closing modal is not open.
    pub fn is_open(&self, ctx: &dyn ViewContext) -> bool {
        self.modal
            .as_ref()
            .is_some_and(|(token, _)| ctx.modal_is_open(*token))
    }

    /// Whether a new modal may open: none of this session is open or closing.
    pub fn can_open(&self, ctx: &dyn ViewContext) -> bool {
        self.token(ctx).is_none()
    }

    /// What the open modal is for. `None` while closing or closed.
    pub fn kind(&self, ctx: &dyn ViewContext) -> Option<&K> {
        self.modal
            .as_ref()
            .filter(|(token, _)| ctx.modal_is_open(*token))
            .map(|(_, kind)| kind)
    }

    /// What the open modal is for, to change in place. `None` while closing or
    /// closed.
    pub fn kind_mut(&mut self, ctx: &dyn ViewContext) -> Option<&mut K> {
        self.modal
            .as_mut()
            .filter(|(token, _)| ctx.modal_is_open(*token))
            .map(|(_, kind)| kind)
    }

    /// The scope, while the modal is open or closing.
    pub fn token(&self, ctx: &dyn ViewContext) -> Option<ModalToken> {
        self.modal
            .as_ref()
            .map(|(token, _)| *token)
            .filter(|token| !ctx.modal_retired(*token))
    }

    /// Queue the close of the open modal, and return what it was for.
    ///
    /// Gives `None` when the modal is not open, so a second answer in one
    /// dispatch finds nothing. The record stays until the next open, so a close
    /// that a failure discards loses nothing.
    pub fn close(&self, ctx: &mut dyn Context) -> Result<Option<&K>> {
        let Some((token, kind)) = self.modal.as_ref() else {
            return Ok(None);
        };
        if !ctx.modal_is_open(*token) {
            return Ok(None);
        }
        ctx.close_modal(*token)?;
        Ok(Some(kind))
    }
}
