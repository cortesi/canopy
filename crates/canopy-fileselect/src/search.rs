//! View search presentation and its bar.
//!
//! The browser holds the query, and says which view a search runs in. The bar
//! is a Canopy [`SearchBar`] at the top of the view pane, with that view as
//! its target: it runs the query and shows the match count at its right, so
//! the view search reads and edits like the find fields. The bar shows while a
//! search is open or holds a query, and `enter` leaves the query in place
//! while focus goes back to where the search opened. The query matches as a
//! smart-case ripgrep regular expression, the same format as content find:
//! `f r` sets the query too, so one engine highlights the view for both. The
//! query outlives the viewed text: switching files re-runs it, and a cancel or
//! a new search drops it.
//!
//! The views follow the shared conventions of
//! [`canopy_widgets::view_search`]: one style for the current match and one
//! for the others, a centred reveal, wrapping steps, and scrollbar marks. So
//! the search reads alike in raw text, a diff, rendered Markdown, and a table,
//! and a new view only joins [`FileSelect::search_target`].

use std::mem;

use canopy::{Child, Widget, runtime::NoticePost};
use canopy_markdown::Markdown;
use canopy_widgets::{
    DiffView, Editor, SearchBar, TableReader,
    view_search::{Keep, SearchStatus, SearchTarget, Searchable},
};

use super::{Context, FileSelect, NodeId, Result, ViewContext, ViewPane};

/// Whether the search bar takes the keys.
///
/// | Bar | Event | Next |
/// | --- | --- | --- |
/// | `Closed` | open | `Open`, the query cleared, with its origin |
/// | `Open` | open | `Open` |
/// | `Open` | enter | `Closed`, focus back to the origin |
/// | `Open` | find takes the keys | `Closed`, the origin dropped |
/// | any | the view has nothing to search | `Closed`, the query held, focus back to the origin from the field |
/// | any | cancel | `Closed`, the query cleared |
///
/// The bar shows while it is open or holds a query. A held query runs again
/// when a searchable view shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Bar {
    /// The bar does not take the keys.
    #[default]
    Closed,
    /// The bar takes typed keys.
    Open {
        /// The node that had focus when the search opened, which takes it
        /// back when the search closes from its field.
        origin: Option<NodeId>,
    },
}

/// View search state: the held query and the bar. Other modules change it
/// through its methods.
#[derive(Default)]
pub(crate) struct ViewSearch {
    /// Query highlighted in the view.
    query: String,
    /// Whether the bar takes the keys.
    bar: Bar,
    /// The attached diff that the query ran in last, and its revision then.
    searched: Option<(NodeId, u64)>,
    /// What the view showed of its search at the last poll.
    polled: SearchStatus,
    /// The pane whose file loads again, so that the next search there keeps
    /// its place.
    reloading: Option<ViewPane>,
}

impl ViewSearch {
    /// Return whether no query is held.
    pub(crate) fn is_empty(&self) -> bool {
        self.query.is_empty()
    }

    /// Return the held query.
    #[cfg(test)]
    pub(crate) fn query(&self) -> &str {
        &self.query
    }

    /// Replace the held query, as content find does with its own.
    pub(crate) fn set_query(&mut self, query: &str) {
        query.clone_into(&mut self.query);
    }

    /// Return whether the bar takes typed keys.
    pub(crate) fn is_open(&self) -> bool {
        matches!(self.bar, Bar::Open { .. })
    }

    /// Return the bar's state.
    #[cfg(test)]
    pub(crate) fn bar(&self) -> Bar {
        self.bar
    }

    /// Say that the file in `pane` loads again, or that the load ended.
    pub(crate) fn set_reloading(&mut self, pane: Option<ViewPane>) {
        self.reloading = pane;
    }

    /// Return what a file that shows in `pane` now keeps of the text before:
    /// its place when the same file loads again there, and nothing otherwise.
    pub(crate) fn keep(&self, pane: ViewPane) -> Keep {
        if self.reloading == Some(pane) {
            Keep::Place
        } else {
            Keep::Nothing
        }
    }

    /// Return whether the search bar should show for a searchable view.
    fn visible(&self) -> bool {
        self.is_open() || !self.query.is_empty()
    }

    /// Open a fresh search from `origin` when the bar is not already open.
    fn start(&mut self, origin: Option<NodeId>) -> bool {
        if self.is_open() {
            return false;
        }
        self.bar = Bar::Open { origin };
        self.query.clear();
        true
    }

    /// Close the bar while keeping the query, and return the origin.
    fn close(&mut self) -> Option<NodeId> {
        match mem::take(&mut self.bar) {
            Bar::Open { origin } => origin,
            Bar::Closed => None,
        }
    }

