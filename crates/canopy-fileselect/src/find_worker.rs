//! Bounded background traversal for recursive glob, content, and fuzzy
//! searches.
//!
//! Searches walk with the `ignore` crate (ripgrep's traversal library), so
//! `.gitignore` filtering is shared across glob, content, and fuzzy searches.
//! Each search walks what the listings show: the hidden-files and gitignore
//! options of the listing filter the walk, so a search finds hidden entries
//! only while the listings show them. Glob matching uses `globset` (ripgrep's
//! glob library); content search uses `grep-searcher` with a `grep-regex`
//! matcher. Fuzzy search ranks a walk it caches between queries.

mod fuzzy;

use std::{
    fs, io, mem,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::TrySendError,
    },
    thread,
    time::{Duration, Instant},
};

use canopy::{
    ScriptEnum,
    runtime::{CancelToken, NodeWakeHandle, Replies, SlotReceiver, WakeSender, Worker},
};
use canopy_widgets::regex_search::{CompiledQuery, RegexMatcher, SearchQuery};
use globset::{GlobBuilder, GlobMatcher};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkMatch};
use ignore::WalkBuilder;

use crate::entry::{Detail, Entry, EntryKind, entry_metadata};

const BATCH_SIZE: usize = 128;
const RESULT_QUEUE_SIZE: usize = 4;
const RESULT_LIMIT: usize = 20_000;
const VISIT_LIMIT: usize = 1_000_000;
const DEPTH_LIMIT: usize = 128;
/// Paths a fuzzy search caches at most.
const CORPUS_LIMIT: usize = 500_000;
/// Matches that fill a fuzzy search's page, so its walk can pause.
const PAGE_MATCHES: usize = 1_000;
/// Paths a fuzzy search walks before it may pause, so a page of matches
/// comes from more than the first corner of a tree.
const SAMPLE_PATHS: usize = 50_000;
/// Best fuzzy matches the results show.
const RANKED_LIMIT: usize = 1_000;
const PARTIAL_BATCH_INTERVAL: Duration = Duration::from_millis(25);
const BACKPRESSURE_RETRY: Duration = Duration::from_millis(2);

/// One incremental update from a recursive search.
pub(crate) enum Update {
    /// Matching entries in filesystem discovery order.
    Entries(Vec<Entry>),
    /// The best fuzzy matches so far, best first, replacing the last ranking.
    /// `positions` holds, for each entry, the grapheme positions in its name
    /// that the query matched. `matched` counts every match, beyond the
    /// ranked few.
    Ranked {
        entries: Vec<Entry>,
        positions: Vec<Box<[u32]>>,
        matched: usize,
    },
    /// The fuzzy walk paused with a page of matches. A narrower query walks
    /// on.
    Paused,
    /// The search ended, possibly after skipping errors or reaching a limit.
    Finished { skipped: usize, limited: bool },
    /// The worker went away before the search ended, as after a panic. The
    /// owner drops the worker, and the next search starts a new one.
    Stopped,
}

/// Which query a search runs: a filename glob, a file-content regex, a fuzzy
/// path query, or a jump through the current listing. Scripts name it in
/// `snake_case`, such as `"glob"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ScriptEnum)]
pub enum FindMode {
    /// Match entry paths against a glob.
    Glob,
    /// Match file contents against a regex; results are the files that match.
    Grep,
    /// Rank relative paths against a fuzzy query, best first.
    Fuzzy,
    /// Rank the current listing in memory. Jump never reaches the worker.
    Jump,
}

/// What a search matches, with its compiled matcher.
enum Query {
    /// Match entry paths against a glob, or basenames when it holds no slash.
    Glob {
        matcher: GlobMatcher,
        match_basename: bool,
    },
    /// Match file contents against a regex; results are the files that match.
    Grep { matcher: RegexMatcher },
    /// Rank relative paths against a fuzzy query.
    Fuzzy { query: String },
}

/// A widget-owned persistent worker for recursive filesystem searches.
///
/// Each search has a generation, which [`Self::restart`] returns. A search
/// ends with [`Update::Finished`] or [`Update::Paused`]; a worker that dies
/// first ends it with [`Update::Stopped`], which [`Self::poll`] reports as
/// soon as it sees the thread gone, whose end also wakes the owner.
pub(crate) struct FindWorker {
    /// The thread, the newest search, and the updates of each search with
    /// its generation.
    worker: Worker<Request, (u64, Update)>,
    /// Drop the cached fuzzy walk before the next search.
    forget: Arc<AtomicBool>,
    /// Whether the current search has sent its last update.
    settled: bool,
    /// Make the thread panic as it takes its next request, for tests.
    #[cfg(test)]
    panic_next: Arc<AtomicBool>,
}

/// What one search shares with the browser: the flag that a newer search
/// or a cancel sets, and the channel of updates.
struct Shared {
    /// Set when a newer search or a cancel replaces the search.
    cancel: CancelToken,
    /// The updates, each with the generation of its search.
    results: WakeSender<(u64, Update)>,
}

