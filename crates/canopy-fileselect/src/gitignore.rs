//! The entries Git ignores below a root, such as build output.
//!
//! A notes root inside a Git worktree can hold `target` or `node_modules`,
//! which can outgrow the link index and churn its watch, so the index skips
//! the directories Git ignores. The listings hide every entry Git ignores
//! when the gitignore option is on. The rules are Git's: each directory's
//! `.gitignore`, the repository's `info/exclude`, and the global excludes.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use ignore::{
    Match,
    gitignore::{Gitignore, GitignoreBuilder},
};

use crate::feed::WatchFilter;

/// The file that holds a directory's own rules.
const GITIGNORE: &str = ".gitignore";

/// The most bytes of a file with rules. Git ignores a larger one.
const MAX_RULES: u64 = 100 * 1024 * 1024;

/// Git's ignore rules for the entries below one root.
pub(crate) struct GitIgnores {
    /// The root, whose own place in the repository is never checked.
    root: PathBuf,
    /// The worktree that holds the root.
    worktree: PathBuf,
    /// The repository's `info/exclude`, then the global excludes, in the
    /// order they take precedence.
    repository: Vec<Gitignore>,
    /// Each directory's `.gitignore`, read on first use, or nothing for a
    /// directory without rules.
    directories: Mutex<HashMap<PathBuf, Option<Arc<Gitignore>>>>,
}

impl GitIgnores {
    /// The rules for the entries below `root`, or nothing when no Git
    /// worktree holds it.
    pub(crate) fn new(root: &Path) -> Option<Self> {
        let worktree = root
            .ancestors()
            .find(|directory| directory.join(".git").exists())?
            .to_path_buf();
        let mut repository = Vec::new();
        if let Some(git_dir) = common_dir(&worktree) {
            let path = git_dir.join("info/exclude");
            let mut exclude = GitignoreBuilder::new(&worktree);
            if holds_rules(&path) {
                // An unreadable file adds nothing. A line that does not parse
                // leaves the others to apply, as it does in a `.gitignore`.
                exclude.add(path);
            }
            if let Ok(exclude) = exclude.build()
                && !exclude.is_empty()
            {
                repository.push(exclude);
            }
        }
        let (global, _) = GitignoreBuilder::new(&worktree).build_global();
        repository.push(global);
        Some(Self {
            root: root.to_path_buf(),
            worktree,
            repository,
            directories: Mutex::default(),
        })
    }

    /// Whether Git ignores `path`, an entry below the root, which is a
    /// directory if `is_dir` is set.
    ///
    /// Only the entry's own name counts: an entry inside a directory that Git
    /// ignores is not ignored for that. A symlink is a file to Git.
    pub(crate) fn ignores_entry(&self, path: &Path, is_dir: bool) -> bool {
        let Some(parent) = path.parent() else {
            return false;
        };
        // The deepest rules take precedence, then the repository's.
        for directory in parent.ancestors() {
            if !directory.starts_with(&self.worktree) {
                break;
            }
            if let Some(rules) = self.rules(directory) {
                match rules.matched(path, is_dir) {
                    Match::Ignore(_) => return true,
                    Match::Whitelist(_) => return false,
                    Match::None => {}
                }
            }
        }
        self.repository
            .iter()
            .find_map(|rules| match rules.matched(path, is_dir) {
                Match::Ignore(_) => Some(true),
                Match::Whitelist(_) => Some(false),
                Match::None => None,
            })
            .unwrap_or(false)
    }

    /// Whether `path`, at or below the root, lies in a directory Git ignores
    /// below the root, or is one.
    ///
    /// A watch's filter asks this of each event. An event for a
    /// `.gitignore` reads its rules again.
    pub(crate) fn ignores(&self, path: &Path) -> bool {
        if path.file_name().is_some_and(|name| name == GITIGNORE)
            && let Some(directory) = path.parent()
        {
            self.forget(directory);
        }
        let Ok(below) = path.strip_prefix(&self.root) else {
            return false;
        };
        let mut directory = self.root.clone();
        let mut parts = below.components().peekable();
        while let Some(part) = parts.next() {
            directory.push(part);
            // The last part is the path itself, which counts only as a
            // directory.
            if parts.peek().is_none() && !directory.is_dir() {
                return false;
            }
            if self.ignores_entry(&directory, true) {
                return true;
            }
        }
        false
    }

    /// Forget the rules of `directory`'s own `.gitignore`, so the next use
    /// reads them again.
    pub(crate) fn forget(&self, directory: &Path) {
        self.lock().remove(directory);
    }

