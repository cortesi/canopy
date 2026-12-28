//! A disposable directory index and disk priority queue.
//!
//! Each live directory cursor contributes only its next child to `frontier`.
//! Directory candidates use subtree bounds, so expanding them preserves global
//! name order even when file names sort between a directory and its children.
//! SQLite owns the frontier, including case-equivalent sibling directories.

use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashSet},
    ffi::OsString,
    fmt,
    fmt::Write as _,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use rusqlite::{Connection, OptionalExtension, params};

use super::{Options, PAGE_SIZE, Page, Seek, Token};
use crate::{
    entry::{
        Detail, Entry, EntryKind, Order, SortDirection, entry_metadata, order_value_for, time_key,
    },
    gitignore::GitIgnores,
};

type Result<T> = std::result::Result<T, String>;

fn error(error: impl fmt::Display) -> String {
    error.to_string()
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    lower: String,
    exact: String,
    native: Vec<u8>,
}

impl Key {
    fn path(root: &Path, path: &Path) -> Self {
        let exact = relative_name(root, path);
        Self {
            lower: exact.to_ascii_lowercase(),
            exact,
            native: encode(path),
        }
    }
}

struct Anchor {
    key: Key,
    inclusive: bool,
}

#[derive(Clone)]
struct Child {
    parent: Vec<u8>,
    native: Vec<u8>,
    name: String,
    lo: String,
    hi: String,
    exact: String,
    kind: EntryKind,
}

impl Child {
    fn key(&self, reverse: bool) -> Key {
        Key {
            lower: if reverse {
                self.hi.clone()
            } else {
                self.lo.clone()
            },
            exact: self.exact.clone(),
            native: self.native.clone(),
        }
    }

    fn entry(self) -> Entry {
        Entry {
            path: decode(&self.native),
            name: self.name,
            kind: self.kind,
            metadata: None,
        }
    }
}

/// Return the code that a row's `kind` column stores for `kind`.
const fn kind_code(kind: EntryKind) -> i64 {
    match kind {
        EntryKind::Directory => 0,
        EntryKind::File => 1,
        EntryKind::Symlink => 2,
        EntryKind::Other => 3,
    }
}

/// Return the kind that a row's `kind` column stores.
fn entry_kind(code: i64) -> EntryKind {
    match code {
        0 => EntryKind::Directory,
        2 => EntryKind::Symlink,
        3 => EntryKind::Other,
        _ => EntryKind::File,
    }
}

pub(super) struct Cache {
    db: Connection,
    root: Option<PathBuf>,
    /// What the page's walk, or the walk of its index, could not read.
    skipped: usize,
    /// The directories `skipped` counts, as one page walks some of them more
    /// than once.
    unreadable: HashSet<Vec<u8>>,
    index: Option<IndexOptions>,
    /// Git's ignore rules below the root, which mark the rows Git ignores,
    /// or nothing when no worktree holds the root.
    ignored: Option<GitIgnores>,
    /// The generation of the ignore rules the cached rows were marked by.
    rules: u64,
}

struct IndexOptions {
    root: PathBuf,
    dotfiles: bool,
    gitignore: bool,
    order: Order,
    random_seed: u64,
    changes: Option<Arc<BTreeMap<PathBuf, crate::ChangeLabel>>>,
    /// What the walk that built the index could not read.
    skipped: usize,
}

impl IndexOptions {
    fn matches(&self, options: &Options) -> bool {
        self.root == options.root
            && self.dotfiles == options.dotfiles
            && self.gitignore == options.gitignore
            && self.order == options.order
            && (self.order != Order::Random || self.random_seed == options.random_seed)
            && match (&self.changes, &options.changes) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }
}