/// Which entries a search walks, as the listings filter them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WalkFilter {
    /// Whether entries whose names start with a dot are walked.
    pub(crate) hidden: bool,
    /// Whether the entries that Git ignores stay out of the walk.
    pub(crate) gitignore: bool,
}

struct Request {
    /// The generation of the search, which the thread sets as it takes it.
    generation: u64,
    root: PathBuf,
    query: Query,
    limits: Limits,
    filter: WalkFilter,
    metadata: Detail,
}

#[derive(Clone, Copy)]
struct Limits {
    results: usize,
    visits: usize,
    depth: usize,
    /// Paths a fuzzy search caches.
    corpus: usize,
    /// Matches that let a fuzzy walk pause.
    page: usize,
    /// Paths a fuzzy walk reads before it may pause.
    sample: usize,
    /// Fuzzy matches each ranking sends.
    ranked: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            results: RESULT_LIMIT,
            visits: VISIT_LIMIT,
            depth: DEPTH_LIMIT,
            corpus: CORPUS_LIMIT,
            page: PAGE_MATCHES,
            sample: SAMPLE_PATHS,
            ranked: RANKED_LIMIT,
        }
    }
}

impl FindWorker {
    /// Start this widget's sole persistent search thread. Each update polls
    /// the owner of `wake`.
    pub(crate) fn new(wake: NodeWakeHandle) -> io::Result<Self> {
        let forget = Arc::new(AtomicBool::new(false));
        #[cfg(test)]
        let panic_next = Arc::new(AtomicBool::new(false));
        let worker = {
            let forget = Arc::clone(&forget);
            #[cfg(test)]
            let panic_next = Arc::clone(&panic_next);
            Worker::spawn(
                "canopy-fileselect-find",
                wake,
                RESULT_QUEUE_SIZE,
                move |jobs, results| {
                    worker_loop(&jobs, &results, &forget, || {
                        #[cfg(test)]
                        assert!(
                            !panic_next.swap(false, Ordering::SeqCst),
                            "injected find worker panic"
                        );
                    });
                },
            )?
        };
        Ok(Self {
            worker,
            forget,
            settled: true,
            #[cfg(test)]
            panic_next,
        })
    }

    /// Cancel the current search and start the latest valid non-empty query,
    /// walking the entries `filter` keeps, and return its generation. A
    /// query that does not compile fails with its fault and leaves the
    /// running search alone. An empty query cancels.
    pub(crate) fn restart(
        &mut self,
        root: PathBuf,
        pattern: &str,
        mode: FindMode,
        filter: WalkFilter,
        metadata: Detail,
    ) -> Result<u64, String> {
        self.restart_with_limits(root, pattern, mode, filter, metadata, Limits::default())
    }

    /// Return the generation of the latest search, which a cancel or a
    /// forget also moves on.
    pub(crate) fn generation(&self) -> u64 {
        self.worker.generation()
    }

    fn restart_with_limits(
        &mut self,
        root: PathBuf,
        pattern: &str,
        mode: FindMode,
        filter: WalkFilter,
        metadata: Detail,
        limits: Limits,
    ) -> Result<u64, String> {
        // The query compiles before anything is cancelled, so a fault leaves
        // the running search alone.
        let query = if pattern.is_empty() {
            None
        } else {
            compile(pattern, mode)?
        };
        self.settled = true;
        // An empty query and a jump only cancel what ran before.
        let Some(query) = query else {
            return Ok(self.worker.cancel());
        };
        let request = Request {
            generation: 0,
            root,
            query,
            limits,
            filter,
            metadata,
        };
        // A worker that has gone takes no search: its poll reports it as
        // stopped.
        self.settled = false;
        Ok(self
            .worker
            .send(request)
            .unwrap_or_else(|_| self.worker.generation()))
    }

    /// Make the thread panic as it takes its next request.
    #[cfg(test)]
    pub(crate) fn panic_next(&self) {
        self.panic_next.store(true, Ordering::SeqCst);
    }

    /// Cancel the current search and drop the walk fuzzy search caches, so
    /// the next fuzzy query reads the filesystem again.
    pub(crate) fn forget(&mut self) {
        self.worker.cancel();
        self.settled = true;
        self.forget.store(true, Ordering::SeqCst);
    }

    /// Drain the updates of the active search. A search whose worker died
    /// ends with [`Update::Stopped`].
    pub(crate) fn poll(&mut self) -> Vec<Update> {
        let Replies { replies, gone } = self.worker.poll();
        let generation = self.worker.generation();
        let mut updates: Vec<Update> = replies
            .into_iter()
            .filter(|(sent, _)| *sent == generation)
            .map(|(_, update)| update)
            .collect();
        if updates
            .iter()
            .any(|update| matches!(update, Update::Finished { .. } | Update::Paused))
        {
            self.settled = true;
        }
        if gone && !mem::replace(&mut self.settled, true) {
            updates.push(Update::Stopped);
        }
        updates
    }
}

