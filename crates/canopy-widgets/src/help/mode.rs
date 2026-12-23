//! Help for a menu.
//!
//! While a menu waits for its key, a small dialog centred over the view lists
//! the keys that the menu binds, the way every other modal panel sits,
//! and `Root` dims the application behind it as it does behind a modal. The
//! panel takes no focus and no keys, so the mode still receives the next key.

use std::mem;

use canopy::{
    Context, NodeId, ViewContext, Widget,
    error::{Error, Result},
    geom::Point,
    layout::{Layout, ScrollOp},
    render::Render,
};

use super::binding_list::{grouped_keys, key_rows_of};
use crate::{Dialog, MenuRow, menu::widget::MenuList};

/// Widest frame: the rows and the frame's two borders.
const MAX_FRAME_WIDTH: u32 = 66;

/// Overlay that shows a menu's bindings in a dialog centred over the view while
/// the menu waits for its key.
///
/// The dialog inside the overlay pushes the `dialog` layer, so the panel
/// reads as every modal panel does, and its rows are a menu's, without a
/// selection.
#[derive(Default)]
pub struct ModeHelp {
    /// The menu that the panel shows, or none while it is hidden.
    menu: Option<String>,
}

impl ModeHelp {
    /// Build the mode help subtree and return its root.
    pub(crate) fn install(context: &mut dyn Context) -> Result<NodeId> {
        let overlay = context.create_detached(Self::default())?;
        // The next key goes to the menu, so the panel lists the keys without a
        // selection.
        Dialog::new().with_max_width(MAX_FRAME_WIDTH).add(
            context,
            overlay,
            MenuList::new().with_selection(false),
        )?;
        Ok(overlay.into())
    }

    /// Show the bindings of the menu that waits for a key, or hide the panel
    /// when none waits, and return whether it shows.
    ///
    /// Contextual help replaces the panel while it is open.
    pub(crate) fn sync(context: &mut dyn Context, overlay: NodeId) -> Result<Shown> {
        let menu = context.menu();
        let before = context.with_widget_mut(overlay, |help: &mut Self, _| {
            Ok(mem::replace(&mut help.menu, menu.clone()))
        })?;
        let Some(mode) = menu else {
            context.set_hidden(overlay, true)?;
            return Ok(Shown::Hidden);
        };
        // A menu lists only what its keys can do now. Help search reads the
        // menu through the same query, so the two always agree.
        let bindings = context.menu_bindings(context.focused_node(), &mode)?;
        let mut rows: Vec<MenuRow> = grouped_keys(&key_rows_of(&bindings))
            .into_iter()
            .map(|(keys, description)| MenuRow::keyed(keys, description))
            .collect();
        if rows.is_empty() {
            rows.push(MenuRow::new(None, "No key bindings in this context"));
        }

        let dialog = context
            .unique_descendant::<Dialog>(overlay)?
            .ok_or_else(|| Error::Internal("the mode help has no dialog".into()))?;
        let list = context
            .unique_descendant::<MenuList>(overlay)?
            .ok_or_else(|| Error::Internal("the mode help has no list of keys".into()))?;
        Dialog::set_title(context, dialog, mode.clone())?;
        let same = before.as_ref() == Some(&mode);
        context.update(list, |list: &mut MenuList| list.set_rows(mode, rows))?;
        let opened = context.set_hidden(overlay, false)?.changed();
        // More keys than rows scroll under the wheel, and each menu opens at
        // the top of its keys, also from another menu.
        if opened || !same {
            context.scroll_node(list, ScrollOp::To(Point::ZERO))?;
        }
        Ok(if opened { Shown::Opened } else { Shown::Kept })
    }
}

/// Whether the mode help panel shows after a sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    /// The panel was hidden and now shows.
    Opened,
    /// The panel showed and still does.
    Kept,
    /// The panel is hidden.
    Hidden,
}

impl Widget for ModeHelp {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn render(&mut self, render: &mut Render, _context: &dyn ViewContext) -> Result<()> {
        render.push_layer("help");
        Ok(())
    }
}
