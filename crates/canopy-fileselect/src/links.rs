//! Finding the files that local Markdown links name: relative paths and
//! wikilinks.
//!
//! A note's links resolve within its notes root, which the host finds, such
//! as an Obsidian vault. Without one, they resolve as paths from the note's
//! own directory, and a wikilink does not search for a note by name.

use std::{
    collections::{HashSet, VecDeque},
    ffi::OsString,
    fs,
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

use canopy_markdown::document::LocalLink;

use crate::{NotesRoot, gitignore::GitIgnores};

/// Entries a wikilink name search reads at most, so a search of a large vault
/// stays bounded.
const SEARCH_LIMIT: usize = 50_000;
/// Indexes kept at once, one per root.
const INDEXES: usize = 4;
/// How long an index serves name searches without a watch to say it is
/// stale.
const INDEX_AGE: Duration = Duration::from_secs(30);

/// What a link names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Resolution {
    /// The file or directory it names.
    Found(PathBuf),
    /// Nothing: a plain path that is not there, or a name a complete search
    /// of a notes root did not find.
    Missing,
    /// Nothing found, but the search could not be complete, and why.
    Indeterminate(&'static str),
}

/// The root a note's links resolve within: its notes root, or its own
/// directory without one.
pub(crate) fn scope(from: &Path, notes: Option<&NotesRoot>) -> Option<PathBuf> {
    notes
        .map(|notes| notes.path.clone())
        .or_else(|| from.parent().map(Path::to_path_buf))
}

/// Return what `link`, written in the note at `from`, names.
///
/// A path resolves against the note's directory, then against the notes
/// root, and a path that names no file also tries `.md`, which a wikilink
/// omits. A plain absolute link may name a file anywhere; an absolute
/// wikilink names a path from the notes root. Within a notes root, a wikilink
/// that matches no such path names a note anywhere within the root whose
/// path ends with it, as Obsidian's shortest links do: the shortest such path
/// wins, and then the one that sorts first. Without a notes root, a wikilink
/// resolves only as a path, so nothing is indexed.
///
/// A name search goes through `indexes`, which hold each root's files across
/// calls. A miss is [`Resolution::Missing`] only when a complete index of a
/// notes root misses.
pub(crate) fn resolve(
    from: &Path,
    link: &LocalLink,
    notes: Option<&NotesRoot>,
    indexes: &mut Indexes,
) -> Resolution {
    let Some(dir) = from.parent() else {
        return Resolution::Missing;
    };
    let path = Path::new(&link.path);
    let rooted = path.strip_prefix("/").unwrap_or(path);
    let mut candidates = Vec::new();
    if path.is_absolute() {
        if !link.wiki {
            candidates.push(path.to_path_buf());
        }
    } else {
        candidates.push(dir.join(path));
    }
    let vault = notes.filter(|notes| notes.search);
    if let Some(vault) = vault {
        candidates.push(vault.path.join(rooted));
    }
    if let Some(found) = candidates
        .iter()
        .find_map(|candidate| existing(candidate, link.wiki))
    {
        return Resolution::Found(found);
    }
    if !link.wiki {
        return Resolution::Missing;
    }
    let Some(vault) = vault else {
        return Resolution::Indeterminate("no notes root to search");
    };
    let index = indexes.get(&vault.path);
    if let Some(found) = best_match(&index.files, rooted) {
        return Resolution::Found(found);
    }
    if index.complete {
        Resolution::Missing
    } else {
        Resolution::Indeterminate("the notes root is too large to search")
    }
}

/// Why a found path is not within a root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outside {
    /// It is no longer there, as an index that has not caught up finds.
    Gone,
    /// It lies outside the root.
    Outside,
}

/// The canonical form of `found`, when it lies within `root` by their
/// canonical paths, so neither `..` nor a symlink can lead outside.
pub(crate) fn within(found: &Path, root: &Path) -> Result<PathBuf, Outside> {
    let found = fs::canonicalize(found).map_err(|_| Outside::Gone)?;
    let root = fs::canonicalize(root).map_err(|_| Outside::Gone)?;
    if found.starts_with(&root) {
        Ok(found)
    } else {
        Err(Outside::Outside)
    }
}

