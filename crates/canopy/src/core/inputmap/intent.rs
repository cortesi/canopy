//! Intents and the per-application intent catalog.
//!
//! An intent is a binding target. The application registers each name of its
//! own before the script API is finalized, so a configuration typo fails at
//! binding registration. The catalog holds names and descriptions only.
//! Widgets decide whether they consume an intent on the current route.

use std::{collections::BTreeMap, fmt};

use crate::{
    error::{Error, Result},
    layout::{ScrollDirection, ScrollOp},
};

/// Name of an application's intent, such as `canopy.clear`.
///
/// A name is dotted, and each segment is nonempty printable ASCII with no
/// spaces. The first segment names the owner of the behavior.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IntentName(&'static str);

impl IntentName {
    /// Name an intent.
    ///
    /// # Panics
    ///
    /// Panics when `name` is malformed. In a constant, that is a compile
    /// error.
    #[must_use]
    #[track_caller]
    pub const fn new(name: &'static str) -> Self {
        let bytes = name.as_bytes();
        let mut index = 0;
        let mut dotted = false;
        let mut segment_is_empty = true;
        while index < bytes.len() {
            if bytes[index] == b'.' {
                assert!(!segment_is_empty, "an intent name has an empty segment");
                dotted = true;
                segment_is_empty = true;
            } else {
                assert!(
                    bytes[index].is_ascii_graphic(),
                    "an intent name takes printable ASCII with no spaces"
                );
                segment_is_empty = false;
            }
            index += 1;
        }
        assert!(
            dotted,
            "an intent name must be dotted, such as canopy.clear"
        );
        assert!(!segment_is_empty, "an intent name has an empty segment");
        Self(name)
    }

    /// Return the name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

impl fmt::Display for IntentName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

/// What a key asks of the focused route.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Intent {
    /// A built-in navigation intent.
    Nav(NavIntent),
    /// An intent that an application or a widget registers by name.
    Named(IntentName),
}

impl Intent {
    /// Return the name that a script binds, such as `canopy.nav.up`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Nav(nav) => nav.name(),
            Self::Named(name) => name.as_str(),
        }
    }

    /// Return the navigation intent, if this is one.
    #[must_use]
    pub const fn nav(self) -> Option<NavIntent> {
        match self {
            Self::Nav(nav) => Some(nav),
            Self::Named(_) => None,
        }
    }
}

impl From<NavIntent> for Intent {
    fn from(nav: NavIntent) -> Self {
        Self::Nav(nav)
    }
}

impl From<IntentName> for Intent {
    fn from(name: IntentName) -> Self {
        Self::Named(name)
    }
}

impl fmt::Display for Intent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

/// One named intent an application registers as bindable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntentSpec {
    /// Name of the intent.
    name: IntentName,
    /// Description that names the widget states that consume the intent.
    description: String,
}

impl IntentSpec {
    /// Build a spec from a name and a nonempty description.
    pub fn new(name: IntentName, description: impl Into<String>) -> Result<Self> {
        let description = description.into();
        if description.trim().is_empty() {
            return Err(Error::Invalid(
                "intent description cannot be empty".to_string(),
            ));
        }
        Ok(Self { name, description })
    }
}

/// A built-in navigation intent.
///
/// Core registers these in every application. At each route node, a widget
/// that accepts one handles it: a cursor widget moves its selection.
/// Otherwise the runtime scrolls that node's view when it can move, as the
/// wheel does, and a view that cannot move declines so the route continues.
/// A widget that takes the key itself keeps it, and its view does not scroll.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NavIntent {
    /// Move up one row.
    Up,
    /// Move down one row.
    Down,
    /// Move left one column.
    Left,
    /// Move right one column.
    Right,
    /// Move up one page.
    PageUp,
    /// Move down one page.
    PageDown,
    /// Move to the first row.
    First,
    /// Move to the last row.
    Last,
}

impl NavIntent {
    /// Every navigation intent.
    pub const ALL: [Self; 8] = [
        Self::Up,
        Self::Down,
        Self::Left,
        Self::Right,
        Self::PageUp,
        Self::PageDown,
        Self::First,
        Self::Last,
    ];

