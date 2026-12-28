//! Fuzzy filename find over a lazily walked, cached path list.
//!
//! Scoring is `canopy_widgets::fuzzy`'s, fzf's algorithm with path bonuses: a
//! match that starts a path component, and runs of consecutive characters, rank
//! highest. The query follows fzf's syntax: spaces separate terms that must
//! all match, and `^`, `$`, `'`, and `!` anchor, quote, or negate a term. Case
//! is smart: a term with an uppercase letter matches case.
//!
//! The walk is cached per search root and runs only as far as the query needs.
//! Each query first ranks the paths already walked, then walks on until it
//! holds a page of matches from a large enough sample, and then pauses. A
//! longer query needs more paths, so the next edit resumes the walk where it
//! stopped. A query that extends the last one ranks only that query's matches.

use std::{
    borrow::Cow,
    collections::HashMap,
    mem,
    path::{Path, PathBuf},
    time::Instant,
};

use canopy_widgets::fuzzy::{self, Case, Haystack, Pattern};

use super::{
    PARTIAL_BATCH_INTERVAL, Request, Shared, Update, WalkFilter, build_walker, cancelled,
    entry_kind, send_update,
};
use crate::entry::{Detail, Entry, EntryKind, entry_metadata};

/// Candidates scored between cancellation checks.
const CANCEL_STRIDE: usize = 4096;

/// One walked path, relative to the search root.
struct Candidate {
    /// The relative path, with `/` separators.
    path: Box<str>,
    kind: EntryKind,
}

/// The walked paths below one root, and the last query's matches over them.
pub(super) struct Corpus {
    root: PathBuf,
    /// The filter the walk applies.
    filter: WalkFilter,
    /// The paused walk, until it ends.
    walk: Option<ignore::Walk>,
    candidates: Vec<Candidate>,
    /// The relative paths that are not UTF-8, by candidate index, as a
    /// candidate's own path only spells them for display.
    natives: HashMap<u32, PathBuf>,
    /// Entries the walk visited, including the ones it could not read.
    visited: usize,
    skipped: usize,
    /// Whether a limit left an entry out: the walk stopped before its end,
    /// or passed a directory at the depth limit.
    limited: bool,
    /// The query `matches` holds, while they cover every candidate.
    query: Option<String>,
    /// Score and candidate index of each match.
    matches: Vec<(u32, u32)>,
}

impl Corpus {
    /// Start a walk below `root` with `filter`, reading nothing until a
    /// query needs it.
    fn new(root: &Path, filter: WalkFilter) -> Self {
        Self {
            root: root.to_path_buf(),
            filter,
            walk: None,
            candidates: Vec::new(),
            natives: HashMap::new(),
            visited: 0,
            skipped: 0,
            limited: false,
            query: None,
            matches: Vec::new(),
        }
    }

    /// Return whether this corpus caches the walk below `root` with `filter`.
    pub(super) fn walks(&self, root: &Path, filter: WalkFilter) -> bool {
        self.root == root && self.filter == filter
    }

    /// Walk to the next entry and cache it, or return `None` at the end.
    fn walk_next(&mut self, request: &Request) -> Option<u32> {
        let limits = request.limits;
        let walk = self
            .walk
            .get_or_insert_with(|| build_walker(&self.root, limits.depth, self.filter));
        loop {
            let Some(result) = walk.next() else {
                self.walk = None;
                return None;
            };
            // A limit reports only when it leaves an entry out.
            if self.visited >= limits.visits || self.candidates.len() >= limits.corpus {
                self.limited = true;
                self.walk = None;
                return None;
            }
            self.visited += 1;
            let Ok(entry) = result else {
                self.skipped += 1;
                continue;
            };
            if entry.depth() == 0 {
                continue;
            }
            if entry.depth() == limits.depth && entry.file_type().is_some_and(|kind| kind.is_dir())
            {
                self.limited = true;
            }
            let Ok(relative) = entry.path().strip_prefix(&self.root) else {
                self.skipped += 1;
                continue;
            };
            let index = u32::try_from(self.candidates.len()).unwrap_or(u32::MAX);
            let path = relative.to_string_lossy();
            if matches!(path, Cow::Owned(_)) {
                self.natives.insert(index, relative.to_path_buf());
            }
            self.candidates.push(Candidate {
                path: path.into(),
                kind: entry_kind(&entry),
            });
            return Some(index);
        }
    }

