//! The pane a host places to the left of the flat listing, and which of the
//! left-hand columns show.
//!
//! Directory browsing puts the parent listing left of the current listing.
//! Flat style has no parent to show, so a host can put a pane of its own in
//! that place, such as a list that chooses what the flat listing holds. Three
//! panes show the side pane, the flat listing, and the view; two panes follow
//! the presentation's [`crate::TwoColumn`] policy (either listing beside view
//! or side pane beside view); one pane shows the view alone.

use canopy::{Context, NodeId, ViewContext, error::Result};

use crate::{FileSelect, listing::ListingColumn, presentation::ColumnSlot};

impl FileSelect {
    /// Place `pane` to the left of the flat listing, or remove the side pane
    /// with `None`.
    ///
    /// `pane` is a detached node, which the browser attaches beside its own
    /// panes. In flat style, three panes show the side pane, the listing, and
    /// the view, and two panes follow [`crate::TwoColumn`] (showing either the
    /// listing or the side pane beside the view). While a side pane is placed,
    /// choosing two or three panes keeps flat style. The previous side pane is
    /// detached and returned, for the host to reuse or remove. If it held
    /// focus, the listing takes the keys.
    pub fn set_side_pane(
        &mut self,
        context: &mut dyn Context,
        pane: Option<NodeId>,
    ) -> Result<Option<NodeId>> {
        let frame = self.nodes()?.side_frame;
        let previous = self.side_pane.take();
        if let Some(previous) = previous {
            if context.is_on_focus_path(previous) {
                self.give_listing_keys(context)?;
            }
            context.detach(previous)?;
        }
        if let Some(pane) = pane {
            context.attach(frame, pane)?;
            self.side_pane = Some(pane);
        }
        if self.flat() {
            self.pane_layout = self.effective_layout();
        }
        self.sync_layout(context)?;
        Ok(previous)
    }

    /// Give the side pane the navigation keys, when it shows, once an open
    /// modal gives them up.
    pub(crate) fn give_side_keys(&mut self, context: &mut dyn Context) -> Result<()> {
        // A move of the keys replaces any that a layout change left waiting.
        self.pending_keys = None;
        if !self.side_shown_now() {
            return Ok(());
        }
        context.focus_when_admitted(self.nodes()?.side)
    }

    /// Return whether the side pane shows in the current column layout.
    pub(crate) fn side_shown_now(&self) -> bool {
        self.visible_columns().contains(&ColumnSlot::Side)
    }

    /// Return whether the layout hides the current listing (outside find).
    pub(crate) fn listing_hidden(&self) -> bool {
        self.view_only() || self.side_and_view()
    }

    /// Return whether the side pane has the navigation keys.
    pub(crate) fn side_has_keys(&self, context: &dyn ViewContext) -> bool {
        self.nodes
            .is_some_and(|nodes| context.is_on_focus_path(nodes.side))
    }

    /// Return whether the layout places the parent listing. Split mode adds
    /// the tabs region right of the view, and leaves the parent in place.
    pub(crate) fn parent_placed(&self) -> bool {
        self.visible_columns().contains(&ColumnSlot::Parent)
    }

