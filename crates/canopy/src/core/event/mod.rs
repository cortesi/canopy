pub mod key;
/// Mouse event types.
pub mod mouse;

use crate::geom::Size;

/// This enum represents all the event types that drive the application.
#[derive(Debug, Clone)]
pub enum Event {
    /// A keystroke
    Key(key::Key),
    /// A mouse action
    Mouse(mouse::MouseEvent),
    /// Terminal resize
    Resize(Size),
    /// Terminal has gained focus
    FocusGained,
    /// Terminal has lost focus
    FocusLost,
    /// Text that the user pasted, with each line break as `\n`. A host that
    /// builds the event itself uses [`Event::paste`].
    Paste(String),
}

impl Event {
    /// Build the paste of `text`. Many terminals send a line break of a paste
    /// as a carriage return, so each `\r\n` and each `\r` becomes `\n`.
    pub fn paste(text: &str) -> Self {
        Self::Paste(text.replace("\r\n", "\n").replace('\r', "\n"))
    }
}
