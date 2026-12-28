//! Find presentation and its integration with the browser's selection.
//!
//! Only the worker touches the recursive walk. The UI drains bounded batches,
//! appends rows without recentering, and reloads the view only when the
//! selection changes. A fuzzy search sends rankings instead, which replace
//! the rows in place and keep the selected row's path. The field owns a real
//! Input so cursor movement and horizontal text scrolling follow Canopy's input
//! behavior.

use std::{io, path::PathBuf};

use canopy::{
    Child, ScriptEnum, Widget,
    icon::Icon,
    input::key::{Key, KeyCode},
};
use canopy_widgets::{Input, SearchProgress, ValueExposure, fuzzy};

use super::{
    Context, Duration, Error, FileSelect, FindWorker, Listing, ListingColumn,
    NO_MATCHES_PLACEHOLDER, NodeId, PollLifetime, Result, ViewContext,
    entry::Entry,
    find_worker::{FindMode, Update},
    listing::{ResultRows, ResultsRefresh},
};

/// How often a running find polls its worker, besides the poll that each
/// update wakes.
const FIND_INTERVAL: Duration = Duration::from_millis(50);
const GLOB_PROMPT: &str = " glob: ";
const GREP_PROMPT: &str = " rg: ";
const FUZZY_PROMPT: &str = " fuzzy: ";
const GO_PROMPT: &str = " go: ";
/// The only empty-list message; progress belongs to the match-count row.
pub(super) const EMPTY_RESULTS: &str = "<no results>";

/// Progress of the find, for automation. Scripts name it in `snake_case`, such
/// as `"complete"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ScriptEnum)]
pub enum FindProgress {
    /// No find is open.
    Closed,
    /// The query is empty.
    Idle,
    /// The worker is still searching.
    Running,
    /// A fuzzy search ranked a page of matches and paused its walk until a
    /// narrower query needs more paths.
    Paused,
    /// The search finished.
    Complete,
    /// The search stopped at a result or traversal limit.
    Limited,
    /// The query failed to compile. The last valid search goes on under it.
    Invalid,
    /// The worker stopped before the search ended. The next query starts a
    /// new worker.
    Faulted,
}

/// Where the search stands, shared by polling, presentation, and
/// automation. An edit of the query that does not compile is kept apart, in
/// [`FindState::edit`], so the last valid search goes on under it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum FindPhase {
    /// The query is empty.
    Idle,
    /// The worker runs the search of generation `worker`. A worker whose
    /// generation moved on no longer runs it.
    Running { worker: u64 },
    /// A fuzzy walk paused with a page of matches.
    Paused,
    /// The search finished.
    Complete,
    /// The search stopped at a limit.
    Limited,
    /// The worker died before the search ended.
    Faulted(String),
}

/// An edit of the query that does not compile, which the field shows while
/// the last valid search goes on.
#[derive(Clone, Debug, PartialEq, Eq)]
struct InvalidEdit {
    /// The edited query.
    query: String,
    /// Why it does not compile.
    error: String,
}

/// A search session. The directory listing and its selection stay untouched.
///
/// | Phase | Event | Next |
/// | --- | --- | --- |
/// | any | valid query | `Running` (`Idle` when empty, `Complete` for a jump) |
/// | any | query that does not compile | same phase, with an `edit` |
/// | `Running` | `Paused`, `Finished` | `Paused`, `Complete`, `Limited` |
/// | `Running` | `Stopped`, a presentation fault | `Faulted`, `Complete` |
/// | `Running` under a jump | the worker moved on | restarts as the jump closes |
/// | any | refresh changing only metadata | same |
/// | any | refresh changing names, or contents for a grep | rerun |
pub(super) struct FindState {
    pub(super) mode: FindMode,
    /// The last valid query, which the search runs.
    pub(super) pattern: String,
    /// An edit of the query that does not compile, which the field shows.
    edit: Option<InvalidEdit>,
    pub(super) listing: Listing,
    /// Grapheme positions each fuzzy row's name matched, beside the rows.
    positions: Vec<Box<[u32]>>,
    pub(super) selected: Option<usize>,
    phase: FindPhase,
    /// Every fuzzy match, beyond the ranked rows the listing holds.
    matched: Option<usize>,
    /// Changes whenever a fuzzy ranking replaces the rows.
    revision: u64,
    skipped: usize,
    /// The filtered column beneath a temporary jump. Its worker keeps its
    /// bounded queue until the jump closes and polling resumes.
    outer: Option<Box<FindState>>,
    /// The ranking revision and the row count the results column was last
    /// given, from which the next snapshot appends.
    published: Option<(u64, usize)>,
}

impl FindState {
    fn new(mode: FindMode, pattern: String) -> Self {
        Self {
            // A jump ranks the listing at once, so it never spins.
            phase: if pattern.is_empty() {
                FindPhase::Idle
            } else if mode == FindMode::Jump {
                FindPhase::Complete
            } else {
                // No worker runs generation 0, so a search that the browser
                // never started restarts where it resumes.
                FindPhase::Running { worker: 0 }
            },
            mode,
            pattern,
            edit: None,
            listing: Listing::default(),
            positions: Vec::new(),
            selected: None,
            matched: None,
            revision: 0,
            skipped: 0,
            outer: None,
            published: None,
        }
    }

    /// A jump over `directory`: the entries rank locally against `pattern`.
    fn jump(directory: &Listing, pattern: String) -> Self {
        let mut find = Self::new(FindMode::Jump, pattern);
        find.refill(directory);
        find
    }

    /// Rank the directory against the jump query by entry name, best match
    /// first.
    ///
    /// The best match is selected, so enter takes the row the user sees.
    fn refill(&mut self, directory: &Listing) {
        let files = match directory.entries.as_slice() {
            [first, files @ ..] if first.is_virtual() => files,
            entries => entries,
        };
        let names = files.iter().map(|entry| entry.name.as_str());
        self.listing = Listing {
            entries: fuzzy::rank(&self.pattern, names)
                .into_iter()
                .map(|index| files[index].clone())
                .collect(),
            ..Listing::default()
        };
        self.selected = (!self.listing.entries.is_empty()).then_some(0);
    }

    /// Replace the rows with a fuzzy ranking.
    ///
    /// The best match stays selected while the selection is on the top row.
    /// A selection the user moved follows its entry to its new row, and
    /// returns to the top when the ranking drops it.
    fn rerank(&mut self, entries: Vec<Entry>, positions: Vec<Box<[u32]>>, matched: usize) {
        let followed = self
            .selected
            .filter(|&index| index > 0)
            .and_then(|index| self.listing.entries.get(index))
            .and_then(|kept| entries.iter().position(|entry| entry.path == kept.path));
        self.selected = followed.or((!entries.is_empty()).then_some(0));
        self.listing.entries = entries;
        self.positions = positions;
        self.matched = Some(matched);
        self.revision = self.revision.wrapping_add(1);
    }

    /// Return the progress of this open find.
    pub(super) fn progress(&self) -> FindProgress {
        if self.edit.is_some() {
            return FindProgress::Invalid;
        }
        match self.phase {
            FindPhase::Idle => FindProgress::Idle,
            FindPhase::Running { .. } => FindProgress::Running,
            FindPhase::Paused => FindProgress::Paused,
            FindPhase::Complete => FindProgress::Complete,
            FindPhase::Limited => FindProgress::Limited,
            FindPhase::Faulted(_) => FindProgress::Faulted,
        }
    }

    /// Return whether the worker runs the search, under an invalid edit too.
    fn running(&self) -> bool {
        matches!(self.phase, FindPhase::Running { .. })
    }

    /// The fault that keeps an invalid query in the field for correction.
    pub(super) fn error(&self) -> Option<&str> {
        self.edit.as_ref().map(|edit| edit.error.as_str())
    }

    /// Return the query the field shows: the invalid edit, or the query the
    /// search runs.
    pub(super) fn query(&self) -> &str {
        self.edit
            .as_ref()
            .map_or(self.pattern.as_str(), |edit| edit.query.as_str())
    }

    /// Return why the session breaks an invariant, or nothing: an edit
    /// differs from the query it stands over, a jump never waits on the
    /// worker, only a jump has a search beneath it, and that search is no
    /// jump, and the selection names a row.
    #[cfg(test)]
    pub(super) fn check(&self) -> std::result::Result<(), String> {
        if self
            .edit
            .as_ref()
            .is_some_and(|edit| edit.query == self.pattern)
        {
            return Err("an invalid edit repeats the valid query".into());
        }
        if self.mode == FindMode::Jump && self.running() {
            return Err("a jump waits on the worker".into());
        }
        if let Some(outer) = &self.outer {
            if self.mode != FindMode::Jump || outer.mode == FindMode::Jump || outer.outer.is_some()
            {
                return Err("only a jump has a search beneath it".into());
            }
            outer.check()?;
        }
        if self
            .selected
            .is_some_and(|index| index >= self.listing.entries.len())
        {
            return Err("the selection names no row".into());
        }
        Ok(())
    }

    /// Return whether the search must run again after the current listing
    /// changed from `old` to `new`. A change of names or kinds reruns any
    /// search, and a grep, under a jump too, also reruns when a file's size
    /// or modification time says its contents changed. Other metadata
    /// keeps the search.
    pub(super) fn reruns_after(&self, old: &Listing, new: &Listing) -> bool {
        let mode = self.outer.as_ref().map_or(self.mode, |outer| outer.mode);
        let key = |entry: &Entry| {
            let contents = (mode == FindMode::Grep)
                .then(|| {
                    entry
                        .metadata
                        .map(|metadata| (metadata.len, metadata.modified))
                })
                .flatten();
            (entry.path.clone(), entry.kind, contents)
        };
        let keys = |listing: &Listing| {
            let mut keys: Vec<_> = listing.entries.iter().map(key).collect();
            keys.sort_by(|a, b| a.0.cmp(&b.0));
            keys
        };
        keys(old) != keys(new)
    }

    /// Return how the next snapshot of the rows relates to what the results
    /// column was last given.
    fn results_refresh(&self, reset: bool) -> ResultsRefresh {
        match self.published {
            _ if reset => ResultsRefresh::Restart,
            None => ResultsRefresh::Restart,
            Some((revision, _)) if revision != self.revision => ResultsRefresh::Replace {
                revision: self.revision,
            },
            Some((_, from)) => ResultsRefresh::Append {
                from,
                revision: self.revision,
            },
        }
    }

    /// Status text for the fixed row below the results. The count always
    /// leads, so it stays on screen while the results scroll; search limits
    /// join it. A query that does not compile runs no search, so its fault
    /// stands alone. The row turns its spinner before the text while the
    /// search runs.
    pub(super) fn status(&self) -> String {
        if let Some(error) = self.error() {
            return error.to_owned();
        }
        if let FindPhase::Faulted(error) = &self.phase {
            return error.clone();
        }
        let suffix = match self.phase {
            FindPhase::Limited => " · limit reached",
            FindPhase::Paused => " · more as you type",
            _ => "",
        };
        let skipped = if self.skipped == 0 {
            String::new()
        } else {
            format!(" · {} unreadable", self.skipped)
        };
        format!(
            "{} matches{suffix}{skipped}",
            self.matched.unwrap_or(self.listing.entries.len())
        )
    }

    /// Explain incomplete searches across the full footer width.
    pub(super) fn footer(&self) -> String {
        if self.edit.is_some()
            || matches!(self.phase, FindPhase::Faulted(_) | FindPhase::Limited)
            || self.skipped > 0
        {
            self.status()
        } else {
            String::new()
        }
    }
}

impl FileSelect {
    pub(super) fn active_listing(&self) -> &Listing {
        self.find
            .as_ref()
            .map_or(&self.directory, |find| &find.listing)
    }

    /// Return the column that shows the active listing: the find's results
    /// while a find is open, and the current listing otherwise.
    pub(super) fn active_column(&self) -> Result<NodeId> {
        let nodes = self.nodes()?;
        Ok(if self.find.is_some() {
            nodes.find_results
        } else {
            nodes.current
        })
    }

    pub(super) fn active_selection_mut(&mut self) -> &mut Option<usize> {
        self.find
            .as_mut()
            .map_or(&mut self.selected, |find| &mut find.selected)
    }

