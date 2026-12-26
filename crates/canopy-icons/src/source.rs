//! Composable icon sources and canonical name validation.

/// Maximum length in bytes accepted for an icon name.
const MAX_ICON_NAME_LEN: usize = 128;

/// Return whether `name` is a safe single-segment icon identifier.
///
/// Only ASCII lowercase letters, digits, hyphens, and underscores are allowed,
/// rejecting path separators, `..`, and whitespace.
#[must_use]
pub fn is_valid_icon_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_ICON_NAME_LEN
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
        })
}

/// Vector source payload returned by an [`IconSource`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconAsset<'a> {
    /// Inner SVG elements on a standard `24x24` Lucide-style stroke grid
    /// (without the outer `<svg>` wrapper). Rasterizes to a reusable alpha
    /// mask tinted cheaply per foreground color.
    StrokedSvgInner(&'a str),
    /// A complete standalone `.svg` document (for example from a user
    /// directory). `currentColor` inherits the resolved foreground, and a root
    /// `stroke-width` attribute scales with the configured stroke width.
    RawSvg(&'a str),
}

/// Supplies vector assets by canonical icon name.
pub trait IconSource: Send + Sync {
    /// Look up the highest-priority asset for `name`.
    fn get(&self, name: &str) -> Option<IconAsset<'_>>;

    /// Return whether this source knows an asset named `name`.
    fn contains(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// Visit candidate assets for `name` in priority order until `visit`
    /// returns `true`.
    ///
    /// Composite sources such as [`LayeredIconSet`] override this so that a
    /// malformed SVG in a higher-priority source falls through cleanly to a
    /// lower-priority fallback source.
    fn visit_candidates(&self, name: &str, visit: &mut dyn FnMut(IconAsset<'_>) -> bool) {
        if let Some(asset) = self.get(name) {
            let _ = visit(asset);
        }
    }
}

/// Searches a list of [`IconSource`]s in priority order.
#[derive(Default)]
pub struct LayeredIconSet {
    /// Ordered icon sources, highest priority first.
    sources: Vec<Box<dyn IconSource>>,
}

impl LayeredIconSet {
    /// Construct an empty layered set.
    #[must_use]
    pub fn new() -> Self {
        Self {
            sources: Vec::new(),
        }
    }

    /// Append a lower-priority source at the end of the search order.
    #[must_use]
    pub fn with_source(mut self, source: impl IconSource + 'static) -> Self {
        self.sources.push(Box::new(source));
        self
    }

    /// Append a boxed lower-priority source at the end of the search order.
    #[must_use]
    pub fn with_boxed(mut self, source: Box<dyn IconSource>) -> Self {
        self.sources.push(source);
        self
    }

    /// Return the number of layered sources.
    #[must_use]
    pub fn len(&self) -> usize {
        self.sources.len()
    }

    /// Return whether no sources are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sources.is_empty()
    }
}

impl IconSource for LayeredIconSet {
    fn get(&self, name: &str) -> Option<IconAsset<'_>> {
        self.sources.iter().find_map(|source| source.get(name))
    }

    fn visit_candidates(&self, name: &str, visit: &mut dyn FnMut(IconAsset<'_>) -> bool) {
        for source in &self.sources {
            let mut matched = false;
            source.visit_candidates(name, &mut |asset| {
                if visit(asset) {
                    matched = true;
                    true
                } else {
                    false
                }
            });
            if matched {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_name_validation_rejects_traversal_and_separators() {
        assert!(is_valid_icon_name("play"));
        assert!(is_valid_icon_name("volume-2"));
        assert!(is_valid_icon_name("my_icon_01"));
        assert!(!is_valid_icon_name(""));
        assert!(!is_valid_icon_name("../play"));
        assert!(!is_valid_icon_name("a/b"));
        assert!(!is_valid_icon_name("a\\b"));
        assert!(!is_valid_icon_name("Play"));
        assert!(!is_valid_icon_name("play.svg"));
        assert!(!is_valid_icon_name(&"a".repeat(MAX_ICON_NAME_LEN + 1)));
    }
}