    /// The rules of `directory`'s own `.gitignore`, read once.
    fn rules(&self, directory: &Path) -> Option<Arc<Gitignore>> {
        if let Some(rules) = self.lock().get(directory) {
            return rules.clone();
        }
        let path = directory.join(GITIGNORE);
        let rules = holds_rules(&path)
            .then(|| Gitignore::new(path).0)
            .filter(|rules| !rules.is_empty())
            .map(Arc::new);
        self.lock().insert(directory.to_path_buf(), rules.clone());
        rules
    }

    /// Lock the directory rules, ignoring poisoning.
    fn lock(&self) -> MutexGuard<'_, HashMap<PathBuf, Option<Arc<Gitignore>>>> {
        self.directories
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// The generation of the ignore rules, which a change to an ignore file
/// moves on. The watch filters move it, and the flat listing's worker reads
/// it: a new generation drops the ignored marks the worker cached.
#[derive(Clone, Default)]
pub(crate) struct Rules(Arc<AtomicU64>);

impl Rules {
    /// Return the current generation.
    pub(crate) fn generation(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }

    /// Note that an ignore file changed.
    pub(crate) fn changed(&self) {
        self.0.fetch_add(1, Ordering::AcqRel);
    }
}

/// Return whether `path` names a file that holds ignore rules: a
/// directory's `.gitignore`, or a repository's `info/exclude`.
fn is_ignore_file(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == GITIGNORE) || path.ends_with(".git/info/exclude")
}

/// The filter that a host's own watch uses to drop changes in directories
/// Git ignores below `root`, such as build output. It keeps its rules fresh
/// as [`watch_filter`] does. A root outside a worktree has no filter.
#[must_use]
pub fn ignored_watch_filter(root: &Path) -> Option<WatchFilter> {
    watch_filter(root, &Rules::default())
}

/// The filter that drops a watch's changes in directories Git ignores below
/// `root`, such as build output, which churn without changing what a listing
/// or an index shows. A root outside a worktree has no filter.
///
/// The filter keeps its own rules fresh: a `.gitignore` event drops the
/// rules it cached for that directory. A change to an ignore file outside
/// the ignored directories passes, and moves `rules` on, so the worker
/// marks its rows again. An ignore file inside an ignored directory, such
/// as one a tool writes into its build output, changes nothing.
pub(crate) fn watch_filter(root: &Path, rules: &Rules) -> Option<WatchFilter> {
    let rules = rules.clone();
    GitIgnores::new(root).map(|ignored| {
        let filter: WatchFilter = Arc::new(move |path| {
            let dropped = ignored.ignores(path);
            if !dropped && is_ignore_file(path) {
                rules.changed();
            }
            !dropped
        });
        filter
    })
}

/// The directory that holds `worktree`'s shared Git files, such as
/// `info/exclude`: its `.git` directory, or for a linked worktree, the main
/// repository's.
fn common_dir(worktree: &Path) -> Option<PathBuf> {
    let marker = worktree.join(".git");
    if marker.is_dir() {
        return Some(marker);
    }
    let text = read_small(&marker)?;
    let git_dir = worktree.join(text.strip_prefix("gitdir:")?.trim());
    match read_small(&git_dir.join("commondir")) {
        Some(common) => Some(git_dir.join(common.trim())),
        None => Some(git_dir),
    }
}

/// Return whether `path` names a file whose rules can be read, or links to
/// one: a regular file of at most [`MAX_RULES`] bytes.
///
/// The open of a FIFO waits for a writer, and a device such as `/dev/zero`
/// never ends, so either would hold the listing that asks for the rules.
/// Such a file in place of one with rules is not opened, and gives none, as
/// an unreadable file does.
fn holds_rules(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_file() && metadata.len() <= MAX_RULES)
}

