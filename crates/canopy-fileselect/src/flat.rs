//! Filesystem adapter for Canopy's provider-ordered paging controller.
//!
//! The pager is the authority on paging, and the scan state that
//! automation reads derives from it:
//!
//! | Pager | Also | Scan state |
//! | --- | --- | --- |
//! | `Loading`, not a refresh | | `loading` |
//! | `Failed` | | `failed` |
//! | `Stalled` | | `stalled` |
//! | `Idle` | rows skipped | `partial` |
//! | `Idle` | more pages | `ready` |
//! | `Idle` | | `complete` |
//!
//! A restart clears what the last listing skipped and any pending refresh.
//! The watch filter keeps its ignore rules fresh, and moves a shared rules
//! generation on when an ignore file changes, which makes the worker mark
//! its rows again.

use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use canopy::{
    Context,
    error::{Error, Result},
    geom::Point,
    input::mouse,
    layout::ScrollOp,
    runtime::{NoticePost, PollLifetime},
};
use canopy_widgets::paged::{
    Capabilities, Direction, Page as ListPage, Paged, ScrollKind, Status, Token,
};

use crate::{
    FileSelect,
    entry::{Entry, Listing, Order},
    flat_worker::{FlatWorker, Options, PAGE_SIZE, Page},
    listing::ListingColumn,
};

const WINDOW_SIZE: usize = PAGE_SIZE * 4;
const PREFETCH: usize = 48;
const REFRESH_INTERVAL: Duration = Duration::from_secs(2);

/// Filesystem worker and refresh policy. Canopy owns rows, cursors, selection,
/// pending navigation, request identities, and eviction.
pub(crate) struct Flat {
    worker: FlatWorker,
    pub(crate) root: PathBuf,
    pub(crate) pager: Paged<Entry, PathBuf, PathBuf>,
    active: Option<Token>,
    refreshing: bool,
    skipped: usize,
    next_refresh: Instant,
    /// The host's watch of the root's tree, when the host watches.
    pub(crate) feed: Option<crate::feed::Watching>,
    /// Whether the host reported a change the listing has not refreshed for.
    stale: bool,
    /// The generation of the ignore rules the listing reads with.
    rules: u64,
    last_scroll: u32,
    scroll_revision: Option<u64>,
    /// The path a restart or a selection seeks, until a page arrives to
    /// select it. A move of the user's own ends it.
    seeking: Option<PathBuf>,
    /// The name a restored seek reports as gone, when the page that arrives
    /// selects another file. A newer seek clears it.
    pub(crate) seek_notice: Option<String>,
}

impl FileSelect {
    pub(crate) fn set_flat_style(&mut self, context: &mut dyn Context, active: bool) -> Result<()> {
        self.require_browser()?;
        if self.flat.is_some() == active {
            if active {
                self.pane_layout = self.effective_layout();
                self.exit_view(context)?;
                self.sync_layout(context)?;
            }
            return Ok(());
        }
        let selected = if active {
            self.selected_entry()
                .filter(|entry| !entry.leads_to_directory())
                .map(|entry| entry.path.clone())
        } else {
            // The listing may still seek its path.
            self.selected_path()
        };
        self.cancel_find();
        if active {
            self.flat = Some(Flat {
                worker: start_worker(context)?,
                root: self.current_dir.clone(),
                pager: Paged::new(
                    WINDOW_SIZE,
                    PAGE_SIZE,
                    |entry: &Entry| entry.path.clone(),
                    Capabilities {
                        last: true,
                        seek: true,
                    },
                ),
                active: None,
                refreshing: false,
                skipped: 0,
                next_refresh: context.now() + REFRESH_INTERVAL,
                feed: None,
                stale: false,
                rules: self.ignore_rules.generation(),
                last_scroll: 0,
                scroll_revision: None,
                seeking: None,
                seek_notice: None,
            });
            self.pane_layout = self.effective_layout();
            self.sync_effective_listing();
            self.directory.replace(Listing::default());
            self.selected = None;
            self.restart_flat(selected);
        } else {
            self.leave_flat();
            // Select the entry in this directory that contains the flat file.
            let name = selected
                .as_ref()
                .and_then(|path| path.strip_prefix(&self.current_dir).ok())
                .and_then(|path| path.components().next())
                .map(|part| part.as_os_str().to_string_lossy().into_owned());
            self.reload(name.as_deref())?;
        }
        self.apply_columns(context)?;
        let nodes = self.nodes()?;
        self.sync_layout(context)?;
        for node in [nodes.current, nodes.find_results] {
            context.update(node, |column: &mut ListingColumn| column.set_flat(active))?;
        }
        self.exit_view(context)?;
        self.sync_panes(context)?;
        context.request_poll()
    }

    /// Drop the flat listing, and its overlays with it: flat style's order
    /// and layout give way to the latest applied options, whether the user
    /// leaves flat style or the browser unmounts in it.
    pub(crate) fn leave_flat(&mut self) {
        if self.flat.take().is_none() {
            return;
        }
        self.sync_effective_listing();
        self.pane_layout = self.effective_layout();
    }