/// The files of one root, for wikilinks that name a note by name.
struct Index {
    /// The root.
    root: PathBuf,
    /// When the files were read.
    built: Instant,
    /// The files under the root, as [`walk`] reads them.
    files: Vec<PathBuf>,
    /// Whether the walk read the whole root.
    complete: bool,
    /// Whether a change below the root may have made it stale.
    stale: bool,
}

/// The indexes of the last few roots searched by name.
///
/// Freshness is kept per root. A root that a live watch covers stays fresh
/// until the watch reports a change. Any other root, unwatched or with a
/// lost watch, is read again once its index is [`INDEX_AGE`] old, even
/// while other roots are watched.
#[derive(Default)]
pub(crate) struct Indexes {
    /// Indexes, most recently used last.
    kept: VecDeque<Index>,
    /// The roots a live watch covers.
    watched: HashSet<PathBuf>,
}

impl Indexes {
    /// Note whether a live watch covers `root`, which keeps its index fresh
    /// until the watch reports a change.
    pub(crate) fn watch(&mut self, root: &Path, live: bool) {
        if live {
            self.watched.insert(root.to_path_buf());
        } else {
            self.watched.remove(root);
        }
    }

    /// Mark the index of `root` stale, so the next search reads it again.
    pub(crate) fn stale(&mut self, root: &Path) {
        if let Some(index) = self.kept.iter_mut().find(|index| index.root == root) {
            index.stale = true;
        }
    }

    /// Drop the index of `root`, and its watch.
    pub(crate) fn forget(&mut self, root: &Path) {
        self.kept.retain(|index| index.root != root);
        self.watched.remove(root);
    }

    /// Read the index of `root` ahead of its first search, unless a fresh one
    /// is kept.
    pub(crate) fn prepare(&mut self, root: &Path) {
        self.get(root);
    }

    /// Return whether no index is kept.
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.kept.is_empty()
    }

    /// The index of `root`, read again when it is stale, and made the most
    /// recently used.
    fn get(&mut self, root: &Path) -> &Index {
        let watched = &self.watched;
        let fresh = |index: &Index| {
            !index.stale && (watched.contains(&index.root) || index.built.elapsed() <= INDEX_AGE)
        };
        let at = self.kept.iter().position(|index| index.root == root);
        if let Some(at) = at
            && fresh(&self.kept[at])
        {
            let index = self.kept.remove(at).expect("a kept index");
            self.kept.push_back(index);
        } else {
            if let Some(at) = at {
                self.kept.remove(at);
            }
            if self.kept.len() == INDEXES {
                self.kept.pop_front();
            }
            let (files, complete) = walk(root);
            self.kept.push_back(Index {
                root: root.to_path_buf(),
                built: Instant::now(),
                files,
                complete,
                stale: false,
            });
        }
        self.kept.back().expect("a kept index")
    }

    /// The roots indexed, least recently used first.
    #[cfg(test)]
    fn roots(&self) -> Vec<PathBuf> {
        self.kept.iter().map(|index| index.root.clone()).collect()
    }
}

/// Return `path`, or `path` with `.md` appended, whichever exists. A wikilink
/// names a note, so its `.md` file comes first.
fn existing(path: &Path, wiki: bool) -> Option<PathBuf> {
    let mut with_md = OsString::from(path.as_os_str());
    with_md.push(".md");
    let with_md = PathBuf::from(with_md);
    let order = if wiki {
        [with_md, path.to_path_buf()]
    } else {
        [path.to_path_buf(), with_md]
    };
    order.into_iter().find(|candidate| candidate.exists())
}

/// The files under `root`, at most [`SEARCH_LIMIT`] entries read, and whether
/// the walk read them all. Hidden directories are skipped, and so are the
/// directories Git ignores, such as build output. Their entries count against
/// no limit. Links are not followed.
fn walk(root: &Path) -> (Vec<PathBuf>, bool) {
    let ignored = GitIgnores::new(root);
    let mut files = Vec::new();
    let mut queue = VecDeque::from([root.to_path_buf()]);
    let mut read = 0;
    while let Some(dir) = queue.pop_front() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            read += 1;
            if read > SEARCH_LIMIT {
                return (files, false);
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                let path = entry.path();
                if !entry.file_name().to_string_lossy().starts_with('.')
                    && !ignored
                        .as_ref()
                        .is_some_and(|ignored| ignored.ignores_entry(&path, true))
                {
                    queue.push_back(path);
                }
            } else if kind.is_file() {
                files.push(entry.path());
            }
        }
    }
    (files, true)
}