    pub(super) fn focus_find_mode(
        &mut self,
        context: &mut dyn Context,
        mode: FindMode,
    ) -> Result<()> {
        self.require_browser()?;
        // A fresh find marks where it starts, for the jump an accepted result
        // makes. Find changes the view's keys below.
        if self.find.is_none() {
            self.mark_jump_origin(context);
        }
        // Find takes the keyboard, so a search bar that is open gives it up
        // and keeps its query and highlights.
        self.close_search_bar(context)?;
        if mode != FindMode::Jump
            && self
                .find
                .as_ref()
                .is_some_and(|find| find.outer.as_ref().is_some_and(|outer| outer.mode == mode))
        {
            self.restore_outer_find(context, None)?;
        }
        if self.find.is_none() {
            let find = self.initial_find(mode, String::new());
            self.find = Some(find);
            switch_field_mode(context, self.nodes()?.find_field, mode, "")?;
            self.sync_find(context, true)?;
            self.sync_panes(context)?;
        } else if self.find.as_ref().is_some_and(|find| find.mode != mode) {
            if mode == FindMode::Jump {
                let outer = self.find.take().map(Box::new);
                self.find = Some(self.initial_jump(String::new(), outer));
                switch_field_mode(context, self.nodes()?.find_field, mode, "")?;
                self.sync_find(context, true)?;
                self.sync_panes(context)?;
            } else {
                // An explicit different recursive search replaces both the
                // jump and its source. Returning to the source keeps it.
                self.find = Some(FindState::new(mode, String::new()));
                switch_field_mode(context, self.nodes()?.find_field, mode, "")?;
                self.restart_find(context, String::new())?;
            }
        }
        context.set_focus(self.nodes()?.find_field).map(|_| ())
    }

    /// Build the state a search starts from. A jump ranks the current listing
    /// and keeps the browser's selected row for orientation.
    fn initial_find(&self, mode: FindMode, pattern: String) -> FindState {
        if mode != FindMode::Jump {
            return FindState::new(mode, pattern);
        }
        self.initial_jump(pattern, None)
    }

    /// Rank the column under the jump, keeping its selection for an empty
    /// query.
    fn initial_jump(&self, pattern: String, outer: Option<Box<FindState>>) -> FindState {
        let (listing, selected) = outer
            .as_ref()
            .map_or((&*self.directory, self.selected), |find| {
                (&find.listing, find.selected)
            });
        let mut find = FindState::jump(listing, pattern);
        if find.pattern.is_empty()
            && let Some(selected) = selected.and_then(|index| listing.entries.get(index))
            && let Some(index) = find
                .listing
                .entries
                .iter()
                .position(|entry| entry.path == selected.path)
        {
            find.selected = Some(index);
        }
        find.outer = outer;
        find
    }

    pub(super) fn replace_find_pattern(
        &mut self,
        context: &mut dyn Context,
        pattern: &str,
        mode: FindMode,
    ) -> Result<()> {
        if self.find.as_ref().is_none_or(|find| find.mode != mode) {
            self.focus_find_mode(context, mode)?;
        }
        // Normalize automation input the same way as typed and pasted input.
        let pattern: String = pattern.chars().filter(|c| !c.is_control()).collect();
        switch_field_mode(context, self.nodes()?.find_field, mode, &pattern)?;
        self.restart_find(context, pattern)
    }

    /// Restart the search for `pattern`. The field's change call carries the
    /// pattern, so the restart never reads the field back.
    pub(super) fn restart_find(
        &mut self,
        context: &mut dyn Context,
        pattern: String,
    ) -> Result<()> {
        self.require_browser()?;
        let mode = self.find.as_ref().map_or(FindMode::Glob, |find| find.mode);
        if mode == FindMode::Jump {
            // The jump sees a stable snapshot of its source. Do not cancel
            // the outer search or discard its queued results on query edits.
            let outer = self.find.as_mut().and_then(|find| find.outer.take());
            let find = self.initial_jump(pattern, outer);
            self.find = Some(find);
            self.sync_find(context, true)?;
            self.sync_panes(context)?;
            return Ok(());
        }
        if mode == FindMode::Grep {
            // The content query is the view search as well: one ripgrep
            // matcher highlights the view for `/` and `f r` alike.
            self.search.set_query(&pattern);
            self.sync_search_field(context)?;
            self.show_search_bar(context)?;
        }
        let reset = match self.start_worker(context, mode, &pattern)? {
            Ok(phase) => {
                let mut find = FindState::new(mode, pattern);
                find.phase = phase;
                self.find = Some(find);
                true
            }
            Err(error) => {
                // The last valid search goes on, and keeps its rows, under
                // the edit that does not compile.
                let mut find = self
                    .find
                    .take()
                    .filter(|find| find.mode == mode)
                    .unwrap_or_else(|| FindState::new(mode, String::new()));
                find.edit = Some(InvalidEdit {
                    query: pattern,
                    error,
                });
                self.find = Some(find);
                false
            }
        };
        self.sync_find(context, reset)?;
        self.sync_panes(context)?;
        if self.find.as_ref().is_some_and(FindState::running) {
            context.request_poll()?;
        }
        Ok(())
    }

    /// Start the worker on `pattern`, creating the worker first when there is
    /// none, and return the phase the search starts in, or the fault of a
    /// query that does not compile. An empty query cancels the search.
    fn start_worker(
        &mut self,
        context: &mut dyn Context,
        mode: FindMode,
        pattern: &str,
    ) -> Result<std::result::Result<FindPhase, String>> {
        if !pattern.is_empty() && self.finder.is_none() {
            let wake = context.wake_handle(PollLifetime::Node)?;
            self.finder = Some(FindWorker::new(wake).map_err(|error| {
                Error::app(io::Error::new(
                    error.kind(),
                    format!("find worker: {error}"),
                ))
            })?);
        }
        let Some(worker) = &mut self.finder else {
            return Ok(Ok(FindPhase::Idle));
        };
        let started = worker.restart(
            self.current_dir.clone(),
            pattern,
            mode,
            self.view.walk_filter(),
            self.view.options().metadata,
        );
        Ok(started.map(|worker| {
            if pattern.is_empty() {
                FindPhase::Idle
            } else {
                FindPhase::Running { worker }
            }
        }))
    }

    /// Start the open search again when the worker no longer runs it, as
    /// for the search under a nested jump once a refresh or a forget moved
    /// the worker on. An invalid edit stays in the field.
    fn revive_find(&mut self, context: &mut dyn Context) -> Result<()> {
        let Some(find) = &self.find else {
            return Ok(());
        };
        let FindPhase::Running { worker } = find.phase else {
            return Ok(());
        };
        if self
            .finder
            .as_ref()
            .is_some_and(|finder| finder.generation() == worker)
        {
            return Ok(());
        }
        self.restart_valid_find(context)
    }

    /// Start the open search's last valid query again. An invalid edit stays
    /// in the field.
    fn restart_valid_find(&mut self, context: &mut dyn Context) -> Result<()> {
        let Some(find) = &self.find else {
            return Ok(());
        };
        let (pattern, edit) = (find.pattern.clone(), find.edit.clone());
        self.restart_find(context, pattern)?;
        if let Some(find) = &mut self.find {
            find.edit = edit;
        }
        self.sync_find(context, false)
    }

    /// Run the open find again, if there is one. The filesystem or the walk
    /// filter changed, so a cached fuzzy walk is stale.
    ///
    /// A search runs its last valid query again, under an invalid edit too.
    /// A jump ranks the listing again, and the search beneath it runs again
    /// as the jump closes, whatever its phase.
    pub(crate) fn rerun_find(&mut self, context: &mut dyn Context) -> Result<()> {
        let Some(find) = &self.find else {
            return Ok(());
        };
        let (query, mode) = (find.query().to_owned(), find.mode);
        let stale = self.finder.as_ref().map_or(0, FindWorker::generation);
        if let Some(worker) = &mut self.finder {
            worker.forget();
        }
        if mode != FindMode::Jump {
            return self.restart_valid_find(context);
        }
        if let Some(outer) = self.find.as_mut().and_then(|find| find.outer.as_mut())
            && !outer.pattern.is_empty()
        {
            // The forget moved the worker on, so the search restarts as
            // the jump closes.
            outer.phase = FindPhase::Running { worker: stale };
        }
        self.replace_find_pattern(context, &query, mode)
    }

    /// Close find, and let the worker drop the walk a fuzzy search cached.
    /// The place that find marked for a jump goes with it, so a jump that an
    /// open find makes reads the mark first.
    pub(super) fn cancel_find(&mut self) {
        self.find = None;
        self.jump_origin = None;
        if let Some(worker) = &mut self.finder {
            worker.forget();
        }
    }

    pub(super) fn leave_find(&mut self, context: &mut dyn Context) -> Result<()> {
        if self.restore_outer_find(context, None)? {
            return Ok(());
        }
        if self.find.is_none() {
            return Ok(());
        }
        self.cancel_find();
        self.focus_listing(context)?;
        self.sync_panes(context)?;
        context.with_widget_mut(
            self.nodes()?.current,
            |column: &mut ListingColumn, context| {
                column.reveal_selection(context);
                Ok(())
            },
        )?;
        // A flat listing waits while a find shows, and takes up its pages
        // again on the next poll.
        context.request_poll()
    }

    /// Close a jump over Find, optionally selecting its match in the source.
    fn restore_outer_find(
        &mut self,
        context: &mut dyn Context,
        selected: Option<PathBuf>,
    ) -> Result<bool> {
        let Some(mut outer) = self.find.as_mut().and_then(|find| find.outer.take()) else {
            return Ok(false);
        };
        if let Some(path) = selected
            && let Some(index) = outer
                .listing
                .entries
                .iter()
                .position(|entry| entry.path == path)
        {
            outer.selected = Some(index);
        }
        let nodes = self.nodes()?;
        switch_field_mode(context, nodes.find_field, outer.mode, outer.query())?;
        self.find = Some(*outer);
        context.set_focus(nodes.root)?;
        self.sync_find(context, true)?;
        self.sync_panes(context)?;
        // A refresh while the jump showed may have moved the worker on.
        self.revive_find(context)?;
        // A worker may have filled its bounded queue while the jump owned
        // the column, so resume draining even without another wake.
        context.request_poll()?;
        Ok(true)
    }

    /// Take the selected jump result, close the search, and select that entry
    /// in the restored listing, which takes the keys. The match then opens as
    /// the right key opens it there: a directory is entered, and a file's view
    /// takes the keys. Without a match, the listing only takes the keys.
    pub(super) fn commit_jump(&mut self, context: &mut dyn Context) -> Result<()> {
        let Some(find) = &self.find else {
            return Ok(());
        };
        if find.mode != FindMode::Jump {
            return Ok(());
        }
        let selected = selected_path(find);
        if !self.restore_outer_find(context, selected.clone())? {
            self.cancel_find();
            if let Some(path) = &selected {
                self.selected = self
                    .directory
                    .entries
                    .iter()
                    .position(|entry| &entry.path == path);
                if !self.flat() {
                    self.selection_moves = self.selection_moves.wrapping_add(1);
                }
            }
            self.focus_listing(context)?;
            if self.flat()
                && let Some(index) = self.selected
            {
                self.select_flat_index(context, index)?;
            } else {
                self.sync_panes(context)?;
            }
        }
        if selected.is_none() {
            return Ok(());
        }
        // The flat listing holds only files, so the right key gives the view
        // the keys there.
        if self.flat() {
            self.focus_view(context)
        } else {
            self.activate_selected(context)
        }
    }

    /// Update only the find pane. Streaming never reloads the selected view.
    pub(super) fn sync_find(&mut self, context: &mut dyn Context, reset: bool) -> Result<()> {
        let nodes = self.nodes()?;
        // An open find shows its results also when the layout hides the
        // listing.
        context.set_hidden(nodes.current, self.listing_hidden() || self.find.is_some())?;
        context.set_hidden(nodes.find, self.find.is_none())?;
        let Some(find) = &self.find else {
            return Ok(());
        };
        let status_text = find.status();
        let running = find.running();
        // Measure every prompt so switching modes never refits the column.
        // The status row leads with its spinner and a blank.
        let chrome_width = (canopy::text::width(&status_text) + 2).max(
            [GLOB_PROMPT, GREP_PROMPT, FUZZY_PROMPT, GO_PROMPT]
                .into_iter()
                .map(canopy::text::width)
                .max()
                .unwrap_or_default()
                + 1,
        );
        let placeholder = match find.mode {
            FindMode::Jump => NO_MATCHES_PLACEHOLDER,
            _ => EMPTY_RESULTS,
        };
        // A jump filters the current listing in place, so its rows keep the
        // listing's colors; glob and grep results use the results
        // presentation with relative paths.
        let in_place = find.mode == FindMode::Jump && find.outer.is_none();
        let refresh = find.results_refresh(reset);
        let published = (find.revision, find.listing.entries.len());
        // A query that does not compile reads red while the user fixes it.
        let invalid = find.error().is_some();
        context.with_widget_mut(nodes.find_results, |column: &mut ListingColumn, context| {
            column.set_in_place(in_place);
            column.show_results(
                context,
                ResultRows {
                    entries: &find.listing.entries,
                    positions: &find.positions,
                },
                find.selected,
                placeholder,
                refresh,
                chrome_width,
            );
            Ok(())
        })?;
        if let Some(find) = &mut self.find {
            find.published = Some(published);
        }
        context.update(nodes.find_status, |status: &mut SearchProgress| {
            status.set(status_text, running);
        })?;
        context.update(nodes.find_field, |field: &mut Input| {
            field.set_invalid(invalid);
        })?;
        self.sync_find_headings(context)
    }