    pub(crate) fn flat_scan_state(&self) -> &'static str {
        match &self.flat {
            None => "off",
            Some(flat) if flat.pager.status() == Status::Loading && !flat.refreshing => "loading",
            Some(flat) if flat.pager.status() == Status::Failed => "failed",
            Some(flat) if flat.pager.status() == Status::Stalled => "stalled",
            Some(flat) if flat.skipped > 0 => "partial",
            Some(flat) if flat.pager.has_before() || flat.pager.has_after() => "ready",
            Some(_) => "complete",
        }
    }

    pub(crate) fn flat_status(&self) -> String {
        let Some(flat) = &self.flat else {
            return String::new();
        };
        let entries = &self.directory.entries;
        let count = entries.len() - usize::from(entries.first().is_some_and(Entry::is_virtual));
        let extent = if flat.pager.has_before() || flat.pager.has_after() {
            "loaded"
        } else {
            "files"
        };
        let state = match self.flat_scan_state() {
            "loading" => " · loading",
            "ready" => " · more available",
            "failed" => " · failed",
            "stalled" => " · paused",
            _ => "",
        };
        let skipped = if flat.skipped > 0 {
            format!(" · {} unreadable", flat.skipped)
        } else {
            String::new()
        };
        format!("flat · {count} {extent}{state}{skipped}")
    }

    pub(crate) fn flat_notice(&self) -> Option<String> {
        let flat = self.flat.as_ref()?;
        if self.flat_scan_state() == "loading" {
            Some(
                if self.view.order == Order::Random {
                    "Shuffling files…"
                } else if self.view.order.needs_metadata() {
                    "Indexing file metadata…"
                } else {
                    "Loading files…"
                }
                .into(),
            )
        } else if self.flat_scan_state() == "failed" {
            Some("The listing could not load; refresh to try again".into())
        } else if flat.skipped > 0 {
            Some(format!("{} unreadable entries", flat.skipped))
        } else {
            None
        }
    }

    fn dispatch_flat(&mut self) {
        let Some(flat) = &mut self.flat else { return };
        if let Some(request) = flat.pager.take_request() {
            flat.active = Some(request.token);
            flat.worker.request(
                Options {
                    root: self.current_dir.clone(),
                    dotfiles: self.view.dotfiles,
                    gitignore: self.view.gitignore,
                    metadata: self.view.options().metadata,
                    order: self.view.order,
                    direction: self.view.direction,
                    random_seed: self.view.random_seed,
                    rules: flat.rules,
                    changes: self
                        .view
                        .changes_only
                        .then(|| Arc::clone(&self.view.changes)),
                    leading_text: self
                        .view
                        .change_text
                        .as_ref()
                        .filter(|_| self.view.changes_only)
                        .map(|(label, _)| *label),
                },
                request.seek,
            );
        } else if flat.pager.status() != Status::Loading && flat.active.take().is_some() {
            flat.worker.cancel();
        }
    }

    /// Restart the listing for a refresh, which keeps its selection. A
    /// worker whose thread has gone gives way to another.
    pub(crate) fn refresh_flat(&mut self, context: &mut dyn Context) -> Result<()> {
        if let Some(flat) = self.flat.as_mut().filter(|flat| flat.worker.gone()) {
            flat.worker = start_worker(context)?;
        }
        self.restart_flat(self.flat_selection());
        Ok(())
    }

    pub(crate) fn restart_flat(&mut self, selected: Option<PathBuf>) {
        let Some(flat) = &mut self.flat else { return };
        let selected = selected.filter(|path| !path.as_os_str().is_empty());
        flat.root.clone_from(&self.current_dir);
        flat.pager.reset();
        flat.refreshing = false;
        // A new listing owes nothing to what the last one skipped or missed.
        flat.skipped = 0;
        flat.stale = false;
        flat.scroll_revision = None;
        flat.worker.invalidate();
        flat.seeking.clone_from(&selected);
        flat.seek_notice = None;
        if let Some(path) = selected {
            flat.pager.seek(path);
        } else {
            flat.pager.first();
        }
        self.dispatch_flat();
    }

    /// Return the path a flat listing seeks until the page that holds it
    /// arrives.
    pub(crate) fn flat_seeking(&self) -> Option<&Path> {
        self.flat.as_ref()?.seeking.as_deref()
    }

    pub(crate) fn publish_flat(&mut self, context: &mut dyn Context) -> Result<()> {
        self.show_current(context)?;
        context.request_poll()
    }

    /// Apply the controller's scroll effect after updating the actual rows.
    /// A reveal takes precedence over a publication's viewport restoration.
    fn finish_flat_scroll(&mut self, context: &mut dyn Context) -> Result<()> {
        let node = self.nodes()?.current;
        let Some(flat) = &mut self.flat else {
            return Ok(());
        };
        if let Some(intent) = flat.pager.take_scroll_intent() {
            match intent.kind {
                ScrollKind::Anchor => {
                    context.scroll_node(
                        node,
                        ScrollOp::To(Point {
                            x: 0,
                            y: u32::try_from(intent.index).unwrap_or(u32::MAX),
                        }),
                    )?;
                }
                ScrollKind::Reveal => {
                    context.with_widget_mut(node, |column: &mut ListingColumn, context| {
                        column.reveal_selection(context);
                        Ok(())
                    })?;
                    flat.scroll_revision = Some(intent.revision);
                    // A reveal that moves nothing wakes no scroll
                    // observation, so a poll confirms it.
                    context.request_poll()?;
                }
            }
        }
        flat.last_scroll = context.view_of(node).unwrap_or_default().scroll.y;
        Ok(())
    }

    /// Show the selection that a move of the user's own made.
    fn sync_flat_selection(&mut self, context: &mut dyn Context) -> Result<()> {
        self.selection_moves = self.selection_moves.wrapping_add(1);
        self.selected = self
            .flat
            .as_ref()
            .and_then(|flat| flat.pager.selected_index());
        self.dispatch_flat();
        self.sync_panes(context)?;
        self.finish_flat_scroll(context)?;
        context.request_poll()
    }

    pub(crate) fn select_flat_index(
        &mut self,
        context: &mut dyn Context,
        index: usize,
    ) -> Result<()> {
        let Some(path) = self
            .directory
            .entries
            .get(index)
            .map(|entry| entry.path.clone())
        else {
            return Ok(());
        };
        self.select_flat_path(context, path)
    }

    pub(crate) fn select_flat_by(&mut self, context: &mut dyn Context, delta: i32) -> Result<bool> {
        if self.flat.is_none() || self.find.is_some() {
            return Ok(false);
        }
        let node = self.nodes()?.current;
        let top = context.view_of(node).unwrap_or_default().scroll.y as usize;
        let flat = self.flat.as_mut().expect("the flat listing is open");
        flat.pager.anchor(top);
        flat.refreshing = false;
        flat.next_refresh = context.now() + REFRESH_INTERVAL;
        // A move of the user's own ends a restart's seek.
        flat.seeking = None;
        flat.seek_notice = None;
        match delta {
            i32::MIN => flat.pager.first(),
            i32::MAX => {
                flat.pager.last();
            }
            _ => {
                flat.pager.navigate(i64::from(delta));
            }
        }
        self.sync_flat_selection(context)?;
        self.prefetch_flat(context, delta.signum())?;
        Ok(true)
    }

    pub(crate) fn select_flat_named(
        &mut self,
        context: &mut dyn Context,
        name: &str,
    ) -> Result<bool> {
        if self.flat.is_none() || self.find.is_some() {
            return Ok(false);
        }
        let relative = Path::new(name);
        if relative.is_absolute()
            || relative
                .components()
                .any(|part| matches!(part, Component::ParentDir))
        {
            return Err(Error::Invalid(
                "flat selection must be a relative file path".into(),
            ));
        }
        let path = self.current_dir.join(relative);
        // A changed file with this name keeps its normal named selection.
        if self.view.changes_only
            && self
                .view
                .change_text
                .as_ref()
                .is_some_and(|(label, _)| *label == name)
            && self
                .view
                .changes
                .get(&path)
                .is_none_or(|label| label.files.is_some())
        {
            self.select_flat_path(context, PathBuf::new())?;
            return Ok(true);
        }
        self.select_flat_path(context, path)?;
        Ok(true)
    }

    /// Select the file at `path`, or seek it when the window does not hold
    /// it.
    pub(crate) fn select_flat_path(
        &mut self,
        context: &mut dyn Context,
        path: PathBuf,
    ) -> Result<()> {
        let Some(flat) = &mut self.flat else {
            return Ok(());
        };
        if let Some(index) = flat
            .pager
            .items()
            .iter()
            .position(|entry| entry.path == path)
        {
            flat.pager.select(index);
            flat.seeking = None;
        } else if path.as_os_str().is_empty() {
            flat.pager.first();
            flat.seeking = None;
        } else {
            flat.seeking = Some(path.clone());
            flat.pager.seek(path);
        }
        flat.seek_notice = None;
        flat.refreshing = false;
        flat.next_refresh = context.now() + REFRESH_INTERVAL;
        self.sync_flat_selection(context)
    }

    fn prefetch_flat(&mut self, context: &mut dyn Context, direction: i32) -> Result<()> {
        if self.find.is_some() {
            return Ok(());
        }
        let node = self.nodes()?.current;
        let view = context.view_of(node).unwrap_or_default();
        let Some(flat) = &mut self.flat else {
            return Ok(());
        };
        let len = flat.pager.items().len();
        let first = view.scroll.y as usize;
        let last = first.saturating_add(view.content.h as usize);
        let selected = flat.pager.selected_index().unwrap_or(first);
        flat.pager.anchor(first);
        if direction > 0
            && flat.pager.has_after()
            && (last + PREFETCH >= len || selected + PREFETCH >= len)
        {
            flat.pager.load(Direction::After);
        } else if direction < 0
            && flat.pager.has_before()
            && (first < PREFETCH || selected < PREFETCH)
        {
            flat.pager.load(Direction::Before);
        }
        self.dispatch_flat();
        Ok(())
    }

    fn install_flat_page(
        &mut self,
        context: &mut dyn Context,
        token: Token,
        page: Page,
    ) -> Result<()> {
        let previous = self.selected_row().map(|entry| entry.path.clone());
        let before = page
            .before
            .then(|| page.entries.first().map(|entry| entry.path.clone()))
            .flatten();
        let after = page
            .after
            .then(|| page.entries.last().map(|entry| entry.path.clone()))
            .flatten();
        let total = (!page.before && !page.after).then_some(page.entries.len() as u64);
        let flat = self.flat.as_mut().expect("the flat listing is open");
        let accepted = flat
            .pager
            .apply(
                token,
                ListPage {
                    items: page.entries,
                    before,
                    after,
                    total,
                },
            )
            .map_err(|error| Error::Invalid(format!("invalid flat page: {error:?}")))?;
        if !accepted {
            return Ok(());
        }
        flat.skipped = page.skipped;
        let sought = flat.seeking.take();
        let notice = flat.seek_notice.take();
        flat.refreshing = false;
        flat.next_refresh = context.now() + REFRESH_INTERVAL;
        let listing = Listing {
            entries: flat.pager.items().to_vec(),
            ..Listing::default()
        };
        self.selected = flat.pager.selected_index();
        if *self.directory != listing {
            self.directory.replace(listing);
        }
        let selected = self.selected_row().map(|entry| entry.path.clone());
        if selected == previous {
            self.show_current(context)?;
        } else {
            self.sync_panes(context)?;
        }
        self.finish_flat_scroll(context)?;
        self.dispatch_flat();
        // A restored file that the listing filters out, or that went, gives
        // way to a neighbouring file.
        if let (Some(sought), Some(name)) = (sought, notice)
            && selected.as_ref() != Some(&sought)
        {
            // The restored entry follows, so a later step back goes past it.
            if let Some(live) = self.live_location(context) {
                self.trajectory.settle(live);
            }
            context.notify(NoticePost::warning(format!("{name} is gone")))?;
        }
        Ok(())
    }

    /// Explicit wheel input takes precedence over queued keyboard movement.
    pub(crate) fn flat_scroll_input(
        &mut self,
        context: &mut dyn Context,
        event: mouse::MouseEvent,
    ) -> Result<()> {
        if self.flat.is_none()
            || self.find.is_some()
            || !matches!(
                event.action,
                mouse::Action::ScrollUp | mouse::Action::ScrollDown
            )
        {
            return Ok(());
        }
        let point = context.view().viewport_to_screen(event.location);
        let view = context.view_of(self.nodes()?.current).unwrap_or_default();
        if view.content_point(point).is_some() {
            let flat = self.flat.as_mut().expect("the flat listing is open");
            flat.pager.set_viewport(view.scroll.y as usize);
            flat.scroll_revision = None;
            self.dispatch_flat();
        }
        Ok(())
    }

    /// Follow the flat listing's scroll, worker, and watch. Nothing polls on
    /// a timer: a scroll of the listing, a worker reply, and a watch report
    /// each wake the browser, and only a listing without a watch rereads on
    /// a deadline. A find holds the listing, and its end wakes it again.
    pub(crate) fn poll_flat(&mut self, context: &mut dyn Context) -> Result<Option<Duration>> {
        if self.flat.is_none() || self.find.is_some() {
            return Ok(None);
        }
        let listing = self.nodes()?.current;
        // A scroll by any path, such as the wheel, a key, or a call, polls the
        // browser. Observing again does nothing.
        context.observe_scroll(listing)?;
        let view = context.view_of(listing).unwrap_or_default();
        let flat = self.flat.as_mut().expect("the flat listing is open");
        flat.pager.anchor(view.scroll.y as usize);
        if let Some(revision) = flat.scroll_revision
            && flat.pager.selected_index().is_some_and(|index| {
                index >= view.scroll.y as usize && index < (view.scroll.y + view.content.h) as usize
            })
        {
            flat.pager.scroll_applied(revision);
            flat.scroll_revision = None;
            flat.last_scroll = view.scroll.y;
        }
        let direction = (i64::from(view.scroll.y) - i64::from(flat.last_scroll)).signum() as i32;
        if direction != 0 && flat.pager.pending_steps() == 0 {
            flat.pager.set_viewport(view.scroll.y as usize);
            flat.next_refresh = context.now() + REFRESH_INTERVAL;
        } else {
            flat.pager.anchor(view.scroll.y as usize);
        }
        flat.last_scroll = view.scroll.y;
        self.prefetch_flat(context, direction)?;
        let flat = self.flat.as_mut().expect("the flat listing is open");
        if let Some(result) = flat.worker.poll()
            && let Some(token) = flat.active.take()
        {
            match result {
                Ok(page) => self.install_flat_page(context, token, page)?,
                Err(error) => {
                    let flat = self.flat.as_mut().expect("the flat listing is open");
                    if flat.pager.fail(token) {
                        flat.refreshing = false;
                        context.notify(NoticePost::error(error))?;
                        self.show_current(context)?;
                    }
                }
            }
        }
        let flat = self.flat.as_mut().expect("the flat listing is open");
        // A change to an ignore file moves the rules on, and the listing
        // reads again with them.
        let rules = self.ignore_rules.generation();
        if flat.rules != rules {
            flat.rules = rules;
            flat.stale = true;
        }
        // With the host's watch, the listing refreshes when its tree
        // changes; without one, on a timer.
        let due = if let Some(feed) = self.watch_feed.as_deref() {
            let root = flat.root.clone();
            let terms = crate::feed::WatchTerms {
                tree: true,
                // A changes-only listing shows dot entries the host marks,
                // so their changes refresh it too.
                skip_hidden: !self.view.dotfiles && !self.view.changes_only,
                // Changes in directories the listing hides, such as build
                // output, need no refresh.
                filter: self.view.gitignore,
            };
            let ignore_rules = &self.ignore_rules;
            // A change made before a new watch started goes unheard, so
            // the listing reads once more.
            let started = crate::feed::Watching::follow(
                &mut flat.feed,
                feed,
                context,
                Some(&root),
                terms,
                || crate::gitignore::watch_filter(&root, ignore_rules),
            )?;
            flat.stale |= started | crate::feed::Watching::changed(&mut flat.feed);
            flat.stale
        } else {
            context.now() >= flat.next_refresh
        };
        if flat.pager.status() == Status::Idle && due {
            flat.stale = false;
            flat.refreshing = flat.pager.refresh();
        }
        // A reread that is due waits for its page, whose reply wakes the
        // browser.
        let reread = self
            .watch_feed
            .is_none()
            .then(|| flat.next_refresh.checked_duration_since(context.now()))
            .flatten();
        self.dispatch_flat();
        Ok(reread)
    }
}