impl Cache {
    pub(super) fn new() -> Result<Self> {
        // An empty name opens a private temporary database. SQLite keeps
        // it in its page cache and spills it to a file that it removes as it
        // creates it, so no exit of the process leaves a file behind. The
        // worker's thread is detached: a file with a name would stay
        // whenever the process ended before the thread did.
        let db = Connection::open("").map_err(error)?;
        db.execute_batch(
            "PRAGMA cache_size=-4096; PRAGMA temp_store=FILE;
             PRAGMA journal_mode=DELETE; PRAGMA synchronous=OFF;
             CREATE TABLE directories(path BLOB PRIMARY KEY, stamp BLOB NOT NULL);
             CREATE TABLE children(
                 parent BLOB NOT NULL, native BLOB NOT NULL, name TEXT NOT NULL,
                 lo TEXT NOT NULL, hi TEXT NOT NULL, exact TEXT NOT NULL,
                 kind INTEGER NOT NULL, hidden INTEGER NOT NULL,
                 ignored INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY(parent,native));
             CREATE INDEX children_forward ON children(parent,lo,exact,native);
             CREATE INDEX children_reverse ON children(parent,hi,exact,native);
             CREATE INDEX children_visible_forward ON children(parent,hidden,lo,exact,native);
             CREATE INDEX children_visible_reverse ON children(parent,hidden,hi,exact,native);
             CREATE INDEX children_overlap ON children(parent,kind,lo,exact,native);
             CREATE TABLE frontier(
                 parent BLOB NOT NULL, native BLOB PRIMARY KEY, name TEXT NOT NULL,
                 lo TEXT NOT NULL, hi TEXT NOT NULL, exact TEXT NOT NULL,
                 kind INTEGER NOT NULL, key TEXT NOT NULL);
             CREATE INDEX frontier_order ON frontier(key,exact,native);
             CREATE TABLE files(
                 native BLOB PRIMARY KEY, name TEXT NOT NULL, lower TEXT NOT NULL,
                 kind INTEGER NOT NULL, missing INTEGER NOT NULL, value BLOB NOT NULL);
             CREATE INDEX files_order ON files(missing,value,lower,name,native);
             CREATE INDEX files_order_descending ON files(missing,value DESC,lower DESC,name DESC,native DESC);
             CREATE INDEX files_name ON files(lower,name,native);"
        ).map_err(error)?;
        Ok(Self {
            db,
            root: None,
            skipped: 0,
            unreadable: HashSet::new(),
            index: None,
            ignored: None,
            rules: 0,
        })
    }

    pub(super) fn invalidate(&mut self) {
        self.index = None;
    }

    pub(super) fn page(&mut self, options: &Options, seek: &Seek, token: &Token) -> Result<Page> {
        let indexed = self.prepare(options, token)?;
        let descending = options.direction == SortDirection::Descending;
        let (reverse, anchor) = match seek {
            Seek::First => (descending, None),
            Seek::Last => (!descending, None),
            Seek::After(path) => (descending, Some((path.as_path(), false))),
            Seek::Before(path) => (!descending, Some((path.as_path(), false))),
            Seek::Around(path) => (descending, Some((path.as_path(), true))),
        };
        let mut entries = if let Seek::Around(path) = seek {
            self.collect_around(options, indexed, path, descending, token)?
        } else {
            let mut entries = self.collect(options, indexed, reverse, anchor, PAGE_SIZE, token)?;
            if reverse != descending {
                entries.reverse();
            }
            entries
        };
        let before = if let Some(first) = entries.first() {
            !self
                .collect(
                    options,
                    indexed,
                    !descending,
                    Some((&first.path, false)),
                    1,
                    token,
                )?
                .is_empty()
        } else {
            false
        };
        let after = if let Some(last) = entries.last() {
            !self
                .collect(
                    options,
                    indexed,
                    descending,
                    Some((&last.path, false)),
                    1,
                    token,
                )?
                .is_empty()
        } else {
            false
        };
        let detail = if options.order.needs_metadata() {
            options.metadata.max(Detail::Stat)
        } else {
            options.metadata
        };
        if detail != Detail::Plain {
            for entry in entries.iter_mut().filter(|entry| !entry.is_virtual()) {
                token.check()?;
                entry.metadata = entry_metadata(&entry.path, detail);
            }
        }
        token.check()?;
        Ok(Page {
            entries,
            before,
            after,
            skipped: self.skipped,
        })
    }

    fn prepare(&mut self, options: &Options, token: &Token) -> Result<bool> {
        token.check()?;
        let cancel = token.clone();
        self.db
            .progress_handler(1024, Some(move || cancel.cancelled()))
            .map_err(error)?;
        self.skipped = 0;
        self.unreadable.clear();
        // New ignore rules mark the rows again: an ignore file edited in
        // place leaves its directory's stamp as it was.
        if self.root.as_ref() != Some(&options.root) || self.rules != options.rules {
            self.rules = options.rules;
            self.invalidate();
            self.db.execute_batch("DELETE FROM directories; DELETE FROM children; DELETE FROM frontier; DELETE FROM files;").map_err(error)?;
            self.root = Some(options.root.clone());
            self.ignored = GitIgnores::new(&options.root);
        }
        let indexed = options.changes.is_some() || options.order.uses_index();
        if !indexed {
            return Ok(false);
        }
        if let Some(index) = self.index.as_ref().filter(|index| index.matches(options)) {
            self.skipped = index.skipped;
        } else {
            // Clear the signature before building: cancelled indexes never pass
            // as complete on a later request with the same options.
            self.invalidate();
            self.index_files(options, token)?;
            token.check()?;
            self.index = Some(IndexOptions {
                root: options.root.clone(),
                dotfiles: options.dotfiles,
                gitignore: options.gitignore,
                order: options.order,
                random_seed: options.random_seed,
                changes: options.changes.clone(),
                skipped: self.skipped,
            });
        }
        Ok(true)
    }