    /// Whether the walk may still find more paths.
    fn walking(&self) -> bool {
        // A directory at the depth limit sets `limited` and the walk goes
        // on, so only a walk that has not started asks the flag.
        self.walk.is_some() || (self.visited == 0 && !self.limited)
    }

    /// Return the best `limit` matches as entries, best first, with the
    /// grapheme positions each matched.
    ///
    /// Equal scores prefer the shorter path, then the path that sorts first,
    /// so a basename match beats the same letters deeper in a tree.
    fn ranked(&self, limit: usize, scorer: &mut Scorer) -> (Vec<Entry>, Vec<Box<[u32]>>) {
        let order = |left: &(u32, u32), right: &(u32, u32)| {
            let (left_path, right_path) = (
                &self.candidates[left.1 as usize].path,
                &self.candidates[right.1 as usize].path,
            );
            right
                .0
                .cmp(&left.0)
                .then(left_path.len().cmp(&right_path.len()))
                .then(left_path.cmp(right_path))
        };
        let mut best = self.matches.clone();
        if best.len() > limit {
            best.select_nth_unstable_by(limit, order);
            best.truncate(limit);
        }
        best.sort_unstable_by(order);
        best.into_iter()
            .map(|(_, index)| {
                let candidate = &self.candidates[index as usize];
                let relative = self
                    .natives
                    .get(&index)
                    .map_or(Path::new(&*candidate.path), PathBuf::as_path);
                let entry = Entry {
                    name: candidate.path.to_string(),
                    path: self.root.join(relative),
                    kind: candidate.kind,
                    metadata: None,
                };
                (entry, scorer.positions(index, candidate))
            })
            .unzip()
    }
}

/// A compiled query, the scratch space scoring reuses, and the match
/// positions of the rows it has ranked.
struct Scorer {
    pattern: Pattern,
    matcher: fuzzy::Scorer,
    /// Positions by candidate index. A walk ranks at every flush, and its
    /// best rows change little between flushes.
    positions: HashMap<u32, Box<[u32]>>,
}

impl Scorer {
    fn new(query: &str) -> Self {
        Self {
            pattern: Pattern::new(query, Case::Smart),
            matcher: fuzzy::Scorer::new(Haystack::Paths),
            positions: HashMap::new(),
        }
    }

    /// Score one candidate, or return `None` when it does not match.
    fn score(&mut self, candidate: &Candidate) -> Option<u32> {
        self.matcher.score(&self.pattern, &candidate.path)
    }

    /// Return the positions of the graphemes a match of candidate `index`
    /// used, in order.
    ///
    /// Only the rows a ranking sends pay for positions, which cost more than
    /// a score, and each row pays once per query.
    fn positions(&mut self, index: u32, candidate: &Candidate) -> Box<[u32]> {
        let Self {
            pattern,
            matcher,
            positions,
        } = self;
        positions
            .entry(index)
            .or_insert_with(|| matcher.positions(pattern, &candidate.path).into())
            .clone()
    }
}

/// Return whether every match of `next` also matched `previous`, so ranking
/// `next` need only rescore the matches of `previous`.
///
/// Extending a query adds letters to a term or adds a term, and both narrow.
/// A negated term widens as it grows, and an escape or an end anchor can
/// change what the earlier text meant, so those rank everything again.
fn narrows(previous: &str, next: &str) -> bool {
    next.starts_with(previous) && !previous.contains(['!', '$', '\\'])
}