    /// Clear the query and close the search bar, and return the origin.
    fn clear(&mut self) -> Option<NodeId> {
        self.query.clear();
        self.close()
    }
}

/// Prompt the view search bar shows before its query.
const SEARCH_PROMPT: &str = " / ";

/// Build the view search bar of the browser of `context`: a field whose edits
/// follow into the query, whose Enter keeps it, and whose Esc drops it.
pub(super) fn search_bar(context: &dyn Context) -> Child<SearchBar> {
    SearchBar::new()
        .with_prompt(SEARCH_PROMPT)
        .with_label("Search view")
        .with_on_change(FileSelect::callback_search_changed(context))
        .with_on_submit(FileSelect::callback_search_submit(context).without_value())
        .with_on_cancel(FileSelect::callback_clear_search(context))
        .named("view_search")
}

impl FileSelect {
    /// Return the view a search runs in: the text view, the Markdown
    /// reader, the table, or an attached stock diff widget. A listing or an
    /// image has nothing to search.
    pub(crate) fn search_target(&self, context: &dyn ViewContext) -> Option<SearchTarget> {
        /// Name the view at `node`, if it is a `W`.
        fn target<W>(context: &dyn ViewContext, node: NodeId) -> Option<SearchTarget>
        where
            W: Searchable + 'static,
        {
            context.typed_id::<W>(node).ok().map(SearchTarget::new)
        }
        let nodes = self.nodes?;
        match self.view_pane {
            ViewPane::Text => target::<Editor>(context, nodes.view),
            ViewPane::Markdown => target::<Markdown>(context, nodes.markdown),
            ViewPane::Table => target::<TableReader>(context, nodes.table),
            ViewPane::Attached => target::<DiffView>(context, self.current_pane()?),
            ViewPane::Listing
            | ViewPane::Image
            | ViewPane::Animated
            | ViewPane::Paged
            | ViewPane::Strip => None,
        }
    }

    /// Run `operation` on the search bar, with the view that shows as its
    /// target.
    fn with_search_bar(
        &self,
        context: &mut dyn Context,
        operation: impl FnOnce(&mut SearchBar, &mut dyn Context) -> Result<()>,
    ) -> Result<()> {
        let target = self.search_target(context);
        context.with_widget_mut(self.nodes()?.search_bar, |bar: &mut SearchBar, context| {
            bar.set_target(context, target)?;
            operation(bar, context)
        })
    }

    /// Open the search bar at the top of the view pane and give it the
    /// keyboard.
    pub(crate) fn open_search(&mut self, context: &mut dyn Context) -> Result<()> {
        if self.search_target(context).is_none() {
            return context.notify(NoticePost::warning("nothing to search"));
        }
        let origin = if self.view_has_keys(context) {
            Some(self.nodes()?.region)
        } else {
            context.focused_node()
        };
        if self.search.start(origin) {
            self.run_search(context)?;
        } else {
            self.show_search_bar(context)?;
        }
        context.set_focus(self.nodes()?.search_field).map(|_| ())
    }

    /// Highlight the matches of `text` in the view, and reveal the first one
    /// on screen or below.
    pub(crate) fn set_search(&mut self, context: &mut dyn Context, text: String) -> Result<()> {
        if self.search_target(context).is_none() {
            return Ok(());
        }
        self.search.query = text;
        self.run_search(context)
    }

    /// Close the search bar and remove the view highlights.
    pub(crate) fn reset_search(&mut self, context: &mut dyn Context) -> Result<()> {
        let from_field = self.search_has_focus(context)?;
        let origin = self.search.clear();
        self.run_search(context)?;
        self.return_from_search(context, origin, from_field)
    }

    /// Close the search bar, keeping the query and its highlights, and give
    /// focus back to where the search opened.
    pub(super) fn commit_search(&mut self, context: &mut dyn Context) -> Result<()> {
        if !self.search.is_open() {
            return Ok(());
        }
        let from_field = self.search_has_focus(context)?;
        let origin = self.search.close();
        self.show_search_bar(context)?;
        self.return_from_search(context, origin, from_field)
    }

    /// Give up the search keyboard, leaving the bar open while it holds a
    /// query. Find calls this before it takes the keyboard, so the search
    /// gives no focus back.
    pub(super) fn close_search_bar(&mut self, context: &mut dyn Context) -> Result<()> {
        self.search.close();
        self.sync_search_field(context)?;
        self.show_search_bar(context)
    }

    /// Return whether the search field holds focus.
    pub(super) fn search_has_focus(&self, context: &dyn ViewContext) -> Result<bool> {
        Ok(context.is_on_focus_path(self.nodes()?.search_field))
    }

