//! A menu of keyed rows, chosen with the keyboard or the mouse.
//!
//! Each row names one action: its key, a label, and a value at the right,
//! such as a setting's current state. In a selectable menu, the arrows, `j`
//! and `k`, the page keys, Home and `g`, and End and `G` move the selection,
//! Enter or Space activates the selected row, and Esc or `q` closes. The key of
//! a row activates that row, also when it is one of these keys. A click selects
//! a row, and a click on the selected row activates it.
//! A menu without selection only lists its rows, as the help of a menu of keys
//! does while that menu waits for its key.
//!
//! [`Menu`](crate::Menu) is the modal: it centres a titled frame over
//! whatever it covers. A host opens it with [`Menu::open`](crate::Menu::open),
//! and it closes itself. A panel that keeps rows of its own, such as an
//! options panel with levels and inline edits, draws them with
//! [`render_row`] and the same styles, so every menu reads the same.
//!
//! The rows draw under the `menu` style layer: `row`, `row/key`,
//! `row/value`, `row/muted`, `row/mark`, `selection`, and `edit`.
//! [`style_rules`] derives them from the palette.

/// The menu widgets, and the drawing of their rows.
pub(crate) mod widget;

pub use widget::{RowLayout, render_row, style_rules};