    fn collect_around(
        &mut self,
        options: &Options,
        indexed: bool,
        path: &Path,
        descending: bool,
        token: &Token,
    ) -> Result<Vec<Entry>> {
        let mut preceding = self.collect(
            options,
            indexed,
            !descending,
            Some((path, false)),
            PAGE_SIZE / 2,
            token,
        )?;
        preceding.reverse();
        let following = self.collect(
            options,
            indexed,
            descending,
            Some((path, true)),
            PAGE_SIZE - preceding.len(),
            token,
        )?;
        preceding.extend(following);
        // At the end, refill from the preceding side without losing the
        // target.
        if preceding.len() < PAGE_SIZE
            && let Some(first) = preceding.first()
        {
            let mut extra = self.collect(
                options,
                indexed,
                !descending,
                Some((&first.path, false)),
                PAGE_SIZE - preceding.len(),
                token,
            )?;
            extra.reverse();
            extra.extend(preceding);
            preceding = extra;
        }
        Ok(preceding)
    }

    fn collect(
        &mut self,
        options: &Options,
        indexed: bool,
        reverse: bool,
        anchor: Option<(&Path, bool)>,
        limit: usize,
        token: &Token,
    ) -> Result<Vec<Entry>> {
        let Some(label) = options.leading_text else {
            return self.collect_files(options, indexed, reverse, anchor, limit, token);
        };
        let forward = reverse == (options.direction == SortDirection::Descending);
        let at_text = anchor.is_some_and(|(path, _)| path.as_os_str().is_empty());
        let include_text = if at_text {
            anchor.is_some_and(|(_, inclusive)| inclusive)
        } else {
            !forward || anchor.is_none()
        };
        if at_text && !forward {
            return Ok(include_text
                .then(|| Entry::leading_text(label))
                .into_iter()
                .collect());
        }
        let file_limit = limit - usize::from(forward && include_text);
        let anchor = anchor.filter(|_| !at_text);
        let mut entries =
            self.collect_files(options, indexed, reverse, anchor, file_limit, token)?;
        if include_text && entries.len() < limit {
            let index = if forward { 0 } else { entries.len() };
            entries.insert(index, Entry::leading_text(label));
        }
        Ok(entries)
    }

    fn collect_files(
        &mut self,
        options: &Options,
        indexed: bool,
        reverse: bool,
        anchor: Option<(&Path, bool)>,
        limit: usize,
        token: &Token,
    ) -> Result<Vec<Entry>> {
        if indexed {
            return self.collect_indexed(options, reverse, anchor, limit, token);
        }
        let anchor = anchor.map(|(path, inclusive)| Anchor {
            key: Key::path(&options.root, path),
            inclusive,
        });
        self.start(options, reverse, anchor.as_ref(), token)?;
        let mut entries = Vec::with_capacity(limit);
        while entries.len() < limit {
            let Some(child) = self.next(options, reverse, anchor.as_ref(), token)? else {
                break;
            };
            entries.push(child.entry());
        }
        Ok(entries)
    }

    fn start(
        &mut self,
        options: &Options,
        reverse: bool,
        anchor: Option<&Anchor>,
        token: &Token,
    ) -> Result<()> {
        token.check()?;
        self.db.execute("DELETE FROM frontier", []).map_err(error)?;
        self.ensure_directory(&options.root, options, token)?;
        self.push_cursor(&encode(&options.root), options, reverse, anchor, None)?;
        Ok(())
    }