/// Compile `pattern` for `mode`. Return none for a jump, which ranks the
/// current listing in the browser and never reaches the worker, and for an
/// empty expression, which finds nothing.
fn compile(pattern: &str, mode: FindMode) -> Result<Option<Query>, String> {
    Ok(Some(match mode {
        FindMode::Glob => {
            let matcher = GlobBuilder::new(pattern)
                .literal_separator(true)
                .case_insensitive(false)
                .build()
                .map_err(|error| format!("invalid glob: {}", error.kind()))?
                .compile_matcher();
            Query::Glob {
                matcher,
                match_basename: !pattern.contains('/'),
            }
        }
        FindMode::Grep => {
            let query = CompiledQuery::new(&SearchQuery::regex(pattern))
                .map_err(|error| format!("invalid regex: {error}"))?;
            match query.matcher() {
                Some(matcher) => Query::Grep {
                    matcher: matcher.clone(),
                },
                None => return Ok(None),
            }
        }
        FindMode::Fuzzy => Query::Fuzzy {
            query: pattern.to_owned(),
        },
        FindMode::Jump => return Ok(None),
    }))
}

/// Apply the ignore rules a search and its root check share.
fn configure_ignore(builder: &mut WalkBuilder, respect_ignore: bool) {
    builder
        .parents(respect_ignore)
        .ignore(respect_ignore)
        .git_global(respect_ignore)
        .git_ignore(respect_ignore)
        .git_exclude(respect_ignore)
        .require_git(false)
        .follow_links(false);
}

/// Return whether `root` itself is ignored by the same rules the walk uses.
///
/// A search rooted inside an ignored directory still searches it: the walk
/// then disables ignore filtering. Each ancestor is matched by name, so a
/// nested path under an ignored directory counts too. Matching stops at the
/// first Git directory above `root`.
fn root_is_ignored(root: &Path) -> bool {
    let mut current = root;
    loop {
        let Some(parent) = current.parent() else {
            return false;
        };
        if parent.as_os_str().is_empty() {
            return false;
        }
        if let Some(name) = current.file_name()
            && current.is_dir()
            && ancestor_ignores(parent, Path::new(name))
        {
            return true;
        }
        if current.join(".git").exists() || parent.join(".git").exists() {
            return false;
        }
        current = parent;
    }
}

/// Return whether `parent`'s ignore rules ignore the child `name`.
fn ancestor_ignores(parent: &Path, name: &Path) -> bool {
    let mut builder = WalkBuilder::new(parent);
    configure_ignore(&mut builder, true);
    builder.hidden(false);
    let mut matchers = builder.build_matchers();
    matchers
        .first_mut()
        .is_some_and(|matcher| matcher.matched(name, true).is_ignore())
}

/// A sink that records whether any match occurred and stops after the first.
struct FoundMatch(bool);

impl Sink for FoundMatch {
    type Error = io::Error;

    fn matched(&mut self, _searcher: &Searcher, _mat: &SinkMatch<'_>) -> Result<bool, io::Error> {
        self.0 = true;
        Ok(false)
    }
}

/// Return whether `path` contains a match, or an error when it cannot be read.
fn file_contains(searcher: &mut Searcher, matcher: &RegexMatcher, path: &Path) -> Result<bool, ()> {
    let mut sink = FoundMatch(false);
    searcher
        .search_path(matcher, path, &mut sink)
        .map(|()| sink.0)
        .map_err(|_| ())
}

/// Decide whether a walked entry matches the request.
///
/// Returns an error when the entry's contents cannot be read; the caller
/// counts those as skipped.
fn entry_is_match(
    query: &Query,
    searcher: &mut Searcher,
    entry: &ignore::DirEntry,
    relative: &Path,
) -> Result<bool, ()> {
    match query {
        Query::Glob {
            matcher,
            match_basename,
        } => {
            let candidate = if *match_basename {
                Path::new(entry.file_name())
            } else {
                relative
            };
            Ok(matcher.is_match(candidate))
        }
        Query::Grep { matcher } => {
            // Content search reads regular files alone. A directory has no
            // text, and the open of a pipe that nothing writes never
            // returns. A symlink to a file is searched, and one that leads
            // nowhere counts as unread.
            let regular = match entry.file_type() {
                Some(kind) if kind.is_symlink() => fs::metadata(entry.path())
                    .map(|target| target.is_file())
                    .map_err(|_| ())?,
                Some(kind) => kind.is_file(),
                None => false,
            };
            if regular {
                file_contains(searcher, matcher, entry.path())
            } else {
                Ok(false)
            }
        }
        // Fuzzy search ranks its own cached walk and never streams here.
        Query::Fuzzy { .. } => Ok(false),
    }
}

/// Classify a walked entry the way directory listings do. The walk follows
/// no links, so a symlink's file type is its own.
fn entry_kind(entry: &ignore::DirEntry) -> EntryKind {
    entry.file_type().map_or(EntryKind::Other, EntryKind::from)
}

/// Build the traversal for one search.
///
/// Ignore files are consulted while the filter keeps ignored entries out,
/// except for a walk rooted inside an ignored directory. Hidden entries,
/// such as `.git` and other dotfiles, walk only while the filter shows them.
fn build_walker(root: &Path, depth: usize, filter: WalkFilter) -> ignore::Walk {
    let respect_ignore = filter.gitignore && !root_is_ignored(root);
    let mut builder = WalkBuilder::new(root);
    configure_ignore(&mut builder, respect_ignore);
    builder.hidden(!filter.hidden).max_depth(Some(depth));
    builder.build()
}

