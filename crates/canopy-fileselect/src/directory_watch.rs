//! Bounded polling for the visible directory listings.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use canopy::{Context, error::Result, layout::ScrollOp};

use crate::{
    FileSelect,
    entry::{Detail, read_listing},
    feed::{WatchTerms, Watching},
    view_pane::ViewPane,
    view_watch::Stamp,
};

/// Directory metadata catches entry creation, removal, and rename cheaply.
const WATCH_INTERVAL: Duration = Duration::from_millis(500);
/// Entry metadata can change without changing the directory's own stamp.
const METADATA_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Default)]
struct ObservedDirectory {
    path: Option<PathBuf>,
    stamp: Option<Stamp>,
}

impl ObservedDirectory {
    fn track(&mut self, path: Option<&Path>) {
        if self.path.as_deref() != path {
            self.path = path.map(Path::to_path_buf);
            self.stamp = path.and_then(Stamp::read);
        }
    }

    fn changed(&self) -> bool {
        self.path
            .as_deref()
            .is_some_and(|path| self.stamp != Stamp::read(path))
    }

    fn accept(&mut self, stamp: Option<Stamp>) {
        self.stamp = stamp;
    }

    fn follow(&mut self, path: &Path, stamp: Option<Stamp>) {
        self.path = Some(path.to_path_buf());
        self.stamp = stamp;
    }
}

/// One cheap stat per visible directory on each tick, or on the host's
/// report of a change. Full listing reads happen on a changed stamp or while
/// metadata columns and orders are active.
pub(crate) struct DirectoryWatch {
    current: ObservedDirectory,
    parent: ObservedDirectory,
    view: ObservedDirectory,
    next_check: Instant,
    next_metadata_check: Instant,
    /// The host's watches of the current, parent, and viewed directories.
    feeds: [Option<Watching>; 3],
}

impl DirectoryWatch {
    pub(crate) fn new(current: Option<&Path>) -> Self {
        let mut watch = Self {
            current: ObservedDirectory::default(),
            parent: ObservedDirectory::default(),
            view: ObservedDirectory::default(),
            next_check: Instant::now() + WATCH_INTERVAL,
            next_metadata_check: Instant::now() + METADATA_INTERVAL,
            feeds: [None, None, None],
        };
        watch.current.track(current);
        watch.parent.track(current.and_then(Path::parent));
        watch
    }

    /// Forget the watches the host could not keep, so the next poll starts
    /// them again.
    pub(crate) fn renew_feeds(&mut self) {
        self.feeds.iter_mut().for_each(Watching::renew);
    }

    /// Drop the host's watches, as when the host's service changes.
    pub(crate) fn clear_feeds(&mut self) {
        self.feeds = [None, None, None];
    }

    /// Watch `path` as the viewed directory, from its state now.
    pub(crate) fn track_view(&mut self, path: Option<&Path>) {
        self.view = ObservedDirectory {
            path: path.map(Path::to_path_buf),
            stamp: path.and_then(Stamp::read),
        };
    }

    /// Use the stamps captured before navigation read its new listings.
    pub(crate) fn follow_location(
        &mut self,
        current: &Path,
        parent: Option<&Path>,
        current_stamp: Option<Stamp>,
        parent_stamp: Option<Stamp>,
    ) {
        self.current.follow(current, current_stamp);
        match parent {
            Some(path) => self.parent.follow(path, parent_stamp),
            None => self.parent.track(None),
        }
    }

    /// Watch `parent` as the parent directory, as when the parent place
    /// moves while the current directory stays.
    pub(crate) fn track_parent(&mut self, parent: Option<&Path>) {
        self.parent.track(parent);
    }
}