    fn next(
        &mut self,
        options: &Options,
        reverse: bool,
        anchor: Option<&Anchor>,
        token: &Token,
    ) -> Result<Option<Child>> {
        loop {
            token.check()?;
            let direction = if reverse { "DESC" } else { "ASC" };
            let child = self.db.query_row(
                &format!("SELECT parent,native,name,lo,hi,exact,kind FROM frontier ORDER BY key {direction},exact {direction},native {direction} LIMIT 1"),
                [], read_child,
            ).optional().map_err(error)?;
            let Some(child) = child else {
                return Ok(None);
            };
            self.db
                .execute("DELETE FROM frontier WHERE native=?1", [&child.native])
                .map_err(error)?;
            self.push_cursor(
                &child.parent,
                options,
                reverse,
                anchor,
                Some(&child.key(reverse)),
            )?;
            if child.kind != EntryKind::Directory {
                return Ok(Some(child));
            }
            let path = decode(&child.native);
            if self.ensure_directory(&path, options, token).is_err() {
                token.check()?;
                if self.unreadable.insert(child.native) {
                    self.skipped = self.skipped.saturating_add(1);
                }
                continue;
            }
            self.push_cursor(&child.native, options, reverse, anchor, None)?;
        }
    }

    /// Select at most two indexed candidates: the next ordered child, and a
    /// directory whose interval contains the anchor. The latter skips directly
    /// to the anchor's ancestors without enumerating preceding subtrees.
    fn push_cursor(
        &self,
        parent: &[u8],
        options: &Options,
        reverse: bool,
        anchor: Option<&Anchor>,
        last: Option<&Key>,
    ) -> Result<()> {
        let column = if reverse { "hi" } else { "lo" };
        let direction = if reverse { "DESC" } else { "ASC" };
        let strict = past(reverse, false);
        let mut conditions = vec!["parent=?1".to_owned()];
        if !options.dotfiles {
            conditions.push("hidden=0".into());
        }
        if options.gitignore {
            conditions.push("ignored=0".into());
        }
        let mut values: Vec<rusqlite::types::Value> = vec![parent.to_vec().into()];
        if let Some(anchor) = anchor {
            let relation = past(reverse, anchor.inclusive);
            add_key_condition(&mut conditions, &mut values, column, relation, &anchor.key);
        }
        if let Some(last) = last {
            add_key_condition(&mut conditions, &mut values, column, strict, last);
        }
        let query = |conditions: &[String],
                     values: &[rusqlite::types::Value],
                     overlapping: bool|
         -> Result<Option<Child>> {
            // For the overlap branch all directory interval endpoints are
            // equal. Ordering only by the remaining key uses its index without
            // sorting every case-equivalent sibling directory into a temp tree.
            let order = if overlapping {
                format!("exact {direction},native {direction}")
            } else {
                format!("{column} {direction},exact {direction},native {direction}")
            };
            self.db.query_row(
                &format!("SELECT parent,native,name,lo,hi,exact,kind FROM children WHERE {} ORDER BY {order} LIMIT 1", conditions.join(" AND ")),
                rusqlite::params_from_iter(values), read_child,
            ).optional().map_err(error)
        };
        let normal = query(&conditions, &values, false)?;
        let overlapping = if let Some(anchor) = anchor {
            let parent_name = relative_name(&options.root, &decode(parent)).to_ascii_lowercase();
            let prefix = if parent_name.is_empty() {
                String::new()
            } else {
                format!("{parent_name}/")
            };
            let remaining = anchor.key.lower.strip_prefix(&prefix);
            if let Some(component) = remaining
                .and_then(|remaining| remaining.split_once('/').map(|(component, _)| component))
            {
                let lower = format!("{prefix}{component}/");
                let mut conditions = vec![
                    "parent=?1".into(),
                    format!("kind={}", kind_code(EntryKind::Directory)),
                    "lo=?2".into(),
                ];
                let mut values = vec![parent.to_vec().into(), lower.into()];
                if !options.dotfiles {
                    conditions.push("hidden=0".into());
                }
                if options.gitignore {
                    conditions.push("ignored=0".into());
                }
                if let Some(last) = last {
                    add_key_condition(&mut conditions, &mut values, column, strict, last);
                }
                query(&conditions, &values, true)?
            } else {
                None
            }
        } else {
            None
        };
        let selected = match (normal, overlapping) {
            (Some(a), Some(b)) => {
                let comparison = a.key(reverse).cmp(&b.key(reverse));
                Some(if (comparison == Ordering::Greater) == reverse {
                    a
                } else {
                    b
                })
            }
            (a, b) => a.or(b),
        };
        if let Some(child) = selected {
            self.db.execute(
                "INSERT OR REPLACE INTO frontier(parent,native,name,lo,hi,exact,kind,key) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
                params![child.parent, child.native, child.name, child.lo, child.hi, child.exact, kind_code(child.kind), child.key(reverse).lower],
            ).map_err(error)?;
        }
        Ok(())
    }