/// Rank `query` below the request's root, walking on as far as it needs.
///
/// A cancelled request leaves the corpus consistent: each walked path is
/// scored before the next is read, and a rescore cut short drops the cached
/// matches so the next query starts over.
pub(super) fn run(shared: &Shared, request: &Request, query: &str, corpus: &mut Option<Corpus>) {
    let corpus = match corpus {
        Some(corpus) if corpus.walks(&request.root, request.filter) => corpus,
        _ => corpus.insert(Corpus::new(&request.root, request.filter)),
    };
    let limits = request.limits;
    let mut scorer = Scorer::new(query);

    let narrow = corpus
        .query
        .as_deref()
        .is_some_and(|previous| narrows(previous, query));
    let previous = mem::take(&mut corpus.matches);
    corpus.query = None;
    let mut matches = Vec::new();
    let candidates: Box<dyn Iterator<Item = u32>> = if narrow {
        Box::new(previous.iter().map(|&(_, index)| index))
    } else {
        Box::new(0..u32::try_from(corpus.candidates.len()).unwrap_or(u32::MAX))
    };
    for (scored, index) in candidates.enumerate() {
        if scored % CANCEL_STRIDE == 0 && cancelled(shared) {
            return;
        }
        if let Some(score) = scorer.score(&corpus.candidates[index as usize]) {
            matches.push((score, index));
        }
    }
    corpus.matches = matches;
    corpus.query = Some(query.to_owned());
    if !send_ranked(shared, request, corpus, &mut scorer) {
        return;
    }

    let mut last_flush = Instant::now();
    let mut dirty = false;
    while corpus.walking()
        && (corpus.matches.len() < limits.page || corpus.candidates.len() < limits.sample)
    {
        if cancelled(shared) {
            return;
        }
        let Some(index) = corpus.walk_next(request) else {
            break;
        };
        if let Some(score) = scorer.score(&corpus.candidates[index as usize]) {
            corpus.matches.push((score, index));
            dirty = true;
        }
        if dirty && last_flush.elapsed() >= PARTIAL_BATCH_INTERVAL {
            if !send_ranked(shared, request, corpus, &mut scorer) {
                return;
            }
            last_flush = Instant::now();
            dirty = false;
        }
    }
    if dirty && !send_ranked(shared, request, corpus, &mut scorer) {
        return;
    }
    let end = if corpus.walking() {
        Update::Paused
    } else {
        Update::Finished {
            skipped: corpus.skipped,
            limited: corpus.limited,
        }
    };
    let _ = send_update(shared, request.generation, end);
}

/// Send the best matches so far, and whether the receiver still listens.
fn send_ranked(shared: &Shared, request: &Request, corpus: &Corpus, scorer: &mut Scorer) -> bool {
    if cancelled(shared) {
        return false;
    }
    let (mut entries, positions) = corpus.ranked(request.limits.ranked, scorer);
    if request.metadata != Detail::Plain {
        // Metadata belongs to emitted rows, never the larger cached corpus.
        // A repeated ranking rereads these stats without repeating the walk.
        for entry in &mut entries {
            if cancelled(shared) {
                return false;
            }
            entry.metadata = entry_metadata(&entry.path, request.metadata);
        }
    }
    send_update(
        shared,
        request.generation,
        Update::Ranked {
            entries,
            positions,
            matched: corpus.matches.len(),
        },
    )
}

#[cfg(test)]
mod tests {
    use std::{
        fs, thread,
        time::{Duration, Instant},
    };

    use tempfile::TempDir;

    use super::{
        super::{
            FindMode, FindWorker, Limits,
            tests::{SHOW_ALL, touch},
        },
        *,
    };

    /// How a fuzzy search ended, with its last ranking.
    #[derive(Debug, PartialEq)]
    enum End {
        Paused,
        Finished { limited: bool },
    }

