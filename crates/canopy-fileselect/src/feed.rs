//! The host's watch service, as the browser sees it.
//!
//! A host that watches the filesystem tells the browser when the directories
//! it shows change, and the browser checks them then. Without a host
//! service, the browser checks them on a timer.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use canopy::{Context, error::Result, runtime::PollLifetime};

/// Wakes the browser when a watch has news. It may run on any thread.
pub type FeedWake = Arc<dyn Fn() + Send + Sync>;

/// Which changed paths a watch reports, beyond its depth and hidden entries.
/// It sees canonical paths, and may run on any thread.
pub type WatchFilter = Arc<dyn Fn(&Path) -> bool + Send + Sync>;

/// A host service that watches paths for the browser.
pub trait WatchFeed: Send {
    /// Watch `path`: its direct entries, or with `tree` everything below it,
    /// dropping hidden entries when `skip_hidden`, and changes that `filter`
    /// rejects. `wake` runs when news waits.
    fn watch(
        &self,
        path: &Path,
        tree: bool,
        skip_hidden: bool,
        filter: Option<WatchFilter>,
        wake: FeedWake,
    ) -> Box<dyn FeedWatch>;
}

/// One watch through a [`WatchFeed`]. Dropping it ends the watch.
pub trait FeedWatch: Send {
    /// Take the news since the last call.
    fn take(&mut self) -> Feed;
}

/// What a watch learned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feed {
    /// Nothing happened.
    Quiet,
    /// Something below the path changed.
    Changed,
    /// The path cannot be watched; no further news comes.
    Unwatched,
}

/// The terms of a watch beyond its path. With the path, they are the
/// watch's identity: a watch starts again only when they change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WatchTerms {
    /// Whether the whole tree is watched.
    pub(crate) tree: bool,
    /// Whether hidden entries are dropped.
    pub(crate) skip_hidden: bool,
    /// Whether a filter of what Git ignores drops changes. The filter
    /// keeps its rules fresh itself, so one watch serves as they change.
    pub(crate) filter: bool,
}

/// A watch on one path, with what it was asked for.
///
/// | State | Event | Next |
/// | --- | --- | --- |
/// | `None` | `follow` with a path | live, a new watch |
/// | live | `follow` with the same path and terms | live, no new watch |
/// | live | `follow` with another path or terms | live, a new watch |
/// | live | the host cannot keep it | lost, reported once as a change |
/// | lost | `follow` with the same identity | lost |
/// | lost | `renew` | `None` |
/// | any | `follow` with no path | `None` |
pub(crate) struct Watching {
    /// The watched path.
    path: PathBuf,
    /// The terms it was asked for.
    terms: WatchTerms,
    /// The host's watch, or nothing once the host could not keep it.
    watch: Option<Box<dyn FeedWatch>>,
}

impl Watching {
    /// Keep `slot` watching `path` through `feed`, starting a new watch when
    /// the path or its terms change, and none when there is no path. Return
    /// whether a new watch started: a change made before it would go
    /// unheard, so the caller checks once.
    ///
    /// `filter` builds the watch's filter, and runs only as a watch starts,
    /// so a poll that repeats the same watch builds none. A watch the host
    /// could not keep stays unwatched for the same identity until
    /// [`Self::renew`].
    pub(crate) fn follow(
        slot: &mut Option<Self>,
        feed: &dyn WatchFeed,
        context: &mut dyn Context,
        path: Option<&Path>,
        terms: WatchTerms,
        filter: impl FnOnce() -> Option<WatchFilter>,
    ) -> Result<bool> {
        let Some(path) = path else {
            *slot = None;
            return Ok(false);
        };
        if slot
            .as_ref()
            .is_some_and(|watching| watching.path == path && watching.terms == terms)
        {
            return Ok(false);
        }
        let wake = context.wake_handle(PollLifetime::Node)?;
        let wake: FeedWake = Arc::new(move || {
            let _ = wake.wake();
        });
        let filter = if terms.filter { filter() } else { None };
        let watch = feed.watch(path, terms.tree, terms.skip_hidden, filter, wake);
        *slot = Some(Self {
            path: path.to_path_buf(),
            terms,
            watch: Some(watch),
        });
        Ok(true)
    }

    /// Take whether anything changed since the last call.
    ///
    /// A watch the host could not keep, as when its path went, counts as a
    /// change once, so the caller reads its path again.
    pub(crate) fn changed(slot: &mut Option<Self>) -> bool {
        let Some(watching) = slot else {
            return false;
        };
        match watching.watch.as_mut().map(|watch| watch.take()) {
            Some(Feed::Changed) => true,
            Some(Feed::Unwatched) => {
                watching.watch = None;
                true
            }
            Some(Feed::Quiet) | None => false,
        }
    }

