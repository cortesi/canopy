//! The link between the listing and a view that spans it.
//!
//! Most views show the selected entry. A spanning view shows every entry of
//! the listing in one pane, one after the other, as a review of a change set
//! shows every diff. The selection then marks where the pane is, and each
//! follows the other:
//!
//! - A scroll of the pane selects the entry it reaches. The pane reaches an
//!   entry when the entry's first row, such as its title, has scrolled out
//!   above the view. From then on, only the selection names what the top of the
//!   view shows. Until a first row has scrolled out, the pane is at its first
//!   entry.
//! - A selection in the listing scrolls the pane to the entry's first row.
//!
//! The host says only where the entries start, with [`Anchors`]. The browser
//! owns the link, so every spanning view links the same way, whatever its
//! pane is. A view of another kind that reaches across columns, such as an
//! outline of the view's headings, adds its own module beside this one.
//!
//! A listing can start with a row of text that the host supplies, such as
//! the message of a commit above its files. The pane spans that row as it
//! spans a file: the row is an entry with the empty path, and the view
//! stays while the listing selects it.
//!
//! # State
//!
//! The link holds the place of the pane: an entry, and the rows of it that
//! lie above the view. A place survives a change of the pane's content,
//! which an offset does not. When rows above the view change, as when a
//! diff arrives, the browser scrolls the pane back to its place.
//!
//! [`Link::follow`] compares the pane with the place, and decides the step:
//!
//! | The pane | Step |
//! | --- | --- |
//! | at the place | nothing |
//! | elsewhere, at the offset the link saw last | its rows moved, or it has yet to go to a selection: scroll to the place |
//! | elsewhere, short of the place, at the end of its canvas | nothing: the place lies past the last screen |
//! | past the place, where the end of its canvas stopped the link's own scroll | the entry's rows moved up meanwhile: scroll to the place |
//! | elsewhere, at another offset | the user scrolled: take the place, and select the entry it reaches |
//! | without the place's entry, at the offset the link saw last | nothing: the pane may show the entry later |
//!
//! A scroll that the link asked for settles with the layout, after the
//! link's look. The link remembers the row it sent the pane to, and a pane
//! that it finds there counts as seen there, so its own scroll is never
//! taken for the user's. The same holds for a pane that the layout moved up,
//! since its canvas now ends above the offset that the link saw last.
//!
//! A canvas that ends above the row stops the pane short of it, and the
//! entries can move before the link looks, as when a diff far above gives up
//! its rows. The place can then lie above the offset, as after a scroll of
//! the user's, so the link remembers that it sent the pane further.
//!
//! A pane has no rows before its first layout, and anchors read then would
//! be those of another width: rows that wrap to the pane lie elsewhere. The
//! link notes the selection, and looks at the pane once it has its layout.
//!
//! [`Link::selected`] notes the selection. A selection that the link did not
//! make is the user's, and moves the place to that entry's first row.
//!
//! A pane that does not show keeps no offset, so the link starts again when
//! its view gives way to another: the view then shows again at the entry
//! that the listing selects.

use std::{
    mem,
    path::{Path, PathBuf},
};

use canopy::{Context, NodeId, ViewContext, error::Result, geom::Rect, layout::RevealAlign};

use crate::{FileSelect, view_pane::ViewPane, views::View};

/// Where one entry of the listing starts in the pane of a spanning view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Anchor {
    /// The entry's path, as the listing spells it: the empty path for the
    /// host's text row.
    pub path: PathBuf,
    /// The row of the pane's canvas that the entry starts at.
    pub row: u32,
}

/// Returns where each entry starts in the pane of a spanning view, with the
/// rows ascending. The browser calls it for the pane's layout as it stands,
/// so it follows a pane whose rows wrap to its width.
pub type Anchors = Box<dyn Fn(&dyn ViewContext) -> Vec<Anchor>>;

/// A place in a spanning pane: an entry, and the rows of it above the view.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Place {
    /// The entry at the top of the view.
    path: PathBuf,
    /// The rows of the entry that lie above the view.
    past: u32,
}

/// What the browser does to keep the listing and the pane together.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// Nothing: the two agree.
    Hold,
    /// Scroll the pane to this row of its canvas.
    Reveal(u32),
    /// Select this entry in the listing.
    Select(PathBuf),
}