    /// Apply the find worker's results, and return when to look again.
    ///
    /// A failure stops the find, so the next poll finds nothing running.
    pub(super) fn poll_find(&mut self, context: &mut dyn Context) -> Result<Option<Duration>> {
        if !self.find.as_ref().is_some_and(FindState::running) {
            return Ok(None);
        }
        let updates = self.finder.as_mut().map_or_else(Vec::new, FindWorker::poll);
        if let Err(error) = self.apply_find_updates(context, updates) {
            if let Some(find) = &mut self.find
                && find.running()
            {
                find.phase = FindPhase::Complete;
            }
            return Err(error);
        }
        // A worker that moved on no longer runs this search.
        self.revive_find(context)?;
        // Each worker update polls this widget at once. The status row turns
        // its spinner by itself while a slow read sends nothing.
        Ok(self
            .find
            .as_ref()
            .is_some_and(FindState::running)
            .then_some(FIND_INTERVAL))
    }

    /// Present one bounded batch from the find worker.
    fn apply_find_updates(
        &mut self,
        context: &mut dyn Context,
        updates: Vec<Update>,
    ) -> Result<()> {
        let Some(find) = &mut self.find else {
            return Ok(());
        };
        let was_selected = selected_path(find);
        let mut stopped = false;
        for update in updates {
            match update {
                Update::Entries(entries) => {
                    find.listing.entries.extend(entries);
                    if find.selected.is_none() && !find.listing.entries.is_empty() {
                        find.selected = Some(0);
                    }
                }
                Update::Ranked {
                    entries,
                    positions,
                    matched,
                } => find.rerank(entries, positions, matched),
                Update::Paused => {
                    find.phase = FindPhase::Paused;
                }
                Update::Finished { skipped, limited } => {
                    find.skipped = skipped;
                    find.phase = if limited {
                        FindPhase::Limited
                    } else {
                        FindPhase::Complete
                    };
                }
                Update::Stopped => {
                    stopped = true;
                    if find.running() {
                        find.phase = FindPhase::Faulted("the find worker stopped".into());
                    }
                }
            }
        }
        // A dead worker goes, and the next search starts a new one.
        if stopped {
            self.finder = None;
        }
        let Some(find) = &self.find else {
            return Ok(());
        };
        // A ranking can put another entry under the selection, and the
        // view follows it.
        let moved = was_selected != selected_path(find);
        if moved || (!find.running() && find.selected.is_none()) {
            self.sync_panes(context)
        } else {
            self.sync_find(context, false)
        }
    }
}

#[cfg(test)]
impl FileSelect {
    /// Stop the worker's search but keep the find running, so a test feeds
    /// it updates of its own.
    pub(super) fn hold_find(&mut self) {
        let Some(worker) = &mut self.finder else {
            return;
        };
        worker.forget();
        let generation = worker.generation();
        if let Some(find) = &mut self.find
            && find.running()
        {
            find.phase = FindPhase::Running { worker: generation };
        }
    }

    /// Return whether the open find's worker still runs its search.
    pub(super) fn find_running(&self) -> bool {
        self.find.as_ref().is_some_and(FindState::running)
    }
}

/// One browser find-navigation action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FindCommand {
    /// Accept the find result.
    Commit,
    /// Leave find mode.
    Leave,
}

impl FileSelect {
    /// Classify one find-navigation key.
    ///
    /// The browser takes these keys only while find is active and the
    /// browser root holds focus. Modifiers are ignored, matching the handler.
    pub(super) fn find_command(&self, key: Key, context: &dyn ViewContext) -> Option<FindCommand> {
        if self.find.is_none() || !context.is_focused() {
            return None;
        }
        Some(match key.key {
            KeyCode::Enter => FindCommand::Commit,
            KeyCode::Esc => FindCommand::Leave,
            _ => return None,
        })
    }

    /// Run the action of a find-navigation key.
    pub(super) fn run_find(
        &mut self,
        command: FindCommand,
        context: &mut dyn Context,
    ) -> Result<()> {
        match command {
            // Enter in find results selects the chosen one where it lives
            // and closes the search, opening nothing. Enter in jump results
            // opens the match as the field's Enter does.
            FindCommand::Commit => {
                if self
                    .find
                    .as_ref()
                    .is_some_and(|find| find.mode == FindMode::Jump)
                {
                    self.commit_jump(context)
                } else {
                    self.go_here(context)
                }
            }
            FindCommand::Leave => self.leave_find(context),
        }
    }
}

/// Return the path of the selected find row, if one is selected.
fn selected_path(find: &FindState) -> Option<PathBuf> {
    find.selected
        .and_then(|index| find.listing.entries.get(index))
        .map(|entry| entry.path.clone())
}

/// Return the prompt, icon, and semantic label the find field shows in `mode`.
fn field_chrome(mode: FindMode) -> (&'static str, &'static str, &'static str) {
    match mode {
        FindMode::Glob => (GLOB_PROMPT, "search", "Find glob"),
        FindMode::Grep => (GREP_PROMPT, "search", "Find rg"),
        FindMode::Fuzzy => (FUZZY_PROMPT, "search", "Find fuzzy"),
        FindMode::Jump => (GO_PROMPT, "corner-down-right", "Go to entry"),
    }
}

/// Build the find field: an `Input` whose edits, Enter, and Esc run the find
/// commands of the browser of `context`.
pub(super) fn find_field(context: &dyn Context) -> Child<Input> {
    let (prompt, icon, label) = field_chrome(FindMode::Glob);
    Input::new("")
        .with_prompt(prompt)
        .with_prompt_icon(Icon::new(icon))
        .with_label(label)
        .with_value_exposure(ValueExposure::Public)
        .with_on_change(FileSelect::callback_find_changed(context))
        .with_on_submit(FileSelect::callback_find_submit(context).without_value())
        .with_on_cancel(FileSelect::callback_close_find(context))
        .named("find_field")
}

/// Retune the find field for `mode`, keeping its caret unless the text
/// changes.
fn switch_field_mode(
    context: &mut dyn Context,
    field: NodeId,
    mode: FindMode,
    value: &str,
) -> Result<()> {
    let (prompt, icon, label) = field_chrome(mode);
    context.update(field, |field: &mut Input| {
        field.set_prompt(prompt);
        field.set_prompt_icon(Some(Icon::new(icon)));
        field.set_label(label);
        field.set_value(value);
    })
}

#[cfg(test)]
mod tests {
    use std::{fmt::Write as _, fs, path::Path};

    use canopy::{
        Widget,
        geom::{Point, Size},
        layout::{FrameMode, ScrollOp},
        style::{Color, themes},
        testing::harness::Harness,
    };
    use canopy_widgets::{scrollbar::ScrollbarGlyphs, view_search};
    use tempfile::{TempDir, tempdir};

    use super::*;
    use crate::{
        entry::{Entry, EntryKind},
        test_support::{browser, numbered_browser, test_tree},
    };

    fn assert_find_phase(
        harness: &mut Harness,
        progress: FindProgress,
        status: &str,
        footer: &str,
    ) {
        let nodes = harness.with_root_widget(|browser: &mut FileSelect| {
            let find = browser.find.as_ref().unwrap();
            assert_eq!(browser.find_state(), progress);
            assert_eq!(find.status(), status);
            assert_eq!(find.footer(), footer);
            browser.nodes.unwrap()
        });
        assert_eq!(
            harness.with_widget(nodes.find_status, |status: &mut SearchProgress| {
                status.running()
            }),
            progress == FindProgress::Running,
            "the spinner follows progress"
        );
        assert_eq!(
            harness.with_widget(nodes.find_field, |field: &mut Input| field.is_invalid()),
            progress == FindProgress::Invalid,
            "the field follows progress"
        );
    }

