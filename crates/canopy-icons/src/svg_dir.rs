//! Bounded, pre-loaded user `.svg` directory icon source.
//!
//! Files are read once when [`SvgDirIconSet::load`] runs (outside render
//! passes) under strict file-count, per-file, and total-byte limits.

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
};

use thiserror::Error;

use crate::source::{IconAsset, IconSource, is_valid_icon_name};

/// Default maximum number of `.svg` files loaded from one directory.
pub const DEFAULT_MAX_FILES: usize = 1024;
/// Default maximum size of one `.svg` file in bytes (`64 KiB`).
pub const DEFAULT_MAX_FILE_BYTES: usize = 64 * 1024;
/// Default maximum total SVG source bytes loaded from one directory (`8 MiB`).
pub const DEFAULT_MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;

/// Resource limits enforced while scanning a user icon directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SvgDirLimits {
    /// Maximum number of `.svg` files accepted.
    pub max_files: usize,
    /// Maximum size of a single `.svg` file in bytes.
    pub max_file_bytes: usize,
    /// Maximum aggregate bytes read across all `.svg` files.
    pub max_total_bytes: usize,
}

impl Default for SvgDirLimits {
    fn default() -> Self {
        Self {
            max_files: DEFAULT_MAX_FILES,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_total_bytes: DEFAULT_MAX_TOTAL_BYTES,
        }
    }
}

/// Errors reported when loading a user SVG icon directory.
#[derive(Debug, Error)]
pub enum SvgDirError {
    /// The icon directory could not be opened or listed.
    #[error("failed to read icon directory {path}: {source}")]
    ReadDir {
        /// Directory path that failed to open.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: io::Error,
    },
}

/// Pre-loaded collection of `.svg` files from a single directory.
///
/// Lookup is purely in-memory; no filesystem reads occur during rendering.
#[derive(Clone, Debug, Default)]
pub struct SvgDirIconSet {
    /// Validated icon name -> raw UTF-8 SVG document text.
    icons: HashMap<String, String>,
    /// Total source bytes retained in memory.
    total_bytes: usize,
}

impl SvgDirIconSet {
    /// Load `.svg` icons from `dir` using [`SvgDirLimits::default`].
    pub fn load(dir: &Path) -> Result<Self, SvgDirError> {
        Self::load_with_limits(dir, SvgDirLimits::default())
    }

    /// Load `.svg` icons from `dir` enforcing `limits`.
    ///
    /// Scanning is non-recursive and deterministic (sorted by filename). Files
    /// that are not regular `.svg` files, have invalid icon names, exceed
    /// `limits.max_file_bytes`, or are not valid UTF-8 are skipped. Scanning
    /// stops once `limits.max_files` or `limits.max_total_bytes` is reached.
    pub fn load_with_limits(dir: &Path, limits: SvgDirLimits) -> Result<Self, SvgDirError> {
        let entries = fs::read_dir(dir).map_err(|source| SvgDirError::ReadDir {
            path: dir.to_path_buf(),
            source,
        })?;

        let mut candidates: Vec<(String, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(ext) = path.extension().and_then(|value| value.to_str()) else {
                continue;
            };
            if !ext.eq_ignore_ascii_case("svg") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
                continue;
            };
            if !is_valid_icon_name(stem) {
                continue;
            }
            // Skip directories and symlinks to directories without recursing.
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            candidates.push((stem.to_owned(), path));
        }
        candidates.sort();

        let mut icons = HashMap::new();
        let mut total_bytes = 0usize;
        let max_file_u64 = u64::try_from(limits.max_file_bytes).unwrap_or(u64::MAX);