/// The link's state. The module docs hold its table.
#[derive(Debug, Default)]
struct Link {
    /// Where the pane is, or where it is going.
    place: Option<Place>,
    /// The pane's scroll offset when the link saw it last.
    offset: u32,
    /// The entry the listing selects, as the link knew it last.
    selected: Option<PathBuf>,
    /// The row the link sent the pane to at its last look, if it sent it.
    sent: Option<u32>,
}

impl Link {
    /// Note that the listing selects `path`, with the pane at `offset`. A
    /// selection that the link did not make is the user's: the place moves
    /// to that entry's first row.
    fn selected(&mut self, path: &Path, offset: u32) {
        if self.selected.as_deref() == Some(path) {
            return;
        }
        self.selected = Some(path.to_path_buf());
        self.place = Some(Place {
            path: path.to_path_buf(),
            past: 0,
        });
        // The pane has yet to move, so the next look does not take its
        // offset for a scroll of the user's.
        self.offset = offset;
    }

    /// Note that the pane can scroll to the offset `last` at most. A canvas
    /// that shrank, as at a new width, ends above an offset seen before, and
    /// the layout then moves the pane to `last`, which is no scroll of the
    /// user's.
    fn bounded(&mut self, last: u32) {
        self.offset = self.offset.min(last);
    }

    /// Decide the step for a pane whose entries start at `anchors`, scrolled
    /// to `offset`. `end` says that the pane shows the end of its canvas.
    fn follow(&mut self, anchors: &[Anchor], offset: u32, end: bool) -> Step {
        let mut seen = mem::replace(&mut self.offset, offset);
        // The pane went where the link sent it, which is no scroll of the
        // user's.
        let sent = self.sent.take();
        if sent == Some(offset) {
            seen = offset;
        }
        // Nor is a stop at the end of a canvas that ends above that row.
        let short = end && sent.is_some_and(|row| offset < row);
        let held = self.place.as_ref().and_then(|place| {
            anchors
                .iter()
                .find(|anchor| anchor.path == place.path)
                .map(|anchor| anchor.row.saturating_add(place.past))
        });
        match held {
            Some(row) if row == offset => Step::Hold,
            Some(row) if seen == offset => {
                self.sent = Some(row);
                Step::Reveal(row)
            }
            Some(row) if end && row > offset => Step::Hold,
            // The entry's rows moved above the offset as the pane arrived.
            Some(row) if short => {
                self.sent = Some(row);
                Step::Reveal(row)
            }
            None if short || seen == offset => Step::Hold,
            _ => self.scrolled(anchors, offset),
        }
    }

    /// Take the place of a pane that the user scrolled to `offset`, and
    /// select the entry it reaches.
    fn scrolled(&mut self, anchors: &[Anchor], offset: u32) -> Step {
        // The last entry that starts at or above the top of the view.
        let top = anchors
            .partition_point(|anchor| anchor.row <= offset)
            .checked_sub(1);
        self.place = top.map(|index| Place {
            path: anchors[index].path.clone(),
            past: offset - anchors[index].row,
        });
        // An entry whose first row still shows is not reached yet. The first
        // entry is, whatever shows.
        let reached = match (top, &self.place) {
            (Some(index), Some(place)) if place.past > 0 => index,
            (Some(index), _) => index.saturating_sub(1),
            (None, _) => 0,
        };
        let Some(path) = anchors.get(reached).map(|anchor| anchor.path.clone()) else {
            return Step::Hold;
        };
        if self.selected.as_ref() == Some(&path) {
            return Step::Hold;
        }
        self.selected = Some(path.clone());
        Step::Select(path)
    }
}

/// What makes a provided view span the listing: where its pane's entries
/// start, and its link.
pub(crate) struct Span {
    /// Where the entries start.
    anchors: Anchors,
    /// The link's state.
    link: Link,
}

