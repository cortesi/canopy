//! A bounded watch of the selected file.
//!
//! With the host's watch service, the file is checked when its directory, or
//! for a link its target's directory, reports a change. Without one, it is
//! checked four times a second.
//!
//! | State | Event | Next |
//! | --- | --- | --- |
//! | `Clean` | a watch event or a check, stamp unchanged | `Clean` |
//! | `Clean` | a watch event or a check, stamp changed | `Dirty`, reload |
//! | `Dirty` | the reload succeeds | `Clean`, the new stamp accepted |
//! | `Dirty` | the reload fails | `Dirty`, retried at `retry_at` |
//! | `Dirty` | `retry_at` passes | reload |
//!
//! `Dirty` returns its deadline, with or without the host's watches, so a
//! failed reload is tried again with no further filesystem event.

use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use canopy::{
    Context,
    error::Result,
    layout::ScrollOp,
    runtime::{NoticePost, PollLifetime},
};
use canopy_widgets::TableReader;

use crate::{
    FileSelect,
    entry::{Entry, EntryKind},
    feed::{WatchTerms, Watching},
    view_pane::ViewPane,
};

/// One stat per quarter second; no directory scan or background thread.
const WATCH_INTERVAL: Duration = Duration::from_millis(250);
/// How long a failed reload waits before it is tried again.
const RELOAD_RETRY: Duration = Duration::from_secs(1);

/// A reload that a check found due.
struct Due {
    /// The stamp to accept once the reload succeeds.
    stamp: Option<Stamp>,
}

/// Whether the view shows what the watched file holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Freshness {
    /// The view shows the file at the accepted stamp.
    Clean,
    /// The file changed, and the view has not reloaded it. A reload is due
    /// at `retry_at`.
    Dirty {
        /// When the next reload is due.
        retry_at: Instant,
    },
}

/// File identity and freshness, following symlinks to what the view reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl Stamp {
    pub(crate) fn read(path: &Path) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        let metadata = fs::metadata(path).ok()?;
        Some(Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            created: metadata.created().ok(),
            #[cfg(unix)]
            identity: (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            ),
        })
    }
}

/// Watch state survives reloads of the same selected path.
pub(crate) struct FileWatch {
    pub(crate) path: PathBuf,
    stamp: Option<Stamp>,
    changed: Option<SystemTime>,
    next_check: Instant,
    /// The file's directory and, for a link, its target's directory.
    directories: [Option<PathBuf>; 2],
    /// The host's watches of those directories.
    pub(crate) feeds: [Option<Watching>; 2],
    /// Whether the view shows what the file holds.
    pub(crate) freshness: Freshness,
    /// Reloads that a test makes fail.
    #[cfg(test)]
    pub(crate) fail_reloads: usize,
}

impl FileWatch {
    /// Return when the file last changed while watched, if it has.
    pub(crate) fn changed(&self) -> Option<SystemTime> {
        self.changed
    }

    /// Accept the file as it is now, as a view that reads it again does.
    fn observe(&mut self) {
        let stamp = Stamp::read(&self.path);
        self.note_change(stamp.as_ref());
        self.stamp = stamp;
    }

    /// Note when the file last changed, if `stamp` differs from the
    /// accepted one.
    fn note_change(&mut self, stamp: Option<&Stamp>) {
        if self.stamp.as_ref() != stamp {
            self.changed = Some(
                stamp
                    .and_then(|stamp| stamp.modified)
                    .unwrap_or_else(SystemTime::now),
            );
        }
    }

    /// Check the file at `now`, and return the reload due, or nothing when
    /// the view is fresh.
    fn check(&mut self, now: Instant) -> Option<Due> {
        self.next_check = now + WATCH_INTERVAL;
        let stamp = Stamp::read(&self.path);
        if self.stamp == stamp && self.freshness == Freshness::Clean {
            return None;
        }
        self.note_change(stamp.as_ref());
        self.freshness = Freshness::Dirty { retry_at: now };
        Some(Due { stamp })
    }

    /// Return whether a failed reload is due again at `now`.
    fn retry_due(&self, now: Instant) -> bool {
        matches!(self.freshness, Freshness::Dirty { retry_at } if now >= retry_at)
    }

    /// Return when a failed reload is due again.
    fn retry_at(&self) -> Option<Instant> {
        match self.freshness {
            Freshness::Dirty { retry_at } => Some(retry_at),
            Freshness::Clean => None,
        }
    }
}