    /// Return the intent name, such as `canopy.nav.up`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Up => "canopy.nav.up",
            Self::Down => "canopy.nav.down",
            Self::Left => "canopy.nav.left",
            Self::Right => "canopy.nav.right",
            Self::PageUp => "canopy.nav.page_up",
            Self::PageDown => "canopy.nav.page_down",
            Self::First => "canopy.nav.first",
            Self::Last => "canopy.nav.last",
        }
    }

    /// Return the scroll this intent makes in a view that does not hold a
    /// cursor.
    ///
    /// `Up`, `Down`, `Left`, and `Right` scroll one line, `PageUp` and
    /// `PageDown` one page, and `First` and `Last` to the top and the
    /// bottom.
    #[must_use]
    pub const fn scroll_op(self) -> ScrollOp {
        match self {
            Self::Up => ScrollOp::Lines(ScrollDirection::Up, 1),
            Self::Down => ScrollOp::Lines(ScrollDirection::Down, 1),
            Self::Left => ScrollOp::Lines(ScrollDirection::Left, 1),
            Self::Right => ScrollOp::Lines(ScrollDirection::Right, 1),
            Self::PageUp => ScrollOp::Pages(ScrollDirection::Up, 1),
            Self::PageDown => ScrollOp::Pages(ScrollDirection::Down, 1),
            Self::First => ScrollOp::Top,
            Self::Last => ScrollOp::Bottom,
        }
    }

    /// Return the catalog description.
    const fn description(self) -> &'static str {
        match self {
            Self::Up => "Move the selection or view up one row",
            Self::Down => "Move the selection or view down one row",
            Self::Left => "Move the view left one column",
            Self::Right => "Move the view right one column",
            Self::PageUp => "Move the selection or view up one page",
            Self::PageDown => "Move the selection or view down one page",
            Self::First => "Move the selection or view to the start",
            Self::Last => "Move the selection or view to the end",
        }
    }
}

/// Bindable intents for one application, with their descriptions.
///
/// Intents are registered during setup, before the script API finalizes.
/// Every catalog starts with the [`NavIntent`]s.
#[derive(Clone, Debug)]
pub struct IntentCatalog {
    /// Each registered intent and its description, by name.
    intents: BTreeMap<&'static str, (Intent, String)>,
}

impl Default for IntentCatalog {
    fn default() -> Self {
        let intents = NavIntent::ALL
            .into_iter()
            .map(|nav| (nav.name(), (nav.into(), nav.description().to_string())))
            .collect();
        Self { intents }
    }
}

impl IntentCatalog {
    /// Register one intent. An identical spec is idempotent. The name of a
    /// navigation intent, and a second description for a name, are errors.
    pub(crate) fn register(&mut self, spec: IntentSpec) -> Result<()> {
        let IntentSpec { name, description } = spec;
        match self.intents.get(name.as_str()) {
            Some((Intent::Nav(_), _)) => Err(Error::Invalid(format!(
                "intent {name} is a built-in navigation intent"
            ))),
            Some((Intent::Named(_), existing)) if *existing == description => Ok(()),
            Some((Intent::Named(_), _)) => Err(Error::Invalid(format!(
                "conflicting intent already registered for {name}"
            ))),
            None => {
                self.intents
                    .insert(name.as_str(), (name.into(), description));
                Ok(())
            }
        }
    }

    /// Return the intent registered as `name`, which reads a script's string
    /// once.
    #[must_use]
    pub(crate) fn resolve(&self, name: &str) -> Option<Intent> {
        self.intents.get(name).map(|(intent, _)| *intent)
    }

    /// Return the description of a registered intent.
    #[must_use]
    pub(crate) fn description(&self, intent: Intent) -> Option<&str> {
        self.intents
            .get(intent.name())
            .map(|(_, description)| description.as_str())
    }

    /// Return the name and description of every registered intent, in name
    /// order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&'static str, &str)> {
        self.intents
            .iter()
            .map(|(name, (_, description))| (*name, description.as_str()))
    }
}
