//! Notes roots: the directory a note's links resolve within, as the host
//! finds it.

use std::path::{Path, PathBuf};

/// The host's notes root lookup: the notes root that holds a note, if any.
pub type NotesRoots = Box<dyn Fn(&Path) -> Option<NotesRoot> + Send>;

/// The directory a note's links resolve within. The host finds it; the
/// browser resolves links against it, and bounds what a note embeds by it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct NotesRoot {
    /// The canonical root directory, which identifies it.
    pub path: PathBuf,
    /// Whether the root is a vault: a path from its root resolves, and a
    /// wikilink that names no path finds a note anywhere in it by name.
    /// Without it, links resolve only as paths from the note's directory,
    /// and nothing is indexed.
    pub search: bool,
}