    /// Give focus back to `origin`, the search's return point, when
    /// `restore` says the search field held focus.
    ///
    /// A return to the view region goes to its focus target, and a return
    /// to the find field needs find still open. Any other return point gives
    /// the browser root the keys.
    pub(super) fn return_from_search(
        &self,
        context: &mut dyn Context,
        origin: Option<NodeId>,
        restore: bool,
    ) -> Result<()> {
        if !restore {
            return Ok(());
        }
        let nodes = self.nodes()?;
        let target = match origin {
            Some(node) if node == nodes.region => self.focus_target()?,
            Some(node) if node == nodes.find_field && self.find.is_some() => node,
            _ => nodes.root,
        };
        context.set_focus(target).map(|_| ())
    }

    /// Record `text`, which the user typed in the bar. The bar has searched
    /// the view for it already.
    pub(super) fn record_search(&mut self, context: &dyn Context, text: String) {
        if self.search_target(context).is_some() {
            self.search.query = text;
        }
    }

    /// Highlight the held query in the view now shown.
    ///
    /// The query matches as a ripgrep regular expression, the same format as
    /// content find, so one engine highlights the view for `/` and `f r`
    /// alike. The first match on screen or below becomes current, and the
    /// view reveals it; the Markdown reader does so once its matches publish.
    /// An empty query clears the highlights, and an invalid expression
    /// highlights nothing. A reload keeps the view's place instead.
    pub(super) fn run_search(&mut self, context: &mut dyn Context) -> Result<()> {
        self.show_search_bar(context)?;
        let keep = self.search.keep(self.view_pane);
        self.with_search_bar(context, |bar, context| {
            bar.search(context, &self.search.query, keep)
        })?;
        self.search.searched = self.shown_diff(context)?;
        Ok(())
    }

    /// Return the match count and the one-based current match of the view now
    /// shown.
    pub(crate) fn displayed_search_status(
        &self,
        context: &dyn ViewContext,
    ) -> Result<(usize, usize)> {
        let Some(target) = self.search_target(context) else {
            return Ok((0, 0));
        };
        let status = target.search_status(context)?;
        Ok((status.count, status.position))
    }

    /// Show matches that the view publishes after its search ran, as the
    /// Markdown reader does.
    pub(crate) fn poll_search(&mut self, context: &mut dyn Context) -> Result<()> {
        let Some(target) = self.search_target(context) else {
            return Ok(());
        };
        let status = target.search_status(context)?;
        if status == self.search.polled {
            return Ok(());
        }
        self.search.polled = status;
        self.with_search_bar(context, SearchBar::refresh)
    }

    /// Move to another match in the view now shown.
    pub(crate) fn navigate_search(&mut self, context: &mut dyn Context, delta: i32) -> Result<()> {
        self.with_search_bar(context, |bar, context| bar.search_next(context, delta))
    }

    /// Return the attached diff that shows, and the revision of its content.
    fn shown_diff(&self, context: &dyn ViewContext) -> Result<Option<(NodeId, u64)>> {
        if self.view_pane != ViewPane::Attached {
            return Ok(None);
        }
        let Some(target) = self.search_target(context) else {
            return Ok(None);
        };
        let node = target.node();
        let revision = context.with_widget(node, |view: &DiffView| Ok(view.revision()))?;
        Ok(Some((node, revision)))
    }

    /// Re-run a held query after an attached diff replaces its content.
    ///
    /// A host calls this after publishing diff content. An unchanged revision
    /// leaves match navigation and scroll alone.
    pub fn refresh_view_search(&mut self, context: &mut dyn Context) -> Result<()> {
        let shown = self.shown_diff(context)?;
        if shown.is_none() || shown == self.search.searched {
            return Ok(());
        }
        self.run_search(context)
    }

    /// Hold the query for a view that has nothing to search: the bar
    /// gives up the keyboard, hides when it holds no query, and reports no
    /// matches. Focus goes back to where the search opened only if the field
    /// held it, so a pane change behind a modal leaves focus alone.
    pub(super) fn hold_search(&mut self, context: &mut dyn Context) -> Result<()> {
        let from_field = self.search_has_focus(context)?;
        let origin = self.search.close();
        self.search.searched = None;
        self.show_search_bar(context)?;
        self.return_from_search(context, origin, from_field)
    }

    /// Show the bar while a search is open or holds a query.
    pub(super) fn show_search_bar(&self, context: &mut dyn Context) -> Result<()> {
        let visible = self.search_target(context).is_some() && self.search.visible();
        context
            .set_hidden(self.nodes()?.search_bar, !visible)
            .map(|_| ())
    }

    /// Mirror the query into the field.
    pub(super) fn sync_search_field(&self, context: &mut dyn Context) -> Result<()> {
        let query = self.search.query.clone();
        context.with_widget_mut(self.nodes()?.search_bar, |bar: &mut SearchBar, context| {
            bar.set_query(context, &query)
        })
    }
}