/// The shortest of `files` whose path ends with `link`, without regard to
/// case, with or without `.md`; of equal lengths, the one that sorts first.
fn best_match(files: &[PathBuf], link: &Path) -> Option<PathBuf> {
    let wanted: Vec<String> = link
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect();
    let (name, parents) = wanted.split_last()?;
    let names = [name.clone(), format!("{name}.md")];
    files
        .iter()
        .filter(|path| {
            path.file_name()
                .is_some_and(|file| names.contains(&file.to_string_lossy().to_lowercase()))
                && path
                    .parent()
                    .into_iter()
                    .flat_map(Path::components)
                    .rev()
                    .map(|component| component.as_os_str().to_string_lossy().to_lowercase())
                    .take(parents.len())
                    .eq(parents.iter().rev().cloned())
        })
        .min_by_key(|path| (path.components().count(), path.as_path()))
        .cloned()
}

#[cfg(test)]
mod tests {
    use std::io;

    use tempfile::tempdir;

    use super::*;

    fn link(path: &str, wiki: bool) -> LocalLink {
        LocalLink {
            path: path.into(),
            fragment: None,
            wiki,
        }
    }

    /// A notes root at `path`.
    fn notes(path: &Path) -> NotesRoot {
        NotesRoot {
            path: path.to_path_buf(),
            search: true,
        }
    }

    #[test]
    fn an_unwatched_root_ages_out_while_another_is_watched() -> io::Result<()> {
        let site = tempdir()?;
        let (watched, hosted) = (site.path().join("watched"), site.path().join("hosted"));
        for root in [&watched, &hosted] {
            fs::create_dir_all(root)?;
            fs::write(root.join("old.md"), "x")?;
        }
        let mut indexes = Indexes::default();
        indexes.watch(&watched, true);
        indexes.prepare(&watched);
        indexes.prepare(&hosted);
        for root in [&watched, &hosted] {
            fs::write(root.join("new.md"), "x")?;
        }
        // Both indexes grow old, without a wait.
        for index in &mut indexes.kept {
            index.built = index
                .built
                .checked_sub(INDEX_AGE * 2)
                .expect("an old instant");
        }
        let knows_new = |indexes: &mut Indexes, root: &Path| {
            indexes.get(root).files.contains(&root.join("new.md"))
        };
        assert!(
            !knows_new(&mut indexes, &watched),
            "a watched root stays fresh"
        );
        assert!(
            knows_new(&mut indexes, &hosted),
            "an unwatched root ages out"
        );
        // A lost watch leaves the root to age too.
        indexes.watch(&watched, false);
        for index in &mut indexes.kept {
            index.built = index
                .built
                .checked_sub(INDEX_AGE * 2)
                .expect("an old instant");
        }
        assert!(knows_new(&mut indexes, &watched));
        Ok(())
    }

    #[test]
    fn wikilinks_resolve_from_the_notes_root_and_by_name() -> io::Result<()> {
        let vault = tempdir()?;
        let root = vault.path();
        for dir in ["work", "daily/2026", "deep/a/b", "deep/c"] {
            fs::create_dir_all(root.join(dir))?;
        }
        for file in [
            "work/verber.md",
            "daily/2026/today.md",
            "deep/a/b/Name.md",
            "deep/c/Name.md",
            "deep/Name.md",
            "work/diagram.png",
        ] {
            fs::write(root.join(file), "x")?;
        }
        let from = root.join("daily/2026/today.md");
        let notes = notes(root);
        let mut indexes = Indexes::default();
        let mut found =
            |path: &str, wiki| resolve(&from, &link(path, wiki), Some(&notes), &mut indexes);
        // A root path, with its extension implied.
        assert_eq!(
            found("work/verber", true),
            Resolution::Found(root.join("work/verber.md"))
        );
        // A bare name anywhere in the root, the shortest path first, without
        // regard to case.
        assert_eq!(
            found("name", true),
            Resolution::Found(root.join("deep/Name.md"))
        );
        assert_eq!(
            found("b/Name", true),
            Resolution::Found(root.join("deep/a/b/Name.md"))
        );
        // An attachment keeps its own extension.
        assert_eq!(
            found("diagram.png", true),
            Resolution::Found(root.join("work/diagram.png"))
        );
        // A relative Markdown link resolves from the note.
        assert_eq!(
            found("../../work/verber.md", false),
            Resolution::Found(root.join("daily/2026/../../work/verber.md"))
        );
        // Plain links do not search by name, and a complete search misses.
        assert_eq!(found("verber", false), Resolution::Missing);
        assert_eq!(found("missing", true), Resolution::Missing);
        Ok(())
    }