    /// Wait for the search to end, and return its last ranking, its match
    /// count, and how it ended.
    fn collect_rows(worker: &mut FindWorker) -> (Vec<Entry>, usize, End) {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut ranked = (Vec::new(), 0);
        loop {
            assert!(Instant::now() < deadline, "search did not end");
            for update in worker.poll() {
                match update {
                    Update::Ranked {
                        entries, matched, ..
                    } => {
                        ranked = (entries, matched);
                    }
                    Update::Paused => return (ranked.0, ranked.1, End::Paused),
                    Update::Finished { limited, .. } => {
                        return (ranked.0, ranked.1, End::Finished { limited });
                    }
                    Update::Entries(_) | Update::Stopped => {
                        panic!("fuzzy search sends rankings")
                    }
                }
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn collect(worker: &mut FindWorker) -> (Vec<String>, usize, End) {
        let (entries, matched, end) = collect_rows(worker);
        (
            entries.into_iter().map(|entry| entry.name).collect(),
            matched,
            end,
        )
    }

    fn search(worker: &mut FindWorker, root: &Path, query: &str, limits: Limits) {
        worker
            .restart_with_limits(
                root.to_path_buf(),
                query,
                FindMode::Fuzzy,
                SHOW_ALL,
                Detail::Plain,
                limits,
            )
            .unwrap();
    }

    #[test]
    fn cached_fuzzy_rankings_read_fresh_metadata_only_when_enabled() {
        let root = TempDir::new().unwrap();
        let path = root.path().join("match.txt");
        touch(&path);
        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        worker
            .restart(
                root.path().to_path_buf(),
                "txt",
                FindMode::Fuzzy,
                SHOW_ALL,
                Detail::Plain,
            )
            .unwrap();
        let (entries, matched, end) = collect_rows(&mut worker);
        assert_eq!((matched, end), (1, End::Finished { limited: false }));
        assert!(entries[0].metadata.is_none());

        // Adding another path proves subsequent metadata reads reuse the
        // completed corpus rather than walking the filesystem again.
        touch(&root.path().join("new.txt"));
        for len in [17, 29] {
            fs::write(&path, vec![b'x'; len]).unwrap();
            worker
                .restart(
                    root.path().to_path_buf(),
                    "txt",
                    FindMode::Fuzzy,
                    SHOW_ALL,
                    Detail::Stat,
                )
                .unwrap();
            let (entries, matched, end) = collect_rows(&mut worker);
            assert_eq!((matched, end), (1, End::Finished { limited: false }));
            assert_eq!(entries[0].name, "match.txt");
            assert_eq!(
                entries[0].metadata.unwrap().len,
                u64::try_from(len).unwrap()
            );
        }
        worker
            .restart(
                root.path().to_path_buf(),
                "txt",
                FindMode::Fuzzy,
                SHOW_ALL,
                Detail::Plain,
            )
            .unwrap();
        let (entries, matched, _) = collect_rows(&mut worker);
        assert_eq!(matched, 1);
        assert!(entries[0].metadata.is_none());
    }

    // APFS refuses a name that is not UTF-8.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_name_that_is_not_utf8_keeps_its_path() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};

        let root = TempDir::new().unwrap();
        let path = root.path().join(OsStr::from_bytes(b"native-\xff.txt"));
        touch(&path);
        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        search(&mut worker, root.path(), "native", Limits::default());
        let (entries, ..) = collect_rows(&mut worker);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "native-\u{fffd}.txt");
        assert_eq!(entries[0].path, path);
    }

    #[test]
    fn boundary_matches_rank_first() {
        let root = TempDir::new().unwrap();
        touch(&root.path().join("src/main.rs"));
        touch(&root.path().join("docs/maintenance/notes.rs"));
        touch(&root.path().join("m/a/i/n.txt"));
        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();

        search(&mut worker, root.path(), "main", Limits::default());
        let (ranked, matched, end) = collect(&mut worker);
        assert_eq!(ranked.first().map(String::as_str), Some("src/main.rs"));
        assert!(ranked.contains(&"m/a/i/n.txt".to_owned()), "{ranked:?}");
        assert_eq!(matched, ranked.len());
        assert_eq!(end, End::Finished { limited: false });

        // An uppercase letter makes the query match case.
        search(&mut worker, root.path(), "Main", Limits::default());
        let (ranked, _, _) = collect(&mut worker);
        assert!(ranked.is_empty(), "{ranked:?}");
    }

    #[test]
    fn a_changed_filter_walks_again_and_hidden_entries_follow_it() {
        let root = TempDir::new().unwrap();
        touch(&root.path().join("src/main.rs"));
        touch(&root.path().join(".hidden/main.rs"));
        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();

        // The cached walk serves a second query under the same filter, and a
        // changed filter drops it: the new walk reads the filesystem again.
        for (hidden, expected) in [
            (false, vec!["src/main.rs"]),
            (true, vec!["src/main.rs", ".hidden/main.rs"]),
            (false, vec!["src/main.rs"]),
        ] {
            let filter = WalkFilter {
                hidden,
                gitignore: true,
            };
            worker
                .restart(
                    root.path().to_path_buf(),
                    "main",
                    FindMode::Fuzzy,
                    filter,
                    Detail::Plain,
                )
                .unwrap();
            let (ranked, _, end) = collect(&mut worker);
            assert_eq!(ranked, expected, "hidden {hidden}");
            assert_eq!(end, End::Finished { limited: false });
        }
    }

    #[test]
    fn a_narrower_query_ranks_the_same_as_a_fresh_one() {
        let root = TempDir::new().unwrap();
        for name in ["alpha/beta.rs", "alphabet.txt", "a/l/p/h/a.md", "gamma.rs"] {
            touch(&root.path().join(name));
        }
        let mut narrowed = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        search(&mut narrowed, root.path(), "al", Limits::default());
        collect(&mut narrowed);
        search(&mut narrowed, root.path(), "alp b", Limits::default());
        let narrowed = collect(&mut narrowed);

        let mut fresh = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        search(&mut fresh, root.path(), "alp b", Limits::default());
        assert_eq!(narrowed, collect(&mut fresh));
        assert_eq!(
            narrowed.0.first().map(String::as_str),
            Some("alpha/beta.rs")
        );
    }

    #[test]
    fn the_walk_pauses_at_a_page_and_a_narrower_query_resumes_it() {
        let root = TempDir::new().unwrap();
        for index in 0..40 {
            touch(&root.path().join(format!("file-{index:02}.txt")));
        }
        touch(&root.path().join("needle.txt"));
        let limits = Limits {
            page: 5,
            sample: 10,
            ranked: 3,
            ..Limits::default()
        };
        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();

        // Every file matches, so a page fills from the first sample.
        search(&mut worker, root.path(), "t", limits);
        let (ranked, matched, end) = collect(&mut worker);
        assert_eq!(end, End::Paused);
        assert_eq!(ranked.len(), 3, "only the best few rows are sent");
        assert!(
            (10..41).contains(&matched),
            "the walk stopped early: {matched}"
        );

        // Only one file matches, so the walk resumes and reaches the end.
        search(&mut worker, root.path(), "tneedle", limits);
        let (ranked, matched, end) = collect(&mut worker);
        assert_eq!(end, End::Finished { limited: false });
        assert_eq!(matched, 0, "{ranked:?}");
        search(&mut worker, root.path(), "needle", limits);
        let (ranked, _, end) = collect(&mut worker);
        assert_eq!(ranked, ["needle.txt"]);
        assert_eq!(end, End::Finished { limited: false });

        // A corpus cap stops the walk and says so.
        let mut capped = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        let limits = Limits {
            corpus: 4,
            ..limits
        };
        search(&mut capped, root.path(), "needle", limits);
        assert_eq!(collect(&mut capped).2, End::Finished { limited: true });

        // A walk that ends at a limit leaves nothing out. The root and the
        // 41 files are 42 visits.
        for limits in [
            Limits {
                corpus: 41,
                ..limits
            },
            Limits {
                visits: 42,
                corpus: Limits::default().corpus,
                ..limits
            },
        ] {
            let mut exact = FindWorker::new(crate::test_support::wake_handle()).unwrap();
            search(&mut exact, root.path(), "needle", limits);
            assert_eq!(collect(&mut exact).2, End::Finished { limited: false });
        }
    }

    #[test]
    fn a_directory_at_the_depth_limit_does_not_end_the_walk() {
        let root = TempDir::new().unwrap();
        for index in 0..24 {
            fs::create_dir(root.path().join(format!("directory{index}"))).unwrap();
        }
        fs::write(root.path().join("needle.txt"), "").unwrap();
        let limits = Limits {
            depth: 1,
            ..Limits::default()
        };
        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        search(&mut worker, root.path(), "needle", limits);
        let (ranked, _, end) = collect(&mut worker);
        assert_eq!(ranked, ["needle.txt"], "the walk passes every directory");
        assert_eq!(end, End::Finished { limited: true });
    }

    #[test]
    fn forgetting_reads_the_filesystem_again() {
        let root = TempDir::new().unwrap();
        touch(&root.path().join("first.txt"));
        let mut worker = FindWorker::new(crate::test_support::wake_handle()).unwrap();
        search(&mut worker, root.path(), "txt", Limits::default());
        assert_eq!(collect(&mut worker).0, ["first.txt"]);

        touch(&root.path().join("second.txt"));
        search(&mut worker, root.path(), "txt", Limits::default());
        assert_eq!(collect(&mut worker).0, ["first.txt"], "the walk is cached");

        worker.forget();
        search(&mut worker, root.path(), "txt", Limits::default());
        assert_eq!(collect(&mut worker).0, ["first.txt", "second.txt"]);
    }

    #[test]
    fn only_extensions_without_negation_or_anchors_narrow() {
        assert!(narrows("ma", "mai"));
        assert!(narrows("ma", "ma in"));
        assert!(!narrows("mai", "ma"));
        assert!(!narrows("!ma", "!mai"));
        assert!(!narrows("ma$", "ma$x"));
    }
}