    /// Show the left-hand columns the layout places, and hide the rest.
    ///
    /// A side pane that stops showing while it has the keys gives them to the
    /// listing. A parent listing that shows again reveals its selection,
    /// because hiding the column cleared its offset.
    pub(crate) fn sync_side_columns(&mut self, context: &mut dyn Context) -> Result<()> {
        let nodes = self.nodes()?;
        let parent = self.parent_placed();
        context.set_hidden(nodes.parent, !parent)?;
        if parent {
            context.with_widget_mut(nodes.parent, |column: &mut ListingColumn, context| {
                column.reveal_selection(context);
                Ok(())
            })?;
        }
        let side = self.side_shown_now();
        if !side && self.side_has_keys(context) {
            self.focus_listing(context)?;
        }
        context.set_hidden(nodes.side, !side).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use canopy::{
        NodeId, ViewContext, Widget,
        error::Result,
        geom::{Line, Size},
        layout::{FrameMode, Layout, MeasureConstraints, Measurement},
        render::Render,
        testing::harness::Harness,
    };

    use crate::{
        ColumnPresentation, ColumnSlot, FileSelect, Presentation, TwoColumn,
        test_support::{browser, test_tree},
    };

    /// Text the side pane shows, which also sets its width.
    const SIDE_TEXT: &str = "side rows";

    /// A pane that draws one row and measures to its width.
    struct Rows;

    impl Widget for Rows {
        fn layout(&self) -> Layout {
            Layout::fill()
        }

        fn measure(&self, c: MeasureConstraints) -> Measurement {
            c.clamp(Size::new(9, 1))
        }

        fn render(&mut self, render: &mut Render, context: &dyn ViewContext) -> Result<()> {
            let area = context.view().view_rect_local();
            render.text("text", Line::new(area.tl.x, area.tl.y, area.w), SIDE_TEXT)
        }
    }

    /// Build a flat browser on the test tree with a side pane placed and
    /// `two_column` layout policy.
    fn flat_with_side_policy(two_column: TwoColumn) -> anyhow::Result<(Harness, NodeId)> {
        let mut harness = browser(test_tree(), 80, 12)?;
        harness.render()?;
        let pane = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            let pane: NodeId = context.create_detached(Rows)?.into();
            browser.set_presentation(
                context,
                Presentation {
                    columns: ColumnPresentation {
                        two_column,
                        ..ColumnPresentation::default()
                    },
                    ..Presentation::default()
                },
            )?;
            browser.set_side_pane(context, Some(pane))?;
            browser.set_flat(context, true)?;
            Ok(pane)
        })?;
        harness.render()?;
        Ok((harness, pane))
    }

    /// Build a flat browser on the test tree with a side pane placed in
    /// side-and-view two-column mode.
    fn flat_with_side() -> anyhow::Result<(Harness, NodeId)> {
        flat_with_side_policy(TwoColumn::SideAndView)
    }

    fn browse<T>(
        harness: &mut Harness,
        action: impl FnOnce(&mut FileSelect, &mut dyn canopy::Context) -> Result<T>,
    ) -> anyhow::Result<T> {
        let value = harness.with_root_widget_context(action)?;
        harness.render()?;
        Ok(value)
    }

    fn shows_side(harness: &Harness) -> bool {
        harness
            .tbuf()
            .lines()
            .iter()
            .any(|line| line.contains(SIDE_TEXT))
    }

    #[test]
    fn the_side_pane_shows_with_two_or_three_panes_in_flat_style() -> anyhow::Result<()> {
        let (mut harness, _) = flat_with_side()?;
        harness.canopy.set_frame_mode(FrameMode::Glyphs);
        harness.render()?;
        let listing_hidden = |harness: &mut Harness| -> anyhow::Result<bool> {
            let current = harness.with_root_widget(|browser: &mut FileSelect| {
                browser.nodes().expect("mounted").current
            });
            Ok(harness
                .canopy
                .with_root_view(|view| view.view_of(current).is_none_or(|view| view.outer.w == 0)))
        };
        assert!(shows_side(&harness), "flat style starts with three panes");
        assert!(!listing_hidden(&mut harness)?);
        assert_eq!(browse(&mut harness, |browser, _| Ok(browser.panes()))?, 3);
        assert!(browse(&mut harness, |browser, _| Ok(browser.side_shown()))?);
        let row = harness.tbuf().lines()[2].clone();
        assert!(
            row.starts_with(&format!("\u{2502}{SIDE_TEXT}"))
                && row.chars().nth(10) == Some('\u{2502}'),
            "the pane fits its rows, then a divider: {row:?}"
        );

        // Two panes keep the side pane beside the view and hide the listing.
        browse(&mut harness, |browser, context| {
            browser.set_panes(context, 2)
        })?;
        assert!(
            shows_side(&harness),
            "two panes keep the side pane beside the view"
        );
        assert!(
            listing_hidden(&mut harness)?,
            "two panes with a side pane hide the listing"
        );
        assert!(
            browse(&mut harness, |browser, _| Ok(browser.side_shown()))?,
            "side_shown stays true in two panes"
        );
        assert!(
            browse(&mut harness, |browser, context| Ok(
                browser.side_focused(context)
            ))?,
            "hiding the listing gives the side pane the keys"
        );
        assert!(
            browse(&mut harness, |browser, _| Ok(browser.flat()))?,
            "flat style stays"
        );
        assert_eq!(browse(&mut harness, |browser, _| Ok(browser.panes()))?, 2);

        browse(&mut harness, |browser, context| {
            browser.set_panes(context, 3)
        })?;
        assert!(shows_side(&harness), "three panes show it again");
        assert!(
            !listing_hidden(&mut harness)?,
            "three panes show the listing again"
        );
        assert!(browse(&mut harness, |browser, _| Ok(browser.flat()))?);

        browse(&mut harness, |browser, context| {
            browser.set_panes(context, 1)
        })?;
        assert!(!shows_side(&harness), "the view alone hides it");
        assert!(listing_hidden(&mut harness)?);
        assert!(browse(&mut harness, |browser, _| Ok(browser.flat()))?);
        browse(&mut harness, FileSelect::exit_view)?;
        assert!(!shows_side(&harness), "the listing's keys keep one pane");
        browse(&mut harness, |browser, context| {
            browser.set_panes(context, 3)
        })?;
        assert!(shows_side(&harness), "three panes restore it");
        Ok(())
    }

    #[test]
    fn the_side_pane_takes_and_gives_back_the_keys() -> anyhow::Result<()> {
        let (mut harness, pane) = flat_with_side()?;
        browse(&mut harness, FileSelect::focus_side)?;
        assert!(browse(&mut harness, |browser, context| Ok(
            browser.side_focused(context)
        ))?);

        browse(&mut harness, FileSelect::exit_view)?;
        assert!(
            !browse(&mut harness, |browser, context| Ok(
                browser.side_focused(context)
            ))?,
            "the listing takes the keys back"
        );

        // Two panes hide the listing; leaving the view returns to the side
        // pane.
        browse(&mut harness, |browser, context| {
            browser.set_panes(context, 2)
        })?;
        assert!(browse(&mut harness, |browser, context| Ok(
            browser.side_focused(context)
        ))?);
        browse(&mut harness, FileSelect::focus_view)?;
        assert!(browse(&mut harness, |browser, context| Ok(
            browser.view_focused(context)
        ))?);
        browse(&mut harness, FileSelect::back_from_view)?;
        assert!(
            browse(&mut harness, |browser, context| Ok(
                browser.side_focused(context)
            ))?,
            "leaving the view in two panes returns to the side pane"
        );

        // One pane hides the side pane and gives the keys to the view.
        browse(&mut harness, |browser, context| {
            browser.set_panes(context, 1)
        })?;
        assert!(
            !browse(&mut harness, |browser, context| Ok(
                browser.side_focused(context)
            ))?,
            "a hidden side pane gives up the keys"
        );
        browse(&mut harness, FileSelect::focus_side)?;
        assert!(
            !browse(&mut harness, |browser, context| Ok(
                browser.side_focused(context)
            ))?,
            "a hidden side pane cannot take the keys"
        );

        browse(&mut harness, |browser, context| {
            browser.set_panes(context, 3)
        })?;
        browse(&mut harness, FileSelect::focus_side)?;
        let removed = browse(&mut harness, |browser, context| {
            browser.set_side_pane(context, None)
        })?;
        assert_eq!(removed, Some(pane), "the host gets its pane back");
        assert!(!browse(&mut harness, |browser, context| Ok(
            browser.side_focused(context)
        ))?);
        assert!(!shows_side(&harness));
        assert_eq!(
            browse(&mut harness, |browser, _| Ok(browser.panes()))?,
            2,
            "flat style without a side pane shows two panes"
        );
        browse(&mut harness, |browser, context| {
            browser.set_panes(context, 3)
        })?;
        assert!(
            !browse(&mut harness, |browser, _| Ok(browser.flat()))?,
            "without a side pane, three panes return to directory browsing"
        );
        Ok(())
    }

    #[test]
    fn the_side_pane_takes_the_keys_once_an_open_modal_closes() -> anyhow::Result<()> {
        let (mut harness, _) = flat_with_side()?;
        let side_focused = |harness: &mut Harness| {
            browse(
                harness,
                |browser, context| Ok(browser.side_focused(context)),
            )
        };
        browse(&mut harness, FileSelect::view_switcher)?;
        browse(&mut harness, FileSelect::focus_side)?;
        assert!(!side_focused(&mut harness)?, "the modal keeps the keys");
        browse(&mut harness, |browser, context| {
            browser.switcher_session.close(context).map(drop)
        })?;
        assert!(side_focused(&mut harness)?, "the side pane takes the keys");
        Ok(())
    }

    #[test]
    fn directory_browsing_never_shows_the_side_pane() -> anyhow::Result<()> {
        let (mut harness, _) = flat_with_side()?;
        browse(&mut harness, |browser, context| {
            browser.set_flat(context, false)
        })?;
        assert!(!shows_side(&harness));
        assert_eq!(
            browse(&mut harness, |browser, _| Ok(browser.panes()))?,
            3,
            "the parent listing takes the third column"
        );
        browse(&mut harness, FileSelect::focus_side)?;
        assert!(!browse(&mut harness, |browser, context| Ok(
            browser.side_focused(context)
        ))?);
        Ok(())
    }

    #[test]
    fn listing_and_view_two_column_policy_hides_the_side_pane() -> anyhow::Result<()> {
        let (mut harness, _) = flat_with_side_policy(TwoColumn::ListingAndView)?;
        assert_eq!(
            browse(&mut harness, |browser, _| Ok(browser.visible_columns()))?,
            [ColumnSlot::Side, ColumnSlot::Listing, ColumnSlot::View]
        );
        browse(&mut harness, |browser, context| {
            browser.set_panes(context, 2)
        })?;
        assert!(
            !shows_side(&harness),
            "listing-and-view hides the side pane"
        );
        assert_eq!(
            browse(&mut harness, |browser, _| Ok(browser.visible_columns()))?,
            [ColumnSlot::Listing, ColumnSlot::View]
        );
        Ok(())
    }
}