        for (name, path) in candidates {
            if icons.len() >= limits.max_files || total_bytes >= limits.max_total_bytes {
                break;
            }
            // `play.svg` and `play.SVG` give one name, which the first takes.
            if icons.contains_key(&name) {
                continue;
            }
            let Ok(file) = File::open(&path) else {
                continue;
            };
            let mut buf = Vec::new();
            let read_limit = max_file_u64.saturating_add(1);
            if file.take(read_limit).read_to_end(&mut buf).is_err() {
                continue;
            }
            if buf.is_empty() || buf.len() > limits.max_file_bytes {
                continue;
            }
            let Some(next_total) = total_bytes.checked_add(buf.len()) else {
                break;
            };
            if next_total > limits.max_total_bytes {
                continue;
            }
            let Ok(svg) = String::from_utf8(buf) else {
                continue;
            };
            total_bytes = next_total;
            icons.insert(name, svg);
        }

        Ok(Self { icons, total_bytes })
    }

    /// Return the number of loaded icons.
    #[must_use]
    pub fn len(&self) -> usize {
        self.icons.len()
    }

    /// Return whether no icons were loaded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.icons.is_empty()
    }

    /// Return total retained UTF-8 bytes across loaded icons.
    #[must_use]
    pub const fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

impl IconSource for SvgDirIconSet {
    fn get(&self, name: &str) -> Option<IconAsset<'_>> {
        if !is_valid_icon_name(name) {
            return None;
        }
        self.icons
            .get(name)
            .map(|svg| IconAsset::RawSvg(svg.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn loads_valid_svgs_and_enforces_name_and_size_bounds() {
        let tmp = TempDir::new().unwrap();
        let small = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="8"/></svg>"#;
        fs::write(tmp.path().join("play.svg"), small).unwrap();
        fs::write(tmp.path().join("BadName.svg"), small).unwrap();
        fs::write(tmp.path().join("notes.txt"), small).unwrap();
        fs::write(tmp.path().join("huge.svg"), "x".repeat(256)).unwrap();
        fs::create_dir(tmp.path().join("nested.svg")).unwrap();

        let limits = SvgDirLimits {
            max_files: 10,
            max_file_bytes: 200,
            max_total_bytes: 1024,
        };
        let set = SvgDirIconSet::load_with_limits(tmp.path(), limits).unwrap();
        assert_eq!(set.len(), 1);
        assert_eq!(set.get("play"), Some(IconAsset::RawSvg(small)));
        assert!(set.get("BadName").is_none());
        assert!(set.get("huge").is_none());
        assert!(set.get("nested").is_none());
        assert!(set.get("../play").is_none());
    }

    #[test]
    fn regression_two_files_of_one_name_count_once() {
        let tmp = TempDir::new().unwrap();
        // The second write replaces the first on a file system that ignores
        // case, and is a file of its own, which sorts first, on another.
        fs::write(tmp.path().join("play.svg"), "<svg>lower</svg>").unwrap();
        fs::write(tmp.path().join("play.SVG"), "<svg>up</svg>").unwrap();

        let set = SvgDirIconSet::load(tmp.path()).unwrap();
        assert_eq!(set.len(), 1);
        assert_eq!(set.get("play"), Some(IconAsset::RawSvg("<svg>up</svg>")));
        assert_eq!(set.total_bytes(), "<svg>up</svg>".len());
    }

    #[test]
    fn caps_file_count_and_total_bytes() {
        let tmp = TempDir::new().unwrap();
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M2 2h20"/></svg>"#;
        for idx in 0..5 {
            fs::write(tmp.path().join(format!("icon-{idx}.svg")), svg).unwrap();
        }
        let by_count = SvgDirIconSet::load_with_limits(
            tmp.path(),
            SvgDirLimits {
                max_files: 2,
                max_file_bytes: 1024,
                max_total_bytes: 10_000,
            },
        )
        .unwrap();
        assert_eq!(by_count.len(), 2);

        let by_bytes = SvgDirIconSet::load_with_limits(
            tmp.path(),
            SvgDirLimits {
                max_files: 10,
                max_file_bytes: 1024,
                max_total_bytes: svg.len() * 3,
            },
        )
        .unwrap();
        assert_eq!(by_bytes.len(), 3);
        assert!(by_bytes.total_bytes() <= svg.len() * 3);
    }
}
