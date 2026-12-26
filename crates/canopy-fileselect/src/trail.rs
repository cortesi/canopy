//! The trail: the links the browser crossed to reach its directory.
//!
//! The browser lists canonical directories. The trail remembers each
//! symlink to a directory that the browser went through, so the parent key
//! returns through the link, and the header spells the path as walked.

use std::{
    ffi::OsString,
    fs, io,
    path::{Component, Path, PathBuf},
};

/// A link that the browser crossed, and the way back through it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Crossing {
    /// The canonical directory that holds the link: where the parent key
    /// returns.
    pub(crate) origin: PathBuf,
    /// The link's name in `origin`, in the filesystem's own bytes: what the
    /// parent key selects.
    pub(crate) name: OsString,
    /// The canonical directory the link leads to.
    pub(crate) target: PathBuf,
}

impl Crossing {
    /// The link itself.
    pub(crate) fn link(&self) -> PathBuf {
        self.origin.join(&self.name)
    }

    /// The link's name as the listing shows it.
    pub(crate) fn display_name(&self) -> String {
        self.name.to_string_lossy().into_owned()
    }

    /// Whether the link still leads to its target.
    fn holds(&self) -> bool {
        fs::canonicalize(self.link()).is_ok_and(|target| target == self.target)
    }
}

/// The links crossed to reach a directory, in order.
///
/// A host keeps one from [`crate::FileSelect::trail`] to spell a later move
/// through the same links, with [`crate::FileSelect::go_to_through`].
///
/// Each origin is at or below the target of the crossing before it, and the
/// directory the trail leads to is at or below the last target. A leading
/// part of a trail keeps both rules for any directory below its last target.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Trail(Vec<Crossing>);

impl Trail {
    /// The crossings, first to last.
    #[cfg(test)]
    pub(crate) fn crossings(&self) -> &[Crossing] {
        &self.0
    }

    /// Whether the trail crosses no link.
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The leading part of the trail whose origins are all within `floor`,
    /// or the whole trail without a floor.
    pub(crate) fn within(&self, floor: Option<&Path>) -> &[Crossing] {
        let Some(floor) = floor else {
            return &self.0;
        };
        let end = self
            .0
            .iter()
            .position(|crossing| !crossing.origin.starts_with(floor))
            .unwrap_or(self.0.len());
        &self.0[..end]
    }

    /// The trail with `crossing` after its crossings.
    pub(crate) fn then(mut self, crossing: Crossing) -> Self {
        self.0.push(crossing);
        self
    }

    /// The trail for a move to `directory`: its longest leading part whose
    /// last target is `directory` or an ancestor of it.
    ///
    /// This needs no filesystem access, since a leading part of a trail
    /// already keeps its order.
    pub(crate) fn toward(&self, directory: &Path) -> Self {
        let end = self
            .0
            .iter()
            .rposition(|crossing| directory.starts_with(&crossing.target))
            .map_or(0, |last| last + 1);
        Self(self.0[..end].to_vec())
    }

    /// The trail as far as its links still hold and it still leads to
    /// `directory`: its longest leading part that passes both checks.
    pub(crate) fn validated(&self, directory: &Path) -> Self {
        let mut end = 0;
        for (index, crossing) in self.0.iter().enumerate() {
            let ordered = index == 0 || crossing.origin.starts_with(&self.0[index - 1].target);
            if !ordered || !crossing.holds() {
                break;
            }
            end = index + 1;
        }
        Self(self.0[..end].to_vec()).toward(directory)
    }

    /// Walk the absolute `path` from the root, and return its canonical
    /// directory and the trail of the links on it. `.` and `..` resolve by
    /// text first, as `cd` resolves them.
    ///
    /// Each component costs one `symlink_metadata`, and each link to a
    /// directory one `canonicalize`, as the parent key would cross it.
    pub(crate) fn walk(path: &Path) -> io::Result<(PathBuf, Self)> {
        let path = &lexical(path);
        if !path.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not absolute", path.display()),
            ));
        }
        let mut canonical = PathBuf::new();
        let mut crossings = Vec::new();
        for component in path.components() {
            match component {
                Component::RootDir | Component::Prefix(_) => {
                    canonical.push(component.as_os_str());
                }
                Component::Normal(name) => {
                    let next = canonical.join(name);
                    if fs::symlink_metadata(&next)?.file_type().is_symlink() {
                        let target = fs::canonicalize(&next)?;
                        if target.is_dir() {
                            crossings.push(Crossing {
                                origin: canonical.clone(),
                                name: name.to_os_string(),
                                target: target.clone(),
                            });
                        }
                        canonical = target;
                    } else {
                        canonical = next;
                    }
                }
                // Lexical resolution leaves neither in an absolute path.
                Component::CurDir | Component::ParentDir => {}
            }
        }
        Ok((canonical, Self(crossings)))
    }
}