    fn ensure_directory(&mut self, path: &Path, options: &Options, token: &Token) -> Result<()> {
        token.check()?;
        if path != options.root && !fs::symlink_metadata(path).map_err(error)?.is_dir() {
            return Err("directory disappeared or became a symlink".into());
        }
        let stamp = directory_stamp(path).map_err(error)?;
        let native = encode(path);
        let cached: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT stamp FROM directories WHERE path=?1",
                [&native],
                |row| row.get(0),
            )
            .optional()
            .map_err(error)?;
        if cached.as_ref() == Some(&stamp) {
            return Ok(());
        }
        // A cancelled or failed scan has no stamp, so its partial rows cannot
        // become a complete cached directory on the next request.
        self.db
            .execute("DELETE FROM directories WHERE path=?1", [&native])
            .map_err(error)?;
        self.db
            .execute("DELETE FROM children WHERE parent=?1", [&native])
            .map_err(error)?;
        // The directory's own rules may have changed with it.
        if let Some(ignored) = &self.ignored {
            ignored.forget(path);
        }
        let result = self.scan_directory(path, &native, options, token);
        if result.is_err() {
            let _ = self.db.execute_batch("ROLLBACK");
        }
        result?;
        // A mutation during the scan forces a fresh scan on the next visit.
        if directory_stamp(path).map_err(error)? == stamp {
            self.db
                .execute(
                    "INSERT INTO directories(path,stamp) VALUES(?1,?2)",
                    params![native, stamp],
                )
                .map_err(error)?;
        }
        Ok(())
    }

    fn scan_directory(
        &mut self,
        path: &Path,
        parent: &[u8],
        options: &Options,
        token: &Token,
    ) -> Result<()> {
        let iterator = fs::read_dir(path).map_err(error)?;
        self.db.execute_batch("BEGIN").map_err(error)?;
        let mut count = 0;
        let mut insert = self.db.prepare_cached("INSERT INTO children(parent,native,name,lo,hi,exact,kind,hidden,ignored) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)").map_err(error)?;
        for item in iterator {
            token.check()?;
            let Ok(item) = item else {
                self.skipped = self.skipped.saturating_add(1);
                continue;
            };
            let path = item.path();
            let Ok(file_type) = item.file_type() else {
                self.skipped = self.skipped.saturating_add(1);
                continue;
            };
            // A link to a directory neither becomes a file row nor a cursor.
            if file_type.is_symlink() && path.is_dir() {
                continue;
            }
            let kind = EntryKind::from(file_type);
            let name = relative_name(&options.root, &path);
            let lower = name.to_ascii_lowercase();
            let (lo, hi, exact) = if kind == EntryKind::Directory {
                (format!("{lower}/"), format!("{lower}0"), String::new())
            } else {
                (lower.clone(), lower, name.clone())
            };
            let hidden = item.file_name().to_string_lossy().starts_with('.');
            // Git ignores a row by its own name, so a scan marks every row
            // and a query leaves out those marked.
            let ignored = self
                .ignored
                .as_ref()
                .is_some_and(|ignored| ignored.ignores_entry(&path, kind == EntryKind::Directory));
            insert
                .execute(params![
                    parent,
                    encode(&path),
                    name,
                    lo,
                    hi,
                    exact,
                    kind_code(kind),
                    hidden,
                    ignored
                ])
                .map_err(error)?;
            count += 1;
            if count % PAGE_SIZE == 0 {
                self.db.execute_batch("COMMIT; BEGIN").map_err(error)?;
                token.check()?;
            }
        }
        self.db.execute_batch("COMMIT").map_err(error)?;
        Ok(())
    }

    fn index_files(&mut self, options: &Options, token: &Token) -> Result<()> {
        self.db.execute("DELETE FROM files", []).map_err(error)?;
        if let Some(changes) = &options.changes {
            for (path, label) in changes.iter() {
                token.check()?;
                let Ok(relative) = path.strip_prefix(&options.root) else {
                    continue;
                };
                // A change lists whatever path it names: the dotfiles option
                // filters a directory walk, not the host's change set.
                if label.files.is_some() || relative.as_os_str().is_empty() {
                    continue;
                }
                // A removed file can give way to a directory of the same
                // name, whose own entries carry their labels.
                let removed = label.kind == Some(crate::ChangeKind::Removed);
                let kind = match fs::symlink_metadata(path) {
                    _ if removed => EntryKind::File,
                    Ok(metadata) if metadata.is_dir() => continue,
                    Ok(metadata) if metadata.file_type().is_symlink() && path.is_dir() => continue,
                    Ok(metadata) if metadata.file_type().is_symlink() => EntryKind::Symlink,
                    _ => EntryKind::File,
                };
                self.insert_file(
                    path,
                    &relative_name(&options.root, path),
                    kind,
                    options.order,
                    options.random_seed,
                )?;
            }
        } else {
            self.start(options, false, None, token)?;
            while let Some(child) = self.next(options, false, None, token)? {
                self.insert_file(
                    &decode(&child.native),
                    &child.name,
                    child.kind,
                    options.order,
                    options.random_seed,
                )?;
            }
        }
        Ok(())
    }

    fn insert_file(
        &self,
        path: &Path,
        name: &str,
        kind: EntryKind,
        order: Order,
        random_seed: u64,
    ) -> Result<()> {
        let metadata = order
            .needs_metadata()
            .then(|| entry_metadata(path, Detail::Stat))
            .flatten();
        let value = order_value_for(metadata, order, random_seed, path);
        self.db.prepare_cached("INSERT OR REPLACE INTO files(native,name,lower,kind,missing,value) VALUES(?1,?2,?3,?4,?5,?6)").map_err(error)?.execute(params![encode(path), name, name.to_ascii_lowercase(), kind_code(kind), value.is_none(), number_key(value.unwrap_or(0)).as_slice()]).map_err(error)?;
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn is_cached(&self, path: &Path) -> bool {
        self.db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM directories WHERE path=?1)",
                [encode(path)],
                |row| row.get(0),
            )
            .unwrap()
    }

    #[cfg(test)]
    pub(super) fn seed_files(
        &mut self,
        options: &Options,
        count: usize,
        token: &Token,
    ) -> Result<()> {
        self.page(options, &Seek::First, token)?;
        let parent = encode(&options.root);
        self.db.execute_batch("BEGIN").map_err(error)?;
        let mut insert = self.db.prepare_cached("INSERT INTO children(parent,native,name,lo,hi,exact,kind,hidden) VALUES(?1,?2,?3,?3,?3,?3,1,0)").map_err(error)?;
        for index in 0..count {
            let name = format!("{index:08}.txt");
            insert
                .execute(params![parent, encode(&options.root.join(&name)), name])
                .map_err(error)?;
            if index % PAGE_SIZE == 0 {
                self.db.execute_batch("COMMIT; BEGIN").map_err(error)?;
            }
        }
        self.db.execute_batch("COMMIT").map_err(error)?;
        Ok(())
    }

    fn collect_indexed(
        &self,
        options: &Options,
        reverse: bool,
        anchor: Option<(&Path, bool)>,
        limit: usize,
        token: &Token,
    ) -> Result<Vec<Entry>> {
        token.check()?;
        let direction = if reverse { "DESC" } else { "ASC" };
        let name_order = format!("lower {direction},name {direction},native {direction}");
        let mut entries = Vec::with_capacity(limit);
        if options.order.uses_index() {
            // Split the known/missing groups into two contiguous indexed
            // ranges. An OR across groups can scan the index prefix
            // for late pages.
            let missing_forward = reverse == (options.direction == SortDirection::Descending);
            let order = format!("value {direction},{name_order}");
            let key = anchor.map(|(path, inclusive)| (Key::path(&options.root, path), inclusive));
            let cached: Option<(i64, Vec<u8>)> = if let Some((key, _)) = &key {
                self.db
                    .query_row(
                        "SELECT missing,value FROM files WHERE native=?1",
                        [&key.native],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()
                    .map_err(error)?
            } else {
                None
            };
            let (first_missing, value) = cached.unwrap_or((
                i64::from(key.is_some() || !missing_forward),
                number_key(0).to_vec(),
            ));
            let mut values: Vec<rusqlite::types::Value> = vec![first_missing.into()];
            let mut condition = " WHERE missing=?1".to_owned();
            if let Some((key, inclusive)) = key {
                let relation = past(reverse, inclusive);
                write!(
                    condition,
                    " AND (value,lower,name,native) {relation} (?2,?3,?4,?5)"
                )
                .map_err(error)?;
                values.extend([
                    value.into(),
                    key.lower.into(),
                    key.exact.into(),
                    key.native.into(),
                ]);
            }
            self.read_indexed(&condition, &values, &order, limit, token, &mut entries)?;
            let second_missing = if missing_forward {
                first_missing + 1
            } else {
                first_missing - 1
            };
            if entries.len() < limit && (0..=1).contains(&second_missing) {
                self.read_indexed(
                    " WHERE missing=?1",
                    &[second_missing.into()],
                    &order,
                    limit - entries.len(),
                    token,
                    &mut entries,
                )?;
            }
        } else {
            let mut values: Vec<rusqlite::types::Value> = Vec::new();
            let condition = if let Some((path, inclusive)) = anchor {
                let key = Key::path(&options.root, path);
                let relation = past(reverse, inclusive);
                values.extend([key.lower.into(), key.exact.into(), key.native.into()]);
                format!(" WHERE (lower,name,native) {relation} (?1,?2,?3)")
            } else {
                String::new()
            };
            self.read_indexed(&condition, &values, &name_order, limit, token, &mut entries)?;
        }
        Ok(entries)
    }

    fn read_indexed(
        &self,
        condition: &str,
        values: &[rusqlite::types::Value],
        order: &str,
        limit: usize,
        token: &Token,
        entries: &mut Vec<Entry>,
    ) -> Result<()> {
        let mut statement = self
            .db
            .prepare(&format!(
                "SELECT native,name,kind FROM files{condition} ORDER BY {order} LIMIT {limit}"
            ))
            .map_err(error)?;
        let mut rows = statement
            .query(rusqlite::params_from_iter(values))
            .map_err(error)?;
        while let Some(row) = rows.next().map_err(error)? {
            token.check()?;
            let native: Vec<u8> = row.get(0).map_err(error)?;
            let kind = entry_kind(row.get(2).map_err(error)?);
            entries.push(Entry {
                path: decode(&native),
                name: row.get(1).map_err(error)?,
                kind,
                metadata: None,
            });
        }
        Ok(())
    }
}

