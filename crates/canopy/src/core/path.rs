use std::{
    fmt,
    hash::{Hash, Hasher},
    str::FromStr,
    sync::Arc,
};

use convert_case::{Case, Casing};

use crate::error::{self, Result};

/// A path of node name components.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path {
    /// Stored path components.
    path: Vec<String>,
}

impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "/{}", self.path.join("/"))
    }
}

impl Path {
    /// Construct an empty path.
    pub fn empty() -> Self {
        Self { path: vec![] }
    }

    /// Pop an item off the end of the path, modifying it in place. Return None
    /// if the path is empty.
    pub fn pop(&mut self) -> Option<String> {
        self.path.pop()
    }

    /// Construct a path from its components.
    pub fn new<I>(v: I) -> Self
    where
        I: IntoIterator,
        I::Item: AsRef<str>,
    {
        Self {
            path: v.into_iter().map(|x| x.as_ref().to_string()).collect(),
        }
    }
}

impl From<&str> for Path {
    fn from(v: &str) -> Self {
        Self::new(v.split('/').filter(|part| !part.is_empty()))
    }
}

/// A validated path filter used to search node paths.
///
/// Filters support `*` for one component and `**` for zero or more components.
/// Literal components must be valid [`NodeName`] values.
#[derive(Debug, Clone)]
pub struct PathFilter {
    /// Original filter string used to construct the filter.
    filter: Box<str>,
    /// Parsed path pattern.
    pattern: PathPattern,
}

impl FromStr for PathFilter {
    type Err = error::Error;

    fn from_str(s: &str) -> Result<Self> {
        Self::new(s)
    }
}

/// Path match metadata used for input precedence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PathMatch {
    /// Count of literal segments in the pattern.
    pub literals: usize,
    /// Number of path components matched.
    pub depth: usize,
    /// Whether the match ends at the end of the path and consumed at least one
    /// component.
    pub anchored_end: bool,
}

impl PathMatch {
    /// Score tuple used for match precedence.
    pub(crate) fn score(&self) -> (usize, usize, usize) {
        (self.literals, usize::from(self.anchored_end), self.depth)
    }
}

/// Parsed path pattern metadata.
#[derive(Debug, Clone)]
struct PathPattern {
    /// Require matches to start at the root.
    anchor_start: bool,
    /// Require matches to end at the path terminus.
    anchor_end: bool,
    /// Pattern segments to match.
    segments: Vec<Segment>,
    /// Count of literal segments in the pattern.
    literals: usize,
}

/// Pattern segment kinds used by the matcher.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    /// Literal component match.
    Lit(String),
    /// Match exactly one component.
    Any,
    /// Match zero or more components.
    AnyDeep,
}

impl PathFilter {
    /// Compile a validated path filter.
    ///
    /// Filters support `*` for one component and `**` for zero or more
    /// components. Literal components must be valid [`NodeName`] values.
    pub fn new(path: &str) -> Result<Self> {
        let anchor_start = path.starts_with('/');
        let anchor_end = path.ends_with('/');
        let mut segments = Vec::new();
        let mut literals = 0;
        for part in path.split('/') {
            if part.is_empty() {
                continue;
            }
            let seg = match part {
                "*" => Segment::Any,
                "**" => Segment::AnyDeep,
                _ => {
                    if !valid_nodename(part) {
                        return Err(error::Error::Invalid(format!(
                            "`{part}` in the path filter `{path}`: a part is `*`, `**`, or a node \
                             name of lower case ASCII letters, digits, and underscores"
                        )));
                    }
                    literals += 1;
                    Segment::Lit(part.to_string())
                }
            };
            segments.push(seg);
        }
        Ok(Self {
            filter: path.into(),
            pattern: PathPattern {
                anchor_start,
                anchor_end,
                segments,
                literals,
            },
        })
    }

    /// Compile a filter after normalizing it to a full-path match.
    pub fn normalized(filter: &str) -> Result<Self> {
        let trimmed = filter.trim_matches('/');
        let normalized = if trimmed.is_empty() {
            String::new()
        } else {
            format!("/{trimmed}/")
        };
        Self::new(&normalized)
    }