impl FileSelect {
    /// Say that the pane of `view`, a view that the host provides, spans
    /// the listing: it shows every entry, one after the other, where other
    /// views show the selected one.
    ///
    /// The browser then links the pane and the listing. A scroll of the pane
    /// selects the entry it reaches, once that entry's first row has left
    /// the top of the view, and a selection scrolls the pane to its entry.
    /// `anchors` returns where each entry starts. The host calls
    /// [`Self::follow_span`] after it changes what the pane shows. A view
    /// that is withdrawn or provided again spans nothing.
    ///
    /// The pane also shows the text of the host's text row, when the
    /// listing has one, so the view applies to that row while it is the
    /// view that a file shows.
    pub fn span_view(
        &mut self,
        context: &mut dyn Context,
        view: View,
        anchors: Anchors,
    ) -> Result<()> {
        let Some(provided) = self.provided.get_mut(&view) else {
            return Ok(());
        };
        // A scroll by any route polls the browser, which then follows it. A
        // new size wraps the pane's rows anew, so it polls the browser too,
        // before the pane paints.
        context.observe_scroll(provided.pane.node)?;
        context.observe_layout(provided.pane.node)?;
        provided.span = Some(Span {
            anchors,
            link: Link::default(),
        });
        self.follow_span(context)
    }

    /// Return the spanning view that shows, and its pane. A find lists its
    /// own results, which the pane does not span.
    fn shown_span(&self) -> Option<(View, NodeId)> {
        let view = self.view_shown?;
        let provided = self.provided.get(&view)?;
        let pane = provided.pane.node;
        (provided.span.is_some()
            && self.view_pane == ViewPane::Attached
            && self.current_pane() == Some(pane)
            && self.find.is_none())
        .then_some((view, pane))
    }

    /// Keep the listing and the pane of the spanning view that shows
    /// together: follow a scroll of the pane with the selection, and a
    /// selection or a change of the pane's rows with a scroll.
    ///
    /// The browser calls this when the selection, the pane's offset, or its
    /// size changes. The host calls it after it changes what the pane shows.
    pub fn follow_span(&mut self, context: &mut dyn Context) -> Result<()> {
        let Some((view, pane)) = self.shown_span() else {
            return Ok(());
        };
        let Some(geometry) = context.view_of(pane) else {
            return Ok(());
        };
        let selected = self.spanned_selection();
        let offset = geometry.scroll.y;
        let last = geometry.canvas.h.saturating_sub(geometry.content.h);
        let Some(span) = self.span_mut(view) else {
            return Ok(());
        };
        if let Some(path) = &selected {
            span.link.selected(path, offset);
        }
        // A pane without a layout has no rows yet, and its anchors would be
        // those of another width. The link notes the selection, and leaves
        // the pane alone until its first layout polls the browser.
        if geometry.content.w == 0 || geometry.content.h == 0 {
            return Ok(());
        }
        let anchors = (span.anchors)(&*context);
        span.link.bounded(last);
        match span.link.follow(&anchors, offset, offset >= last) {
            Step::Hold => Ok(()),
            // The reveal settles with the layout, so it reaches a row that
            // the canvas holds only once the pane's new rows are laid out.
            Step::Reveal(row) => context.with_widget_dyn_mut(pane, |_, context| {
                context.reveal_area(Rect::new(geometry.scroll.x, row, 1, 1), RevealAlign::Top(0));
                Ok(())
            }),
            Step::Select(path) => {
                if !self.select_listed(context, &path)? {
                    // The listing does not hold the entry, so its selection
                    // stays, and is no pick of the user's.
                    let selected = self.spanned_selection();
                    if let Some(span) = self.span_mut(view) {
                        span.link.selected = selected;
                    }
                }
                Ok(())
            }
        }
    }

    /// Return the path of the row that the listing selects, as an anchor
    /// names it: a file's path, or the empty path for the host's text row.
    /// A flat listing that seeks a path selects that path.
    fn spanned_selection(&self) -> Option<PathBuf> {
        self.seeking()
            .map(Path::to_path_buf)
            .or_else(|| self.selected_row().map(|entry| entry.path.clone()))
    }

    /// Return what makes `view` span the listing.
    fn span_mut(&mut self, view: View) -> Option<&mut Span> {
        self.provided.get_mut(&view)?.span.as_mut()
    }

    /// Start again the link of each spanning view whose pane is not
    /// `shown`, the attached pane that shows.
    pub(crate) fn rest_spans(&mut self, shown: Option<NodeId>) {
        for provided in self.provided.values_mut() {
            if let Some(span) = &mut provided.span
                && Some(provided.pane.node) != shown
            {
                span.link = Link::default();
            }
        }
    }