/// Serve each search that `jobs` hands over, sending its updates on
/// `results`. `before` runs as the thread takes each search, for tests.
fn worker_loop(
    jobs: &SlotReceiver<Request>,
    results: &WakeSender<(u64, Update)>,
    forget: &AtomicBool,
    before: impl Fn(),
) {
    // Fuzzy search keeps its walk between requests, until the root changes
    // or the owner forgets it.
    let mut corpus = None;
    while let Some(job) = jobs.recv() {
        if forget.swap(false, Ordering::SeqCst) {
            corpus = None;
        }
        before();
        let mut request = job.request;
        request.generation = job.generation;
        let shared = Shared {
            cancel: job.cancel,
            results: results.clone(),
        };
        if let Query::Fuzzy { query } = &request.query {
            fuzzy::run(&shared, &request, query, &mut corpus);
        } else {
            run_search(&shared, &request);
        }
    }
}

fn run_search(shared: &Shared, request: &Request) {
    let mut batch = Vec::with_capacity(BATCH_SIZE);
    let mut matched = 0;
    let mut skipped = 0;
    let mut limited = false;
    let mut last_flush = Instant::now();
    let walker = build_walker(&request.root, request.limits.depth, request.filter);
    let mut searcher = SearcherBuilder::new()
        .binary_detection(BinaryDetection::quit(b'\x00'))
        .line_number(false)
        .multi_line(false)
        .build();

    for (visited, result) in walker.enumerate() {
        if cancelled(shared) {
            return;
        }
        if !batch.is_empty()
            && last_flush.elapsed() >= PARTIAL_BATCH_INTERVAL
            && !flush_batch(shared, request, &mut batch, &mut last_flush)
        {
            return;
        }
        if visited == request.limits.visits {
            limited = true;
            break;
        }

        let Ok(entry) = result else {
            skipped += 1;
            continue;
        };
        if entry.depth() == 0 {
            continue;
        }
        if entry.depth() == request.limits.depth
            && entry.file_type().is_some_and(|kind| kind.is_dir())
        {
            limited = true;
        }
        let Ok(relative) = entry.path().strip_prefix(&request.root) else {
            skipped += 1;
            continue;
        };
        if matched == request.limits.results {
            limited = true;
            break;
        }
        match entry_is_match(&request.query, &mut searcher, &entry, relative) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(()) => {
                skipped += 1;
                continue;
            }
        }

        let kind = entry_kind(&entry);
        let metadata = entry_metadata(entry.path(), request.metadata);
        if cancelled(shared) {
            return;
        }
        batch.push(Entry {
            name: relative.to_string_lossy().into_owned(),
            path: entry.into_path(),
            kind,
            metadata,
        });
        matched += 1;
        if (matched == 1
            || batch.len() == BATCH_SIZE
            || last_flush.elapsed() >= PARTIAL_BATCH_INTERVAL)
            && !flush_batch(shared, request, &mut batch, &mut last_flush)
        {
            return;
        }
    }

    if !batch.is_empty() && !send_update(shared, request.generation, Update::Entries(batch)) {
        return;
    }
    let _ = send_update(
        shared,
        request.generation,
        Update::Finished { skipped, limited },
    );
}

fn flush_batch(
    shared: &Shared,
    request: &Request,
    batch: &mut Vec<Entry>,
    last_flush: &mut Instant,
) -> bool {
    let entries = mem::replace(batch, Vec::with_capacity(BATCH_SIZE));
    if !send_update(shared, request.generation, Update::Entries(entries)) {
        return false;
    }
    *last_flush = Instant::now();
    true
}

/// Return whether a newer search or a cancel replaced the search.
fn cancelled(shared: &Shared) -> bool {
    shared.cancel.is_cancelled()
}