    /// Return the original filter string.
    pub fn as_str(&self) -> &str {
        &self.filter
    }

    /// Check whether the path filter matches a given path, returning match
    /// metadata.
    pub(crate) fn check_match(&self, path: &Path) -> Option<PathMatch> {
        let parts = &path.path;
        let mut best: Option<PathMatch> = None;
        let starts = if self.pattern.anchor_start {
            0..=0
        } else {
            0..=parts.len()
        };
        for start in starts {
            if let Some(end) = walk_match_end(&self.pattern.segments, parts, 0, start) {
                if self.pattern.anchor_end && end != parts.len() {
                    continue;
                }
                let depth = end.saturating_sub(start);
                let candidate = PathMatch {
                    literals: self.pattern.literals,
                    depth,
                    anchored_end: end == parts.len() && depth > 0,
                };
                if best.is_none_or(|best| candidate.score() > best.score()) {
                    best = Some(candidate);
                }
            }
        }
        best
    }
}

/// Recursively resolve the furthest matching end index for a segment sequence.
fn walk_match_end(
    segments: &[Segment],
    parts: &[String],
    seg_idx: usize,
    part_idx: usize,
) -> Option<usize> {
    if seg_idx == segments.len() {
        return Some(part_idx);
    }
    match &segments[seg_idx] {
        Segment::Lit(lit) => {
            if part_idx < parts.len() && parts[part_idx] == *lit {
                walk_match_end(segments, parts, seg_idx + 1, part_idx + 1)
            } else {
                None
            }
        }
        Segment::Any => {
            if part_idx < parts.len() {
                walk_match_end(segments, parts, seg_idx + 1, part_idx + 1)
            } else {
                None
            }
        }
        Segment::AnyDeep => {
            let mut best: Option<usize> = None;
            for next in part_idx..=parts.len() {
                if let Some(end) = walk_match_end(segments, parts, seg_idx + 1, next) {
                    best = Some(best.map_or(end, |best_end| best_end.max(end)));
                }
            }
            best
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn pathfilter() -> Result<()> {
        let v = PathFilter::new("")?;
        assert!(v.check_match(&"/any/thing".into()).is_some());
        assert!(v.check_match(&"/".into()).is_some());

        let v = PathFilter::new("bar")?;
        assert!(v.check_match(&"/foo/bar".into()).is_some());
        assert!(v.check_match(&"/bar/foo".into()).is_some());
        assert!(v.check_match(&"/foo/foo".into()).is_none());

        let v = PathFilter::new("foo/*/bar")?;
        assert!(v.check_match(&"/foo/oink/bar".into()).is_some());
        assert!(v.check_match(&"/oink/foo/oink/bar/oink".into()).is_some());
        assert!(v.check_match(&"/foo/bar".into()).is_none());
        assert!(v.check_match(&"/foo/oink/oink/bar".into()).is_none());

        let v = PathFilter::new("/foo")?;
        assert!(v.check_match(&"/foo".into()).is_some());
        assert!(v.check_match(&"/foo/bar".into()).is_some());
        assert!(v.check_match(&"/bar/foo/bar".into()).is_none());

        let v = PathFilter::new("foo/")?;
        assert!(v.check_match(&"/foo".into()).is_some());
        assert!(v.check_match(&"/bar/foo".into()).is_some());
        assert!(v.check_match(&"/foo/bar".into()).is_none());

        let v = PathFilter::new("foo/**/bar")?;
        assert!(v.check_match(&"/foo/bar".into()).is_some());
        assert!(v.check_match(&"/foo/x/bar".into()).is_some());
        assert!(v.check_match(&"/foo/x/y/bar".into()).is_some());
        assert!(v.check_match(&"/bar/foo/x/bar/x".into()).is_some());

        let v = PathFilter::new("foo/**/bar/")?;
        assert!(v.check_match(&"/foo/bar".into()).is_some());
        assert!(v.check_match(&"/foo/x/bar".into()).is_some());
        assert!(v.check_match(&"/foo/x/bar/x".into()).is_none());

        Ok(())
    }

    #[test]
    fn path_filters_validate_literal_components() {
        assert!(PathFilter::new("valid_name/**").is_ok());
        assert!(PathFilter::new("invalid-name").is_err());
        assert!(PathFilter::new("InvalidName").is_err());
        assert!(PathFilter::new("editor*").is_err());
    }

    #[test]
    fn a_refused_path_filter_names_its_part_and_the_rule() {
        let error = PathFilter::new("editor/Tab-Bar/**").expect_err("not a node name");
        assert_eq!(
            error.to_string(),
            "invalid: `Tab-Bar` in the path filter `editor/Tab-Bar/**`: a part is `*`, `**`, or a \
             node name of lower case ASCII letters, digits, and underscores"
        );
    }

    proptest! {
        #[test]
        fn literal_path_matches_when_anchored(components in prop::collection::vec("[a-z]{1,8}", 1..6)) {
            let join = components.join("/");
            let matcher = PathFilter::new(&format!("/{join}/")).expect("matcher");
            let path = Path::new(&components);
            let m = matcher.check_match(&path).expect("match");
            prop_assert_eq!(m.literals, components.len());
            prop_assert_eq!(m.depth, components.len());
            prop_assert!(m.anchored_end);
        }

        #[test]
        fn any_deep_matches_all_paths(components in prop::collection::vec("[a-z]{1,8}", 0..6)) {
            let matcher = PathFilter::new("**").expect("matcher");
            let path = Path::new(&components);
            let m = matcher.check_match(&path).expect("match");
            prop_assert_eq!(m.depth, components.len());
        }
    }
}

/// Return true if the character is valid in a node name.
const fn valid_nodename_char(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'
}

/// Return true if the full name is valid.
const fn valid_nodename(name: &str) -> bool {
    let bytes = name.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        // A byte of a character beyond ASCII maps to one that is not ASCII.
        if !valid_nodename_char(bytes[at] as char) {
            return false;
        }
        at += 1;
    }
    !bytes.is_empty()
}

/// Return the bare name of a type, given the text of
/// [`type_name`](std::any::type_name): no path and no type arguments.
pub(crate) fn short_type_name(name: &str) -> &str {
    let name = match generic_arguments(name) {
        Some(start) => &name[..start],
        None => name,
    };
    name.rsplit("::").next().unwrap_or(name)
}

/// Return the byte offset of the bracketed arguments that end `name`, or
/// `None` when it does not end with a balanced group.
fn generic_arguments(name: &str) -> Option<usize> {
    if !name.ends_with('>') {
        return None;
    }
    let bytes = name.as_bytes();
    let mut depth = 0usize;
    for at in (0..bytes.len()).rev() {
        match bytes[at] {
            // The `>` of an arrow, as in `fn(u8) -> u8`, closes nothing.
            b'>' if at > 0 && bytes[at - 1] == b'-' => {}
            b'>' => depth += 1,
            b'<' if depth <= 1 => return (depth == 1).then_some(at),
            b'<' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// A node name: lower case ASCII letters, digits, and underscores. Two names
/// are equal when their text is. A clone shares the text.
#[derive(Debug, Clone)]
pub struct NodeName(NameText);

/// The text of a node name.
#[derive(Debug, Clone)]
enum NameText {
    /// Text of a literal.
    Literal(&'static str),
    /// Text made at run time.
    Shared(Arc<str>),
}

impl NodeName {
    /// Name a node by a literal.
    ///
    /// Panics when `name` is empty or holds a character other than a lower
    /// case ASCII letter, a digit, or an underscore. In a `const`, that is a
    /// compile error.
    #[track_caller]
    pub const fn new(name: &'static str) -> Self {
        assert!(
            valid_nodename(name),
            "a node name holds lower case ASCII letters, digits, and underscores, and at least one"
        );
        Self(NameText::Literal(name))
    }

    /// Return the name's text.
    pub fn as_str(&self) -> &str {
        match &self.0 {
            NameText::Literal(name) => name,
            NameText::Shared(name) => name,
        }
    }

    /// Takes a string and munges it into a valid node name. It does this by
    /// first converting the string to snake case, then removing all invalid
    /// characters.
    pub fn convert(name: &str) -> Self {
        let raw = name.to_case(Case::Snake);
        let filtered: String = raw.chars().filter(|x| valid_nodename_char(*x)).collect();
        if filtered.is_empty() {
            Self(NameText::Literal("node"))
        } else {
            Self(NameText::Shared(filtered.into()))
        }
    }
}

impl PartialEq for NodeName {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for NodeName {}

impl Hash for NodeName {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl fmt::Display for NodeName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl PartialEq<&str> for NodeName {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

#[cfg(test)]
mod name_tests {
    use std::{any::type_name, collections::HashSet, marker::PhantomData, panic};

    use super::*;
    use crate::Widget;

    #[test]
    fn valid_nodename_char_is_ascii() {
        assert!(valid_nodename_char('a'));
        assert!(valid_nodename_char('0'));
        assert!(valid_nodename_char('_'));
        assert!(!valid_nodename_char('A'));
        assert!(!valid_nodename_char('-'));
        assert!(!valid_nodename(""));
        assert!(!valid_nodename("caf\u{e9}"));
    }

    #[test]
    fn nodename_convert() {
        assert_eq!(NodeName::convert("Foo"), "foo");
        assert_eq!(NodeName::convert("FooBar"), "foo_bar");
        assert_eq!(NodeName::convert("FooBar Voing"), "foo_bar_voing");
        assert_eq!(NodeName::convert(""), "node");
        assert_eq!(NodeName::convert("!!!"), "node");
    }

    #[test]
    fn a_literal_name_is_checked() {
        const NAME: NodeName = NodeName::new("foo_2");
        assert_eq!(NAME, "foo_2");
        for bad in ["", "A", "a-b", "a b", "\u{e9}"] {
            assert!(
                panic::catch_unwind(|| NodeName::new(bad)).is_err(),
                "{bad:?} is not a node name"
            );
        }
    }

    #[test]
    fn names_compare_and_hash_by_text() {
        let (literal, made) = (NodeName::new("foo_bar"), NodeName::convert("FooBar"));
        assert_eq!(literal, made);
        assert_ne!(literal, NodeName::new("foo"));
        assert!(HashSet::from([literal]).contains(&made));
    }

    /// A widget without type arguments.
    struct Plain;

    impl Widget for Plain {}

    /// A widget with a type argument.
    struct Chooser<T>(PhantomData<T>);

    impl<T: 'static> Widget for Chooser<T> {}

    /// Makes a widget of a type that is local to a trait method.
    trait Local {
        /// Return the widget.
        fn local() -> Box<dyn Widget>;
    }

    impl Local for Chooser<String> {
        fn local() -> Box<dyn Widget> {
            /// A widget local to a method of a trait.
            struct Inner<T>(PhantomData<T>);
            impl<T: 'static> Widget for Inner<T> {}
            Box::new(Inner(PhantomData::<Self>))
        }
    }

    #[test]
    fn a_default_name_has_no_path_and_no_type_arguments() {
        assert_eq!(Plain.name(), "plain");
        assert_eq!(Chooser::<String>(PhantomData).name(), "chooser");
        assert_eq!(
            Chooser::<fn(u8) -> Chooser<u8>>(PhantomData).name(),
            "chooser"
        );
        assert_eq!(
            Chooser::<(Plain, Option<Vec<Plain>>)>(PhantomData).name(),
            "chooser"
        );
        assert_eq!(Chooser::<String>::local().name(), "inner");
    }

    #[test]
    fn a_short_type_name_drops_one_balanced_group() {
        assert_eq!(short_type_name(type_name::<Plain>()), "Plain");
        for (name, short) in [
            ("Bare", "Bare"),
            ("a::b::Foo<c::D<e::F>>", "Foo"),
            ("a::Foo<fn(u8) -> b::Bar<u8>>", "Foo"),
            ("<a::B<c::D> as e::F<g::H>>::method::Local", "Local"),
            ("<a::B as c::D>::method::Local<e::F>", "Local"),
            ("a::Foo>", "Foo>"),
            ("", ""),
        ] {
            assert_eq!(short_type_name(name), short, "{name}");
        }
    }
}
