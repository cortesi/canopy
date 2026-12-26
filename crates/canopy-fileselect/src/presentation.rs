//! Host-supplied mode presentation and column topology.
//!
//! [`Presentation`] lets a host declare a mode's display policy and default
//! overrides along the same three axes as [`crate::FileSelectOptions`]:
//! `listing`, `columns`, and `view`. Any `Some` override takes precedence over
//! the corresponding browser option while the presentation holds, while `None`
//! lets the user's option stand.
//!
//! [`FileSelect::visible_columns`] is the single source of truth for which
//! columns show in the browser row from left to right.

use std::mem;

use canopy::{Context, error::Result};
use canopy_options::Order as ViewOrder;

use crate::{
    FileSelect,
    entry::{Order, SortDirection},
    view::PaneLayout,
    views::View,
};

/// A column in the browser row, in order from left to right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnSlot {
    /// The host's side pane, placed left of the flat listing.
    Side,
    /// The parent directory listing, in directory columns.
    Parent,
    /// The current listing, or the open find pane in its place.
    Listing,
    /// The main view pane.
    View,
    /// The persistent tabs column in split mode.
    Tabs,
}

/// How two columns are composed when flat style holds a host side pane.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TwoColumn {
    /// Show the current listing beside the view, hiding the side pane.
    #[default]
    ListingAndView,
    /// Show the host's side pane beside the view, hiding the listing.
    SideAndView,
}

/// Listing defaults that a host supplies for the active mode.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListingPresentation {
    /// Default sort order for the mode, or `None` to inherit `files.order`.
    pub order: Option<Order>,
    /// Default sort direction for the mode, or `None` to inherit
    /// `files.direction`.
    pub direction: Option<SortDirection>,
    /// Default gitignore filtering for the mode, or `None` to inherit
    /// `files.gitignore`.
    pub gitignore: Option<bool>,
}

/// Column topology and layout defaults that a host supplies for the active
/// mode.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ColumnPresentation {
    /// Which two columns show when two panes are active beside a side pane.
    pub two_column: TwoColumn,
    /// Layout override for the mode, or `None` to inherit `columns.layout`.
    pub layout: Option<PaneLayout>,
}

/// View defaults that a host supplies for the active mode.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewPresentation {
    /// Default view order for the mode, or `None` to inherit `view.order`.
    pub order: Option<ViewOrder<View>>,
}

/// Hierarchical display policy and default overrides that a host applies to
/// [`FileSelect`] for the active mode.
///
/// Mirrors [`crate::FileSelectOptions`] (`listing`, `columns`, `view`) so a
/// host overrides only the axes a mode cares about and leaves the rest at
/// `Default`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Presentation {
    /// Listing defaults.
    pub listing: ListingPresentation,
    /// Column topology and layout defaults.
    pub columns: ColumnPresentation,
    /// Right-hand view defaults.
    pub view: ViewPresentation,
}

impl FileSelect {
    /// Return the host presentation currently applied to the browser.
    #[must_use]
    pub fn presentation(&self) -> &Presentation {
        &self.presentation
    }

    /// Compute and apply the effective listing order, direction, gitignore
    /// filter, and implied metadata columns from the active presentation,
    /// flat style, and applied user options. Return whether any axis changed.
    pub(crate) fn sync_effective_listing(&mut self) -> bool {
        let options = self.options.applied().files.clone();
        let flat = self.flat();
        let order = self.presentation.listing.order.unwrap_or(if flat {
            Order::Alphabetic
        } else {
            options.order
        });
        let direction = self.presentation.listing.direction.unwrap_or(if flat {
            SortDirection::Ascending
        } else {
            options.direction
        });
        let gitignore = self.presentation.listing.gitignore.unwrap_or(if flat {
            true
        } else {
            options.gitignore
        });
        let listing_changed = self.view.order != order
            || self.view.direction != direction
            || self.view.gitignore != gitignore;
        self.view.order = order;
        self.view.direction = direction;
        self.view.gitignore = gitignore;
        let columns = self.shown_columns(&options);
        let columns_changed = self.view.columns != columns;
        self.view.columns = columns;
        listing_changed || columns_changed
    }

    /// Apply `presentation` to the browser, updating only the axes that
    /// changed.
    ///
    /// A `Some` override replaces the corresponding base option while this
    /// presentation holds; `None` lets the user's base option stand.
    pub fn set_presentation(
        &mut self,
        context: &mut dyn Context,
        presentation: Presentation,
    ) -> Result<()> {
        if self.presentation == presentation {
            return Ok(());
        }
        let was_hidden = self.listing_hidden();
        let previous = mem::replace(&mut self.presentation, presentation);

        if previous.listing != self.presentation.listing && self.sync_effective_listing() {
            self.reload_active(context)?;
        }

        if previous.columns != self.presentation.columns {
            let layout = self.effective_layout();
            if self.pane_layout == layout {
                self.sync_layout(context)?;
                if !was_hidden
                    && self.listing_hidden()
                    && !context.is_on_focus_path(self.nodes()?.root)
                {
                    context.request_poll()?;
                }
            } else {
                self.show_layout(context, layout)?;
            }
        }

        if previous.view != self.presentation.view {
            self.sync_views(context)?;
        }
        Ok(())
    }

    /// Return the columns currently visible in the browser row, left to right.
    #[must_use]
    pub fn visible_columns(&self) -> Vec<ColumnSlot> {
        let mut columns = Vec::with_capacity(5);
        let has_side = self.flat.is_some() && self.side_pane.is_some();
        let side_only = self.side_and_view();
        if has_side && (self.pane_layout == PaneLayout::Three || side_only) {
            columns.push(ColumnSlot::Side);
        }
        if self.flat.is_none() && self.pane_layout == PaneLayout::Three {
            columns.push(ColumnSlot::Parent);
        }
        if self.find.is_some() || (self.pane_layout != PaneLayout::One && !side_only) {
            columns.push(ColumnSlot::Listing);
        }
        columns.push(ColumnSlot::View);
        if self.split_shown_now() {
            columns.push(ColumnSlot::Tabs);
        }
        columns
    }

    /// Return the layout in force from the presentation and the options,
    /// collapsing three columns without a side pane in flat style to two.
    pub(crate) fn effective_layout(&self) -> PaneLayout {
        let layout = self
            .presentation
            .columns
            .layout
            .unwrap_or(self.options.applied().columns.layout);
        match layout {
            PaneLayout::Three if self.flat() && self.side_pane.is_none() => PaneLayout::Two,
            layout => layout,
        }
    }

    /// Return the effective view order: the mode's override when set, else the
    /// user's `view.order` option.
    pub(crate) fn effective_view_order(&self) -> &ViewOrder<View> {
        self.presentation
            .view
            .order
            .as_ref()
            .unwrap_or(&self.view_order)
    }

    /// Return whether two panes show the host's side pane beside the view
    /// with the listing hidden.
    pub(crate) fn side_and_view(&self) -> bool {
        self.pane_layout == PaneLayout::Two
            && self.flat.is_some()
            && self.side_pane.is_some()
            && self.presentation.columns.two_column == TwoColumn::SideAndView
    }
}