impl From<&[Crossing]> for Trail {
    fn from(crossings: &[Crossing]) -> Self {
        Self(crossings.to_vec())
    }
}

/// Spell `directory` as walked through `crossings`, which lead to it.
///
/// The walked path starts at the first origin. Each crossing adds its link's
/// name, then the part of the next origin, or of `directory` after the last
/// crossing, below its target.
pub(crate) fn logical(crossings: &[Crossing], directory: &Path) -> PathBuf {
    logical_parts(crossings, directory).0
}

/// Spell `directory` as [`logical`] does, and return the walked path with
/// the number of components that lead up to and include each crossed link.
pub(crate) fn logical_parts(crossings: &[Crossing], directory: &Path) -> (PathBuf, Vec<usize>) {
    let Some(first) = crossings.first() else {
        return (directory.to_path_buf(), Vec::new());
    };
    let mut path = first.origin.clone();
    let mut links = Vec::with_capacity(crossings.len());
    for (index, crossing) in crossings.iter().enumerate() {
        path.push(&crossing.name);
        links.push(path.components().count());
        let next = crossings
            .get(index + 1)
            .map_or(directory, |next| next.origin.as_path());
        if let Ok(rest) = next.strip_prefix(&crossing.target)
            && !rest.as_os_str().is_empty()
        {
            path.push(rest);
        }
    }
    (path, links)
}