    /// Select the entry at `path` in the listing, and return whether the
    /// listing holds it. A flat listing seeks an entry outside its window.
    fn select_listed(&mut self, context: &mut dyn Context, path: &Path) -> Result<bool> {
        if self.flat() {
            self.select_flat_path(context, path.to_path_buf())?;
            return Ok(true);
        }
        let Some(index) = self
            .directory
            .entries
            .iter()
            .position(|entry| entry.path == path)
        else {
            return Ok(false);
        };
        self.select_active(Some(index));
        self.sync_panes(context)?;
        Ok(true)
    }

    /// Return the generation of the listing, which changes whenever its
    /// entries may have, so a host reads [`Self::listed_paths`] again only
    /// then.
    #[must_use]
    pub fn listing_generation(&self) -> u64 {
        self.directory.generation()
    }

    /// Return the paths of the rows that the listing holds, in its order.
    /// The host's text row has the empty path, as its [`Anchor`] has. A
    /// flat listing holds a window of its files around the selection, so a
    /// host that spans the listing shows a bounded part of a large tree.
    #[must_use]
    pub fn listed_paths(&self) -> Vec<PathBuf> {
        self.directory
            .entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, fs, rc::Rc, time::Duration};

    use canopy::{
        Widget,
        geom::{Point, Size},
        layout::{CanvasContext, ScrollOp},
        runtime::TurnInput,
        testing::harness::Harness,
    };

    use super::*;
    use crate::{PaneFooter, PaneKeys, test_support::browser};

    /// Return anchors of `entries`, each a name and its row.
    fn anchors(entries: &[(&str, u32)]) -> Vec<Anchor> {
        entries
            .iter()
            .map(|(name, row)| Anchor {
                path: PathBuf::from(name),
                row: *row,
            })
            .collect()
    }

    /// Return a link that holds `name` at its first row, as after the user
    /// selected it with the pane at `offset`.
    fn selecting(name: &str, offset: u32) -> Link {
        let mut link = Link::default();
        link.selected(Path::new(name), offset);
        link
    }

    /// Return the step that selects `name`.
    fn select(name: &str) -> Step {
        Step::Select(PathBuf::from(name))
    }

    #[test]
    fn a_scroll_selects_an_entry_once_its_first_row_has_left_the_view() {
        let entries = anchors(&[("a", 0), ("b", 10), ("c", 20)]);
        let mut link = selecting("a", 0);
        assert_eq!(link.follow(&entries, 0, false), Step::Hold);
        // (offset, the step): b's first row still shows at 10, and has left
        // the view at 11.
        for (offset, step) in [
            (5, Step::Hold),
            (10, Step::Hold),
            (11, select("b")),
            (19, Step::Hold),
            (20, Step::Hold),
            (25, select("c")),
            (20, select("b")),
            (10, select("a")),
            (0, Step::Hold),
        ] {
            assert_eq!(link.follow(&entries, offset, false), step, "at {offset}");
            // A look without a move changes nothing.
            assert_eq!(link.follow(&entries, offset, false), Step::Hold);
        }
    }

    #[test]
    fn a_selection_scrolls_the_pane_to_its_entry_and_holds_there() {
        let entries = anchors(&[("a", 0), ("b", 10), ("c", 20)]);
        let mut link = selecting("a", 0);
        assert_eq!(link.follow(&entries, 0, false), Step::Hold);
        link.selected(Path::new("c"), 0);
        assert_eq!(link.follow(&entries, 0, false), Step::Reveal(20));
        // The pane arrives, with c's first row at the top. The rule of a
        // scroll would select b there, and the user's selection holds.
        assert_eq!(link.follow(&entries, 20, false), Step::Hold);
        assert_eq!(link.selected.as_deref(), Some(Path::new("c")));
        // The same selection again is no new pick.
        link.selected(Path::new("c"), 20);
        assert_eq!(link.follow(&entries, 20, false), Step::Hold);
        // A scroll then follows the rule again.
        assert_eq!(link.follow(&entries, 19, false), select("b"));
    }

    #[test]
    fn a_selection_past_the_last_screen_holds_at_the_end_of_the_canvas() {
        let entries = anchors(&[("a", 0), ("b", 10), ("c", 20)]);
        let mut link = selecting("c", 0);
        assert_eq!(link.follow(&entries, 0, false), Step::Reveal(20));
        // The canvas ends before c's first row can reach the top.
        assert_eq!(link.follow(&entries, 14, true), Step::Hold);
        assert_eq!(link.selected.as_deref(), Some(Path::new("c")));
        // The pane goes on to the place once the canvas grows.
        assert_eq!(link.follow(&entries, 14, false), Step::Reveal(20));
        // A scroll away from the end is the user's.
        assert_eq!(link.follow(&entries, 12, false), select("b"));
    }