/// Return the SQL comparison that pages past an anchor: the rows after it,
/// or before it in `reverse`, and the anchor itself when `inclusive`.
fn past(reverse: bool, inclusive: bool) -> &'static str {
    match (reverse, inclusive) {
        (false, false) => ">",
        (false, true) => ">=",
        (true, false) => "<",
        (true, true) => "<=",
    }
}

fn add_key_condition(
    conditions: &mut Vec<String>,
    values: &mut Vec<rusqlite::types::Value>,
    column: &str,
    relation: &str,
    key: &Key,
) {
    let first = values.len() + 1;
    conditions.push(format!(
        "({column},exact,native) {relation} (?{first},?{},?{})",
        first + 1,
        first + 2
    ));
    values.extend([
        key.lower.clone().into(),
        key.exact.clone().into(),
        key.native.clone().into(),
    ]);
}

fn read_child(row: &rusqlite::Row<'_>) -> rusqlite::Result<Child> {
    Ok(Child {
        parent: row.get(0)?,
        native: row.get(1)?,
        name: row.get(2)?,
        lo: row.get(3)?,
        hi: row.get(4)?,
        exact: row.get(5)?,
        kind: entry_kind(row.get(6)?),
    })
}

fn relative_name(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    // Use one separator for display and interval keys on every platform.
    relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn number_key(value: i128) -> [u8; 16] {
    let mut bytes = value.to_be_bytes();
    bytes[0] ^= 0x80;
    bytes
}

fn directory_stamp(path: &Path) -> io::Result<Vec<u8>> {
    let metadata = fs::metadata(path)?;
    let mut stamp = metadata.len().to_be_bytes().to_vec();
    for time in [metadata.modified().ok(), metadata.created().ok()] {
        stamp.push(u8::from(time.is_some()));
        stamp.extend(time.map_or(0, time_key).to_be_bytes());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        stamp.extend(metadata.dev().to_be_bytes());
        stamp.extend(metadata.ino().to_be_bytes());
        stamp.extend(metadata.ctime().to_be_bytes());
        stamp.extend(metadata.ctime_nsec().to_be_bytes());
    }
    Ok(stamp)
}

#[cfg(unix)]
fn encode(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt as _;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(unix)]
fn decode(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStringExt as _;
    OsString::from_vec(bytes.to_vec()).into()
}

#[cfg(windows)]
fn encode(path: &Path) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt as _;
    path.as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect()
}