impl FileSelect {
    /// Refresh changed current, parent, and selected-directory listings through
    /// the same poll turns used by file views and headless automation.
    pub(crate) fn poll_directories(
        &mut self,
        context: &mut dyn Context,
    ) -> Result<Option<Duration>> {
        let current = self.current_dir.clone();
        let place = self.parent_place();
        let parent = place.as_ref().map(|place| place.directory.clone());
        self.directory_watch.track_parent(parent.as_deref());
        let view_path = (self.view_pane == ViewPane::Listing)
            .then(|| {
                self.selected_entry()
                    .filter(|entry| entry.leads_to_directory())
            })
            .flatten()
            .map(|entry| entry.path.clone());
        let flat = self.flat();
        let parent_placed = self.parent_placed();
        let paths = [
            (!flat).then_some(current.as_path()),
            parent_placed.then_some(parent.as_deref()).flatten(),
            view_path.as_deref(),
        ];
        let Some((due, check_metadata)) = self.due_directories(context, paths)? else {
            return Ok(Some(
                self.directory_watch
                    .next_check
                    .saturating_duration_since(Instant::now()),
            ));
        };

        if !flat
            && due[0]
            && (self.directory_watch.current.changed()
                || (check_metadata && self.view.options().metadata != Detail::Plain))
        {
            let stamp = Stamp::read(&current);
            if let Ok(listing) = read_listing(&current, self.view.options()) {
                if listing != *self.directory {
                    let selected = self.selected_entry().map(|entry| entry.path.clone());
                    // A file view reloads in place, so only a directory
                    // view needs its offset back.
                    let view_node = match self.view_pane {
                        ViewPane::Listing => Some(self.nodes()?.listing),
                        ViewPane::Text
                        | ViewPane::Table
                        | ViewPane::Image
                        | ViewPane::Animated
                        | ViewPane::Paged
                        | ViewPane::Strip
                        | ViewPane::Attached
                        | ViewPane::Markdown => None,
                    };
                    let offset =
                        view_node.and_then(|node| context.view_of(node).map(|view| view.scroll));
                    self.refresh_listing(context, listing, crate::navigate::RefreshCause::Watch)?;
                    if selected == self.selected_entry().map(|entry| entry.path.clone())
                        && let (Some(node), Some(offset)) = (view_node, offset)
                    {
                        context.scroll_node(node, ScrollOp::To(offset))?;
                    }
                }
                self.directory_watch.current.accept(stamp);
            }
        }

        if parent_placed && due[1] && self.directory_watch.parent.changed() {
            // A change beside the current directory can be a crossed link
            // that changed, which moves the parent place.
            if self.check_trail() {
                self.reload_parent();
                self.show_parent(context)?;
                let parent = self.parent_place().map(|place| place.directory);
                self.directory_watch.track_parent(parent.as_deref());
            } else if let (Some(place), Some(parent)) = (&place, &parent) {
                let stamp = Stamp::read(parent);
                if let Ok(listing) = self.read_parent(place) {
                    if listing != *self.parent {
                        self.parent.replace(listing);
                        self.parent_selected = self.locate_in_parent();
                        self.show_parent(context)?;
                    }
                    self.directory_watch.parent.accept(stamp);
                }
            }
        }

        self.directory_watch.view.track(view_path.as_deref());
        if let Some(path) = view_path
            && due[2]
            && (self.directory_watch.view.changed()
                || (check_metadata && self.view.options().metadata != Detail::Plain))
        {
            let stamp = Stamp::read(&path);
            if let Ok(listing) = read_listing(&path, self.view.options()) {
                if self.view_listing.as_ref() != Some(&listing) {
                    self.show_directory_view(context, listing)?;
                }
                self.directory_watch.view.accept(stamp);
            }
        }

        Ok(self.watch_feed.is_none().then(|| {
            self.directory_watch
                .next_check
                .saturating_duration_since(Instant::now())
        }))
    }

    /// Return which of the current, parent, and viewed directories at
    /// `paths` to check now, and whether to read their entries' metadata
    /// too; nothing when the timer is not yet due.
    ///
    /// With the host's watches, a directory is checked when the host reports
    /// a change in it, and its entries' metadata with it.
    fn due_directories(
        &mut self,
        context: &mut dyn Context,
        paths: [Option<&Path>; 3],
    ) -> Result<Option<([bool; 3], bool)>> {
        if let Some(feed) = self.watch_feed.as_deref() {
            let terms = WatchTerms::default();
            let mut due = [false; 3];
            for ((slot, path), due) in self
                .directory_watch
                .feeds
                .iter_mut()
                .zip(paths)
                .zip(&mut due)
            {
                let started = Watching::follow(slot, feed, context, path, terms, || None)?;
                *due = started | Watching::changed(slot);
            }
            return Ok(Some((due, true)));
        }
        let now = Instant::now();
        if now < self.directory_watch.next_check {
            return Ok(None);
        }
        self.directory_watch.next_check = now + WATCH_INTERVAL;
        let check_metadata = now >= self.directory_watch.next_metadata_check;
        if check_metadata {
            self.directory_watch.next_metadata_check = now + METADATA_INTERVAL;
        }
        Ok(Some(([true; 3], check_metadata)))
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        time::{Duration, Instant},
    };