impl FileSelect {
    /// Whether the selected file still matches the reader's loaded stamp.
    pub(crate) fn view_file_unchanged(&self) -> bool {
        self.view_watch
            .as_ref()
            .is_some_and(|watch| watch.stamp.is_some() && watch.stamp == Stamp::read(&watch.path))
    }

    /// Follow the selected file; switching paths starts a new baseline.
    pub(crate) fn watch_view(
        &mut self,
        context: &mut dyn Context,
        selected: Option<&Entry>,
    ) -> Result<()> {
        let path = selected
            .filter(|entry| matches!(entry.kind, EntryKind::File | EntryKind::Symlink))
            .filter(|entry| !entry.leads_to_directory())
            .map(|entry| &entry.path);
        if self.view_watch.as_ref().map(|watch| &watch.path) == path {
            if let Some(watch) = &mut self.view_watch {
                watch.observe();
            }
            return Ok(());
        }
        self.view_watch = path.map(|path| {
            // A link's target may lie in another directory, whose changes
            // the view must hear too.
            let directory = path.parent().map(Path::to_path_buf);
            let target = fs::canonicalize(path)
                .ok()
                .and_then(|target| target.parent().map(Path::to_path_buf))
                .filter(|target| directory.as_ref() != Some(target));
            FileWatch {
                path: path.clone(),
                stamp: Stamp::read(path),
                changed: None,
                next_check: Instant::now() + WATCH_INTERVAL,
                directories: [directory, target],
                feeds: [None, None],
                freshness: Freshness::Clean,
                #[cfg(test)]
                fail_reloads: 0,
            }
        });
        if self.view_watch.is_some() {
            context.wake_handle(PollLifetime::Node)?.wake()?;
        }
        Ok(())
    }

    /// Reload changes through normal turns, including headless automation.
    pub(crate) fn poll_view(&mut self, context: &mut dyn Context) -> Result<Option<Duration>> {
        let Some(watch) = &mut self.view_watch else {
            return Ok(None);
        };
        let fed = self.watch_feed.is_some();
        let now = Instant::now();
        let retry = watch.retry_due(now);
        let due = if let Some(feed) = self.watch_feed.as_deref() {
            // The watches start on the first poll, whenever the host's
            // service arrived, and both take their news, whichever reports.
            let mut due = false;
            let terms = WatchTerms::default();
            for (slot, directory) in watch.feeds.iter_mut().zip(&watch.directories) {
                let started =
                    Watching::follow(slot, feed, context, directory.as_deref(), terms, || None)?;
                due |= started | Watching::changed(slot);
            }
            due
        } else {
            now >= watch.next_check
        };
        if (due || retry)
            && let Some(Due { stamp }) = watch.check(now)
        {
            let path = watch.path.clone();
            let reloaded = self.reload_watched(context);
            // The reload may have moved the view on to another file.
            if let Some(watch) = self.view_watch.as_mut().filter(|watch| watch.path == path) {
                match &reloaded {
                    Ok(()) => {
                        watch.stamp = stamp;
                        watch.freshness = Freshness::Clean;
                    }
                    Err(_) => {
                        watch.freshness = Freshness::Dirty {
                            retry_at: now + RELOAD_RETRY,
                        };
                    }
                }
            }
            // A failed reload is a notice, so the poll still returns the
            // retry deadline: a failed poll keeps no deadline of its own.
            if let Err(error) = reloaded {
                context.notify(NoticePost::error(error.message()))?;
            }
        }
        let Some(watch) = &self.view_watch else {
            return Ok(None);
        };
        let deadline = if fed {
            watch.retry_at()
        } else {
            Some(
                watch
                    .retry_at()
                    .map_or(watch.next_check, |at| at.min(watch.next_check)),
            )
        };
        Ok(deadline.map(|at| at.saturating_duration_since(Instant::now())))
    }

    /// Reload the watched view, failing as a test asks.
    fn reload_watched(&mut self, context: &mut dyn Context) -> Result<()> {
        #[cfg(test)]
        if let Some(watch) = self.view_watch.as_mut()
            && watch.fail_reloads > 0
        {
            watch.fail_reloads -= 1;
            return Err(canopy::error::Error::Invalid(
                "injected reload failure".into(),
            ));
        }
        self.reload_view(context)
    }
}