#[cfg(windows)]
fn decode(bytes: &[u8]) -> PathBuf {
    use std::os::windows::ffi::OsStringExt as _;
    let wide = bytes
        .chunks_exact(2)
        .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]))
        .collect::<Vec<_>>();
    OsString::from_wide(&wide).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_kinds_read_back_from_their_codes() {
        for kind in [
            EntryKind::Directory,
            EntryKind::File,
            EntryKind::Symlink,
            EntryKind::Other,
        ] {
            assert!(entry_kind(kind_code(kind)) == kind);
        }
    }

    #[test]
    fn the_cache_keeps_no_named_file() -> anyhow::Result<()> {
        let cache = Cache::new().map_err(anyhow::Error::msg)?;
        // SQLite gives a private temporary database an empty path.
        assert_eq!(cache.db.path(), Some(""));
        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn native_path_encoding_is_lossless() {
        use std::os::unix::ffi::OsStringExt as _;
        let path = PathBuf::from(OsString::from_vec(b"/native-\xff/name-\xfe".to_vec()));
        assert_eq!(decode(&encode(&path)), path);
    }

    #[test]
    fn case_equivalent_directory_cursors_merge_on_every_filesystem() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let upper = root.path().join("upper");
        let lower = root.path().join("lower");
        fs::create_dir(&upper)?;
        fs::create_dir(&lower)?;
        let token = Token::default();
        let options = Options {
            root: root.path().to_path_buf(),
            dotfiles: false,
            gitignore: false,
            metadata: Detail::Plain,
            order: Order::Alphabetic,
            direction: SortDirection::Ascending,
            random_seed: 0,
            rules: 0,
            changes: None,
            leading_text: None,
        };
        let mut cache = Cache::new().map_err(anyhow::Error::msg)?;
        cache.root = Some(root.path().to_path_buf());
        // Native directories have safe distinct names, while their cached
        // logical keys simulate A/ and a/ on case-insensitive test hosts too.
        for path in [root.path(), upper.as_path(), lower.as_path()] {
            cache.db.execute(
                "INSERT INTO directories(path,stamp) VALUES(?1,?2)",
                params![encode(path), directory_stamp(path)?],
            )?;
        }
        for (path, name) in [(&upper, "A"), (&lower, "a")] {
            cache.db.execute("INSERT INTO children(parent,native,name,lo,hi,exact,kind,hidden) VALUES(?1,?2,?3,'a/','a0','',0,0)", params![encode(root.path()), encode(path), name])?;
        }
        for (parent, name) in [
            (&upper, "A/z"),
            (&upper, "A/same"),
            (&lower, "a/b"),
            (&lower, "a/same"),
        ] {
            let path = parent.join(name.split_once('/').unwrap().1);
            cache.db.execute("INSERT INTO children(parent,native,name,lo,hi,exact,kind,hidden) VALUES(?1,?2,?3,?4,?4,?3,1,0)", params![encode(parent), encode(&path), name, name.to_ascii_lowercase()])?;
        }
        for reverse in [false, true] {
            cache
                .start(&options, reverse, None, &token)
                .map_err(anyhow::Error::msg)?;
            let mut names = Vec::new();
            while let Some(child) = cache
                .next(&options, reverse, None, &token)
                .map_err(anyhow::Error::msg)?
            {
                names.push(child.name);
            }
            let mut expected = vec!["a/b", "A/same", "a/same", "A/z"];
            if reverse {
                expected.reverse();
            }
            assert_eq!(names, expected);
        }
        Ok(())
    }

    #[test]
    fn metadata_keyset_queries_use_index_ranges() -> anyhow::Result<()> {
        let cache = Cache::new().map_err(anyhow::Error::msg)?;
        for direction in ["ASC", "DESC"] {
            let mut statement = cache.db.prepare(&format!("EXPLAIN QUERY PLAN SELECT native,name,kind FROM files WHERE missing=?1 AND (value,lower,name,native) > (?2,?3,?4,?5) ORDER BY value {direction},lower {direction},name {direction},native {direction} LIMIT 256"))?;
            let plan = statement
                .query_map(
                    params![0, number_key(0).as_slice(), "x", "x", b"x"],
                    |row| row.get::<_, String>(3),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            assert!(
                plan.iter()
                    .any(|line| line.contains("SEARCH files USING INDEX")),
                "{plan:?}"
            );
            assert!(
                !plan
                    .iter()
                    .any(|line| line.contains("TEMP B-TREE") || line.contains("SCAN files")),
                "{plan:?}"
            );
        }
        Ok(())
    }
}