/// Resolve the `.` and `..` components of `path` by text, as `cd` does,
/// rather than through the links that `path` names.
#[must_use]
pub fn lexical(path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            // `..` at the root stays at the root, as `cd /..` does. A
            // relative path keeps a leading `..` it cannot resolve.
            Component::ParentDir => {
                if !resolved.pop() && !resolved.has_root() {
                    resolved.push(component.as_os_str());
                }
            }
            _ => resolved.push(component.as_os_str()),
        }
    }
    resolved
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::symlink, slice};

    use tempfile::tempdir;

    use super::*;

    /// A crossing of the link `name` in `origin` to `target`.
    fn crossing(origin: &str, name: &str, target: &str) -> Crossing {
        Crossing {
            origin: PathBuf::from(origin),
            name: OsString::from(name),
            target: PathBuf::from(target),
        }
    }

    #[test]
    fn the_logical_path_spells_each_link_as_walked() {
        let plans = crossing("/repo", "plans", "/store/plans");
        assert_eq!(logical(&[], Path::new("/store")), PathBuf::from("/store"));
        assert_eq!(
            logical(slice::from_ref(&plans), Path::new("/store/plans")),
            PathBuf::from("/repo/plans")
        );
        assert_eq!(
            logical(slice::from_ref(&plans), Path::new("/store/plans/sub/deep")),
            PathBuf::from("/repo/plans/sub/deep")
        );
        // A second link below the first, which leads to an unrelated tree.
        let nested = [plans, crossing("/store/plans/sub", "x", "/elsewhere")];
        let (path, links) = logical_parts(&nested, Path::new("/elsewhere/y"));
        assert_eq!(path, PathBuf::from("/repo/plans/sub/x/y"));
        assert_eq!(links, [3, 5], "the components up to each link");
    }

    #[test]
    fn a_cycle_spells_each_turn() {
        // `/a/b/up -> /a`, crossed, then `b`, then `up` again.
        let up = crossing("/a/b", "up", "/a");
        let trail = [up.clone(), up];
        assert_eq!(
            logical(&trail, Path::new("/a")),
            PathBuf::from("/a/b/up/b/up")
        );
        assert_eq!(
            logical(&trail[..1], Path::new("/a/b")),
            PathBuf::from("/a/b/up/b")
        );
    }

    #[test]
    fn a_name_that_is_not_text_keeps_its_bytes() {
        use std::os::unix::ffi::OsStringExt;

        let name = OsString::from_vec(vec![b'p', 0xff, b's']);
        let link = Crossing {
            origin: PathBuf::from("/repo"),
            name: name.clone(),
            target: PathBuf::from("/store"),
        };
        assert_eq!(link.link(), Path::new("/repo").join(&name));
        assert_eq!(
            logical(&[link], Path::new("/store")),
            Path::new("/repo").join(name)
        );
    }

    #[test]
    fn a_move_keeps_the_crossings_that_lead_there() {
        let trail = Trail(vec![
            crossing("/repo", "plans", "/store"),
            crossing("/store/sub", "x", "/elsewhere"),
        ]);
        assert_eq!(trail.toward(Path::new("/elsewhere/y")), trail);
        assert_eq!(
            trail.toward(Path::new("/store/other")).crossings(),
            &trail.crossings()[..1]
        );
        assert!(trail.toward(Path::new("/repo")).is_empty());
    }

    #[test]
    fn a_floor_hides_crossings_from_outside_it() {
        let trail = Trail(vec![
            crossing("/repo", "plans", "/vault/plans"),
            crossing("/vault/plans", "x", "/vault/x"),
        ]);
        assert_eq!(trail.within(None).len(), 2);
        assert_eq!(trail.within(Some(Path::new("/vault"))), &[] as &[Crossing]);
        assert_eq!(trail.within(Some(Path::new("/"))).len(), 2);
    }

    #[test]
    fn validation_keeps_the_links_that_still_lead_there() -> anyhow::Result<()> {
        let root = tempdir()?;
        let root = fs::canonicalize(root.path())?;
        let (repo, store, elsewhere) = (root.join("repo"), root.join("store"), root.join("else"));
        for directory in [&repo, &store.join("sub"), &elsewhere] {
            fs::create_dir_all(directory)?;
        }
        symlink(&store, repo.join("plans"))?;
        let plans = Crossing {
            origin: repo.clone(),
            name: "plans".into(),
            target: store.clone(),
        };
        let trail = Trail(vec![plans.clone()]);
        assert_eq!(trail.validated(&store.join("sub")), trail);

        // An ordinary directory below the target that became a link: the
        // crossing holds, but no longer leads to the directory entered.
        assert!(trail.validated(&elsewhere).is_empty());

        // A retargeted link holds no more.
        fs::remove_file(repo.join("plans"))?;
        symlink(&elsewhere, repo.join("plans"))?;
        assert!(trail.validated(&store).is_empty());
        Ok(())
    }

    #[test]
    fn a_walk_crosses_each_link_on_the_path() -> anyhow::Result<()> {
        let root = tempdir()?;
        let root = fs::canonicalize(root.path())?;
        let (repo, store) = (root.join("repo"), root.join("store"));
        fs::create_dir_all(store.join("sub"))?;
        fs::create_dir_all(repo.join("src"))?;
        symlink(&store, repo.join("plans"))?;
        symlink("..", repo.join("src/up"))?;
        symlink(root.join("nowhere"), repo.join("broken"))?;

        let (directory, trail) = Trail::walk(&repo.join("src"))?;
        assert_eq!(directory, repo.join("src"));
        assert!(trail.is_empty(), "no links");

        let (directory, trail) = Trail::walk(&repo.join("plans/sub"))?;
        assert_eq!(directory, store.join("sub"));
        assert_eq!(
            trail.crossings(),
            [Crossing {
                origin: repo.clone(),
                name: "plans".into(),
                target: store.clone(),
            }]
        );

        // A link to an ancestor, then a link below it.
        let (directory, trail) = Trail::walk(&repo.join("src/up/plans"))?;
        assert_eq!(directory, store);
        assert_eq!(trail.crossings().len(), 2);
        assert_eq!(
            logical(trail.crossings(), &directory),
            repo.join("src/up/plans")
        );

        assert!(Trail::walk(&repo.join("broken")).is_err());
        assert!(Trail::walk(Path::new("relative")).is_err());
        // `..` resolves by text: `src/up/../..` is the repository, not the
        // parent of `up`'s target.
        let (directory, trail) = Trail::walk(&repo.join("src/up/../../plans"))?;
        assert_eq!(directory, store);
        assert_eq!(logical(trail.crossings(), &directory), repo.join("plans"));
        Ok(())
    }

    #[test]
    fn lexical_resolution_follows_the_text() {
        assert_eq!(lexical(Path::new("/repo/plans/..")), PathBuf::from("/repo"));
        assert_eq!(
            lexical(Path::new("/repo/./a/../b")),
            PathBuf::from("/repo/b")
        );
        assert_eq!(lexical(Path::new("/../repo")), PathBuf::from("/repo"));
        assert_eq!(lexical(Path::new("../repo")), PathBuf::from("../repo"));
    }
}