impl FileSelect {
    /// Read the selected file the view shows again, in place, whichever
    /// watch saw it change. The view keeps its place, the match current
    /// before stays current, and a table keeps its column page and its
    /// selected cell. The Markdown reader finds its own place in the new
    /// text, and goes on following its tail.
    pub(crate) fn reload_view(&mut self, context: &mut dyn Context) -> Result<()> {
        let nodes = self.nodes()?;
        let pane = self.view_pane;
        let view = self.scrolling_view(&nodes).unwrap_or(nodes.view);
        let offset = context.view_of(view).unwrap_or_default().scroll;
        let cell = if pane == ViewPane::Table {
            Some(context.with_widget(nodes.table, |reader: &TableReader| {
                Ok((reader.first_column(), reader.cursor()))
            })?)
        } else {
            None
        };
        self.search.set_reloading(Some(pane));
        let shown = self.show_selected_view(context);
        self.search.set_reloading(None);
        shown?;
        if pane == ViewPane::Markdown {
            // A pending position that cannot apply here gives way to the
            // reader's own.
            self.drop_unmatched_pending_view();
            return Ok(());
        }
        if self.view_pane == ViewPane::Paged {
            return Ok(());
        }
        context.scroll_node(view, ScrollOp::To(offset))?;
        if let Some((first, cursor)) = cell.filter(|_| self.view_pane == pane) {
            context.update(nodes.table, |reader: &mut TableReader| {
                reader.set_first_column(first);
                reader.set_cursor(cursor);
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use canopy::testing::harness::Harness;
    use tempfile::tempdir;

    use super::*;
    use crate::{
        entry::TextCounts,
        test_support::{colors_of, footer},
    };

    const WAIT: Duration = Duration::from_secs(3);

    fn browser(path: &Path) -> anyhow::Result<Harness> {
        Ok(crate::test_support::browser(path, 180, 12)?)
    }

    fn counts(harness: &mut Harness) -> Option<TextCounts> {
        harness.with_root_widget(|browser: &mut FileSelect| browser.view_counts)
    }

    fn changed(harness: &mut Harness) -> bool {
        harness.with_root_widget(|browser: &mut FileSelect| {
            browser
                .view_watch
                .as_ref()
                .is_some_and(|watch| watch.changed.is_some())
        })
    }

    #[test]
    fn edits_reload_without_losing_scroll_focus_or_search() -> anyhow::Result<()> {
        let root = tempdir()?;
        let path = root.path().join("text.txt");
        let initial = "first line\n".repeat(50);
        fs::write(&path, &initial)?;
        let mut harness = browser(root.path())?;
        harness.render()?;
        assert!(
            !changed(&mut harness),
            "an old modification is not a watched change"
        );
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.focus_view(context)?;
            browser.search_view(context, "first".into())?;
            browser.scroll_view(context, 5)?;
            Ok(())
        })?;
        harness.render()?;
        let offset = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            Ok(browser.view_offset(context))
        })?;

        // Same length, different contents: length alone cannot detect an edit.
        fs::write(&path, initial.replace("first", "other"))?;
        harness.wait_until(WAIT, |harness| Ok(changed(harness)))?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            assert_eq!(browser.view_offset(context), offset);
            assert!(browser.view_focused(context));
            assert_eq!(
                browser.search_matches(context)?,
                0,
                "search is rerun over the new text"
            );
            assert_eq!(browser.search.query(), "first");
            Ok(())
        })?;
        assert!(harness.tbuf().lines().join("\n").contains("other line"));
        let (modified, background) = colors_of(&harness, "modified now").expect("changed age");
        let (text, content_background) = colors_of(&harness, "other line").expect("new content");
        assert_ne!(modified, text, "the change is colored");
        assert_ne!(
            background, content_background,
            "the bar has its own background"
        );
        Ok(())
    }

    #[test]
    fn an_edit_reloads_a_table_on_its_column_page_and_rows() -> anyhow::Result<()> {
        use canopy::layout::ScrollDirection;
        use canopy_widgets::TableReader;

        let root = tempdir()?;
        let path = root.path().join("wide.csv");
        let header = (0..12).map(|c| format!("column{c}")).collect::<Vec<_>>();
        let mut text = header.join(",") + "\n";
        for row in 0..60 {
            let cells = (0..12).map(|c| format!("r{row}c{c}")).collect::<Vec<_>>();
            text += &(cells.join(",") + "\n");
        }
        fs::write(&path, &text)?;
        let mut harness = browser(root.path())?;
        harness.render()?;
        let first = |harness: &mut Harness| -> anyhow::Result<usize> {
            Ok(
                harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                    context.with_widget(browser.nodes()?.table, |reader: &TableReader| {
                        Ok(reader.first_column())
                    })
                })?,
            )
        };
        // A held query's first match lies on the first column page.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.focus_view(context)?;
            browser.search_view(context, "r0c0".into())?;
            browser.scroll_view(context, 20)?;
            for _ in 0..3 {
                browser.pan_view_by(context, ScrollDirection::Right)?;
            }
            Ok(())
        })?;
        harness.render()?;
        let (column, offset) = (
            first(&mut harness)?,
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                Ok(browser.view_offset(context))
            })?,
        );
        assert!(column > 0 && offset > 0, "{column} {offset}");

        // A selected cell past the first column page holds too.
        let cursor = |harness: &mut Harness| -> anyhow::Result<Option<(usize, usize)>> {
            Ok(
                harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                    context.with_widget(browser.nodes()?.table, |reader: &TableReader| {
                        Ok(reader.cursor())
                    })
                })?,
            )
        };
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.interact(context)?;
            browser.pan_view_by(context, ScrollDirection::Right)
        })?;
        harness.render()?;
        let selected = cursor(&mut harness)?;
        assert_eq!(selected.map(|(_, at)| at), Some(column + 1));
        let column = first(&mut harness)?;
        let offset = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            Ok(browser.view_offset(context))
        })?;

        // Same length, different contents.
        fs::write(&path, text.replace("r59", "x59"))?;
        harness.wait_until(WAIT, |harness| Ok(changed(harness)))?;
        harness.render()?;
        assert_eq!(first(&mut harness)?, column, "the column page holds");
        assert_eq!(cursor(&mut harness)?, selected, "the selected cell holds");
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            assert_eq!(browser.view_offset(context), offset, "the rows hold");
            assert_eq!(browser.search_matches(context)?, 1);
            assert_eq!(
                browser.search_position(context)?,
                1,
                "the match stays current"
            );
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn an_edit_reloads_text_with_its_current_match_and_offset() -> anyhow::Result<()> {
        use std::fmt::Write as _;

        let root = tempdir()?;
        let path = root.path().join("log.txt");
        let mut text = String::new();
        for line in 0..80 {
            writeln!(text, "line {line} needle")?;
        }
        fs::write(&path, &text)?;
        let mut harness = browser(root.path())?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.focus_view(context)?;
            browser.search_view(context, "needle".into())?;
            browser.search_next(context, 40)
        })?;
        harness.render()?;
        let (position, offset) =
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                Ok((
                    browser.search_position(context)?,
                    browser.view_offset(context),
                ))
            })?;
        assert_eq!(position, 41);
        assert!(offset > 0);
        // The log grows by a line.
        fs::write(&path, format!("{text}line 80 needle\n"))?;
        harness.wait_until(WAIT, |harness| Ok(changed(harness)))?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            assert_eq!(browser.search_matches(context)?, 81);
            assert_eq!(browser.search_position(context)?, 41);
            assert_eq!(browser.view_offset(context), offset);
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn replacement_reload_and_deletion_reselects_the_listing() -> anyhow::Result<()> {
        let root = tempdir()?;
        let path = root.path().join("text.txt");
        fs::write(&path, "old")?;
        let mut harness = browser(root.path())?;
        harness.render()?;
        let replacement = root.path().join("replacement");
        fs::write(&replacement, "new")?;
        // Editors can preserve both size and modification time on a save.
        fs::File::open(&replacement)?
            .set_times(fs::FileTimes::new().set_modified(fs::metadata(&path)?.modified()?))?;
        fs::rename(&replacement, &path)?;
        harness.wait_until(WAIT, |harness| Ok(changed(harness)))?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("new"));
        fs::remove_file(&path)?;
        harness.wait_until(WAIT, |harness| {
            Ok(harness.with_root_widget(|browser: &mut FileSelect| {
                browser.directory.entries.is_empty() && browser.selected.is_none()
            }))
        })?;
        harness.render()?;
        assert!(counts(&mut harness).is_none());
        fs::write(&path, "back again with words")?;
        harness.wait_until(WAIT, |harness| {
            Ok(harness
                .with_root_widget(|browser: &mut FileSelect| browser.selected_name() == "text.txt")
                && counts(harness).is_some_and(|counts| counts.words == 4))
        })?;
        Ok(())
    }

    #[test]
    fn counts_use_original_unicode_and_label_the_read_limit() -> anyhow::Result<()> {
        let root = tempdir()?;
        let path = root.path().join("text.txt");
        fs::write(&path, "héllo\t世界\r\nlast\n")?;
        let mut harness = browser(root.path())?;
        harness.render()?;
        assert_eq!(
            counts(&mut harness),
            Some(TextCounts {
                lines: 2,
                words: 3,
                partial: false,
            })
        );
        fs::write(
            &path,
            vec![b'x'; usize::try_from(2 * crate::entry::FILE_VIEW_LIMIT)? + 100],
        )?;
        harness.wait_until(WAIT, |harness| {
            Ok(counts(harness).is_some_and(|counts| counts.partial))
        })?;
        let observed = counts(&mut harness).expect("text counts");
        assert!(observed.partial);
        assert!(harness.with_root_widget(|browser: &mut FileSelect| {
            browser
                .view_watch
                .as_ref()
                .and_then(|watch| watch.stamp.as_ref())
                .unwrap()
                .len
                == 2 * crate::entry::FILE_VIEW_LIMIT + 100
        }));
        harness.render()?;
        assert!(
            footer(&harness).contains("(partial)"),
            "{:?}",
            footer(&harness)
        );
        fs::write(&path, "")?;
        harness.wait_until(WAIT, |harness| {
            Ok(counts(harness).is_some_and(|counts| counts.lines == 0))
        })?;
        assert_eq!(counts(&mut harness).unwrap().lines, 0);
        assert_eq!(counts(&mut harness).unwrap().words, 0);
        Ok(())
    }

    #[test]
    fn the_footer_colors_values_apart_from_units() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("stats.txt"), "one two\n")?;
        let mut harness = browser(root.path())?;
        harness.render()?;
        let line = footer(&harness);
        assert!(line.contains("1 line · 2 words"), "{line:?}");
        assert!(
            !line.contains(" B"),
            "the footer leaves sizes to the metadata: {line:?}"
        );
        let (value, ground) = colors_of(&harness, "1 line").expect("the line count");
        let (unit, unit_ground) = colors_of(&harness, "line ·").expect("the line unit");
        assert_ne!(value, unit, "a value reads apart from its unit");
        assert_eq!(ground, unit_ground, "both sit on the bar's ground");
        Ok(())
    }

    #[test]
    fn the_view_keeps_watching_and_selection_changes_reset_the_age() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::create_dir(root.path().join("directory"))?;
        fs::write(root.path().join("a.txt"), "alpha")?;
        fs::write(root.path().join("b.txt"), "beta")?;
        let mut harness = browser(root.path())?;
        harness.script("file_select.select_named('a.txt')")?;
        harness.render()?;
        assert!(
            footer(&harness).contains("1 line"),
            "{:?}",
            footer(&harness)
        );
        harness.script("file_select.enter_view()")?;
        harness.render()?;
        assert!(
            footer(&harness).contains("1 line"),
            "the view alone keeps the view's counts"
        );
        harness.script("file_select.focus_view()")?;
        fs::write(root.path().join("a.txt"), "alpha changed")?;
        harness.wait_until(WAIT, |harness| Ok(changed(harness)))?;
        harness.render()?;
        assert!(colors_of(&harness, "modified now").is_some());
        harness.script("file_select.select_named('b.txt')")?;
        assert!(!changed(&mut harness));
        harness.script("file_select.select_named('directory')")?;
        harness.render()?;
        assert!(harness.with_root_widget(|browser: &mut FileSelect| browser.view_watch.is_none()));
        assert!(!harness.tbuf().lines().join("\n").contains("lines ·"));
        Ok(())
    }

    #[test]
    fn image_changes_reload_and_recover_with_unavailable_text_counts() -> anyhow::Result<()> {
        let root = tempdir()?;
        let path = root.path().join("image.png");
        let image = crate::test_support::test_tree().join("swatch.png");
        fs::copy(&image, &path)?;
        let mut harness = browser(root.path())?;
        harness.render()?;
        assert!(counts(&mut harness).is_none());
        assert!(
            footer(&harness).contains(" image ") && !footer(&harness).contains("lines"),
            "an image names its kind and has no counts: {:?}",
            footer(&harness)
        );
        fs::write(&path, "invalid image")?;
        harness.wait_until(WAIT, |harness| {
            Ok(harness.with_root_widget(|browser: &mut FileSelect| {
                browser.view_pane == crate::view_pane::ViewPane::Text
            }))
        })?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("image unavailable"));
        fs::copy(&image, &path)?;
        // The pane changes at once, and the pixels follow from the loader.
        harness.wait_until(WAIT, |harness| {
            Ok(harness.with_root_widget(|browser: &mut FileSelect| {
                browser.view_pane == crate::view_pane::ViewPane::Image && browser.view_ready()
            }))
        })?;
        assert!(changed(&mut harness));
        assert!(counts(&mut harness).is_none());
        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn a_symlink_follows_edits_outside_the_listing() -> anyhow::Result<()> {
        let root = tempdir()?;
        let outside = tempdir()?;
        let target = outside.path().join("text.txt");
        fs::write(&target, "original")?;
        std::os::unix::fs::symlink(&target, root.path().join("link.txt"))?;
        let mut harness = browser(root.path())?;
        harness.render()?;
        fs::write(&target, "edited outside")?;
        harness.wait_until(WAIT, |harness| {
            Ok(counts(harness).is_some_and(|counts| counts.words == 2))
        })?;
        assert!(changed(&mut harness));
        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn a_fed_symlink_watches_its_target_directory() -> anyhow::Result<()> {
        let root = tempdir()?;
        let outside = tempdir()?;
        let target = fs::canonicalize(outside.path())?.join("text.txt");
        fs::write(&target, "original")?;
        std::os::unix::fs::symlink(&target, root.path().join("link.txt"))?;
        let feed = crate::feed::testing::ScriptedFeed::default();
        let mut browser = FileSelect::new(root.path())?;
        browser.set_watch_feed(Some(Box::new(feed.clone())));
        let mut harness = Harness::builder(browser)
            .register::<FileSelect>()
            .size(180, 12)
            .build()?;
        harness.render()?;
        let directory = target.parent().unwrap().to_path_buf();
        assert!(
            feed.watched().contains(&(directory, false)),
            "the target's directory is watched: {:?}",
            feed.watched()
        );
        fs::write(&target, "edited outside")?;
        feed.change(&target);
        harness.wait_until(WAIT, |harness| {
            Ok(counts(harness).is_some_and(|counts| counts.words == 2))
        })?;
        Ok(())
    }

    #[test]
    fn a_failed_reload_recovers_with_no_second_filesystem_event() -> anyhow::Result<()> {
        let root = tempdir()?;
        let path = fs::canonicalize(root.path())?.join("text.txt");
        fs::write(&path, "original")?;
        let feed = crate::feed::testing::ScriptedFeed::default();
        let mut browser = FileSelect::new(root.path())?;
        browser.set_watch_feed(Some(Box::new(feed.clone())));
        let mut harness = Harness::builder(browser)
            .register::<FileSelect>()
            .size(180, 12)
            .build()?;
        harness.render()?;
        harness.with_root_widget(|browser: &mut FileSelect| {
            let watch = browser.view_watch.as_mut().unwrap();
            watch.fail_reloads = 1;
        });
        fs::write(&path, "edited once more")?;
        feed.change(&path);
        let retry = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.poll_view(context)
        })?;
        assert!(
            retry.is_some_and(|retry| retry <= RELOAD_RETRY),
            "the failed poll asks to run again, at {retry:?}"
        );
        assert!(
            harness
                .canopy
                .notices()
                .iter()
                .any(|notice| notice.message.contains("injected reload failure")),
            "the failure shows"
        );
        harness.with_root_widget(|browser: &mut FileSelect| {
            let watch = browser.view_watch.as_mut().unwrap();
            assert!(
                matches!(watch.freshness, Freshness::Dirty { .. }),
                "the watch stays dirty"
            );
            // The retry falls due, without a wait.
            watch.freshness = Freshness::Dirty {
                retry_at: Instant::now(),
            };
        });
        // With no further event, the next poll reloads.
        let deadline = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.poll_view(context)
        })?;
        assert_eq!(deadline, None, "a clean watch under a feed has no deadline");
        assert!(counts(&mut harness).is_some_and(|counts| counts.words == 3));
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser
                .view_watch
                .as_ref()
                .unwrap()
                .freshness),
            Freshness::Clean
        );
        Ok(())
    }
}