    /// Whether the host still keeps the watch.
    pub(crate) fn live(&self) -> bool {
        self.watch.is_some()
    }

    /// Forget a watch the host could not keep, so the next
    /// [`Self::follow`] starts it again.
    pub(crate) fn renew(slot: &mut Option<Self>) {
        if slot
            .as_ref()
            .is_some_and(|watching| watching.watch.is_none())
        {
            *slot = None;
        }
    }
}

impl crate::FileSelect {
    /// Forget every watch the host could not keep, as a refresh does, so the
    /// next poll watches its path again.
    pub(crate) fn renew_watches(&mut self) {
        self.directory_watch.renew_feeds();
        if let Some(flat) = &mut self.flat {
            Watching::renew(&mut flat.feed);
        }
        if let Some(watch) = &mut self.view_watch {
            watch.feeds.iter_mut().for_each(Watching::renew);
        }
        for (_, slot) in &mut self.links.roots {
            Watching::renew(slot);
        }
        for (_, _, slot) in &mut self.links.images.directories {
            Watching::renew(slot);
        }
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use std::{
        mem,
        path::{Path, PathBuf},
        sync::{Arc, Mutex},
    };

    use super::{Feed, FeedWake, FeedWatch, WatchFeed, WatchFilter};

    /// One watch a scripted feed made: its path, whether it covers the
    /// tree, its filter, its pending news, and its wake.
    type Entry = (
        PathBuf,
        bool,
        Option<WatchFilter>,
        Arc<Mutex<Feed>>,
        FeedWake,
    );

    /// A feed that tests drive: they mark paths changed and wake the
    /// browser.
    #[derive(Clone, Default)]
    pub(crate) struct ScriptedFeed {
        /// The watches made, live or dropped.
        watches: Arc<Mutex<Vec<Entry>>>,
    }

    impl ScriptedFeed {
        /// Report that the watches of `path` cannot be kept.
        pub(crate) fn unwatch(&self, path: &Path) {
            let watches = self.watches.lock().unwrap();
            for (watched, _, _, news, wake) in watches.iter() {
                if watched == path && Arc::strong_count(news) > 1 {
                    *news.lock().unwrap() = Feed::Unwatched;
                    wake();
                }
            }
        }

        /// Report a change at `path` to every watch that covers it.
        pub(crate) fn change(&self, path: &Path) {
            let watches = self.watches.lock().unwrap();
            for (watched, tree, filter, news, wake) in watches.iter() {
                let covers = if *tree {
                    path.starts_with(watched)
                } else {
                    path == watched || path.parent() == Some(watched)
                };
                let kept = filter.as_ref().is_none_or(|filter| filter(path));
                if covers && kept && Arc::strong_count(news) > 1 {
                    *news.lock().unwrap() = Feed::Changed;
                    wake();
                }
            }
        }

        /// Whether the live tree watch of `watched` reports a change at
        /// `path`, or nothing when no live tree watch covers `watched`.
        pub(crate) fn reports(&self, watched: &Path, path: &Path) -> Option<bool> {
            let live = self.watches.lock().unwrap();
            let (_, _, filter, _, _) = live.iter().find(|(at, tree, _, news, _)| {
                at == watched && *tree && Arc::strong_count(news) > 1
            })?;
            Some(filter.as_ref().is_none_or(|filter| filter(path)))
        }

        /// The number of watches made, live or dropped.
        pub(crate) fn made(&self) -> usize {
            self.watches.lock().unwrap().len()
        }

        /// The paths watched now, with whether each covers its tree.
        pub(crate) fn watched(&self) -> Vec<(PathBuf, bool)> {
            self.watches
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, _, _, news, _)| Arc::strong_count(news) > 1)
                .map(|(path, tree, _, _, _)| (path.clone(), *tree))
                .collect()
        }
    }

    impl WatchFeed for ScriptedFeed {
        fn watch(
            &self,
            path: &Path,
            tree: bool,
            _skip_hidden: bool,
            filter: Option<WatchFilter>,
            wake: FeedWake,
        ) -> Box<dyn FeedWatch> {
            let news = Arc::new(Mutex::new(Feed::Quiet));
            self.watches.lock().unwrap().push((
                path.to_path_buf(),
                tree,
                filter,
                Arc::clone(&news),
                wake,
            ));
            Box::new(ScriptedWatch(news))
        }
    }

    /// One scripted watch; it holds its news while it lives.
    struct ScriptedWatch(Arc<Mutex<Feed>>);

    impl FeedWatch for ScriptedWatch {
        fn take(&mut self) -> Feed {
            mem::replace(&mut *self.0.lock().unwrap(), Feed::Quiet)
        }
    }
}