    use canopy::testing::harness::Harness;
    use tempfile::tempdir;

    use super::*;
    use crate::{
        entry::{ListingOptions, Order},
        test_support::browser,
    };

    const WAIT: Duration = Duration::from_secs(4);

    #[test]
    fn navigation_watches_the_new_directory_before_the_next_poll() -> anyhow::Result<()> {
        let root = tempdir()?;
        let child = root.path().join("child");
        fs::create_dir(&child)?;
        let mut harness = browser(root.path(), 60, 10)?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.go_to(context, &child, None)
        })?;
        fs::write(child.join("new.txt"), "new")?;
        harness.with_root_widget(|browser: &mut FileSelect| {
            browser.directory_watch.next_check = Instant::now();
        });
        harness.wait_until(WAIT, |harness| {
            Ok(harness.with_root_widget(|browser: &mut FileSelect| {
                browser
                    .directory
                    .entries
                    .iter()
                    .any(|entry| entry.name == "new.txt")
            }))
        })?;
        Ok(())
    }

    #[test]
    fn visible_listings_follow_external_changes_and_keep_selection() -> anyhow::Result<()> {
        let root = tempdir()?;
        let work = root.path().join("work");
        let child = work.join("child");
        fs::create_dir_all(&child)?;
        fs::write(work.join("a.txt"), "a")?;
        fs::write(work.join("b.txt"), "line\n".repeat(50))?;
        let mut harness = browser(&work, 80, 12)?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "b.txt".into())
        })?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.scroll_view(context, 5)
        })?;
        let view_offset =
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                Ok(browser.view_offset(context))
            })?;
        assert!(view_offset > 0);

        fs::write(work.join("a0.txt"), "new")?;
        harness.wait_until(WAIT, |harness| {
            Ok(harness.with_root_widget(|browser: &mut FileSelect| {
                browser
                    .directory
                    .entries
                    .iter()
                    .any(|entry| entry.name == "a0.txt")
            }))
        })?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
            "b.txt"
        );
        assert_eq!(
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                Ok(browser.view_offset(context))
            })?,
            view_offset
        );

        fs::remove_file(work.join("b.txt"))?;
        harness.wait_until(WAIT, |harness| {
            Ok(harness
                .with_root_widget(|browser: &mut FileSelect| browser.selected_name() == "a0.txt"))
        })?;

        fs::create_dir(root.path().join("sibling"))?;
        harness.wait_until(WAIT, |harness| {
            Ok(harness.with_root_widget(|browser: &mut FileSelect| {
                browser
                    .parent
                    .entries
                    .iter()
                    .any(|entry| entry.name == "sibling")
            }))
        })?;

        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "child".into())
        })?;
        fs::write(child.join("inside.txt"), "text")?;
        harness.wait_until(WAIT, |harness| {
            Ok(harness.with_root_widget(|browser: &mut FileSelect| {
                browser.view_listing.as_ref().is_some_and(|listing| {
                    listing
                        .entries
                        .iter()
                        .any(|entry| entry.name == "inside.txt")
                })
            }))
        })?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("inside.txt"));
        fs::rename(child.join("inside.txt"), child.join("renamed.txt"))?;
        harness.wait_until(WAIT, |harness| {
            Ok(harness.with_root_widget(|browser: &mut FileSelect| {
                browser.view_listing.as_ref().is_some_and(|listing| {
                    listing
                        .entries
                        .iter()
                        .any(|entry| entry.name == "renamed.txt")
                        && listing
                            .entries
                            .iter()
                            .all(|entry| entry.name != "inside.txt")
                })
            }))
        })?;
        Ok(())
    }

    #[test]
    fn supplied_directory_view_needs_no_source_and_retains_view_state() -> anyhow::Result<()> {
        let root = tempdir()?;
        let child = root.path().join("child");
        fs::create_dir(&child)?;
        for index in 0..40 {
            fs::write(child.join(format!("entry_{index:02}.txt")), "text")?;
        }
        let mut harness = browser(root.path(), 80, 12)?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "child".into())?;
            browser.toggle_centered(context)?;
            browser.focus_view(context)?;
            browser.search.set_query("held query");
            Ok(())
        })?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.scroll_view(context, 5)
        })?;
        let (offset, focus, generation) =
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                Ok((
                    context.view_of(browser.nodes()?.listing).unwrap().scroll,
                    context.focused_node(),
                    browser.view_listing.generation(),
                ))
            })?;
        assert!(offset.y > 0);
        fs::write(child.join("added.txt"), "new")?;
        let listing = read_listing(&child, ListingOptions::plain(false))?;
        fs::remove_dir_all(&child)?;

        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.show_directory_view(context, listing)?;
            assert_eq!(
                browser.view_listing.generation(),
                generation.wrapping_add(1)
            );
            assert_eq!(
                context.view_of(browser.nodes()?.listing).unwrap().scroll,
                offset
            );
            assert_eq!(context.focused_node(), focus);
            assert_eq!(browser.search.query(), "held query");
            assert!(browser.centered);
            assert!(browser.view_watch.is_none());
            assert_eq!(browser.view_pane, ViewPane::Listing);
            assert!(browser.view_listing.as_ref().is_some_and(|listing| {
                listing
                    .entries
                    .iter()
                    .any(|entry| entry.name == "added.txt")
            }));
            Ok(())
        })?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("entry_"));
        assert!(!harness.tbuf().contains_text("unavailable"));
        Ok(())
    }

    #[test]
    fn metadata_order_reconciles_without_directory_stamp_change() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("first.txt"), "a")?;
        fs::write(root.path().join("second.txt"), "bb")?;
        let mut harness = browser(root.path(), 80, 12)?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_order(context, Order::Size)
        })?;
        fs::write(root.path().join("first.txt"), "longer")?;
        // The metadata check is due now, so the test does not wait for it.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            let now = Instant::now();
            browser.directory_watch.next_check = now;
            browser.directory_watch.next_metadata_check = now;
            browser.poll_directories(context).map(|_| ())
        })?;
        let last = harness.with_root_widget(|browser: &mut FileSelect| {
            browser.directory.entries.last().map(|entry| {
                (
                    entry.name.clone(),
                    entry.metadata.map(|metadata| metadata.len),
                )
            })
        });
        assert_eq!(last, Some(("first.txt".into(), Some(6))));
        Ok(())
    }

    #[test]
    fn a_listing_refresh_reloads_a_changed_table_in_place() -> anyhow::Result<()> {
        use std::fmt::Write as _;

        use canopy::layout::ScrollDirection;
        use canopy_widgets::TableReader;

        let root = tempdir()?;
        let path = root.path().join("people.csv");
        let mut text = "name,role,city\n".to_owned();
        for row in 0..30 {
            writeln!(text, "person {row},hay,city {row}")?;
        }
        fs::write(&path, &text)?;
        let mut harness = browser(root.path(), 80, 16)?;
        harness.render()?;
        let place = |harness: &mut Harness| -> anyhow::Result<_> {
            Ok(
                harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                    let rows = context
                        .with_widget(browser.nodes()?.table, |reader: &TableReader| {
                            Ok((reader.data().rows().len(), reader.cursor()))
                        })?;
                    Ok((rows, browser.search_position(context)?))
                })?,
            )
        };
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            // An order by size reads the entries' metadata, so an edit
            // changes the listing.
            browser.set_order(context, Order::Size)?;
            browser.select_named(context, "people.csv".into())?;
            browser.focus_view(context)?;
            browser.search_view(context, "hay".into())?;
            browser.search_next(context, 3)?;
            browser.interact(context)?;
            browser.pan_view_by(context, ScrollDirection::Down)?;
            browser.pan_view_by(context, ScrollDirection::Right)
        })?;
        harness.render()?;
        let before = place(&mut harness)?;
        assert_eq!(before, ((30, Some((4, 2))), 4));

        writeln!(text, "person 30,hay,city 30")?;
        fs::write(&path, &text)?;
        // The listing's watch sees the edit before the file's watch does.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            let now = Instant::now();
            browser.directory_watch.next_check = now;
            browser.directory_watch.next_metadata_check = now;
            browser.poll_directories(context).map(|_| ())
        })?;
        harness.render()?;
        assert_eq!(place(&mut harness)?, ((31, Some((4, 2))), 4));
        Ok(())
    }

    #[test]
    fn a_fed_listing_changes_when_the_host_reports_and_not_before() -> anyhow::Result<()> {
        let root = tempdir()?;
        let work = fs::canonicalize(root.path())?.join("work");
        fs::create_dir_all(&work)?;
        let feed = crate::feed::testing::ScriptedFeed::default();
        let mut browser = FileSelect::new(&work)?;
        browser.set_watch_feed(Some(Box::new(feed.clone())));
        let mut harness = Harness::builder(browser)
            .register::<FileSelect>()
            .size(80, 12)
            .build()?;
        harness.render()?;
        let current =
            harness.with_root_widget(|browser: &mut FileSelect| browser.current_dir.clone());
        assert!(feed.watched().contains(&(current.clone(), false)));
        let listed = |harness: &mut Harness| {
            harness.with_root_widget(|browser: &mut FileSelect| {
                browser
                    .directory
                    .entries
                    .iter()
                    .any(|entry| entry.name == "new.txt")
            })
        };
        fs::write(current.join("new.txt"), "new")?;
        // The timer is due, so only the feed keeps the listing from checking.
        harness.with_root_widget(|browser: &mut FileSelect| {
            browser.directory_watch.next_check = Instant::now();
        });
        for _ in 0..3 {
            harness.render()?;
        }
        assert!(!listed(&mut harness), "nothing checks without a report");
        feed.change(&current.join("new.txt"));
        harness.wait_until(WAIT, |harness| Ok(listed(harness)))?;
        Ok(())
    }

    #[test]
    fn an_unwatched_listing_reads_once_and_watches_again_on_refresh() -> anyhow::Result<()> {
        let root = tempdir()?;
        let work = fs::canonicalize(root.path())?.join("work");
        fs::create_dir_all(&work)?;
        let feed = crate::feed::testing::ScriptedFeed::default();
        let mut browser = FileSelect::new(&work)?;
        browser.set_watch_feed(Some(Box::new(feed.clone())));
        let mut harness = Harness::builder(browser)
            .register::<FileSelect>()
            .size(80, 12)
            .build()?;
        harness.render()?;
        let current =
            harness.with_root_widget(|browser: &mut FileSelect| browser.current_dir.clone());
        let listed = |harness: &mut Harness, name: &str| {
            harness.with_root_widget(|browser: &mut FileSelect| {
                browser
                    .directory
                    .entries
                    .iter()
                    .any(|entry| entry.name == name)
            })
        };
        // The directory goes and comes back, which drops its watch.
        fs::write(current.join("made.txt"), "")?;
        feed.unwatch(&current);
        harness.wait_until(WAIT, |harness| Ok(listed(harness, "made.txt")))?;
        let live = |harness: &mut Harness| {
            harness.with_root_widget(|browser: &mut FileSelect| {
                browser.directory_watch.feeds[0]
                    .as_ref()
                    .is_some_and(crate::feed::Watching::live)
            })
        };
        assert!(!live(&mut harness), "a lost watch is not kept");
        let poll = |harness: &mut Harness| {
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.poll_directories(context).map(|_| ())
            })
        };
        for _ in 0..3 {
            poll(&mut harness)?;
        }
        assert!(
            !live(&mut harness),
            "a lost watch stays lost until a refresh"
        );
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.refresh(context)
        })?;
        poll(&mut harness)?;
        assert!(live(&mut harness), "a refresh watches again");
        fs::write(current.join("later.txt"), "")?;
        feed.change(&current.join("later.txt"));
        harness.wait_until(WAIT, |harness| Ok(listed(harness, "later.txt")))?;
        Ok(())
    }
}