/// Start the thread that reads the flat listing's pages.
fn start_worker(context: &mut dyn Context) -> Result<FlatWorker> {
    FlatWorker::new(context.wake_handle(PollLifetime::Node)?)
        .map_err(|error| Error::app(format!("flat listing worker: {error}")))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use canopy::{
        input::mouse,
        testing::{ManualClock, harness::Harness},
    };
    use tempfile::tempdir;

    use super::*;
    use crate::{
        Column,
        test_support::{browser, mouse_at},
    };

    /// How long a wait may take before the test counts it as hung. A page
    /// can take seconds on a loaded machine.
    const WAIT: Duration = Duration::from_secs(30);

    fn complete(harness: &mut Harness) -> anyhow::Result<()> {
        harness.wait_until(WAIT, |harness| {
            Ok(harness
                .with_root_widget(|browser: &mut FileSelect| browser.flat_state() == "complete"))
        })?;
        Ok(())
    }

    /// A flat listing of 1,600 files, more than its window holds, ready on
    /// its first page. Its clock stands still, so no reread interrupts the
    /// paging under test.
    fn long_flat_listing() -> anyhow::Result<(tempfile::TempDir, Harness)> {
        let root = tempdir()?;
        for index in 0..1600 {
            fs::write(root.path().join(format!("{index:05}.txt")), "")?;
        }
        let mut harness = Harness::builder(FileSelect::new(root.path())?)
            .register::<FileSelect>()
            .size(70, 12)
            .clock(Arc::new(ManualClock::new()))
            .build()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_flat(context, true)
        })?;
        harness.wait_until(WAIT, |harness| {
            Ok(
                harness
                    .with_root_widget(|browser: &mut FileSelect| browser.flat_state() == "ready"),
            )
        })?;
        harness.with_root_widget(|browser: &mut FileSelect| {
            assert_eq!(browser.directory.entries.len(), PAGE_SIZE);
            assert_eq!(browser.selected_name(), "00000.txt");
        });
        Ok((root, harness))
    }

    #[test]
    fn flat_pages_on_demand_and_navigation_survives_window_eviction() -> anyhow::Result<()> {
        let (_root, mut harness) = long_flat_listing()?;
        // Idle polls are not permission to walk and retain the entire tree,
        // and only the reread without a watch waits on a deadline.
        for _ in 0..4 {
            let deadline =
                harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                    browser.poll_flat(context)
                })?;
            assert!(
                deadline.is_some_and(|wait| wait <= REFRESH_INTERVAL),
                "{deadline:?}"
            );
        }
        harness.with_root_widget(|browser: &mut FileSelect| {
            assert_eq!(browser.directory.entries.len(), PAGE_SIZE);
            assert_eq!(browser.flat.as_ref().unwrap().pager.status(), Status::Idle);
        });
        for target in [300, 600, 900, 1200, 1500, 1200, 900, 600, 300, 0] {
            let current = harness.with_root_widget(|browser: &mut FileSelect| {
                browser
                    .selected_name()
                    .trim_end_matches(".txt")
                    .parse::<i32>()
                    .unwrap()
            });
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.select_by(context, target - current)
            })?;
            let reached = harness.wait_until(WAIT, |harness| {
                Ok(harness.with_root_widget(|browser: &mut FileSelect| {
                    browser.selected_name() == format!("{target:05}.txt")
                }))
            });
            if reached.is_err() {
                harness.with_root_widget(|browser: &mut FileSelect| {
                    let flat = browser.flat.as_ref().unwrap();
                    panic!("target {target}: selected {}, rows {:?}..{:?}, before {} after {} pending {} request {:?}", browser.selected_name(), browser.directory.entries.first().map(|e| &e.name), browser.directory.entries.last().map(|e| &e.name), flat.pager.has_before(), flat.pager.has_after(), flat.pager.pending_steps(), flat.pager.status());
                });
            }
            harness.render()?;
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                let view = context.view_of(browser.nodes()?.current).unwrap();
                let selected = u32::try_from(browser.selected.unwrap()).unwrap();
                assert!(
                    selected >= view.scroll.y && selected < view.scroll.y + view.content.h,
                    "selection {selected} must remain in viewport {:?} for {target}",
                    view.scroll
                );
                Ok(())
            })?;
            assert!(harness.with_root_widget(|browser: &mut FileSelect| {
                browser.directory.entries.len() <= WINDOW_SIZE
            }));
        }
        Ok(())
    }

    #[test]
    fn the_wheel_pages_without_moving_the_selection_and_seeks_reach_any_file() -> anyhow::Result<()>
    {
        let (_root, mut harness) = long_flat_listing()?;
        // Wheel movement loads more rows without changing the selected file.
        for _ in 0..6 {
            let tail = harness.with_root_widget(|browser: &mut FileSelect| {
                browser
                    .flat
                    .as_ref()
                    .unwrap()
                    .pager
                    .has_after()
                    .then(|| browser.directory.entries.last().unwrap().path.clone())
            });
            let Some(tail) = tail else { break };
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                context.scroll_node(
                    browser.nodes()?.current,
                    canopy::layout::ScrollOp::To(canopy::geom::Point { x: 0, y: u32::MAX }),
                )
            })?;
            harness.render()?;
            harness.wait_until(WAIT, |harness| {
                Ok(harness.with_root_widget(|browser: &mut FileSelect| {
                    browser
                        .directory
                        .entries
                        .last()
                        .is_some_and(|entry| entry.path != tail)
                }))
            })?;
        }
        harness.with_root_widget(|browser: &mut FileSelect| {
            assert_eq!(browser.selected_name(), "00000.txt");
            assert!(browser.directory.entries.len() <= WINDOW_SIZE);
        });
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_by(context, 1)
        })?;
        harness.wait_until(WAIT, |harness| {
            Ok(harness.with_root_widget(|browser: &mut FileSelect| {
                browser.selected_name() == "00001.txt"
            }))
        })?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_last(context)
        })?;
        harness.wait_until(WAIT, |harness| {
            Ok(harness.with_root_widget(|browser: &mut FileSelect| {
                browser.selected_name() == "01599.txt"
            }))
        })?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "00010.txt".into())
        })?;
        harness.wait_until(WAIT, |harness| {
            Ok(harness.with_root_widget(|browser: &mut FileSelect| {
                browser.selected_name() == "00010.txt"
            }))
        })?;
        Ok(())
    }

    #[test]
    fn wheel_events_page_the_listing_through_scroll_observation() -> anyhow::Result<()> {
        let (_root, mut harness) = long_flat_listing()?;
        harness.render()?;
        let (x, y) = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            let origin = context
                .view_of(browser.nodes()?.current)
                .unwrap()
                .content
                .tl;
            Ok((origin.x + 2, origin.y + 2))
        })?;
        let last = |harness: &mut Harness| {
            harness.with_root_widget(|browser: &mut FileSelect| {
                browser
                    .directory
                    .entries
                    .last()
                    .map(|entry| entry.path.clone())
            })
        };
        let tail = last(&mut harness);
        // The wheel's default scrolls the listing, which polls the browser,
        // and the next page loads before the rows run out.
        for _ in 0..PAGE_SIZE {
            mouse_at(&mut harness, mouse::Action::ScrollDown, x, y)?;
        }
        let scrolled = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            Ok(context.view_of(browser.nodes()?.current).unwrap().scroll.y)
        })?;
        assert!(scrolled > 0, "the wheel scrolls the listing");
        harness.wait_until(WAIT, |harness| Ok(last(harness) != tail))?;
        harness.with_root_widget(|browser: &mut FileSelect| {
            assert_eq!(browser.selected_name(), "00000.txt");
        });
        Ok(())
    }

    #[test]
    fn a_find_holds_the_flat_listing_and_its_end_takes_it_up() -> anyhow::Result<()> {
        let (_root, mut harness) = long_flat_listing()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.start_find(context)?;
            assert_eq!(
                browser.poll_flat(context)?,
                None,
                "a find holds the listing"
            );
            browser.close_find(context)?;
            browser.select_by(context, 400)
        })?;
        harness.wait_until(WAIT, |harness| {
            Ok(harness.with_root_widget(|browser: &mut FileSelect| {
                browser.selected_name() == "00400.txt"
            }))
        })?;
        Ok(())
    }

    #[test]
    fn without_a_watch_the_flat_listing_rereads_at_its_deadline() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("kept.txt"), "")?;
        let clock = Arc::new(ManualClock::new());
        let mut harness = Harness::builder(FileSelect::new(root.path())?)
            .register::<FileSelect>()
            .size(70, 12)
            .clock(Arc::clone(&clock))
            .build()?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_flat(context, true)
        })?;
        complete(&mut harness)?;
        fs::write(root.path().join("added.txt"), "")?;
        let listed = |harness: &mut Harness| {
            harness.with_root_widget(|browser: &mut FileSelect| browser.directory.entries.len())
        };
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            let wait = browser.poll_flat(context)?;
            assert!(wait.is_some_and(|wait| wait > Duration::ZERO), "{wait:?}");
            Ok(())
        })?;
        assert_eq!(
            listed(&mut harness),
            1,
            "nothing rereads before the deadline"
        );
        // The deadline passes without the test waiting for it.
        clock.advance(REFRESH_INTERVAL)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.poll_flat(context).map(|_| ())
        })?;
        harness.wait_until(WAIT, |harness| Ok(listed(harness) == 2))?;
        Ok(())
    }

    #[test]
    fn flat_lists_relative_files_in_name_order_and_keeps_native_selection() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::create_dir_all(root.path().join("nested/deep"))?;
        fs::create_dir(root.path().join("empty"))?;
        fs::write(root.path().join("nested/deep/b.txt"), "nested content")?;
        fs::write(root.path().join("a.txt"), "top")?;
        fs::write(root.path().join(".hidden"), "hidden")?;
        // Ignored files are still browsing entries.
        fs::write(root.path().join(".ignore"), "a.txt\n")?;
        let mut harness = crate::test_support::glyph_browser(root.path(), 70, 12)?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "a.txt".into())?;
            browser.set_flat(context, true)
        })?;
        complete(&mut harness)?;
        harness.with_root_widget(|browser: &mut FileSelect| {
            assert_eq!(browser.panes(), 2);
            assert_eq!(browser.view.order, Order::Alphabetic);
            assert_eq!(browser.selected_name(), "a.txt");
            assert_eq!(
                browser
                    .directory
                    .entries
                    .iter()
                    .map(|entry| entry.name.as_str())
                    .collect::<Vec<_>>(),
                ["a.txt", "nested/deep/b.txt"]
            );
        });
        harness.render()?;
        assert_eq!(
            harness.tbuf().lines()[2].matches('│').count(),
            3,
            "flat must hide the parent pane, leaving two boxes"
        );
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "nested/deep/b.txt".into())?;
            assert_eq!(
                browser.selected_path(),
                Some(browser.current_dir.join("nested/deep/b.txt"))
            );
            browser.open_selected(context)?;
            assert!(browser.view_focused(context));
            Ok(())
        })?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("nested content"));
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_panes(context, 3)?;
            assert!(!browser.flat());
            assert_eq!(browser.selected_name(), "nested");
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn flat_navigation_changes_the_root_and_restores_relative_positions() -> anyhow::Result<()> {
        let root = tempdir()?;
        let child = root.path().join("child");
        fs::create_dir(&child)?;
        fs::write(child.join("a.txt"), "a")?;
        fs::write(child.join("b.txt"), "b")?;
        fs::write(root.path().join("top.txt"), "top")?;
        let mut harness = browser(&child, 70, 12)?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "b.txt".into())?;
            browser.set_flat(context, true)
        })?;
        complete(&mut harness)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.open_parent(context)
        })?;
        complete(&mut harness)?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
            "child/b.txt"
        );
        let position = harness.with_root_widget(|browser: &mut FileSelect| browser.position());
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.go_here(context)
        })?;
        complete(&mut harness)?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
            "b.txt"
        );
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.open_directory(
                context,
                position.directory.display().to_string(),
                position.selected.unwrap(),
            )
        })?;
        complete(&mut harness)?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
            "child/b.txt"
        );
        Ok(())
    }

    #[test]
    fn flat_refreshes_nested_changes_and_keeps_selection_and_metadata() -> anyhow::Result<()> {
        let root = tempdir()?;
        let child = root.path().join("nested");
        fs::create_dir(&child)?;
        fs::write(child.join("kept.txt"), "kept")?;
        let mut harness = browser(root.path(), 70, 12)?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_flat(context, true)
        })?;
        complete(&mut harness)?;
        // The reread's deadline passes without the test waiting for it.
        let due = |harness: &mut Harness| {
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.flat.as_mut().unwrap().next_refresh = context.now();
                context.request_poll()
            })
        };
        fs::write(child.join("added.txt"), "added")?;
        due(&mut harness)?;
        harness.wait_until(WAIT, |harness| {
            Ok(harness.with_root_widget(|browser: &mut FileSelect| {
                browser.directory.entries.len() == 2 && browser.flat_state() == "complete"
            }))
        })?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
            "nested/kept.txt"
        );
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_column(context, Column::Size, true)
        })?;
        complete(&mut harness)?;
        assert!(harness.with_root_widget(|browser: &mut FileSelect| {
            browser
                .directory
                .entries
                .iter()
                .all(|entry| entry.metadata.is_some())
        }));
        fs::remove_file(child.join("kept.txt"))?;
        due(&mut harness)?;
        harness.wait_until(WAIT, |harness| {
            Ok(harness.with_root_widget(|browser: &mut FileSelect| {
                browser.selected_name() == "nested/added.txt" && browser.flat_state() == "complete"
            }))
        })?;
        // A click from the view selects the flat row and returns focus.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.focus_view(context)
        })?;
        harness.render()?;
        let point = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            let origin = context
                .view_of(browser.nodes()?.current)
                .unwrap()
                .content
                .tl;
            Ok((origin.x + 2, origin.y + 1))
        })?;
        mouse_at(&mut harness, mouse::Action::Down, point.0, point.1)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            assert_eq!(context.focused_node(), Some(browser.nodes()?.root));
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn a_fed_flat_listing_refreshes_when_its_tree_changes() -> anyhow::Result<()> {
        let root = tempdir()?;
        let base = fs::canonicalize(root.path())?;
        fs::create_dir_all(base.join("deep"))?;
        fs::write(base.join("deep/one.txt"), "")?;
        let feed = crate::feed::testing::ScriptedFeed::default();
        let mut browser = FileSelect::new(&base)?;
        browser.set_watch_feed(Some(Box::new(feed.clone())));
        let mut harness = Harness::builder(browser)
            .register::<FileSelect>()
            .size(80, 12)
            .build()?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_flat(context, true)
        })?;
        complete(&mut harness)?;
        assert!(feed.watched().contains(&(base.clone(), true)));
        let listed = |harness: &mut Harness| {
            harness.with_root_widget(|browser: &mut FileSelect| {
                browser.flat.as_ref().is_some_and(|flat| {
                    flat.pager
                        .items()
                        .iter()
                        .any(|entry| entry.path.ends_with("deep/two.txt"))
                })
            })
        };
        fs::write(base.join("deep/two.txt"), "")?;
        feed.change(&base.join("deep/two.txt"));
        harness.wait_until(WAIT, |harness| Ok(listed(harness)))?;
        Ok(())
    }

    /// A fed flat listing of a Git worktree that hides what Git ignores,
    /// complete over `files`.
    fn ignoring_flat(
        files: &[&str],
        rules: &str,
    ) -> anyhow::Result<(
        tempfile::TempDir,
        PathBuf,
        Harness,
        crate::feed::testing::ScriptedFeed,
    )> {
        let root = tempdir()?;
        let base = fs::canonicalize(root.path())?;
        fs::create_dir_all(base.join(".git"))?;
        fs::write(base.join(".gitignore"), rules)?;
        for file in files {
            fs::write(base.join(file), "")?;
        }
        let feed = crate::feed::testing::ScriptedFeed::default();
        let mut browser = FileSelect::new(&base)?;
        browser.view.gitignore = true;
        browser.set_watch_feed(Some(Box::new(feed.clone())));
        let mut harness = Harness::builder(browser)
            .register::<FileSelect>()
            .size(80, 12)
            .build()?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_flat(context, true)
        })?;
        complete(&mut harness)?;
        Ok((root, base, harness, feed))
    }

    /// The names the flat listing holds.
    fn flat_names(harness: &mut Harness) -> Vec<String> {
        harness.with_root_widget(|browser: &mut FileSelect| {
            browser
                .directory
                .entries
                .iter()
                .map(|entry| entry.name.clone())
                .collect()
        })
    }

    #[test]
    fn an_ignore_file_edited_in_place_updates_the_watch_and_the_listing() -> anyhow::Result<()> {
        let (_root, base, mut harness, feed) = ignoring_flat(&["a.log", "b.txt"], "*.log\n")?;
        assert_eq!(flat_names(&mut harness), ["b.txt"]);
        let made = feed.made();
        // A poll that changes nothing builds no new watch.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.poll_flat(context).map(drop)
        })?;
        assert_eq!(feed.made(), made, "an unchanged poll keeps its watch");

        fs::write(base.join(".gitignore"), "*.txt\n")?;
        feed.change(&base.join(".gitignore"));
        harness.wait_until(WAIT, |harness| {
            Ok(flat_names(harness) == ["a.log"]
                && harness.with_root_widget(|browser: &mut FileSelect| {
                    browser.flat_state() == "complete"
                }))
        })?;
        assert_eq!(
            feed.reports(&base, &base.join("b.txt")),
            Some(true),
            "the filter reads the new rules"
        );
        Ok(())
    }

    #[test]
    fn flat_mode_ignores_gitignored_directories_by_default() -> anyhow::Result<()> {
        let root = tempdir()?;
        let base = fs::canonicalize(root.path())?;
        fs::create_dir_all(base.join(".git"))?;
        fs::create_dir_all(base.join("target/debug"))?;
        fs::create_dir_all(base.join("tmp"))?;
        fs::create_dir_all(base.join("src"))?;
        fs::write(base.join(".gitignore"), "target/\ntmp/\n*.log\n")?;
        fs::write(base.join("target/debug/app"), "")?;
        fs::write(base.join("tmp/scratch.txt"), "")?;
        fs::write(base.join("debug.log"), "")?;
        fs::write(base.join("src/main.rs"), "")?;

        let browser = FileSelect::new(&base)?;
        let mut harness = Harness::builder(browser)
            .register::<FileSelect>()
            .size(80, 12)
            .build()?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_flat(context, true)
        })?;
        complete(&mut harness)?;
        assert_eq!(
            flat_names(&mut harness),
            ["src/main.rs"],
            "flat mode hides target/, tmp/, and *.log by default"
        );

        // Leaving flat mode restores the tree-mode gitignore option (false).
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_flat(context, false)
        })?;
        assert!(
            harness.with_root_widget(|browser: &mut FileSelect| !browser.view.gitignore),
            "leaving flat mode restores files.gitignore"
        );
        Ok(())
    }

    #[test]
    fn flat_transitions_and_overlaid_order_keep_metadata_columns_in_sync() -> anyhow::Result<()> {
        let (_root, _base, mut harness, _feed) = ignoring_flat(&["a.txt", "b.txt"], "")?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_flat(context, false)?;
            browser.apply_order(context, crate::Order::Size)
        })?;
        assert!(
            harness.with_root_widget(|b: &mut FileSelect| b.view.columns.get(crate::Column::Size)),
            "size order shows size column in tree mode"
        );

        // Entering flat mode resets effective order to alphabetic and drops the
        // order-implied size column.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_flat(context, true)
        })?;
        assert!(
            harness.with_root_widget(|b: &mut FileSelect| !b.view.columns.get(crate::Column::Size)),
            "flat mode drops the tree size column when switching to alphabetic"
        );

        // Explicitly picking size order in flat mode restores the size column
        // even though options.files.order was already Order::Size.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.apply_order(context, crate::Order::Size)
        })?;
        assert!(
            harness.with_root_widget(|b: &mut FileSelect| b.view.columns.get(crate::Column::Size)),
            "overlaid apply_order(Size) in flat mode restores the size column"
        );

        // Leaving flat mode after switching back to alphabetic restores tree's
        // Order::Size and its size column.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_flat(context, false)
        })?;
        assert!(
            harness.with_root_widget(|b: &mut FileSelect| b.view.columns.get(crate::Column::Size)),
            "leaving flat mode keeps implied columns in sync with restored order"
        );
        Ok(())
    }

    #[test]
    fn a_path_still_sought_survives_a_refresh_and_leaving_flat_style() -> anyhow::Result<()> {
        let root = tempdir()?;
        for name in ["a.txt", "b.txt"] {
            fs::write(root.path().join(name), "")?;
        }
        let mut harness = browser(root.path(), 80, 12)?;
        harness.render()?;
        // Nothing polls between the calls, so no page has answered the seek.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "b.txt".into())?;
            browser.set_flat(context, true)?;
            browser.refresh(context)?;
            assert!(
                browser
                    .seeking()
                    .is_some_and(|path| path.ends_with("b.txt")),
                "a refresh keeps the path the listing seeks"
            );
            browser.set_flat(context, false)
        })?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
            "b.txt"
        );
        Ok(())
    }

    #[test]
    fn a_refresh_replaces_a_worker_whose_thread_has_gone() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("a.txt"), "")?;
        let mut harness = browser(root.path(), 80, 12)?;
        let refresh = |harness: &mut Harness| {
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.refresh(context)
            })
        };
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_flat(context, true)?;
            browser.flat.as_mut().unwrap().worker = FlatWorker::stopped();
            Ok(())
        })?;
        refresh(&mut harness)?;
        harness.wait_until(WAIT, |harness| {
            Ok(harness
                .with_root_widget(|browser: &mut FileSelect| browser.flat_state() == "failed"))
        })?;
        refresh(&mut harness)?;
        complete(&mut harness)?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
            "a.txt"
        );
        Ok(())
    }

    #[test]
    fn a_restart_clears_what_the_last_listing_skipped() -> anyhow::Result<()> {
        let (_root, _base, mut harness, _feed) = ignoring_flat(&["a.txt"], "")?;
        harness.with_root_widget(|browser: &mut FileSelect| {
            let flat = browser.flat.as_mut().unwrap();
            flat.skipped = 3;
            flat.stale = true;
            browser.restart_flat(None);
            let flat = browser.flat.as_ref().unwrap();
            assert_eq!(flat.skipped, 0);
            assert!(!flat.stale);
        });
        Ok(())
    }

    #[test]
    fn a_failed_page_shows_as_failed() -> anyhow::Result<()> {
        let (root, base, mut harness, _feed) = ignoring_flat(&["a.txt"], "")?;
        fs::remove_dir_all(&base)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.restart_flat(None);
            context.request_poll()
        })?;
        harness.wait_until(WAIT, |harness| {
            Ok(harness
                .with_root_widget(|browser: &mut FileSelect| browser.flat_state() != "loading"))
        })?;
        harness.with_root_widget(|browser: &mut FileSelect| {
            assert_eq!(browser.flat_state(), "failed");
            assert!(
                browser.flat_status().contains("failed"),
                "{}",
                browser.flat_status()
            );
        });
        drop(root);
        Ok(())
    }
}