/// The text of a small Git marker file, read at most 4 KiB.
fn read_small(path: &Path) -> Option<String> {
    use std::io::Read as _;

    if !holds_rules(path) {
        return None;
    }
    let mut text = String::new();
    fs::File::open(path)
        .ok()?
        .take(4096)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap, fs, io, os::unix::fs::symlink, path::Path, process::Command,
        sync::mpsc, thread, time::Duration,
    };

    use tempfile::{TempDir, tempdir};

    use super::{GitIgnores, MAX_RULES, Rules, watch_filter};

    /// Each file that the rules of [`linked_worktree`] come from, with the
    /// names its worktree still ignores when that file gives nothing.
    const RULE_FILES: [(&str, &[&str]); 4] = [
        ("tree/.gitignore", &["excluded"]),
        ("tree/.git", &["local"]),
        ("main/.git/worktrees/tree/commondir", &["local"]),
        ("main/.git/info/exclude", &["local"]),
    ];

    /// Lay out a repository at `main` that excludes `excluded`, and a linked
    /// worktree of it at `tree` that ignores `local`.
    fn linked_worktree() -> io::Result<TempDir> {
        let site = tempdir()?;
        let main = site.path().join("main/.git");
        let tree = site.path().join("tree");
        fs::create_dir_all(main.join("info"))?;
        fs::create_dir_all(main.join("worktrees/tree"))?;
        fs::create_dir(&tree)?;
        fs::write(main.join("info/exclude"), "excluded\n")?;
        fs::write(main.join("worktrees/tree/commondir"), "../..\n")?;
        fs::write(tree.join(".git"), "gitdir: ../main/.git/worktrees/tree\n")?;
        fs::write(tree.join(".gitignore"), "local\n")?;
        Ok(site)
    }

    /// The names the worktree of a [`linked_worktree`] at `site` ignores.
    fn ignored_names(site: &Path) -> Vec<&'static str> {
        let tree = site.join("tree");
        let ignored = GitIgnores::new(&tree).expect("a worktree holds the root");
        ["local", "excluded"]
            .into_iter()
            .filter(|name| ignored.ignores_entry(&tree.join(name), false))
            .collect()
    }

    #[test]
    fn the_rules_of_each_directory_and_the_repository_apply() -> io::Result<()> {
        let site = tempdir()?;
        let root = fs::canonicalize(site.path())?;
        fs::create_dir_all(root.join(".git/info"))?;
        fs::write(root.join(".git/info/exclude"), "excluded/\n")?;
        fs::write(root.join(".gitignore"), "target/\nnotes.log\n")?;
        for directory in ["target", "excluded", "docs/build", "docs/kept", "notes"] {
            fs::create_dir_all(root.join(directory))?;
        }
        fs::write(root.join("docs/.gitignore"), "build/\n!kept/\n")?;
        let ignored = GitIgnores::new(&root).expect("a worktree holds the root");
        assert!(ignored.ignores_entry(&root.join("target"), true));
        assert!(ignored.ignores_entry(&root.join("excluded"), true));
        assert!(ignored.ignores_entry(&root.join("docs/build"), true));
        assert!(!ignored.ignores_entry(&root.join("docs/kept"), true));
        assert!(!ignored.ignores_entry(&root.join("notes"), true));
        assert!(ignored.ignores(&root.join("target/debug/out.rlib")));
        assert!(ignored.ignores(&root.join("target")));
        assert!(
            !ignored.ignores(&root.join("notes.log")),
            "only directories are skipped"
        );
        assert!(!ignored.ignores(&root.join("notes/today.md")));
        Ok(())
    }

    #[test]
    fn an_entry_matches_by_its_own_name_and_kind() -> io::Result<()> {
        let site = tempdir()?;
        let root = fs::canonicalize(site.path())?;
        fs::create_dir(root.join(".git"))?;
        fs::write(root.join(".gitignore"), "*.log\n!keep.log\nbuild/\n")?;
        let ignored = GitIgnores::new(&root).expect("a worktree holds the root");
        assert!(ignored.ignores_entry(&root.join("debug.log"), false));
        assert!(!ignored.ignores_entry(&root.join("keep.log"), false));
        assert!(ignored.ignores_entry(&root.join("build"), true));
        assert!(
            !ignored.ignores_entry(&root.join("build"), false),
            "a rule for directories passes a file"
        );
        assert!(
            !ignored.ignores_entry(&root.join("build/out.txt"), false),
            "an entry inside an ignored directory keeps its own name's verdict"
        );
        Ok(())
    }

    #[test]
    fn a_root_inside_an_ignored_directory_keeps_its_own_events() -> io::Result<()> {
        let site = tempdir()?;
        let worktree = fs::canonicalize(site.path())?;
        fs::create_dir(worktree.join(".git"))?;
        fs::write(worktree.join(".gitignore"), "target/\n")?;
        let root = worktree.join("target/doc");
        fs::create_dir_all(root.join("sub"))?;
        let ignored = GitIgnores::new(&root).expect("a worktree holds the root");
        assert!(!ignored.ignores(&root.join("sub/page.md")));
        Ok(())
    }

    #[test]
    fn a_changed_gitignore_is_read_again() -> io::Result<()> {
        let site = tempdir()?;
        let root = fs::canonicalize(site.path())?;
        fs::create_dir(root.join(".git"))?;
        fs::create_dir(root.join("out"))?;
        let ignored = GitIgnores::new(&root).expect("a worktree holds the root");
        assert!(!ignored.ignores(&root.join("out")));
        fs::write(root.join(".gitignore"), "out/\n")?;
        assert!(!ignored.ignores(&root.join(".gitignore")));
        assert!(ignored.ignores(&root.join("out")));
        Ok(())
    }

    #[test]
    fn a_watch_filter_follows_an_edited_gitignore_and_skips_ignored_ones() -> io::Result<()> {
        let site = tempdir()?;
        let root = fs::canonicalize(site.path())?;
        fs::create_dir(root.join(".git"))?;
        fs::create_dir_all(root.join("out"))?;
        fs::write(root.join(".gitignore"), "out/\n")?;
        let rules = Rules::default();
        let filter = watch_filter(&root, &rules).expect("a worktree holds the root");
        assert!(!filter(&root.join("out/a.txt")));
        // A tool writes an ignore file into its ignored output.
        assert!(!filter(&root.join("out/.gitignore")));
        assert_eq!(
            rules.generation(),
            0,
            "an ignored ignore file changes nothing"
        );

        fs::write(root.join(".gitignore"), "")?;
        assert!(filter(&root.join(".gitignore")));
        assert_eq!(rules.generation(), 1, "an edit moves the rules on");
        assert!(
            filter(&root.join("out/a.txt")),
            "the same filter reads the new rules"
        );
        Ok(())
    }

    #[test]
    fn outside_a_worktree_nothing_is_ignored() -> io::Result<()> {
        let site = tempdir()?;
        let root = fs::canonicalize(site.path())?;
        // A temporary directory may sit inside a checkout on some hosts.
        if root
            .ancestors()
            .any(|directory| directory.join(".git").exists())
        {
            return Ok(());
        }
        assert!(GitIgnores::new(&root).is_none());
        Ok(())
    }

    #[test]
    fn a_rule_file_gives_what_its_link_names_and_an_unreadable_one_nothing() -> io::Result<()> {
        for (file, rest) in RULE_FILES {
            let site = linked_worktree()?;
            let path = site.path().join(file);
            let all = ["local", "excluded"];
            assert_eq!(ignored_names(site.path()), all, "{file} is a file");
            let kept = site.path().join("kept");
            fs::rename(&path, &kept)?;
            symlink(&kept, &path)?;
            assert_eq!(ignored_names(site.path()), all, "{file} links to a file");
            fs::remove_file(&path)?;
            symlink("/dev/null", &path)?;
            assert_eq!(ignored_names(site.path()), rest, "{file} links to nothing");
            fs::remove_file(&path)?;
            fs::create_dir(&path)?;
            assert_eq!(ignored_names(site.path()), rest, "{file} is a directory");
            fs::remove_dir(&path)?;
            // Without its `.git`, the tree is no worktree.
            if file != "tree/.git" {
                assert_eq!(ignored_names(site.path()), rest, "{file} is missing");
            }
        }
        Ok(())
    }

    #[test]
    fn a_line_that_is_no_glob_leaves_the_other_rules_of_its_file() -> io::Result<()> {
        for (file, name) in [
            ("tree/.gitignore", "local"),
            ("main/.git/info/exclude", "excluded"),
        ] {
            let site = linked_worktree()?;
            // A range that runs backwards does not parse.
            fs::write(site.path().join(file), format!("[z-a]\n{name}\n[z-a]\n"))?;
            let all = ["local", "excluded"];
            assert_eq!(ignored_names(site.path()), all, "{file}");
        }
        Ok(())
    }

    #[test]
    fn a_rule_file_above_gits_limit_gives_nothing() -> io::Result<()> {
        for (file, rest) in RULE_FILES {
            let site = linked_worktree()?;
            // The file keeps its text, and the hole after it takes no space.
            fs::File::options()
                .write(true)
                .open(site.path().join(file))?
                .set_len(MAX_RULES + 1)?;
            assert_eq!(ignored_names(site.path()), rest, "{file}");
        }
        Ok(())
    }

    #[test]
    fn a_fifo_in_place_of_a_rule_file_gives_nothing() -> io::Result<()> {
        let mut sites = Vec::new();
        let mut expected = BTreeMap::new();
        let (sender, results) = mpsc::channel();
        for (file, rest) in RULE_FILES {
            for kind in ["a pipe", "a link to a pipe"] {
                let site = linked_worktree()?;
                let path = site.path().join(file);
                let pipe = site.path().join("pipe");
                let made = Command::new("mkfifo").arg(&pipe).status()?;
                assert!(made.success(), "mkfifo makes a pipe");
                fs::remove_file(&path)?;
                if kind == "a pipe" {
                    fs::rename(&pipe, &path)?;
                } else {
                    symlink(&pipe, &path)?;
                }
                expected.insert((file, kind), rest.to_vec());
                let root = site.path().to_path_buf();
                let sender = sender.clone();
                // An open of a pipe never returns, so other threads risk it.
                thread::spawn(move || sender.send(((file, kind), ignored_names(&root))));
                sites.push(site);
            }
        }
        drop(sender);
        // The results end with the last thread, or when a thread hangs.
        let mut found = BTreeMap::new();
        while let Ok((case, names)) = results.recv_timeout(Duration::from_secs(5)) {
            found.insert(case, names);
        }
        assert_eq!(found, expected, "a case that is absent waits for its pipe");
        Ok(())
    }
}