    #[test]
    fn rows_that_change_above_the_view_scroll_the_pane_back_to_its_place() {
        let mut link = selecting("a", 0);
        let entries = anchors(&[("a", 0), ("b", 10), ("c", 20)]);
        assert_eq!(link.follow(&entries, 0, false), Step::Hold);
        assert_eq!(link.follow(&entries, 13, false), select("b"));
        // a grows by thirty rows, as when its diff arrives.
        let grown = anchors(&[("a", 0), ("b", 40), ("c", 50)]);
        assert_eq!(link.follow(&grown, 13, false), Step::Reveal(43));
        assert_eq!(link.follow(&grown, 43, false), Step::Hold);
        assert_eq!(link.selected.as_deref(), Some(Path::new("b")));
    }

    #[test]
    fn a_pane_that_arrives_where_the_link_sent_it_was_not_scrolled_by_the_user() {
        let entries = anchors(&[("a", 0), ("b", 10), ("c", 20)]);
        let mut link = selecting("a", 0);
        assert_eq!(link.follow(&entries, 0, false), Step::Hold);
        link.selected(Path::new("c"), 0);
        assert_eq!(link.follow(&entries, 0, false), Step::Reveal(20));
        // The pane arrives, and its rows change before the link looks again,
        // as when the layout of its diffs changes.
        let wrapped = anchors(&[("a", 0), ("b", 30), ("c", 60)]);
        assert_eq!(link.follow(&wrapped, 20, false), Step::Reveal(60));
        assert_eq!(link.follow(&wrapped, 60, false), Step::Hold);
        assert_eq!(link.selected.as_deref(), Some(Path::new("c")));
        // A pane that the user scrolled meanwhile follows the rule.
        link.selected(Path::new("a"), 60);
        assert_eq!(link.follow(&wrapped, 60, false), Step::Reveal(0));
        assert_eq!(link.follow(&wrapped, 45, false), select("b"));
    }

    #[test]
    fn a_pane_that_stops_short_of_where_the_link_sent_it_was_not_scrolled_by_the_user() {
        let entries = anchors(&[("a", 0), ("b", 30), ("c", 32)]);
        let mut link = selecting("b", 0);
        assert_eq!(link.follow(&entries, 0, false), Step::Reveal(30));
        // The canvas ends at 25, short of b, and the rows of a leave before
        // the link looks again, as when the review drops a distant diff. The
        // offset now lies past both files.
        let shrunk = anchors(&[("a", 0), ("b", 10), ("c", 12)]);
        assert_eq!(link.follow(&shrunk, 25, true), Step::Reveal(10));
        assert_eq!(link.selected.as_deref(), Some(Path::new("b")));
        assert_eq!(link.follow(&shrunk, 5, true), Step::Hold);
        assert_eq!(link.selected.as_deref(), Some(Path::new("b")));
    }

    #[test]
    fn an_entry_that_the_pane_does_not_show_waits() {
        let mut link = selecting("new", 4);
        let entries = anchors(&[("a", 0), ("b", 10)]);
        assert_eq!(
            link.follow(&entries, 4, false),
            Step::Hold,
            "the pane may show the entry later"
        );
        assert_eq!(link.follow(&[], 4, false), Step::Hold);
        let shown = anchors(&[("a", 0), ("b", 10), ("new", 30)]);
        assert_eq!(link.follow(&shown, 4, false), Step::Reveal(30));
        // A scroll before the entry shows follows the rule.
        let mut link = selecting("new", 4);
        assert_eq!(link.follow(&entries, 12, false), select("b"));
    }

    #[test]
    fn rows_before_the_first_entry_belong_to_it() {
        let entries = anchors(&[("a", 3), ("b", 10)]);
        let mut link = Link::default();
        assert_eq!(link.follow(&entries, 1, false), select("a"));
        assert_eq!(link.follow(&entries, 1, false), Step::Hold);
        assert_eq!(link.follow(&entries, 0, false), Step::Hold);
    }

    /// The width from which the rows of a [`Tall`] pane wrap less.
    const WIDE: u32 = 100;