    #[test]
    fn find_phase_follows_restarts_and_worker_updates() -> anyhow::Result<()> {
        let fixture = tempdir()?;
        let root = fixture.path().join("root");
        fs::create_dir(&root)?;
        fs::write(root.join("alpha.txt"), "")?;
        let mut harness = harness(&root, 90)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.start_fuzzy(context)
        })?;
        assert_find_phase(&mut harness, FindProgress::Idle, "0 matches", "");

        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_find_fuzzy(context, "alpha".into())?;
            // The production update handler gets a deterministic batch;
            // worker scheduling cannot change the phase under this test.
            browser.hold_find();
            assert_eq!(browser.poll_find(context)?, Some(FIND_INTERVAL));
            Ok(())
        })?;
        assert_find_phase(&mut harness, FindProgress::Running, "0 matches", "");
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.apply_find_updates(
                context,
                vec![
                    Update::Ranked {
                        entries: browser.directory.entries.clone(),
                        positions: vec![Box::default()],
                        matched: 7,
                    },
                    Update::Paused,
                ],
            )?;
            assert_eq!(browser.poll_find(context)?, None);
            Ok(())
        })?;
        assert_find_phase(
            &mut harness,
            FindProgress::Paused,
            "7 matches · more as you type",
            "",
        );
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.apply_find_updates(
                context,
                vec![Update::Finished {
                    skipped: 2,
                    limited: false,
                }],
            )?;
            assert_eq!(browser.poll_find(context)?, None);
            Ok(())
        })?;
        assert_find_phase(
            &mut harness,
            FindProgress::Complete,
            "7 matches · 2 unreadable",
            "7 matches · 2 unreadable",
        );

        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_find_glob(context, "[".into())?;
            assert_eq!(browser.poll_find(context)?, None);
            let error = browser.find_submit(context).unwrap_err();
            assert!(error.to_string().contains("invalid glob"), "{error}");
            Ok(())
        })?;
        let fault = "invalid glob: unclosed character class; missing ']'";
        assert_find_phase(&mut harness, FindProgress::Invalid, fault, fault);
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_find_fuzzy(context, "alpha".into())?;
            browser.hold_find();
            Ok(())
        })?;
        assert_find_phase(&mut harness, FindProgress::Running, "0 matches", "");
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.apply_find_updates(
                context,
                vec![
                    Update::Entries(browser.directory.entries.clone()),
                    Update::Paused,
                    Update::Finished {
                        skipped: 1,
                        limited: true,
                    },
                ],
            )?;
            assert_eq!(browser.poll_find(context)?, None);
            Ok(())
        })?;
        let limited = "1 matches · limit reached · 1 unreadable";
        assert_find_phase(&mut harness, FindProgress::Limited, limited, limited);
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_find_fuzzy(context, String::new())
        })?;
        assert_find_phase(&mut harness, FindProgress::Idle, "0 matches", "");
        Ok(())
    }

    #[test]
    fn a_find_presentation_error_stops_polling_and_keeps_its_fault() -> anyhow::Result<()> {
        let root = tempdir()?;
        let mut harness = harness(root.path(), 90)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.start_find(context)?;
            // Keep the worker out of this presentation-failure test.
            browser.find = Some(FindState::new(FindMode::Glob, "*".into()));
            let nodes = browser.nodes.take();
            let error = browser.poll_find(context).unwrap_err();
            browser.nodes = nodes;
            assert!(matches!(error, Error::NotFound(ref name) if name == "browser panes"));
            assert_eq!(browser.find_state(), FindProgress::Complete);
            assert_eq!(browser.poll_find(context)?, None);
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn fuzzy_rows_highlight_the_letters_the_query_matched() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::create_dir_all(root.path().join("src"))?;
        fs::create_dir_all(root.path().join("docs"))?;
        fs::write(root.path().join("src/main.rs"), "")?;
        fs::write(root.path().join("docs/domain.md"), "")?;
        let mut harness = harness(root.path(), 90)?;
        harness.script(
            r#"
            file_select.set_find_fuzzy("main")
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
        "#,
        )?;
        harness.render()?;
        let (node, names) = harness.with_root_widget(|browser: &mut FileSelect| {
            let find = browser.find.as_ref().unwrap();
            (
                browser.nodes.unwrap().find_results,
                find.listing
                    .entries
                    .iter()
                    .map(|entry| entry.name.clone())
                    .collect::<Vec<_>>(),
            )
        });
        assert_eq!(names, ["src/main.rs", "docs/domain.md"]);
        let origin = harness
            .canopy
            .with_root_view(|view| view.view_of(node).unwrap().outer.tl);
        let cell = |column: usize, row: u32| -> anyhow::Result<_> {
            let point = Point {
                x: u32::try_from(origin.x)? + 1 + u32::try_from(column)?,
                y: u32::try_from(origin.y)? + row,
            };
            Ok(harness.buf().get(point).unwrap().clone())
        };
        let palette = themes::default_dark();
        let marked =
            |cell: &canopy::render::Cell| cell.style.attrs.bold && cell.style.attrs.underline;

        // "domain" holds "main" as a run, so those four letters are marked
        // and the rest of the path is not.
        for column in 0..14 {
            let shown = cell(column, 1)?;
            let expected = (7..11).contains(&column);
            assert_eq!(marked(&shown), expected, "column {column}: {shown:?}");
            if expected {
                assert_eq!(shown.style.fg, palette.yellow);
            }
        }
        // The selection takes the accent while the field has the keyboard,
        // and its letters keep the selection's own colour.
        let shown = cell(4, 0)?;
        assert!(marked(&shown), "{shown:?}");
        assert_eq!(shown.style.fg, palette.bg);
        assert_eq!(shown.style.bg, palette.accent);
        assert!(!marked(&cell(0, 0)?));

        // The results keep it when they take the keyboard.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.find_results(context)
        })?;
        harness.render()?;
        let shown = harness
            .buf()
            .get(Point {
                x: u32::try_from(origin.x)? + 5,
                y: u32::try_from(origin.y)?,
            })
            .unwrap()
            .clone();
        assert!(marked(&shown), "{shown:?}");
        assert_eq!(shown.style.fg, palette.bg);
        assert_eq!(shown.style.bg, palette.accent);
        Ok(())
    }

    #[test]
    fn highlights_follow_their_letters_into_a_trimmed_path() -> anyhow::Result<()> {
        check_trimmed_highlights("zq.txt")
    }

    #[test]
    fn highlights_follow_their_letters_in_a_name_that_ends_in_a_zero_width_space()
    -> anyhow::Result<()> {
        check_trimmed_highlights("zq.txt\u{200b}")
    }

    /// Find `zq` in a deep directory that holds only `name`, and check that
    /// the trimmed row marks those two letters and no others.
    fn check_trimmed_highlights(name: &str) -> anyhow::Result<()> {
        let root = tempdir()?;
        let deep = root.path().join("a".repeat(40));
        fs::create_dir_all(&deep)?;
        fs::write(deep.join(name), "")?;
        let mut harness = harness(root.path(), 60)?;
        harness.script(
            r#"
            file_select.set_find_fuzzy("zq")
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
        "#,
        )?;
        harness.render()?;
        let node = harness
            .with_root_widget(|browser: &mut FileSelect| browser.nodes.unwrap().find_results);
        let area = harness
            .canopy
            .with_root_view(|view| view.view_of(node).unwrap().outer);
        let cells: Vec<_> = (0..area.w)
            .map(|x| {
                harness
                    .buf()
                    .get(Point {
                        x: u32::try_from(area.tl.x).unwrap() + x,
                        y: u32::try_from(area.tl.y).unwrap(),
                    })
                    .unwrap()
                    .clone()
            })
            .collect();
        let row: String = cells.iter().map(|cell| cell.ch).collect();
        assert!(row.starts_with(" … "), "the path is trimmed: {row:?}");
        assert!(row.contains("/zq.txt"), "the name is shown: {row:?}");
        for cell in &cells {
            let marked = cell.style.attrs.bold && cell.style.attrs.underline;
            assert_eq!(marked, matches!(cell.ch, 'z' | 'q'), "{row:?}: {cell:?}");
        }
        Ok(())
    }

    #[test]
    fn a_ranking_keeps_the_top_row_or_follows_a_moved_selection() {
        let entries = |names: &[&str]| -> Vec<Entry> {
            names
                .iter()
                .map(|name| Entry {
                    name: (*name).to_owned(),
                    path: Path::new("/root").join(name),
                    kind: EntryKind::File,
                    metadata: None,
                })
                .collect()
        };
        let selected = |find: &FindState| {
            selected_path(find).and_then(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
        };
        let mut find = FindState::new(FindMode::Fuzzy, "q".into());

        find.rerank(entries(&["b", "c"]), Vec::new(), 7);
        assert_eq!(selected(&find).as_deref(), Some("b"));
        assert!(
            find.status().contains("7 matches"),
            "the count is every match"
        );

        // On the top row, the selection stays with the best match.
        find.rerank(entries(&["a", "b", "c"]), Vec::new(), 7);
        assert_eq!(selected(&find).as_deref(), Some("a"));

        // A moved selection follows its entry, and goes back to the top when
        // the ranking drops it.
        find.selected = Some(2);
        find.rerank(entries(&["c", "a", "b"]), Vec::new(), 7);
        assert_eq!(selected(&find).as_deref(), Some("c"));
        find.selected = Some(1);
        find.rerank(entries(&["c", "b"]), Vec::new(), 7);
        assert_eq!(selected(&find).as_deref(), Some("c"));
        find.rerank(Vec::new(), Vec::new(), 0);
        assert_eq!(find.selected, None);
    }

    #[test]
    fn the_find_field_takes_text_and_edits_and_leaves_chords_to_bindings() -> Result<()> {
        let mut harness = browser(test_tree(), 60, 12)?;
        harness.render()?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.start_find(context)?;
            let field = selector.nodes()?.find_field;
            for (spec, taken) in [
                ("a", true),
                ("enter", true),
                ("esc", true),
                ("home", true),
                ("backspace", true),
                ("f1", false),
                ("ctrl-a", false),
                ("alt-x", false),
            ] {
                let key = Key::parse_spec(spec)?;
                let accepts = context.with_widget_mut(field, |field: &mut Input, context| {
                    Ok(field.accepts_key(key, context))
                })?;
                assert_eq!(accepts, taken, "the field's claim on {spec}");
            }
            Ok(())
        })
    }

    fn harness(path: &Path, width: u32) -> anyhow::Result<Harness> {
        let mut harness = Harness::builder(FileSelect::new(path)?)
            .register::<FileSelect>()
            .size(width, 12)
            .script(
                "find",
                r#"
                canopy.keymap({
                    {key="f", description="Find", action=canopy.menu("find")},
                    {key="j", description="Next", action=command.file_select.select_by(1)},
                    {key="k", description="Previous", action=command.file_select.select_by(-1)},
                    {key="N", description="Next match", action=command.file_select.search_next(1)},
                    {key="ctrl-x", description="Clear", action="canopy.clear"},
                    {key="up", description="Up", action="canopy.nav.up"},
                    {key="down", description="Down", action="canopy.nav.down"},
                    {key="home", description="First", action="canopy.nav.first"},
                    {key="end", description="Last", action="canopy.nav.last"},
                    {key="esc", description="Back", action=command.file_select.cancel()},
                })
                canopy.keymap({mode="find",
                    {key="g", description="glob", action=command.file_select.start_find()},
                })
            "#,
            )
            .build()?;
        harness.render()?;
        Ok(harness)
    }

    #[test]
    fn find_chrome_bumps_the_shared_column_width_until_browsing_releases_it() -> anyhow::Result<()>
    {
        // Repeated navigation reads the parent too. Keep it inside the
        // fixture so this test never scans the shared system temp directory.
        let fixture = tempdir()?;
        let root = fixture.path().join("root");
        fs::create_dir_all(root.join("x"))?;
        let mut harness = harness(&root, 120)?;
        let nodes = harness.with_root_widget(|browser: &mut FileSelect| browser.nodes.unwrap());
        let width = |harness: &Harness, node| {
            harness
                .canopy
                .with_root_view(|view| view.view_of(node).unwrap().outer.w)
        };
        let original = width(&harness, nodes.current);
        harness.key('f')?;
        harness.key('g')?;
        harness.render()?;
        let bumped = width(&harness, nodes.find);
        assert!(harness.tbuf().contains_text("glob:"));
        assert!(harness.tbuf().contains_text("<no results>"));
        assert!(harness.tbuf().contains_text("0 matches"));
        assert!(!harness.tbuf().contains_text("Find: enter"));
        assert_eq!(harness.tbuf().lines().last().unwrap().trim(), "");
        assert!(bumped >= canopy::text::width(GLOB_PROMPT));
        assert!(bumped > original, "find makes room for its controls");
        harness.key(Key::parse_spec("Esc")?)?;
        harness.render()?;
        assert_eq!(
            width(&harness, nodes.current),
            bumped,
            "browsing keeps the find bump"
        );
        for _ in 0..4 {
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.reset(context)
            })?;
            harness.render()?;
            assert_eq!(
                width(&harness, nodes.current),
                bumped,
                "the usual hold spans four smaller listings"
            );
        }
        harness
            .with_root_widget_context(|browser: &mut FileSelect, context| browser.reset(context))?;
        harness.render()?;
        assert_eq!(
            width(&harness, nodes.current),
            original,
            "the fifth listing releases the shared bump"
        );
        harness.key('f')?;
        harness.key('g')?;
        harness.render()?;
        assert_eq!(width(&harness, nodes.find), bumped);
        Ok(())
    }

    #[test]
    fn the_field_trades_focus_emphasis_while_the_results_keep_the_accent() -> anyhow::Result<()> {
        let fixture = tempdir()?;
        let root = fixture.path().join("root");
        fs::create_dir_all(root.join("alpha"))?;
        let mut harness = harness(&root, 90)?;
        harness.script(
            r#"
            file_select.set_find_glob("*")
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
        "#,
        )?;
        let nodes = harness.with_root_widget(|browser: &mut FileSelect| browser.nodes.unwrap());
        let style = |harness: &Harness, node, x| {
            let origin = harness
                .canopy
                .with_root_view(|view| view.view_of(node).unwrap().outer.tl);
            harness
                .buf()
                .get(Point {
                    x: u32::try_from(origin.x).unwrap() + x,
                    y: u32::try_from(origin.y).unwrap(),
                })
                .unwrap()
                .style
        };
        harness.render()?;
        assert!(harness.tbuf().contains_text("glob: *"));
        assert_eq!(
            style(&harness, nodes.find_field, 1).fg,
            themes::default_dark().accent
        );
        assert!(style(&harness, nodes.find_field, 1).attrs.bold);
        assert_eq!(
            style(&harness, nodes.find_results, 1).bg,
            themes::default_dark().accent,
            "the selected result takes the accent while the field has the keyboard"
        );
        // Empty space at the end of the input participates in its focus cue.
        assert_eq!(
            style(&harness, nodes.find_field, 12).bg,
            themes::default_dark().element_bg
        );
        harness.key(Key::parse_spec("Enter")?)?;
        harness.render()?;
        assert_eq!(
            style(&harness, nodes.find_results, 1).bg,
            themes::default_dark().accent
        );
        assert_eq!(
            style(&harness, nodes.find_field, 1).fg,
            themes::default_dark().faint_fg
        );
        assert!(!style(&harness, nodes.find_field, 1).attrs.bold);
        assert_eq!(
            style(&harness, nodes.find_field, 12).bg,
            themes::default_dark().panel_bg
        );
        harness.key('f')?;
        harness.key('g')?;
        harness.render()?;
        assert_eq!(
            style(&harness, nodes.find_field, 1).fg,
            themes::default_dark().accent
        );
        assert_eq!(
            style(&harness, nodes.find_results, 1).bg,
            themes::default_dark().accent
        );
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
            "alpha"
        );
        Ok(())
    }

    #[test]
    fn up_and_down_move_the_results_while_the_find_field_keeps_focus() -> anyhow::Result<()> {
        let fixture = tempdir()?;
        let root = fixture.path().join("root");
        fs::create_dir_all(root.join("alpha"))?;
        fs::create_dir_all(root.join("beta"))?;
        let mut harness = harness(&root, 90)?;
        harness.key('f')?;
        harness.key('g')?;
        harness.script(
            r#"
            file_select.set_find_glob("*")
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
        "#,
        )?;
        let nodes = harness.with_root_widget(|browser: &mut FileSelect| browser.nodes.unwrap());
        let focused = |harness: &Harness| harness.canopy.with_root_view(|view| view.focused_node());
        let selected = |harness: &mut Harness| {
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name())
        };
        assert_eq!(focused(&harness), Some(nodes.find_field));
        let first = selected(&mut harness);

        harness.key(Key::parse_spec("Down")?)?;
        assert_ne!(
            selected(&mut harness),
            first,
            "down moves the results from the field"
        );
        assert_eq!(
            focused(&harness),
            Some(nodes.find_field),
            "the field keeps focus"
        );
        harness.key(Key::parse_spec("Up")?)?;
        assert_eq!(selected(&mut harness), first, "up moves the results back");
        assert_eq!(focused(&harness), Some(nodes.find_field));
        Ok(())
    }

    #[test]
    fn find_keyboard_edits_restarts_and_restores_the_directory() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::create_dir(root.path().join("nested"))?;
        fs::write(root.path().join("nested/first.rs"), "fn first() {}")?;
        fs::write(root.path().join("nested/second.rs"), "fn second() {}")?;
        fs::write(root.path().join("keep.txt"), "keep")?;
        let mut harness = harness(root.path(), 90)?;
        harness.script(r#"
            file_select.select_named("keep.txt")
            canopy.send_key("f"); canopy.send_key("g")
            canopy.assert(file_select.find_state() == "idle")
            for _, key in {"*", ".", "r", "s"} do canopy.send_key(key) end
            canopy.assert(file_select.find_glob() == "*.rs", "glob expected *.rs: " .. file_select.find_glob())
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
            canopy.assert(file_select.find_count() == 2)
            canopy.send_key("enter")
            file_select.select_named("nested/first.rs")
            canopy.send_key("f"); canopy.send_key("g")
            canopy.send_key("home")
            canopy.send_key("F")
            canopy.assert(file_select.find_glob() == "F*.rs", "F is text while editing: " .. file_select.find_glob())
            canopy.send_key("backspace")
            canopy.assert(file_select.find_glob() == "*.rs", "glob expected *.rs: " .. file_select.find_glob())
            canopy.send_key("ctrl-x")
            canopy.assert(file_select.find_count() == 0)
            canopy.assert(file_select.find_state() == "idle")
            canopy.send_key("[")
            canopy.assert(file_select.find_state() == "invalid")
            canopy.send_key("enter")
            canopy.send_key("f"); canopy.send_key("g")
            canopy.send_key("esc")
            canopy.assert(file_select.find_state() == "closed")
            canopy.assert(file_select.selected_name() == "keep.txt")
        "#)?;
        Ok(())
    }

    #[test]
    fn a_find_file_lands_in_its_parent_and_positions_bookmark_the_real_entry() -> anyhow::Result<()>
    {
        let root = tempdir()?;
        let nested = root.path().join("nested");
        fs::create_dir(&nested)?;
        fs::write(nested.join("file.txt"), "view this text")?;
        let mut harness = harness(root.path(), 90)?;
        harness.script(
            r#"
            canopy.send_key("f"); canopy.send_key("g")
            file_select.set_find_glob("*.txt")
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
        "#,
        )?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("view this text"));
        let position = harness.with_root_widget(|browser: &mut FileSelect| browser.position());
        assert_eq!(position.directory, fs::canonicalize(&nested)?);
        assert_eq!(position.selected.as_deref(), Some("file.txt"));
        // Enter in the field keeps the find open and gives the results the
        // keys.
        let nodes = harness.with_root_widget(|browser: &mut FileSelect| browser.nodes.unwrap());
        harness.key(Key::parse_spec("Enter")?)?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.find_state()),
            FindProgress::Complete
        );
        assert!(
            harness
                .canopy
                .with_root_view(|view| view.focused_node() == Some(nodes.root)),
            "the results take the keyboard"
        );
        // Enter in the results selects the match in its directory, and the
        // listing takes the keys.
        harness.key(Key::parse_spec("Enter")?)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            assert_eq!(browser.find_state(), FindProgress::Closed);
            assert_eq!(browser.current_name(), "nested");
            assert_eq!(browser.selected_name(), "file.txt");
            assert!(!browser.view_focused(context), "the listing keeps the keys");
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn enter_in_the_results_selects_a_directory_where_open_selected_enters_it() -> anyhow::Result<()>
    {
        let root = tempdir()?;
        fs::create_dir_all(root.path().join("outer/inner"))?;
        fs::write(root.path().join("outer/inner/leaf.txt"), "")?;
        let mut harness = harness(root.path(), 90)?;
        for (commit, current, selected) in [
            (
                "canopy.send_key(\"enter\"); canopy.send_key(\"enter\")",
                "outer",
                "inner",
            ),
            (
                "canopy.send_key(\"enter\"); file_select.open_selected()",
                "inner",
                "leaf.txt",
            ),
        ] {
            harness.script(&format!(
                r#"
                file_select.warp_to({root:?})
                canopy.send_key("f"); canopy.send_key("g")
                file_select.set_find_glob("inner")
                canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
                {commit}
                local commit = {commit:?}
                canopy.assert(file_select.find_state() == "closed", commit .. " should close the find")
                canopy.assert(file_select.current_name() == {current:?}, commit .. " lists {current}")
                canopy.assert(file_select.selected_name() == {selected:?}, commit .. " selects {selected}")
                canopy.assert(not file_select.view_focused(), "the listing keeps the keys")
            "#,
                root = root.path().display().to_string(),
            ))?;
        }
        Ok(())
    }

    #[test]
    fn streamed_rows_keep_scroll_focus_view_and_a_capped_width() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("view.txt"), "view line\n".repeat(100))?;
        let mut harness = harness(root.path(), 90)?;
        harness.script("file_select.start_find(); file_select.find_results()")?;
        // Feed a deterministic stream boundary so worker scheduling cannot
        // hide a recentering bug by finishing before the user scrolls.
        let append = |harness: &mut Harness, start, end| -> Result<()> {
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                let find = browser.find.as_mut().unwrap();
                find.listing.entries.extend((start..end).map(|n| Entry {
                    name: format!("deep/very-long-directory/子目录/file-{n:03}.txt"),
                    path: root.path().join("view.txt"),
                    kind: EntryKind::File,
                    metadata: None,
                }));
                find.selected = Some(15);
                browser.sync_find(context, false)
            })
        };
        append(&mut harness, 0, 30)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.sync_panes(context)
        })?;
        harness.render()?;
        let nodes = harness.with_root_widget(|browser: &mut FileSelect| browser.nodes.unwrap());
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            context.scroll_node(nodes.find_results, ScrollOp::To(Point { x: 0, y: 3 }))?;
            browser.scroll_view(context, 4)
        })?;
        harness.render()?;
        let before = harness
            .canopy
            .with_root_view(|view| view.view_of(nodes.find_results).unwrap().scroll);
        let view = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            Ok(browser.view_offset(context))
        })?;
        harness.key('f')?;
        harness.key('g')?;
        append(&mut harness, 30, 60)?;
        harness.render()?;
        assert!(
            harness
                .canopy
                .with_root_view(|view| view.focused_node() == Some(nodes.find_field)),
            "arrivals preserve glob focus"
        );
        // The query is empty here, so enter would cancel; the command moves
        // to the results the way a nonempty enter does.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.find_results(context)
        })?;
        assert!(
            harness
                .canopy
                .with_root_view(|view| view.focused_node() == Some(nodes.root)),
            "the results take the keyboard"
        );
        assert_eq!(
            harness
                .canopy
                .with_root_view(|view| view.view_of(nodes.find_results).unwrap().scroll),
            before
        );
        assert_eq!(
            harness.with_root_widget_context(|browser: &mut FileSelect, context| Ok(
                browser.view_offset(context)
            ))?,
            view
        );
        assert!(
            harness
                .canopy
                .with_root_view(|view| view.view_of(nodes.find).unwrap().outer.w)
                <= 30
        );
        assert!(
            harness.tbuf().lines().join("\n").contains("…"),
            "long paths trim on the left"
        );
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.equalsize(context)
        })?;
        harness.render()?;
        assert!(
            harness
                .canopy
                .with_root_view(|view| view.view_of(nodes.find).unwrap().outer.w)
                <= 30
        );
        for width in [120, 45, 12, 3, 1] {
            harness.canopy.set_screen_size(Size::new(width, 12))?;
            harness.render()?;
            assert!(
                harness
                    .canopy
                    .with_root_view(|view| view.view_of(nodes.find).unwrap().outer.w)
                    <= width / 3
            );
        }
        Ok(())
    }

    #[test]
    fn focus_and_selection_work_while_the_real_worker_streams() -> anyhow::Result<()> {
        let root = tempdir()?;
        for index in 0..1800 {
            fs::write(root.path().join(format!("file-{index:04}.txt")), "")?;
        }
        fs::write(root.path().join("only.rs"), "fn main() {}")?;
        let mut harness = harness(root.path(), 90)?;
        harness.script(r#"
            canopy.send_key("f"); canopy.send_key("g")
            file_select.set_find_glob("*.txt")
            canopy.send_key("enter")
            canopy.wait_for(function() return file_select.find_count() > 1 end, 2000)
            canopy.assert(file_select.find_state() == "running", "the bounded drain leaves a live search")
            canopy.send_key("end")
            canopy.send_key("f"); canopy.send_key("g")
            canopy.assert(file_select.find_glob() == "*.txt", "f g returns to the field without changing the pattern")
        "#).map_err(|error| anyhow::anyhow!("first streaming batch: {error}"))?;
        let selected = harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name());
        harness.script(&format!(r#"
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
            canopy.assert(file_select.selected_name() == {selected:?}, "arrivals leave selection alone")
            canopy.send_key("enter")
            canopy.send_key("up")
            canopy.assert(file_select.selected_name() ~= {selected:?}, "results remain navigable")
            canopy.send_key("f"); canopy.send_key("g")
            file_select.set_find_glob("*.rs")
            canopy.assert(file_select.find_count() == 0, "restart clears results synchronously")
        "#)).map_err(|error| anyhow::anyhow!("further streaming batches: {error}"))?;
        harness.script(r#"
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
            canopy.assert(file_select.find_count() == 1)
            canopy.assert(file_select.selected_name() == "only.rs", "old batches cannot leak into the new search")
            canopy.send_key("q")
            canopy.assert(file_select.find_glob() == "*.rsq", "focus remains in the field throughout streaming")
        "#).map_err(|error| anyhow::anyhow!("replacement search: {error}"))?;
        Ok(())
    }

    /// A grep search with its match view selected.
    struct MarkedView {
        /// Scratch tree, kept alive for the files under search.
        _root: TempDir,
        /// Harness with the match view selected.
        harness: Harness,
        /// Screen column of the divider carrying the view's track.
        divider: u32,
        /// Screen height in rows.
        height: u32,
    }

    /// Run a "needle" grep over a 100-line file with matches every 25 lines
    /// and select the file, so its view carries match marks.
    fn marked_grep_view() -> anyhow::Result<MarkedView> {
        let root = tempdir()?;
        let mut long = String::new();
        for line in 1..=100 {
            if line % 25 == 0 {
                writeln!(long, "needle {line}")?;
            } else {
                writeln!(long, "filler {line}")?;
            }
        }
        fs::write(root.path().join("long.txt"), &long)?;
        let mut harness = harness(root.path(), 90)?;
        harness.canopy.set_frame_mode(FrameMode::Glyphs);
        harness.script(
            r#"
            file_select.start_grep()
            file_select.set_find_grep("needle")
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
            file_select.select_named("long.txt")
        "#,
        )?;
        harness.render()?;
        // The divider right of the view pane carries its scrollbar track.
        let view = harness.with_root_widget(|browser: &mut FileSelect| browser.nodes.unwrap().view);
        let divider = u32::try_from(
            harness
                .canopy
                .with_root_view(|context| context.view_of(view).unwrap().outer.right()),
        )?;
        let height = u32::try_from(harness.tbuf().lines().len())?;
        Ok(MarkedView {
            _root: root,
            harness,
            divider,
            height,
        })
    }

    #[test]
    fn the_count_row_stays_pinned_below_the_scrolling_results() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::create_dir_all(root.path().join("deep/very-long-directory/subdir"))?;
        for n in 0..30 {
            fs::write(
                root.path()
                    .join(format!("deep/very-long-directory/subdir/file-{n:03}.txt")),
                "needle here\n",
            )?;
        }
        let mut harness = harness(root.path(), 90)?;
        harness.script(
            r#"
            file_select.start_grep()
            file_select.set_find_grep("needle")
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
        "#,
        )?;
        harness.render()?;
        let nodes = harness.with_root_widget(|browser: &mut FileSelect| browser.nodes.unwrap());
        let views = harness.canopy.with_root_view(|view| {
            let at = |node| view.view_of(node).map(|view| view.outer);
            (
                at(nodes.find),
                at(nodes.find_results),
                at(nodes.find_status),
            )
        });
        let (Some(find), Some(results), Some(status)) = views else {
            panic!("the find pane keeps its rows");
        };
        assert_eq!(
            (status.tl.y, status.h),
            (find.tl.y + i32::try_from(find.h)? - 1, 1),
            "the status row is one pinned row at the pane's bottom, got {status:?} in {find:?}"
        );
        assert_eq!(
            (results.tl.y, results.h),
            (find.tl.y + 1, find.h - 2),
            "the results take the space between the field and the status"
        );
        let status_line = |harness: &Harness| {
            harness
                .tbuf()
                .lines()
                .get(usize::try_from(status.tl.y).unwrap())
                .cloned()
                .unwrap_or_default()
        };
        assert!(
            status_line(&harness).contains("30 matches"),
            "the count shows before any scrolling"
        );
        // Scrolling the results to the bottom leaves the count in place.
        harness.with_root_widget_context(|_: &mut FileSelect, context| {
            context.scroll_node(
                nodes.find_results,
                ScrollOp::To(Point { x: 0, y: u32::MAX }),
            )?;
            Ok(())
        })?;
        harness.render()?;
        let top = usize::try_from(results.tl.y)?;
        let bottom = top + usize::try_from(results.h)?;
        assert!(
            harness.tbuf().lines()[top..bottom]
                .iter()
                .any(|row| row.contains("file-")),
            "matches fill the scrolled viewport"
        );
        assert!(
            status_line(&harness).contains("30 matches"),
            "the count stays pinned while results scroll, got {:?}",
            status_line(&harness)
        );
        Ok(())
    }

    #[test]
    fn scrolling_over_a_mark_keeps_the_match_color() -> anyhow::Result<()> {
        let marked = marked_grep_view()?;
        let mut harness = marked.harness;
        // The mark carries the full match yellow, the current match's
        // background, as its foreground, so it survives the block thumb glyph
        // on scroll-over.
        let mark = harness
            .canopy
            .style()
            .resolve(view_search::MARK)
            .fg
            .solid_color();
        let text_match = harness
            .canopy
            .style()
            .resolve(view_search::CURRENT)
            .bg
            .solid_color();
        let thumb = harness
            .canopy
            .style()
            .resolve("columns/thumb")
            .fg
            .solid_color();
        assert_eq!(mark, text_match, "the mark shows the match color");
        assert_ne!(mark, thumb, "the test needs the two colors apart");
        let (divider, height) = (marked.divider, marked.height);
        let column = |harness: &Harness| {
            (0..height)
                .filter_map(|y| {
                    harness
                        .buf()
                        .get(Point { x: divider, y })
                        .map(|cell| (cell.ch, cell.style.fg))
                })
                .collect::<Vec<_>>()
        };
        assert!(
            column(&harness)
                .iter()
                .any(|&(ch, fg)| ch == ScrollbarGlyphs::THIN.track_vertical && Some(fg) == mark),
            "matches mark the open track"
        );
        // Step the thumb down through the track: every mark-colored cell is
        // a thin mark or the thumb in the mark color, and the thumb crosses
        // at least one mark along the way.
        let mut crossed = false;
        for _ in 0..60 {
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.scroll_view(context, 1)
            })?;
            harness.render()?;
            for &(ch, fg) in &column(&harness) {
                if Some(fg) == mark {
                    assert!(
                        ch == ScrollbarGlyphs::THIN.track_vertical
                            || ch == ScrollbarGlyphs::THIN.thumb_vertical,
                        "a mark-colored cell is a mark or the thumb over one, got {ch:?}"
                    );
                    crossed |= ch == ScrollbarGlyphs::THIN.thumb_vertical;
                }
            }
        }
        assert!(crossed, "the thumb slides over a mark");
        Ok(())
    }

    #[test]
    fn grep_matches_mark_the_view_scrollbar() -> anyhow::Result<()> {
        let marked = marked_grep_view()?;
        let harness = marked.harness;
        // Marks share the divider glyph and read through color alone.
        let mark = harness
            .canopy
            .style()
            .resolve(view_search::MARK)
            .fg
            .solid_color();
        let column: Vec<Color> = (0..marked.height)
            .filter_map(|y| {
                harness
                    .buf()
                    .get(Point {
                        x: marked.divider,
                        y,
                    })
                    .map(|cell| cell.style.fg)
            })
            .collect();
        assert!(
            column.iter().filter(|&&fg| Some(fg) == mark).count() >= 3,
            "matches mark the view track, got {column:?}"
        );
        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn find_uses_listing_colors_and_stops_its_spinner() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::create_dir(root.path().join("folder"))?;
        fs::write(root.path().join("file.txt"), "")?;
        std::os::unix::fs::symlink("file.txt", root.path().join("link"))?;
        let mut harness = harness(root.path(), 90)?;
        harness.script(
            r#"
            file_select.set_find_glob("*")
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
            file_select.select_named("file.txt")
        "#,
        )?;
        harness.render()?;
        let (node, status, entries) = harness.with_root_widget(|browser: &mut FileSelect| {
            let find = browser.find.as_ref().unwrap();
            let nodes = browser.nodes.unwrap();
            (
                nodes.find_results,
                nodes.find_status,
                find.listing.entries.clone(),
            )
        });
        let spinning = harness.with_widget(status, |status: &mut SearchProgress| status.running());
        assert!(!spinning, "the status row stops its spinner");
        let origin = harness
            .canopy
            .with_root_view(|view| view.view_of(node).unwrap().outer.tl);
        for (name, color) in [
            ("folder", themes::default_dark().blue),
            ("link", themes::default_dark().cyan),
        ] {
            let row = entries.iter().position(|entry| entry.name == name).unwrap();
            let cell = harness
                .buf()
                .get(Point {
                    x: u32::try_from(origin.x)? + 1,
                    y: u32::try_from(origin.y)? + u32::try_from(row)?,
                })
                .unwrap();
            assert_eq!(
                cell.style.fg, color,
                "{name} uses the ordinary listing color"
            );
        }
        Ok(())
    }

    #[test]
    fn a_reopened_jump_reveals_its_selection_again() -> anyhow::Result<()> {
        let (_root, mut harness) = numbered_browser(60, 90, 12)?;
        let mut jump = || -> anyhow::Result<Point> {
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.close_find(context)?;
                browser.select_named(context, "file-050.txt".into())?;
                browser.start_jump(context)
            })?;
            harness.render()?;
            let results =
                harness.with_root_widget(|browser: &mut FileSelect| browser.nodes.unwrap());
            Ok(harness
                .canopy
                .with_root_view(|view| view.view_of(results.find_results).unwrap().scroll))
        };
        let first = jump()?;
        assert!(first.y > 0, "the selection lies below the first page");
        assert_eq!(jump()?, first);
        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn a_jump_uses_listing_colors() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::create_dir(root.path().join("folder"))?;
        fs::write(root.path().join("file.txt"), "")?;
        std::os::unix::fs::symlink("file.txt", root.path().join("link"))?;
        let mut harness = harness(root.path(), 90)?;
        harness.script(
            r#"
            file_select.select_named("file.txt")
            file_select.start_jump()
            "#,
        )?;
        harness.render()?;
        let (node, entries) = harness.with_root_widget(|browser: &mut FileSelect| {
            let find = browser.find.as_ref().unwrap();
            (
                browser.nodes.unwrap().find_results,
                find.listing.entries.clone(),
            )
        });
        let origin = harness
            .canopy
            .with_root_view(|view| view.view_of(node).unwrap().outer.tl);
        let cell = |name: &str| {
            let row = entries.iter().position(|entry| entry.name == name).unwrap();
            harness
                .buf()
                .get(Point {
                    x: u32::try_from(origin.x).unwrap() + 1,
                    y: u32::try_from(origin.y).unwrap() + u32::try_from(row).unwrap(),
                })
                .unwrap()
        };
        for (name, color) in [
            ("folder", themes::default_dark().blue),
            ("link", themes::default_dark().cyan),
        ] {
            assert_eq!(
                cell(name).style.fg,
                color,
                "{name} uses the ordinary listing color"
            );
        }
        let selected = cell("file.txt").style;
        assert_eq!(
            (selected.fg, selected.bg),
            (themes::default_dark().bg, themes::default_dark().accent),
            "the best match keeps the accent selection while the field has focus"
        );
        Ok(())
    }

    #[test]
    fn go_here_reveals_a_result_in_its_own_directory() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::create_dir(root.path().join("nested"))?;
        fs::create_dir(root.path().join("nested").join("inner"))?;
        fs::write(root.path().join("nested").join("deep.txt"), "text\n")?;
        fs::write(root.path().join("top.txt"), "text\n")?;
        let mut harness = harness(root.path(), 90)?;
        harness.script(
            r#"
            file_select.set_find_glob("**/*.txt")
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
            file_select.select_named("nested/deep.txt")
            file_select.go_here()
            "#,
        )?;
        harness.render()?;
        let (mode, directory, selected) = harness.with_root_widget(|browser: &mut FileSelect| {
            (
                browser.find_mode(),
                browser.current_dir().to_path_buf(),
                browser.selected_name(),
            )
        });
        assert_eq!(mode, None, "the search closes");
        assert_eq!(
            directory,
            fs::canonicalize(root.path().join("nested"))?,
            "the listing moves to the directory that holds the result"
        );
        assert_eq!(selected, "deep.txt", "the result is selected there");

        // A directory result reveals the directory in its parent listing.
        harness.script(
            r#"
            file_select.set_find_glob("inner")
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
            file_select.select_named("inner")
            file_select.go_here()
            "#,
        )?;
        let (directory, selected) = harness.with_root_widget(|browser: &mut FileSelect| {
            (browser.current_dir().to_path_buf(), browser.selected_name())
        });
        assert_eq!(directory, fs::canonicalize(root.path().join("nested"))?);
        assert_eq!(selected, "inner");
        Ok(())
    }

    #[test]
    fn grep_mode_lists_files_by_content_with_its_own_prompt() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("match.rs"), "fn needle() {}\n")?;
        fs::write(root.path().join("plain.rs"), "fn plain() {}\n")?;
        let mut harness = harness(root.path(), 90)?;
        harness.script(
            r#"
            canopy.assert(file_select.find_mode() == nil)
            file_select.start_grep()
            canopy.assert(file_select.find_mode() == "grep")
            canopy.assert(file_select.find_grep() == "")
            canopy.assert(file_select.find_glob() == "")
        "#,
        )?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("rg:"));
        assert!(!harness.tbuf().contains_text("glob:"));
        harness.script(
            r#"
            file_select.set_find_grep("needle")
            canopy.assert(file_select.find_grep() == "needle")
            canopy.assert(file_select.find_glob() == "")
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
            canopy.assert(file_select.find_count() == 1)
            canopy.assert(file_select.selected_name() == "match.rs")
            canopy.send_key("enter")
            canopy.send_key("esc")
            canopy.assert(file_select.find_mode() == nil)
        "#,
        )?;
        Ok(())
    }

    #[test]
    fn grep_reports_an_invalid_regex_without_results() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("match.txt"), "needle\n")?;
        let mut harness = harness(root.path(), 90)?;
        harness.script(
            r#"
            file_select.set_find_grep("(")
            canopy.assert(file_select.find_state() == "invalid")
            canopy.assert(file_select.find_count() == 0)
            canopy.assert(file_select.find_grep() == "(")
        "#,
        )?;
        Ok(())
    }

    #[test]
    fn an_invalid_regex_reads_red_and_enter_names_its_fault() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("match.txt"), "needle\n")?;
        let mut harness = harness(root.path(), 90)?;
        harness.script("file_select.start_grep()")?;
        harness.type_text("(")?;
        harness.render()?;
        let nodes = harness.with_root_widget(|browser: &mut FileSelect| browser.nodes.unwrap());
        let invalid = |harness: &mut Harness| {
            harness.with_widget(nodes.find_field, |field: &mut Input| field.is_invalid())
        };
        assert!(invalid(&mut harness), "the field marks the query");
        // The parser's report spans lines; the bar keeps only its fault.
        let screen = harness.tbuf().lines().join("\n");
        assert!(screen.contains("invalid regex: unclosed group"), "{screen}");
        assert!(!screen.contains("regex parse error"), "{screen}");

        harness.key(Key::parse_spec("Enter")?)?;
        let notice = harness
            .canopy
            .notices()
            .last()
            .map(|notice| notice.message.clone());
        assert_eq!(notice.as_deref(), Some("invalid regex: unclosed group"));
        assert_eq!(
            harness.canopy.with_root_view(|view| view.focused_node()),
            Some(nodes.find_field),
            "the field keeps focus for the fix"
        );

        harness.type_text("needle)")?;
        harness.script(
            r#"canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)"#,
        )?;
        assert!(!invalid(&mut harness), "a valid query clears the mark");
        Ok(())
    }

    #[test]
    fn nested_jump_preserves_the_filter_and_reset_clears_both_layers() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::create_dir(root.path().join("nested"))?;
        for name in ["nested/alpha.luau", "nested/beta.luau", "alpha.txt"] {
            fs::write(root.path().join(name), "text\n")?;
        }
        let mut harness = harness(root.path(), 90)?;
        harness.script(
            r#"
            file_select.set_flat(true)
            canopy.wait_for(function() return file_select.flat_state() == "complete" end, 2000)
            file_select.set_find_fuzzy(".luau")
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
            file_select.select_named("nested/beta.luau")
            file_select.set_jump("alpha")
            canopy.assert(file_select.find_count() == 1)
            canopy.assert(file_select.selected_name() == "nested/alpha.luau")
            canopy.send_key("Enter")
            canopy.assert(file_select.find_mode() == "fuzzy")
            canopy.assert(file_select.find_fuzzy() == ".luau")
            canopy.assert(file_select.find_count() == 2)
            canopy.assert(file_select.selected_name() == "nested/alpha.luau")

            file_select.set_jump("beta")
            file_select.close_find()
            canopy.assert(file_select.selected_name() == "nested/alpha.luau")
            canopy.assert(file_select.find_fuzzy() == ".luau")
            file_select.set_jump("beta")
            file_select.start_fuzzy()
            canopy.assert(file_select.find_mode() == "fuzzy")
            canopy.assert(file_select.find_fuzzy() == ".luau")
            file_select.set_jump("beta")
        "#,
        )?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.reset_baseline(context)?;
            assert!(
                browser.find.is_none(),
                "reset clears the jump and outer filter"
            );
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn nested_jump_holds_a_snapshot_and_resumes_the_outer_worker() -> anyhow::Result<()> {
        let root = tempdir()?;
        for index in 0..513 {
            fs::write(root.path().join(format!("file-{index:03}.luau")), "")?;
        }
        let mut harness = harness(root.path(), 90)?;
        // Stay within one UI turn so the recursive worker cannot publish any
        // results before the jump captures the currently empty column.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_find_glob(context, "*.luau".into())?;
            browser.start_jump(context)?;
            browser.set_jump(context, "file".into())?;
            assert_eq!(
                browser.find_count(),
                0,
                "jump must not fall back to the directory"
            );
            Ok(())
        })?;
        harness.render()?;
        harness.script(
            r#"
            file_select.set_jump("")
            canopy.assert(file_select.find_count() == 0, "query edits keep the same snapshot")
            file_select.close_find()
            canopy.assert(file_select.find_glob() == "*.luau")
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 3000)
            canopy.assert(file_select.find_count() == 513, "closing the jump resumes queued batches")
            file_select.set_jump("000")
            file_select.set_find_grep("new query")
            canopy.assert(file_select.find_mode() == "grep")
            file_select.close_find()
            canopy.assert(file_select.find_state() == "closed", "a new filter discards the old layers")
        "#,
        )?;
        Ok(())
    }

    #[test]
    fn switching_fields_starts_a_new_search() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("needle.txt"), "needle\n")?;
        let mut harness = harness(root.path(), 90)?;
        harness.script(
            r#"
            file_select.set_find_grep("needle")
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
            canopy.assert(file_select.find_count() == 1)
            file_select.start_find()
            canopy.assert(file_select.find_mode() == "glob")
            canopy.assert(file_select.find_glob() == "", "a different field starts empty")
            canopy.assert(file_select.find_state() == "idle")
            file_select.start_grep()
            canopy.assert(file_select.find_mode() == "grep")
            canopy.assert(file_select.find_grep() == "", "switching back starts empty too")
            canopy.assert(file_select.find_state() == "idle")
        "#,
        )?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("rg:"));
        // The open field keeps its query when the same field opens again.
        harness.script(
            r#"
            file_select.set_find_grep("needle")
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
            file_select.start_grep()
            canopy.assert(file_select.find_grep() == "needle", "the open field keeps its query")
        "#,
        )?;
        Ok(())
    }

    #[test]
    fn enter_on_an_empty_field_cancels_find() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("needle.txt"), "needle\n")?;
        let mut harness = harness(root.path(), 90)?;
        for open in ["file_select.start_find()", "file_select.start_grep()"] {
            harness.script(open)?;
            harness.key(Key::parse_spec("Enter")?)?;
            harness.with_root_widget(|browser: &mut FileSelect| {
                assert_eq!(
                    browser.find_mode(),
                    None,
                    "enter on an empty field cancels: {open}"
                );
            });
        }
        Ok(())
    }

    #[test]
    fn grep_selection_starts_the_view_three_rows_above_the_match() -> anyhow::Result<()> {
        let root = tempdir()?;
        let mut body = (1..=100)
            .map(|n| format!("line {n:03}"))
            .collect::<Vec<_>>();
        body[49] = "needle here".into();
        fs::write(root.path().join("tall.txt"), body.join("\n") + "\n")?;
        let mut harness = harness(root.path(), 90)?;
        harness.canopy.set_frame_mode(FrameMode::Glyphs);
        harness.script(
            r#"
            file_select.set_find_grep("needle")
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
            canopy.assert(file_select.find_count() == 1)
            canopy.assert(file_select.search_matches() == 1)
        "#,
        )?;
        // The reveal queues behind layout, so settle a frame before reading
        // the scroll position.
        harness.render()?;
        harness.script(
            r#"
            canopy.assert(file_select.view_offset() == 46, "row 49 sits three below the top; got " .. tostring(file_select.view_offset()))
        "#,
        )?;
        Ok(())
    }

    #[test]
    fn grep_selection_drives_the_one_view_highlighter() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("two.txt"), "needle and Needle\n")?;
        fs::write(root.path().join("one.txt"), "a needle here\nneedle again\n")?;
        fs::write(root.path().join("three.txt"), "NEEDLE\n")?;
        let mut harness = harness(root.path(), 90)?;
        harness.script(
            r#"
            file_select.set_find_grep("needle")
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
            canopy.assert(file_select.find_count() == 3, "a lowercase expression ignores case")
            file_select.select_named("two.txt")
            canopy.assert(file_select.search_matches() == 2, "the highlights ignore case alike")
            file_select.select_named("one.txt")
            canopy.assert(file_select.search_matches() == 2, "moving retargets the highlights")
            canopy.assert(file_select.search_position() == 1)
            file_select.find_results()
            canopy.send_key("N")
            canopy.assert(file_select.search_position() == 2, "N jumps to the next match")
            canopy.send_key("N")
            canopy.assert(file_select.search_position() == 1, "view matches wrap")
            file_select.set_find_grep("Ne+dle")
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
            canopy.assert(file_select.find_count() == 1, "the expression lists its own matches")
            canopy.assert(file_select.search_matches() == 1, "the expression highlights its own match")
        "#,
        )?;
        // The ripgrep query is the view search, so the bar holds it too.
        harness.render()?;
        assert!(
            harness.tbuf().contains_text("/ Ne+dle"),
            "the query should show in the search bar"
        );
        harness.script(
            r#"
            file_select.set_find_glob("*.txt")
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
            file_select.select_named("two.txt")
            canopy.assert(file_select.search_matches() == 1, "the query outlives the mode switch")
            file_select.clear_search()
            canopy.assert(file_select.search_matches() == 0, "clearing drops the view highlights")
        "#,
        )?;
        Ok(())
    }

    /// Turn the harness until the open find no longer runs.
    fn settle(harness: &mut Harness) -> anyhow::Result<()> {
        harness.wait_until(Duration::from_secs(5), |harness| {
            Ok(!harness.with_root_widget(|browser: &mut FileSelect| browser.find_running()))
        })?;
        Ok(())
    }

    #[test]
    fn a_refresh_under_a_nested_jump_runs_the_outer_search_as_the_jump_closes() -> anyhow::Result<()>
    {
        let root = tempdir()?;
        fs::write(root.path().join("one.txt"), "")?;
        let mut harness = harness(root.path(), 90)?;
        // One turn: the outer search runs as the jump opens over it.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_find_glob(context, "*.txt".into())?;
            browser.start_jump(context)?;
            fs::write(root.path().join("two.txt"), "").map_err(Error::app)?;
            browser.refresh(context)?;
            browser.close_find(context)
        })?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.find_mode()),
            Some(FindMode::Glob)
        );
        settle(&mut harness)?;
        harness.with_root_widget(|browser: &mut FileSelect| {
            assert_eq!(
                browser.find_state(),
                FindProgress::Complete,
                "the spinner stops"
            );
            assert_eq!(
                browser.find_count(),
                2,
                "the outer search sees the new file"
            );
        });
        Ok(())
    }

    #[test]
    fn a_refresh_under_a_jump_reruns_a_finished_outer_search_as_the_jump_closes()
    -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("one.txt"), "")?;
        let mut harness = harness(root.path(), 90)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_find_glob(context, "*.txt".into())
        })?;
        settle(&mut harness)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            assert_eq!(browser.find_state(), FindProgress::Complete);
            browser.start_jump(context)?;
            fs::write(root.path().join("two.txt"), "").map_err(Error::app)?;
            browser.refresh(context)?;
            browser.close_find(context)
        })?;
        settle(&mut harness)?;
        harness.with_root_widget(|browser: &mut FileSelect| {
            assert_eq!(browser.find_mode(), Some(FindMode::Glob));
            assert_eq!(
                browser.find_count(),
                2,
                "the outer search sees the new file"
            );
        });
        Ok(())
    }

    #[test]
    fn a_refresh_under_an_invalid_edit_reruns_the_last_valid_search() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("one.txt"), "")?;
        let mut harness = harness(root.path(), 90)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_find_glob(context, "*.txt".into())
        })?;
        settle(&mut harness)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_find_glob(context, "[".into())?;
            fs::write(root.path().join("two.txt"), "").map_err(Error::app)?;
            browser.refresh(context)
        })?;
        settle(&mut harness)?;
        harness.with_root_widget(|browser: &mut FileSelect| {
            assert_eq!(browser.find_state(), FindProgress::Invalid);
            assert_eq!(browser.find_glob(), "[", "the field keeps the edit");
            assert_eq!(browser.find_count(), 2, "the valid search ran again");
        });
        Ok(())
    }

    #[test]
    fn a_refresh_command_reruns_a_find_whatever_the_listing_shows() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::create_dir(root.path().join("sub"))?;
        fs::write(root.path().join("one.txt"), "")?;
        let mut harness = harness(root.path(), 90)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_find_glob(context, "*.txt".into())
        })?;
        settle(&mut harness)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            // The current listing's names stay as they were.
            fs::write(root.path().join("sub/two.txt"), "").map_err(Error::app)?;
            browser.refresh(context)
        })?;
        settle(&mut harness)?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.find_count()),
            2,
            "the recursive search sees the new file"
        );
        Ok(())
    }

    /// The current listing with each entry's metadata set by `metadata`.
    fn with_metadata(
        browser: &FileSelect,
        metadata: impl Fn(&Entry) -> crate::entry::EntryMetadata,
    ) -> Listing {
        let mut listing = (*browser.directory).clone();
        for entry in &mut listing.entries {
            entry.metadata = Some(metadata(entry));
        }
        listing
    }

    #[test]
    fn a_metadata_change_keeps_a_search_and_a_content_change_reruns_a_grep() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("match.rs"), "needle\n")?;
        fs::write(root.path().join("plain.rs"), "plain\n")?;
        let mut harness = harness(root.path(), 90)?;
        let mode_only = |entry: &Entry| crate::entry::EntryMetadata {
            len: 0,
            modified: None,
            created: None,
            mode: Some(u32::from(entry.name.len() == 7)),
            lines: None,
        };
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_find_glob(context, "*.rs".into())
        })?;
        settle(&mut harness)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            let generation = browser.finder.as_ref().map(FindWorker::generation);
            let listing = with_metadata(browser, mode_only);
            browser.refresh_listing(context, listing, crate::navigate::RefreshCause::Watch)?;
            assert_eq!(
                browser.finder.as_ref().map(FindWorker::generation),
                generation,
                "a metadata change keeps the glob"
            );
            assert_eq!(browser.find_count(), 2);
            Ok(())
        })?;

        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_find_grep(context, "needle".into())
        })?;
        settle(&mut harness)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            assert_eq!(browser.find_count(), 1);
            let generation = browser.finder.as_ref().map(FindWorker::generation);
            let listing = with_metadata(browser, mode_only);
            browser.refresh_listing(context, listing, crate::navigate::RefreshCause::Watch)?;
            assert_eq!(
                browser.finder.as_ref().map(FindWorker::generation),
                generation,
                "permissions keep the grep"
            );
            Ok(())
        })?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            fs::write(root.path().join("plain.rs"), "needle too\n").map_err(Error::app)?;
            let listing = with_metadata(browser, |entry| crate::entry::EntryMetadata {
                len: u64::from(entry.name == "plain.rs"),
                ..mode_only(entry)
            });
            browser.refresh_listing(context, listing, crate::navigate::RefreshCause::Watch)
        })?;
        settle(&mut harness)?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.find_count()),
            2,
            "a content change reruns the grep"
        );
        Ok(())
    }

    #[test]
    fn a_refresh_under_find_keeps_the_selected_entry() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("b.txt"), "")?;
        let mut harness = harness(root.path(), 90)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "b.txt".into())?;
            browser.set_find_glob(context, "*.txt".into())?;
            fs::write(root.path().join("a.txt"), "").map_err(Error::app)?;
            browser.refresh(context)?;
            browser.close_find(context)
        })?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
            "b.txt"
        );
        Ok(())
    }

    #[test]
    fn a_new_order_under_find_keeps_the_selected_entry() -> anyhow::Result<()> {
        let root = tempdir()?;
        for name in ["a.txt", "b.txt"] {
            fs::write(root.path().join(name), "")?;
        }
        let mut harness = harness(root.path(), 90)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "b.txt".into())?;
            browser.set_find_glob(context, "a*".into())?;
            browser.set_order(context, crate::Order::Size)?;
            browser.close_find(context)
        })?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
            "b.txt"
        );
        Ok(())
    }

    #[test]
    fn an_invalid_edit_keeps_the_running_search() -> anyhow::Result<()> {
        let root = tempdir()?;
        for name in ["a.txt", "b.txt"] {
            fs::write(root.path().join(name), "")?;
        }
        let mut harness = harness(root.path(), 90)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_find_glob(context, "*.txt".into())?;
            browser.set_find_glob(context, "[".into())
        })?;
        settle(&mut harness)?;
        harness.with_root_widget(|browser: &mut FileSelect| {
            assert_eq!(browser.find_state(), FindProgress::Invalid);
            assert_eq!(browser.find_glob(), "[", "the field keeps the edit");
            assert_eq!(browser.find_count(), 2, "the valid search finished");
            let find = browser.find.as_ref().unwrap();
            assert_eq!(find.pattern, "*.txt");
            assert_eq!(find.phase, FindPhase::Complete);
        });
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_find_glob(context, "a*".into())
        })?;
        settle(&mut harness)?;
        harness.with_root_widget(|browser: &mut FileSelect| {
            assert_eq!(browser.find_state(), FindProgress::Complete);
            assert_eq!(browser.find_count(), 1);
        });
        Ok(())
    }

    #[test]
    fn a_dead_worker_faults_the_find_and_the_next_query_starts_another() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("a.txt"), "")?;
        let mut harness = harness(root.path(), 90)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_find_glob(context, "*.txt".into())
        })?;
        settle(&mut harness)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.finder.as_ref().unwrap().panic_next();
            browser.set_find_glob(context, "a*".into())
        })?;
        settle(&mut harness)?;
        harness.with_root_widget(|browser: &mut FileSelect| {
            assert_eq!(browser.find_state(), FindProgress::Faulted);
            assert!(browser.finder.is_none(), "the dead worker goes");
            assert_eq!(
                browser.find.as_ref().unwrap().footer(),
                "the find worker stopped"
            );
        });
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_find_glob(context, "*.txt".into())
        })?;
        settle(&mut harness)?;
        harness.with_root_widget(|browser: &mut FileSelect| {
            assert_eq!(browser.find_state(), FindProgress::Complete);
            assert_eq!(browser.find_count(), 1);
        });
        Ok(())
    }

    #[test]
    fn a_shorter_snapshot_or_a_reordered_ranking_replaces_the_rows() -> anyhow::Result<()> {
        let root = tempdir()?;
        for name in ["a.txt", "b.txt", "c.txt"] {
            fs::write(root.path().join(name), "")?;
        }
        let mut harness = harness(root.path(), 90)?;
        let rows = |harness: &mut Harness| {
            let node = harness
                .with_root_widget(|browser: &mut FileSelect| browser.nodes.unwrap().find_results);
            harness.with_widget(node, |column: &mut ListingColumn| column.shown_rows())
        };
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.start_find(context)?;
            let mut find = FindState::new(FindMode::Glob, "*".into());
            find.listing.entries.clone_from(&browser.directory.entries);
            find.selected = Some(0);
            browser.find = Some(find);
            browser.sync_find(context, true)?;
            // The same revision, with fewer rows.
            browser.find.as_mut().unwrap().listing.entries.truncate(1);
            browser.sync_find(context, false)
        })?;
        assert_eq!(rows(&mut harness), (vec!["a.txt".to_owned()], Some(0)));

        // A ranking of the same length in another order: the moved
        // selection follows its entry.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            let mut entries = browser.directory.entries.clone();
            let find = browser.find.as_mut().unwrap();
            find.listing.entries.clone_from(&entries);
            find.selected = Some(2);
            browser.sync_find(context, false)?;
            entries.reverse();
            browser.apply_find_updates(
                context,
                vec![Update::Ranked {
                    positions: vec![Box::default(); entries.len()],
                    entries,
                    matched: 3,
                }],
            )
        })?;
        assert_eq!(
            rows(&mut harness),
            (
                vec!["c.txt".to_owned(), "b.txt".to_owned(), "a.txt".to_owned()],
                Some(0)
            ),
            "c.txt stays selected"
        );
        Ok(())
    }

    #[test]
    fn a_cancelled_find_leaves_no_jump_origin_and_a_nested_jump_keeps_it() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::create_dir(root.path().join("d"))?;
        for name in ["a.txt", "b.txt"] {
            fs::write(root.path().join(name), "")?;
        }
        let mut harness = harness(root.path(), 90)?;
        let directory = fs::canonicalize(root.path().join("d"))?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "a.txt".into())?;
            browser.set_find_glob(context, "*.txt".into())?;
            // A jump over the find keeps its mark as it opens and closes.
            browser.start_jump(context)?;
            browser.close_find(context)?;
            assert!(
                browser.jump_origin.is_some(),
                "the nested jump keeps the mark"
            );
            browser.close_find(context)?;
            assert!(browser.jump_origin.is_none(), "the cancel drops it");
            // A later jump starts from where the browser stands then.
            browser.select_named(context, "b.txt".into())?;
            browser.jump_to(context, &directory, None)?;
            browser.back(context)?;
            assert_eq!(browser.selected_name(), "b.txt");
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn a_find_that_ends_in_a_move_leaves_no_jump_origin() -> anyhow::Result<()> {
        /// A move that closes the find of `browser` over the directory.
        type Move = fn(&mut FileSelect, &mut dyn Context, &Path) -> Result<()>;
        let moves: [(&str, Move); 2] = [
            ("a jump that opens its match", |browser, context, _| {
                browser.set_jump(context, "a.txt".into())?;
                browser.commit_jump(context)?;
                browser.exit_view(context)
            }),
            ("a move past the find", |browser, context, directory| {
                browser.set_find_glob(context, "*.txt".into())?;
                browser.go_to(context, directory, None)
            }),
        ];
        for (label, leave) in moves {
            let root = tempdir()?;
            fs::create_dir(root.path().join("d"))?;
            for name in ["a.txt", "b.txt", "c.txt"] {
                fs::write(root.path().join(name), "")?;
            }
            let mut harness = harness(root.path(), 90)?;
            let directory = fs::canonicalize(root.path())?;
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.select_named(context, "c.txt".into())?;
                leave(browser, context, &directory)?;
                assert!(browser.find.is_none(), "{label} closes the find");
                // A later jump starts from where the browser stands then.
                browser.select_named(context, "b.txt".into())?;
                browser.jump_to(context, &directory.join("d"), None)?;
                browser.back(context)?;
                assert_eq!(browser.selected_name(), "b.txt", "{label}");
                Ok(())
            })?;
        }
        Ok(())
    }

    /// One step of the find model.
    #[derive(Clone, Debug)]
    enum Step {
        /// Run a glob.
        Glob(&'static str),
        /// Run a grep.
        Grep(&'static str),
        /// Run a fuzzy search.
        Fuzzy(&'static str),
        /// Open a jump, or edit its query.
        Jump(&'static str),
        /// Close the jump, or the find.
        Close,
        /// Add a file, then refresh.
        Add(u8),
        /// Remove a file, then refresh.
        Remove(u8),
        /// Turn the harness until the find settles.
        Settle,
    }

    fn step() -> impl proptest::strategy::Strategy<Value = Step> {
        use proptest::prelude::*;
        prop_oneof![
            prop::sample::select(vec!["*.txt", "a*", "["]).prop_map(Step::Glob),
            prop::sample::select(vec!["x", "("]).prop_map(Step::Grep),
            prop::sample::select(vec!["a", "t"]).prop_map(Step::Fuzzy),
            prop::sample::select(vec!["", "a"]).prop_map(Step::Jump),
            Just(Step::Close),
            (0..4u8).prop_map(Step::Add),
            (0..4u8).prop_map(Step::Remove),
            Just(Step::Settle),
        ]
    }

    /// Run `steps`, check the session after each, and check that once every
    /// jump closes, the search settles on what the directory holds.
    fn find_session(steps: &[Step]) -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("a0.txt"), "x")?;
        let mut harness = harness(root.path(), 90)?;
        let file = |index: u8| root.path().join(format!("a{index}.txt"));
        for step in steps {
            harness.with_root_widget_context(|browser: &mut FileSelect, context| match step {
                Step::Glob(pattern) => browser.set_find_glob(context, (*pattern).into()),
                Step::Grep(pattern) => browser.set_find_grep(context, (*pattern).into()),
                Step::Fuzzy(pattern) => browser.set_find_fuzzy(context, (*pattern).into()),
                Step::Jump(pattern) => {
                    if browser.find_mode() != Some(FindMode::Jump) {
                        browser.start_jump(context)?;
                    }
                    browser.set_jump(context, (*pattern).into())
                }
                Step::Close => browser.close_find(context),
                Step::Add(index) => {
                    fs::write(file(*index), "x").map_err(Error::app)?;
                    browser.refresh(context)
                }
                Step::Remove(index) => {
                    let _ = fs::remove_file(file(*index));
                    browser.refresh(context)
                }
                Step::Settle => Ok(()),
            })?;
            if matches!(step, Step::Settle) {
                settle(&mut harness)?;
            }
            harness
                .with_root_widget(|browser: &mut FileSelect| {
                    browser.find.as_ref().map_or(Ok(()), FindState::check)
                })
                .map_err(|error| anyhow::anyhow!("after {step:?}: {error}"))?;
        }
        // Every jump closes, and the search beneath settles.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            if browser.find_mode() == Some(FindMode::Jump) {
                browser.close_find(context)?;
            }
            Ok(())
        })?;
        settle(&mut harness)?;
        let files = fs::read_dir(root.path())?.count();
        harness.with_root_widget(|browser: &mut FileSelect| {
            let Some(find) = &browser.find else {
                return Ok(());
            };
            anyhow::ensure!(
                browser.find_state() != FindProgress::Running,
                "the find settles, at {:?}",
                find.phase
            );
            // An invalid edit leaves the last valid search running beneath.
            if find.mode == FindMode::Glob && find.pattern == "*.txt" {
                anyhow::ensure!(
                    browser.find_count() == files,
                    "the glob finds {} of {files} files",
                    browser.find_count()
                );
            }
            Ok(())
        })
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config {
            cases: 6,
            rng_seed: proptest::test_runner::RngSeed::Fixed(0x00f1_4d00),
            ..proptest::test_runner::Config::default()
        })]

        #[test]
        fn find_keys_jumps_and_directory_changes_keep_the_session(
            steps in proptest::collection::vec(step(), 1..10),
        ) {
            find_session(&steps)
                .map_err(|error| proptest::test_runner::TestCaseError::fail(format!("{error:?}")))?;
        }
    }
}