    #[test]
    fn a_name_search_skips_the_directories_git_ignores() -> io::Result<()> {
        let site = tempdir()?;
        let root = fs::canonicalize(site.path())?;
        fs::create_dir_all(root.join(".git"))?;
        fs::create_dir_all(root.join("target/doc"))?;
        fs::create_dir_all(root.join("notes"))?;
        fs::write(root.join(".gitignore"), "target/\n*.log\n")?;
        fs::write(root.join("target/doc/built.md"), "x")?;
        fs::write(root.join("notes/kept.md"), "x")?;
        fs::write(root.join("notes/run.log"), "x")?;
        let (files, complete) = walk(&root);
        assert!(complete);
        assert!(
            !files
                .iter()
                .any(|file| file.starts_with(root.join("target"))),
            "{files:?}"
        );
        assert!(files.contains(&root.join("notes/kept.md")));
        assert!(
            files.contains(&root.join("notes/run.log")),
            "an ignored file in a kept directory stays"
        );

        let from = root.join("notes/kept.md");
        let notes = NotesRoot {
            path: root.clone(),
            search: true,
        };
        let mut indexes = Indexes::default();
        assert_eq!(
            resolve(&from, &link("built", true), Some(&notes), &mut indexes),
            Resolution::Missing,
            "a name search does not look in build output"
        );
        assert_eq!(
            resolve(
                &from,
                &link("target/doc/built", true),
                Some(&notes),
                &mut indexes
            ),
            Resolution::Found(root.join("target/doc/built.md")),
            "a link that names the file still resolves"
        );
        Ok(())
    }

    #[test]
    fn a_journal_finds_a_page_in_a_sibling_folder_of_its_graph() -> io::Result<()> {
        let graph = tempdir()?;
        let root = graph.path();
        for dir in ["journals", "pages", "logseq"] {
            fs::create_dir_all(root.join(dir))?;
        }
        fs::write(root.join("pages/Some Page.md"), "x")?;
        let from = root.join("journals/2026_10_19.md");
        let graph = NotesRoot {
            path: root.to_path_buf(),
            search: true,
        };
        let mut indexes = Indexes::default();
        assert_eq!(
            resolve(&from, &link("Some Page", true), Some(&graph), &mut indexes),
            Resolution::Found(root.join("pages/Some Page.md"))
        );
        // Without the graph as its root, the journal searches only its own
        // folder, and cannot judge a miss.
        assert_eq!(
            resolve(&from, &link("Some Page", true), None, &mut indexes),
            Resolution::Indeterminate("no notes root to search")
        );
        Ok(())
    }

    #[test]
    fn of_equal_lengths_the_path_that_sorts_first_wins() -> io::Result<()> {
        let dir = tempdir()?;
        for file in ["b/note.md", "a/note.md"] {
            fs::create_dir_all(dir.path().join(file).parent().unwrap())?;
            fs::write(dir.path().join(file), "x")?;
        }
        let from = dir.path().join("index.md");
        let mut indexes = Indexes::default();
        let notes = notes(dir.path());
        assert_eq!(
            resolve(&from, &link("note", true), Some(&notes), &mut indexes),
            Resolution::Found(dir.path().join("a/note.md"))
        );
        Ok(())
    }