    /// A pane of a hundred rows, or of forty once it is wide.
    struct Tall;

    impl Widget for Tall {
        fn canvas(&self, content: Size, _context: &CanvasContext) -> Size {
            Size::new(content.w, if content.w < WIDE { 100 } else { 40 })
        }
    }

    /// A browser on three files, with a spanning view.
    struct Site {
        /// The directory, which lasts as long as the browser.
        _root: crate::test_support::TestDir,
        /// The browser.
        harness: Harness,
        /// The pane of the spanning view.
        pane: NodeId,
        /// The row that each file starts at in the pane.
        rows: Rc<RefCell<Vec<u32>>>,
        /// The width of the pane at each read of its anchors.
        widths: Rc<RefCell<Vec<u32>>>,
    }

    impl Site {
        /// Build the browser, and show the spanning view.
        fn new() -> anyhow::Result<Self> {
            let root = crate::test_support::test_dir()?;
            for name in ["a.txt", "b.txt", "c.txt"] {
                fs::write(root.path().join(name), "text\n")?;
            }
            let directory = fs::canonicalize(root.path())?;
            let mut harness = browser(root.path(), 90, 12)?;
            harness.render()?;
            let rows = Rc::new(RefCell::new(vec![0, 10, 20]));
            let starts = Rc::clone(&rows);
            let widths = Rc::new(RefCell::new(Vec::new()));
            let read = Rc::clone(&widths);
            let pane = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                let pane: NodeId = context.create_detached(Tall)?.into();
                browser.provide_view(
                    context,
                    View::Changes,
                    pane,
                    PaneFooter::default(),
                    PaneKeys::View,
                )?;
                browser.span_view(
                    context,
                    View::Changes,
                    Box::new(move |context| {
                        read.borrow_mut()
                            .push(context.view_of(pane).map_or(0, |view| view.content.w));
                        ["a.txt", "b.txt", "c.txt"]
                            .iter()
                            .zip(starts.borrow().iter())
                            .map(|(name, row)| Anchor {
                                path: directory.join(name),
                                row: *row,
                            })
                            .collect()
                    }),
                )?;
                browser.set_view_applies(View::Changes, true);
                browser.pick_view(context, Some("changes".into()))?;
                Ok(pane)
            })?;
            harness.render()?;
            Ok(Self {
                _root: root,
                harness,
                pane,
                rows,
                widths,
            })
        }

        /// Return the selected name and the pane's offset.
        fn state(&mut self) -> anyhow::Result<(String, u32)> {
            let pane = self.pane;
            Ok(self
                .harness
                .with_root_widget_context(|browser: &mut FileSelect, context| {
                    Ok((
                        browser.selected_name(),
                        context.view_of(pane).unwrap_or_default().scroll.y,
                    ))
                })?)
        }

        /// Run `act` on the browser, and settle the layout. A turn follows,
        /// as in the running application, for the look that the link asks
        /// for once a pane that just showed has its layout.
        fn act(
            &mut self,
            act: impl FnOnce(&mut FileSelect, &mut dyn Context) -> Result<()>,
        ) -> anyhow::Result<()> {
            self.harness.with_root_widget_context(act)?;
            self.harness.render()?;
            self.harness.canopy.turn(TurnInput::Wake)?;
            self.harness.render()?;
            Ok(())
        }

        /// Scroll the view to `row`, as a key does.
        fn scroll_to(&mut self, row: u32) -> anyhow::Result<()> {
            self.act(|browser, context| {
                browser.scroll_view_content(context, ScrollOp::To(Point { x: 0, y: row }))
            })
        }

        /// Pick the view named `view`.
        fn pick(&mut self, view: &str) -> anyhow::Result<()> {
            self.act(|browser, context| browser.pick_view(context, Some(view.into())))
        }
    }

    #[test]
    fn the_selection_follows_the_pane_and_the_pane_the_selection() -> anyhow::Result<()> {
        let mut site = Site::new()?;
        assert_eq!(site.state()?, ("a.txt".into(), 0));
        assert_eq!(
            site.harness
                .with_root_widget(|browser: &mut FileSelect| browser.view()),
            "changes"
        );

        // b's first row shows at the top, and then has left the view.
        site.scroll_to(10)?;
        assert_eq!(site.state()?, ("a.txt".into(), 10));
        site.scroll_to(11)?;
        assert_eq!(site.state()?, ("b.txt".into(), 11));

        // A selection of the user's scrolls the pane to its entry.
        site.act(|browser, context| browser.select_named(context, "c.txt".into()))?;
        assert_eq!(site.state()?, ("c.txt".into(), 20));
        site.scroll_to(19)?;
        assert_eq!(site.state()?, ("b.txt".into(), 19));

        // Rows that arrive above the view keep the pane at its place: nine
        // rows into b.
        *site.rows.borrow_mut() = vec![0, 30, 40];
        site.act(FileSelect::follow_span)?;
        assert_eq!(site.state()?, ("b.txt".into(), 39));
        Ok(())
    }

    #[test]
    fn a_scroll_by_another_route_polls_the_browser() -> anyhow::Result<()> {
        let mut site = Site::new()?;
        let pane = site.pane;
        // The wheel and a pane's own commands scroll the node itself.
        site.act(|_, context| {
            context
                .scroll_node(pane, ScrollOp::To(Point { x: 0, y: 25 }))
                .map(drop)
        })?;
        site.harness
            .wait_until(Duration::from_secs(10), |harness| {
                Ok(
                    harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name())
                        == "c.txt",
                )
            })?;
        Ok(())
    }

    #[test]
    fn a_new_width_keeps_the_pane_at_its_place() -> anyhow::Result<()> {
        let mut site = Site::new()?;
        site.scroll_to(19)?;
        assert_eq!(site.state()?, ("b.txt".into(), 19));
        // A narrower pane wraps the rows above its place.
        *site.rows.borrow_mut() = vec![0, 30, 40];
        site.harness.canopy.set_screen_size(Size::new(60, 12))?;
        site.act(|_, _| Ok(()))?;
        assert_eq!(site.state()?, ("b.txt".into(), 39), "nine rows into b");
        Ok(())
    }

    #[test]
    fn a_width_that_cuts_the_canvas_keeps_the_pane_at_its_place() -> anyhow::Result<()> {
        let mut site = Site::new()?;
        *site.rows.borrow_mut() = vec![0, 50, 80];
        site.scroll_to(60)?;
        assert_eq!(site.state()?, ("b.txt".into(), 60));
        // The canvas of a wider pane ends above the old offset, so the layout
        // moves the pane to its end, which is no scroll of the user's.
        *site.rows.borrow_mut() = vec![0, 10, 20];
        site.harness.canopy.set_screen_size(Size::new(160, 12))?;
        site.act(|_, _| Ok(()))?;
        assert!(
            site.widths
                .borrow()
                .last()
                .is_some_and(|width| *width >= WIDE),
            "the pane is wide"
        );
        assert_eq!(site.state()?, ("b.txt".into(), 20), "ten rows into b");
        Ok(())
    }

    #[test]
    fn the_link_reads_the_anchors_of_a_pane_only_once_it_has_its_layout() -> anyhow::Result<()> {
        // A pane's rows can wrap to its width, so anchors read before its
        // layout would name rows that it never has.
        let mut site = Site::new()?;
        site.act(FileSelect::follow_span)?;
        site.pick("raw")?;
        site.act(|browser, context| browser.select_named(context, "c.txt".into()))?;
        site.pick("changes")?;
        assert_eq!(site.state()?, ("c.txt".into(), 20));
        let widths = site.widths.borrow();
        assert!(!widths.is_empty(), "the link reads the anchors");
        assert!(
            widths.iter().all(|width| *width > 0),
            "each read comes after a layout: {widths:?}"
        );
        Ok(())
    }

    #[test]
    fn a_view_that_shows_again_goes_to_the_selected_entry() -> anyhow::Result<()> {
        let mut site = Site::new()?;
        site.scroll_to(15)?;
        assert_eq!(site.state()?, ("b.txt".into(), 15));
        // Another view shows, and the selection moves under it.
        site.pick("raw")?;
        site.pick("changes")?;
        assert_eq!(
            site.state()?,
            ("b.txt".into(), 10),
            "the pane starts again at the selected entry"
        );
        site.pick("raw")?;
        site.act(|browser, context| browser.select_named(context, "c.txt".into()))?;
        site.pick("changes")?;
        assert_eq!(site.state()?, ("c.txt".into(), 20));
        Ok(())
    }
}