/// Send `update` of the search `generation`, waiting while the channel is
/// full, and return whether the browser still listens. A replaced search
/// sends nothing more.
fn send_update(shared: &Shared, generation: u64, update: Update) -> bool {
    let mut sent = (generation, update);
    loop {
        if cancelled(shared) {
            return false;
        }
        match shared.results.try_send(sent) {
            Ok(()) => return true,
            Err(TrySendError::Disconnected(_)) => return false,
            Err(TrySendError::Full(returned)) => {
                sent = returned;
                thread::park_timeout(BACKPRESSURE_RETRY);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        process::Command,
        time::{Duration, Instant},
    };

    use tempfile::TempDir;

    use super::*;

    /// The filter of listings that show hidden entries and hide what Git
    /// ignores.
    pub(super) const SHOW_ALL: WalkFilter = WalkFilter {
        hidden: true,
        gitignore: true,
    };

    pub(super) fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, b"test").unwrap();
    }

    fn collect(worker: &mut FindWorker) -> (Vec<Entry>, usize, bool, usize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut entries = Vec::new();
        let mut finish = None;
        let mut finish_count = 0;
        while Instant::now() < deadline && finish.is_none() {
            for update in worker.poll() {
                match update {
                    Update::Entries(mut batch) => {
                        assert!(batch.len() <= BATCH_SIZE);
                        entries.append(&mut batch);
                    }
                    Update::Finished { skipped, limited } => {
                        finish_count += 1;
                        finish = Some((skipped, limited));
                    }
                    Update::Ranked { .. } | Update::Paused | Update::Stopped => {
                        panic!("glob and content search stream entries")
                    }
                }
            }
            thread::sleep(Duration::from_millis(1));
        }
        let (skipped, limited) = finish.expect("search did not finish");
        for update in worker.poll() {
            if matches!(update, Update::Finished { .. }) {
                finish_count += 1;
            }
        }
        (entries, skipped, limited, finish_count)
    }

    fn names(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|entry| entry.name.as_str()).collect()
    }

    #[test]
    fn glob_and_grep_read_metadata_only_when_requested() {
        let root = TempDir::new().unwrap();
        fs::create_dir(root.path().join("nested")).unwrap();
        fs::write(root.path().join("first.txt"), "needle").unwrap();
        fs::write(root.path().join("nested/second.txt"), "needle\nwith bytes").unwrap();
        fs::write(root.path().join("unmatched.rs"), "other").unwrap();
        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        let details = [Detail::Plain, Detail::Stat, Detail::Lines, Detail::Plain];
        for (mode, pattern) in [(FindMode::Glob, "*.txt"), (FindMode::Grep, "needle")] {
            for detail in details {
                worker
                    .restart(root.path().to_path_buf(), pattern, mode, SHOW_ALL, detail)
                    .unwrap();
                let (entries, skipped, limited, finish_count) = collect(&mut worker);
                assert_eq!(entries.len(), 2);
                assert_eq!((skipped, limited, finish_count), (0, false, 1));
                for entry in entries {
                    assert_eq!(entry.metadata.is_some(), detail != Detail::Plain);
                    if let Some(metadata) = entry.metadata {
                        let first = entry.name == "first.txt";
                        assert_eq!(metadata.len, if first { 6 } else { 17 });
                        let lines = metadata.lines.map(|count| count.lines);
                        let expected =
                            (detail == Detail::Lines).then_some(if first { 1 } else { 2 });
                        assert_eq!(lines, expected, "only the lines column reads the files");
                    }
                }
            }
        }
    }

    #[test]
    fn basename_and_relative_patterns_have_expected_semantics() {
        let root = TempDir::new().unwrap();
        touch(&root.path().join("top.txt"));
        touch(&root.path().join("nested/child.txt"));
        touch(&root.path().join("nested/deep/leaf.txt"));
        touch(&root.path().join("nested/UPPER.TXT"));
        touch(&root.path().join(".hidden.txt"));

        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        worker
            .restart(
                root.path().to_path_buf(),
                "*.txt",
                FindMode::Glob,
                SHOW_ALL,
                Detail::Plain,
            )
            .unwrap();
        let (entries, skipped, limited, finish_count) = collect(&mut worker);
        let found = names(&entries);
        assert!(found.contains(&"top.txt"), "found: {found:?}");
        assert!(found.contains(&"nested/child.txt"), "found: {found:?}");
        assert!(found.contains(&"nested/deep/leaf.txt"), "found: {found:?}");
        assert!(found.contains(&".hidden.txt"), "found: {found:?}");
        assert!(!found.contains(&"nested/UPPER.TXT"));
        assert_eq!(skipped, 0);
        assert!(!limited);
        assert_eq!(finish_count, 1);

        worker
            .restart(
                root.path().to_path_buf(),
                "nested/*.txt",
                FindMode::Glob,
                SHOW_ALL,
                Detail::Plain,
            )
            .unwrap();
        let (entries, _, _, _) = collect(&mut worker);
        assert_eq!(names(&entries), vec!["nested/child.txt"]);

        worker
            .restart(
                root.path().to_path_buf(),
                "nested/**/*.txt",
                FindMode::Glob,
                SHOW_ALL,
                Detail::Plain,
            )
            .unwrap();
        let (entries, _, _, _) = collect(&mut worker);
        let found = names(&entries);
        assert!(found.contains(&"nested/child.txt"));
        assert!(found.contains(&"nested/deep/leaf.txt"));

        worker
            .restart(
                root.path().to_path_buf(),
                "*.rs",
                FindMode::Glob,
                SHOW_ALL,
                Detail::Plain,
            )
            .unwrap();
        let (entries, skipped, limited, finish_count) = collect(&mut worker);
        assert!(entries.is_empty());
        assert_eq!(skipped, 0);
        assert!(!limited);
        assert_eq!(finish_count, 1);
    }

    #[test]
    fn an_invalid_pattern_keeps_the_search_and_an_empty_one_cancels() {
        let root = TempDir::new().unwrap();
        touch(&root.path().join("match.txt"));
        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        let restart = |worker: &mut FindWorker, pattern: &str, mode: FindMode| {
            worker.restart(
                root.path().to_path_buf(),
                pattern,
                mode,
                SHOW_ALL,
                Detail::Plain,
            )
        };

        let running = restart(&mut worker, "*.txt", FindMode::Glob).unwrap();
        assert!(restart(&mut worker, "[", FindMode::Glob).is_err());
        restart(&mut worker, "(", FindMode::Grep).unwrap_err();
        assert_eq!(worker.generation(), running, "a fault cancels nothing");
        let (entries, ..) = collect(&mut worker);
        assert_eq!(names(&entries), ["match.txt"], "the valid search goes on");

        restart(&mut worker, "*.txt", FindMode::Glob).unwrap();
        let cancel = restart(&mut worker, "", FindMode::Glob).unwrap();
        assert!(cancel > running);
        thread::sleep(Duration::from_millis(10));
        assert!(worker.poll().is_empty());
    }

    #[test]
    fn a_worker_that_dies_stops_its_search() {
        let root = TempDir::new().unwrap();
        touch(&root.path().join("match.txt"));
        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        worker.panic_next();
        worker
            .restart(
                root.path().to_path_buf(),
                "*.txt",
                FindMode::Glob,
                SHOW_ALL,
                Detail::Plain,
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut updates = Vec::new();
        while Instant::now() < deadline && updates.is_empty() {
            updates = worker.poll();
            thread::yield_now();
        }
        assert!(
            matches!(updates.as_slice(), [Update::Stopped]),
            "the dead worker ends its search"
        );
        assert!(worker.poll().is_empty(), "once");
    }

    #[test]
    fn pattern_errors_name_the_fault_on_one_line() {
        let root = TempDir::new().unwrap();
        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        let mut error = |pattern, mode| {
            worker
                .restart(
                    root.path().to_path_buf(),
                    pattern,
                    mode,
                    SHOW_ALL,
                    Detail::Plain,
                )
                .unwrap_err()
        };
        assert_eq!(error("(", FindMode::Grep), "invalid regex: unclosed group");
        assert_eq!(
            error(r"\p{Nope}", FindMode::Grep),
            "invalid regex: Unicode property not found"
        );
        assert_eq!(
            error("[", FindMode::Glob),
            "invalid glob: unclosed character class; missing ']'"
        );
    }

    #[test]
    fn restart_only_delivers_the_latest_search() {
        let old_root = TempDir::new().unwrap();
        let new_root = TempDir::new().unwrap();
        for index in 0..1_000 {
            touch(&old_root.path().join(format!("old-{index}.txt")));
        }
        touch(&new_root.path().join("fresh.txt"));

        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        worker
            .restart(
                old_root.path().to_path_buf(),
                "*.txt",
                FindMode::Glob,
                SHOW_ALL,
                Detail::Stat,
            )
            .unwrap();
        worker
            .restart(
                new_root.path().to_path_buf(),
                "*.txt",
                FindMode::Glob,
                SHOW_ALL,
                Detail::Plain,
            )
            .unwrap();
        let (entries, skipped, limited, finish_count) = collect(&mut worker);
        assert_eq!(names(&entries), vec!["fresh.txt"]);
        assert!(
            entries[0].metadata.is_none(),
            "cancelled request metadata does not leak"
        );
        assert_eq!(skipped, 0);
        assert!(!limited);
        assert_eq!(finish_count, 1);
    }

    #[test]
    fn first_match_streams_before_the_rest_of_the_batch() {
        let root = TempDir::new().unwrap();
        touch(&root.path().join("first.txt"));
        touch(&root.path().join("second.txt"));
        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        worker
            .restart(
                root.path().to_path_buf(),
                "*.txt",
                FindMode::Glob,
                SHOW_ALL,
                Detail::Plain,
            )
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let updates = worker.poll();
            if let Some(update) = updates.first() {
                let Update::Entries(entries) = update else {
                    panic!("search finished before delivering its first entry");
                };
                assert_eq!(entries.len(), 1);
                break;
            }
            assert!(Instant::now() < deadline, "search did not stream a match");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn injectable_limits_report_truncation() {
        let root = TempDir::new().unwrap();
        for index in 0..10 {
            touch(&root.path().join(format!("file-{index}.txt")));
        }
        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        worker
            .restart_with_limits(
                root.path().to_path_buf(),
                "*.txt",
                FindMode::Glob,
                SHOW_ALL,
                Detail::Plain,
                Limits {
                    results: 3,
                    visits: 100,
                    depth: 128,
                    ..Limits::default()
                },
            )
            .unwrap();
        let (entries, skipped, limited, finish_count) = collect(&mut worker);
        assert_eq!(entries.len(), 3);
        assert_eq!(skipped, 0);
        assert!(limited);
        assert_eq!(finish_count, 1);

        worker
            .restart_with_limits(
                root.path().to_path_buf(),
                "*",
                FindMode::Glob,
                SHOW_ALL,
                Detail::Plain,
                Limits {
                    results: 100,
                    visits: 2,
                    depth: 128,
                    ..Limits::default()
                },
            )
            .unwrap();
        let (entries, _, limited, _) = collect(&mut worker);
        assert!(entries.len() <= 2);
        assert!(limited);

        // The root and its one file use the whole budget, and nothing is
        // left out.
        let single = TempDir::new().unwrap();
        touch(&single.path().join("only.txt"));
        worker
            .restart_with_limits(
                single.path().to_path_buf(),
                "*",
                FindMode::Glob,
                SHOW_ALL,
                Detail::Plain,
                Limits {
                    results: 100,
                    visits: 2,
                    depth: 128,
                    ..Limits::default()
                },
            )
            .unwrap();
        let (entries, _, limited, _) = collect(&mut worker);
        assert_eq!(entries.len(), 1);
        assert!(
            !limited,
            "a walk that ends at the visit limit omits nothing"
        );

        let deep_root = TempDir::new().unwrap();
        touch(&deep_root.path().join("directory/omitted/file.txt"));
        worker
            .restart_with_limits(
                deep_root.path().to_path_buf(),
                "*",
                FindMode::Glob,
                SHOW_ALL,
                Detail::Plain,
                Limits {
                    results: 100,
                    visits: 100,
                    depth: 1,
                    ..Limits::default()
                },
            )
            .unwrap();
        let (entries, _, limited, _) = collect(&mut worker);
        assert_eq!(names(&entries), vec!["directory"]);
        assert!(limited);
    }

    #[test]
    fn traversal_errors_are_counted_and_still_finish() {
        let root = TempDir::new().unwrap();
        let missing = root.path().join("missing");
        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        worker
            .restart(missing, "*", FindMode::Glob, SHOW_ALL, Detail::Plain)
            .unwrap();
        let (entries, skipped, limited, finish_count) = collect(&mut worker);
        assert!(entries.is_empty());
        assert_eq!(skipped, 1);
        assert!(!limited);
        assert_eq!(finish_count, 1);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_cycles_are_returned_but_never_followed() {
        use std::os::unix::fs::symlink;

        let root = TempDir::new().unwrap();
        fs::create_dir(root.path().join("directory")).unwrap();
        symlink(root.path(), root.path().join("directory/cycle")).unwrap();
        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        worker
            .restart(
                root.path().to_path_buf(),
                "*",
                FindMode::Glob,
                SHOW_ALL,
                Detail::Plain,
            )
            .unwrap();
        let (entries, skipped, limited, _) = collect(&mut worker);
        let cycle = entries
            .iter()
            .find(|entry| entry.name == "directory/cycle")
            .unwrap();
        assert!(matches!(cycle.kind, EntryKind::Symlink));
        assert_eq!(entries.len(), 2);
        assert_eq!(skipped, 0);
        assert!(!limited);
    }

    #[cfg(unix)]
    #[test]
    fn grep_reads_regular_files_alone() {
        use std::os::unix::fs::symlink;

        let root = TempDir::new().unwrap();
        fs::write(root.path().join("match.rs"), "fn needle() {}\n").unwrap();
        symlink(root.path().join("match.rs"), root.path().join("link.rs")).unwrap();
        symlink(root.path().join("nowhere"), root.path().join("broken.rs")).unwrap();
        // The open of a pipe that nothing writes would never return.
        let made = Command::new("mkfifo")
            .arg(root.path().join("pipe"))
            .status()
            .unwrap();
        assert!(made.success(), "mkfifo makes a pipe");
        symlink(root.path().join("pipe"), root.path().join("pipe-link")).unwrap();

        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        worker
            .restart(
                root.path().to_path_buf(),
                "needle",
                FindMode::Grep,
                SHOW_ALL,
                Detail::Plain,
            )
            .unwrap();
        let (entries, skipped, _, finish_count) = collect(&mut worker);
        let mut found = names(&entries);
        found.sort_unstable();
        assert_eq!(found, ["link.rs", "match.rs"]);
        assert_eq!(skipped, 1, "the link that leads nowhere is unread");
        assert_eq!(finish_count, 1);
    }

    #[test]
    fn grep_lists_files_whose_contents_match() {
        let root = TempDir::new().unwrap();
        fs::write(root.path().join("match.rs"), "fn needle() {}\n").unwrap();
        fs::write(root.path().join("other.rs"), "fn plain() {}\n").unwrap();
        fs::create_dir(root.path().join("sub")).unwrap();
        fs::write(root.path().join("sub/nested.txt"), "a needle here\n").unwrap();

        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        worker
            .restart(
                root.path().to_path_buf(),
                "needle",
                FindMode::Grep,
                SHOW_ALL,
                Detail::Plain,
            )
            .unwrap();
        let (entries, skipped, limited, finish_count) = collect(&mut worker);
        let found = names(&entries);
        assert!(found.contains(&"match.rs"), "found: {found:?}");
        assert!(found.contains(&"sub/nested.txt"), "found: {found:?}");
        assert!(!found.contains(&"other.rs"), "found: {found:?}");
        assert_eq!(skipped, 0);
        assert!(!limited);
        assert_eq!(finish_count, 1);
    }

    #[test]
    fn grep_supports_regex_and_skips_binary_files() {
        let root = TempDir::new().unwrap();
        fs::write(root.path().join("code.rs"), "fn main() {}\n").unwrap();
        fs::write(root.path().join("binary.bin"), b"fn \x00 main\n").unwrap();

        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        worker
            .restart(
                root.path().to_path_buf(),
                "fn\\s+main",
                FindMode::Grep,
                SHOW_ALL,
                Detail::Plain,
            )
            .unwrap();
        let (entries, _, _, _) = collect(&mut worker);
        let found = names(&entries);
        assert!(found.contains(&"code.rs"), "found: {found:?}");
        assert!(!found.contains(&"binary.bin"), "found: {found:?}");
    }

    #[test]
    fn grep_never_lists_directories() {
        let root = TempDir::new().unwrap();
        fs::create_dir(root.path().join("needle")).unwrap();
        fs::write(root.path().join("needle/file.txt"), "nothing\n").unwrap();

        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        worker
            .restart(
                root.path().to_path_buf(),
                "needle",
                FindMode::Grep,
                SHOW_ALL,
                Detail::Plain,
            )
            .unwrap();
        let (entries, _, _, _) = collect(&mut worker);
        assert!(entries.is_empty(), "found: {:?}", names(&entries));
    }

    /// Make `root` a worktree, as far as the ignore rules can tell.
    fn init_git_repo(root: &Path) {
        fs::create_dir(root.join(".git")).unwrap();
    }

    #[test]
    fn searches_respect_gitignore_while_the_filter_asks() {
        let root = TempDir::new().unwrap();
        init_git_repo(root.path());
        fs::write(root.path().join(".gitignore"), "ignored/\n").unwrap();
        fs::create_dir(root.path().join("ignored")).unwrap();
        fs::write(root.path().join("ignored/skip.txt"), "content\n").unwrap();
        fs::write(root.path().join("kept.txt"), "content\n").unwrap();

        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        for (mode, pattern) in [(FindMode::Glob, "*.txt"), (FindMode::Grep, "content")] {
            for gitignore in [true, false] {
                let filter = WalkFilter {
                    hidden: false,
                    gitignore,
                };
                worker
                    .restart(
                        root.path().to_path_buf(),
                        pattern,
                        mode,
                        filter,
                        Detail::Plain,
                    )
                    .unwrap();
                let (entries, _, _, _) = collect(&mut worker);
                let found = names(&entries);
                assert!(found.contains(&"kept.txt"), "{mode:?}: found: {found:?}");
                assert_eq!(
                    found.contains(&"ignored/skip.txt"),
                    !gitignore,
                    "{mode:?} gitignore {gitignore}: found: {found:?}"
                );
            }
        }
    }

    #[test]
    fn searches_walk_hidden_entries_only_while_the_filter_shows_them() {
        let root = TempDir::new().unwrap();
        init_git_repo(root.path());
        fs::write(root.path().join("visible.txt"), "needle\n").unwrap();
        fs::write(root.path().join(".hidden.txt"), "needle\n").unwrap();
        fs::write(root.path().join(".git/needle.txt"), "needle\n").unwrap();

        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        for (mode, pattern) in [(FindMode::Glob, "*.txt"), (FindMode::Grep, "needle")] {
            for hidden in [false, true] {
                let filter = WalkFilter {
                    hidden,
                    gitignore: true,
                };
                worker
                    .restart(
                        root.path().to_path_buf(),
                        pattern,
                        mode,
                        filter,
                        Detail::Plain,
                    )
                    .unwrap();
                let (entries, _, _, _) = collect(&mut worker);
                let mut found = names(&entries);
                found.sort_unstable();
                let expected = if hidden {
                    vec![".git/needle.txt", ".hidden.txt", "visible.txt"]
                } else {
                    vec!["visible.txt"]
                };
                assert_eq!(found, expected, "{mode:?} hidden {hidden}");
            }
        }
    }

    #[test]
    fn searches_inside_an_ignored_directory_still_search() {
        let root = TempDir::new().unwrap();
        init_git_repo(root.path());
        fs::write(root.path().join(".gitignore"), "ignored/\n").unwrap();
        fs::create_dir(root.path().join("ignored")).unwrap();
        fs::write(root.path().join("ignored/skip.txt"), "content\n").unwrap();

        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        worker
            .restart(
                root.path().join("ignored"),
                "*.txt",
                FindMode::Glob,
                SHOW_ALL,
                Detail::Plain,
            )
            .unwrap();
        let (entries, _, _, _) = collect(&mut worker);
        assert_eq!(names(&entries), vec!["skip.txt"]);

        worker
            .restart(
                root.path().join("ignored"),
                "content",
                FindMode::Grep,
                SHOW_ALL,
                Detail::Plain,
            )
            .unwrap();
        let (entries, _, _, _) = collect(&mut worker);
        assert_eq!(names(&entries), vec!["skip.txt"]);

        fs::create_dir(root.path().join("ignored/nested")).unwrap();
        fs::write(root.path().join("ignored/nested/deeper.txt"), "content\n").unwrap();
        worker
            .restart(
                root.path().join("ignored/nested"),
                "*.txt",
                FindMode::Glob,
                SHOW_ALL,
                Detail::Plain,
            )
            .unwrap();
        let (entries, _, _, _) = collect(&mut worker);
        assert_eq!(names(&entries), vec!["deeper.txt"]);
    }
}