    #[test]
    fn a_root_that_does_not_search_bounds_paths_and_finds_no_names() -> io::Result<()> {
        let dir = tempdir()?;
        fs::create_dir_all(dir.path().join("docs"))?;
        fs::create_dir_all(dir.path().join("assets"))?;
        fs::write(dir.path().join("assets/x.png"), "x")?;
        fs::write(dir.path().join("other.md"), "x")?;
        let from = dir.path().join("docs/guide.md");
        let root = NotesRoot {
            path: dir.path().to_path_buf(),
            search: false,
        };
        let mut indexes = Indexes::default();
        assert_eq!(
            resolve(
                &from,
                &link("../assets/x.png", false),
                Some(&root),
                &mut indexes
            ),
            Resolution::Found(dir.path().join("docs/../assets/x.png")),
            "a path from the note's directory resolves"
        );
        assert_eq!(
            scope(&from, Some(&root)),
            Some(dir.path().to_path_buf()),
            "the root bounds what the note embeds"
        );
        assert_eq!(
            resolve(&from, &link("/other", true), Some(&root), &mut indexes),
            Resolution::Indeterminate("no notes root to search"),
            "a path from the root needs a vault"
        );
        assert_eq!(
            resolve(&from, &link("other", true), Some(&root), &mut indexes),
            Resolution::Indeterminate("no notes root to search"),
            "a bare name does not search"
        );
        assert!(indexes.is_empty(), "nothing is indexed");
        Ok(())
    }

    #[test]
    fn without_a_notes_root_a_wikilink_resolves_only_as_a_path() -> io::Result<()> {
        let dir = tempdir()?;
        fs::create_dir_all(dir.path().join("notes"))?;
        fs::write(dir.path().join("notes/other.md"), "x")?;
        let from = dir.path().join("index.md");
        let mut indexes = Indexes::default();
        assert_eq!(
            resolve(&from, &link("notes/other", true), None, &mut indexes),
            Resolution::Found(dir.path().join("notes/other.md")),
            "a path from the note's directory resolves"
        );
        assert_eq!(
            resolve(&from, &link("other", true), None, &mut indexes),
            Resolution::Indeterminate("no notes root to search"),
            "a bare name does not search"
        );
        assert!(indexes.is_empty(), "nothing is indexed");
        Ok(())
    }

    #[test]
    fn a_stale_index_is_read_again_and_four_are_kept() -> io::Result<()> {
        let dir = tempdir()?;
        let roots: Vec<PathBuf> = (0..5).map(|i| dir.path().join(format!("r{i}"))).collect();
        for root in &roots {
            fs::create_dir_all(root.join("sub"))?;
        }
        let mut indexes = Indexes::default();
        let search = |indexes: &mut Indexes, root: &Path| {
            resolve(
                &root.join("index.md"),
                &link("late", true),
                Some(&notes(root)),
                indexes,
            )
        };
        assert_eq!(search(&mut indexes, &roots[0]), Resolution::Missing);
        // Only a name search finds a note in a subdirectory.
        fs::write(roots[0].join("sub/late.md"), "x")?;
        assert_eq!(
            search(&mut indexes, &roots[0]),
            Resolution::Missing,
            "a fresh index is not read again"
        );
        indexes.stale(&roots[0]);
        assert_eq!(
            search(&mut indexes, &roots[0]),
            Resolution::Found(roots[0].join("sub/late.md"))
        );
        for root in &roots[1..] {
            search(&mut indexes, root);
        }
        assert_eq!(indexes.roots(), roots[1..]);
        indexes.forget(&roots[2]);
        assert_eq!(
            indexes.roots(),
            [&roots[1], &roots[3], &roots[4]].map(Clone::clone)
        );
        Ok(())
    }

    #[test]
    fn containment_is_canonical() -> io::Result<()> {
        let dir = tempdir()?;
        let root = dir.path().join("vault");
        fs::create_dir_all(&root)?;
        fs::write(dir.path().join("secret.txt"), "x")?;
        fs::write(root.join("inside.md"), "x")?;
        assert!(within(&root.join("inside.md"), &root).is_ok());
        assert_eq!(
            within(&root.join("../secret.txt"), &root),
            Err(Outside::Outside)
        );
        assert_eq!(within(&root.join("gone.md"), &root), Err(Outside::Gone));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("secret.txt"), root.join("link.txt"))?;
            assert_eq!(within(&root.join("link.txt"), &root), Err(Outside::Outside));
        }
        Ok(())
    }
}
