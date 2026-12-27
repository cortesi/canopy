//! The appearance and reservations of a framed widget.

use std::{error, fmt};

pub use canopy::render::Pattern;
use canopy::{
    error::Error,
    layout::{Edges, FrameInsets},
    text::{self, Truncate},
};

use crate::{BoxGlyphs, CaptionPlacement};

/// A rejected frame specification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// Stroke widths run from 1 to 64.
    Width(u8),
    /// Corner radii run from 1 to 256.
    Radius(u16),
    /// Rounded elbows require a solid line.
    PatternedCorners,
    /// A connected row needs solid bars and dividers.
    PatternedColumns,
    /// A plain border owns no scrollbar.
    BorderTrack,
    /// Columns owns only vertical scrollbars.
    HorizontalTrack,
    /// Columns supplies the captions for each pane separately.
    PaneCaption,
    /// Focus must preserve both cell reservations and stroke geometry.
    Geometry,
    /// Focus must preserve caption contents.
    Captions,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Width(v) => write!(f, "frame width {v} outside 1..=64"),
            Self::Radius(v) => write!(f, "frame radius {v} outside 1..=256"),
            Self::PatternedCorners => f.write_str("rounded corners require a solid frame"),
            Self::PatternedColumns => f.write_str("columns require solid frames"),
            Self::BorderTrack => f.write_str("a border cannot have a scrollbar"),
            Self::HorizontalTrack => f.write_str("columns cannot have horizontal scrollbars"),
            Self::PaneCaption => f.write_str("set columns captions on individual panes"),
            Self::Geometry => f.write_str("focused frame changes geometry"),
            Self::Captions => f.write_str("focused frame changes captions"),
        }
    }
}

impl error::Error for FrameError {}

impl From<FrameError> for Error {
    fn from(value: FrameError) -> Self {
        Self::Invalid(value.to_string())
    }
}

/// Define a checked scalar for a stroke or corner.
macro_rules! bounded {
    ($(#[$doc:meta])* $name:ident, $ty:ty, $range:expr) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
        pub struct $name($ty);

        impl $name {
            /// Check and wrap a raw value.
            pub fn new(value: $ty) -> Result<Self, FrameError> {
                if ($range).contains(&value) {
                    Ok(Self(value))
                } else {
                    Err(FrameError::$name(value))
                }
            }

            /// The checked value.
            pub const fn get(self) -> $ty {
                self.0
            }
        }
    };
}

bounded!(
    /// Stroke width in 256ths of a cell width, from 1 to 64.
    Width,
    u8,
    1..=64
);
bounded!(
    /// Corner radius in 256ths of a cell width, from 1 to 256.
    Radius,
    u16,
    1..=256
);

/// Foreground style paths for an outline. A missing side claims no edge.
/// Width and pattern belong to the entire frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sides {
    /// Top edge.
    pub top: Option<String>,
    /// Right edge.
    pub right: Option<String>,
    /// Bottom edge.
    pub bottom: Option<String>,
    /// Left edge.
    pub left: Option<String>,
}

/// Shape of an elbow between two strokes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Corner {
    /// Right angle.
    #[default]
    Square,
    /// Rounded elbow.
    Round(Radius),
}

/// Requested shape of each corner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Corners {
    /// Upper left.
    pub top_left: Corner,
    /// Upper right.
    pub top_right: Corner,
    /// Lower right.
    pub bottom_right: Corner,
    /// Lower left.
    pub bottom_left: Corner,
}

impl Corners {
    /// Use the same corner at every elbow.
    pub const fn all(corner: Corner) -> Self {
        Self {
            top_left: corner,
            top_right: corner,
            bottom_right: corner,
            bottom_left: corner,
        }
    }
}

/// A selectable caption in a header or footer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caption {
    /// Full text, before fitting.
    pub text: String,
    /// Style path for the caption.
    pub style: String,
    /// Which end to truncate.
    pub truncate: Truncate,
}

/// A reserved row with up to two captions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Band {
    /// Left caption, fitted in the remaining space.
    pub start: Option<Caption>,
    /// Right caption, fitted first.
    pub end: Option<Caption>,
}

impl Band {
    /// Room for both captions and their separator between the side rules.
    fn width(&self, inline: bool) -> u32 {
        let mut width = 0u32;
        for caption in [&self.start, &self.end].into_iter().flatten() {
            let cells = text::width(&caption.text);
            if cells > 0 {
                width = width
                    .saturating_add(u32::from(width > 0))
                    .saturating_add(cells)
                    .saturating_add(2 * u32::from(inline));
            }
        }
        // One cell of rule on each side of the whole band.
        width.saturating_add(2 * u32::from(inline && width > 0))
    }
}

/// What to show when one scrolling target reaches this edge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Track {
    /// No track reservation or pointer handling.
    #[default]
    Off,
    /// Only presses on the thumb start a drag.
    Thumb,
    /// Show a rule and accept presses along the track.
    RuleAndThumb,
}

/// Glyphs at branches of a shared outline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JunctionGlyphs {
    /// Tee with its stem up.
    pub tee_up: char,
    /// Tee with its stem right.
    pub tee_right: char,
    /// Tee with its stem down.
    pub tee_down: char,
    /// Tee with its stem left.
    pub tee_left: char,
    /// Four arms.
    pub cross: char,
}

/// A frame's strokes, ground, captions and scrollbars.
///
/// Every side shares one width and pattern. Rounded corners and connected
/// panes require a solid line. Use square corners on an independent frame
/// for double, dashed or dotted lines. Focus can recolor the frame while
/// its geometry stays fixed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameSpec {
    /// Width shared by all present sides.
    pub width: Width,
    /// One line pattern throughout the outline.
    pub pattern: Pattern,
    /// Present sides and their individual colors.
    pub sides: Sides,
    /// Elbow shapes. Different adjacent style paths produce a square join.
    pub corners: Corners,
    /// Requested space from the body side of each rule cell to the ink,
    /// in 256ths of a cell width on both axes. The default is 128. The
    /// renderer clamps this to leave at least one pixel on both sides
    /// of the ink where supported. Zero asks for the smallest safe gap.
    /// Shared dividers stay centered. Glyphs use their font's geometry.
    pub clearance: u16,
    /// Style path for the ground throughout the box.
    pub fill: Option<String>,
    /// Extra space between the frame and the body, in whole cells.
    pub padding: Edges,
    /// Header placement. Titles interrupt the top rule by default.
    pub caption_placement: CaptionPlacement,
    /// Reserved title band.
    pub header: Option<Band>,
    /// Reserved bottom row.
    pub footer: Option<Band>,
    /// Track on the right.
    pub vertical: Track,
    /// Track on the bottom, separate from any footer.
    pub horizontal: Track,
    /// Glyphs for terminals without borders.
    pub fallback: BoxGlyphs,
    /// Custom glyphs for branches only.
    pub junctions: Option<JunctionGlyphs>,
}

impl FrameSpec {
    /// A thin square outline with no padding, ground, bands or tracks.
    pub fn outline(style: impl Into<String>) -> Self {
        let style = style.into();
        Self {
            width: Width(24),
            pattern: Pattern::Solid,
            sides: Sides {
                top: Some(style.clone()),
                right: Some(style.clone()),
                bottom: Some(style.clone()),
                left: Some(style),
            },
            corners: Corners::default(),
            clearance: 128,
            fill: None,
            padding: Edges::default(),
            caption_placement: CaptionPlacement::Inline,
            header: None,
            footer: None,
            vertical: Track::Off,
            horizontal: Track::Off,
            fallback: BoxGlyphs::SINGLE,
            junctions: None,
        }
    }

    /// A main pane with rounded outside corners and a vertical track.
    /// Put adjoining panels in [`crate::Columns`] to share their dividers.
    pub fn panel() -> Self {
        Self {
            fill: Some("pane/background".into()),
            vertical: Track::RuleAndThumb,
            corners: Corners::all(Corner::Round(Radius(96))),
            fallback: BoxGlyphs::ROUND,
            ..Self::outline("columns/divider")
        }
    }

    /// A square inset for an editor or control on its parent's ground.
    pub fn inset() -> Self {
        Self::outline("frame/inset")
    }

    /// A single top rule, optionally titled, above related controls.
    pub fn group() -> Self {
        let mut spec = Self::outline("frame/group");
        spec.sides.left = None;
        spec.sides.bottom = None;
        spec.sides.right = None;
        spec
    }

    /// The rounded stock frame with a ground and both scrollbars.
    pub fn framed() -> Self {
        Self::dialog()
    }

    /// An opaque, rounded dialog with tracks for either axis of overflow.
    pub fn dialog() -> Self {
        Self {
            fill: Some("background".into()),
            vertical: Track::RuleAndThumb,
            horizontal: Track::RuleAndThumb,
            corners: Corners::all(Corner::Round(Radius(96))),
            fallback: BoxGlyphs::ROUND,
            ..Self::outline("frame")
        }
    }

    /// The stock frame while it has focus.
    pub fn focused() -> Self {
        let mut spec = Self::framed();
        spec.recolor("frame/focused");
        spec
    }

    /// Force ASCII rules, corners and junctions even on a native terminal.
    pub fn ascii() -> Self {
        Self {
            fallback: BoxGlyphs::ASCII,
            junctions: Some(JunctionGlyphs {
                tee_up: '+',
                tee_down: '+',
                tee_left: '+',
                tee_right: '+',
                cross: '+',
            }),
            ..Self::outline("frame")
        }
    }

    /// Change the style of every present side and the width of the outline.
    /// Preserve the line pattern, corners and missing sides.
    pub fn set_outline(&mut self, style: impl AsRef<str>, width: u8) -> Result<(), FrameError> {
        self.width = Width::new(width)?;
        self.recolor(style.as_ref());
        Ok(())
    }

    /// Replace the color source without adding missing sides.
    fn recolor(&mut self, style: &str) {
        let Sides {
            top,
            right,
            bottom,
            left,
        } = &mut self.sides;
        for source in [top, right, bottom, left].into_iter().flatten() {
            style.clone_into(source);
        }
    }

    /// Map legacy glyphs to the corresponding independent outline.
    pub(crate) fn use_glyphs(&mut self, glyphs: BoxGlyphs) {
        self.fallback = glyphs;
        self.corners = if glyphs == BoxGlyphs::ROUND {
            Corners::all(Corner::Round(Radius(96)))
        } else {
            Corners::default()
        };
        let (width, pattern) = match glyphs {
            BoxGlyphs::DOUBLE => (64, Pattern::Double),
            BoxGlyphs::SINGLE_THICK => (48, Pattern::Solid),
            _ => (24, Pattern::Solid),
        };
        self.width = Width(width);
        self.pattern = pattern;
    }

    /// The look of a pane with stock style paths.
    pub(crate) fn pane(glyphs: BoxGlyphs, marked: bool) -> Self {
        let mut spec = Self::panel();
        if marked {
            spec.recolor("columns/divider/focused");
            spec.fill = Some("pane/focused/background".into());
        }
        // A double or heavy glyph is a fallback choice. Connected dividers
        // always meet a solid bar of the same width, even on focus changes.
        spec.fallback = glyphs;
        if glyphs != BoxGlyphs::ROUND {
            spec.corners = Corners::default();
        }
        spec
    }

    /// Clockwise, starting at the upper left. The two arms of a round
    /// corner must share a color source throughout an animation.
    pub(crate) fn radii(&self) -> [Option<u16>; 4] {
        let Sides {
            top,
            right,
            bottom,
            left,
        } = &self.sides;
        let c = self.corners;
        [
            (c.top_left, left, top),
            (c.top_right, top, right),
            (c.bottom_right, right, bottom),
            (c.bottom_left, bottom, left),
        ]
        .map(|(corner, a, b)| match corner {
            Corner::Round(r) if a.is_some() && a == b => Some(r.get()),
            _ => None,
        })
    }

    /// Verify values which depend on the whole specification.
    pub(crate) fn validate(&self) -> Result<(), FrameError> {
        if self.pattern != Pattern::Solid && self.corners != Corners::default() {
            return Err(FrameError::PatternedCorners);
        }
        Ok(())
    }

    /// Focus can recolor a frame without changing geometry or track behavior.
    pub(crate) fn validate_focus(&self, focused: &Self) -> Result<(), FrameError> {
        focused.validate()?;
        if self.header != focused.header || self.footer != focused.footer {
            return Err(FrameError::Captions);
        }
        if self.insets() != focused.insets()
            || self.padding != focused.padding
            || self.clearance != focused.clearance
            || self.width != focused.width
            || self.pattern != focused.pattern
            || self.corners != focused.corners
            || self.radii() != focused.radii()
            || self.vertical != focused.vertical
            || self.horizontal != focused.horizontal
        {
            return Err(FrameError::Geometry);
        }
        Ok(())
    }

    /// Pass only layout-affecting reservations into the layout driver.
    pub(crate) fn insets(&self) -> FrameInsets {
        FrameInsets {
            top: self.sides.top.is_some(),
            right: self.sides.right.is_some(),
            bottom: self.sides.bottom.is_some(),
            left: self.sides.left.is_some(),
            header: self.header.is_some(),
            header_width: self.header.as_ref().map_or(0, |band| {
                band.width(
                    self.caption_placement == CaptionPlacement::Inline && self.sides.top.is_some(),
                )
            }),
            caption_placement: self.caption_placement,
            footer: self.footer.is_some(),
            vertical: self.vertical != Track::Off,
            horizontal: self.horizontal != Track::Off,
            force_glyphs: self.fallback == BoxGlyphs::ASCII,
            ..FrameInsets::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_frames_share_geometry_and_accept_partial_theme_overrides() {
        use canopy::style::{Color, Paint, StyleMap};

        for spec in [
            FrameSpec::panel(),
            FrameSpec::dialog(),
            FrameSpec::inset(),
            FrameSpec::group(),
        ] {
            assert_eq!(spec.caption_placement, CaptionPlacement::Inline);
            assert_eq!((spec.width.get(), spec.clearance), (24, 128));
            assert_eq!(spec.padding, Edges::default());
        }
        let mut map = StyleMap::new();
        map.rules().fg("frame", Color::Blue).apply();
        for spec in [FrameSpec::inset(), FrameSpec::group()] {
            let path = spec.sides.top.unwrap();
            assert_eq!(map.resolve(&path).fg, Paint::Solid(Color::Blue));
            map.rules().fg(&path, Color::Red).apply();
            assert_eq!(map.resolve(&path).fg, Paint::Solid(Color::Red));
        }
    }

    #[test]
    fn frame_values_enforce_their_wire_ranges() {
        assert_eq!(Width::new(0), Err(FrameError::Width(0)));
        assert_eq!(Width::new(65), Err(FrameError::Width(65)));
        assert_eq!(Width::new(64).unwrap().get(), 64);
        assert_eq!(Radius::new(0), Err(FrameError::Radius(0)));
        assert_eq!(Radius::new(257), Err(FrameError::Radius(257)));
        assert_eq!(Radius::new(256).unwrap().get(), 256);
    }

    #[test]
    fn clearance_is_independent_of_cell_padding_and_stable_on_focus() {
        let frame = FrameSpec::framed();
        let mut focused = FrameSpec::focused();
        assert_eq!(frame.clearance, 128);
        assert_eq!(frame.padding, Edges::default());
        focused.clearance = 96;
        assert_eq!(frame.insets(), focused.insets());
        assert_eq!(frame.validate_focus(&focused), Err(FrameError::Geometry));
    }

    #[test]
    fn focus_rejects_new_widths_even_when_they_snap_to_the_same_pixels() {
        let mut resting = FrameSpec::outline("resting");
        resting.width = Width::new(30).unwrap();
        let marked = FrameSpec::outline("marked");
        assert!(matches!(
            crate::Columns::new().with_frames(resting.clone(), marked.clone()),
            Err(FrameError::Geometry)
        ));
        assert!(matches!(
            crate::Frame::from_spec(resting)
                .unwrap()
                .with_focus_spec(marked),
            Err(FrameError::Geometry)
        ));
    }

    #[test]
    fn rounded_elbows_require_one_color_source_even_before_animation() {
        let mut resting = FrameSpec::framed();
        let mut marked = FrameSpec::focused();
        assert_eq!(resting.radii(), [Some(96); 4]);
        marked.sides.left = Some("contrast".into());
        assert_eq!(marked.radii(), [None, Some(96), Some(96), None]);
        assert_eq!(resting.validate_focus(&marked), Err(FrameError::Geometry));
        resting.sides.left = Some("muted".into());
        assert_eq!(resting.validate_focus(&marked), Ok(()));
        marked.corners.top_right = Corner::Square;
        assert_eq!(resting.validate_focus(&marked), Err(FrameError::Geometry));
    }

    #[test]
    fn patterns_are_uniform_and_only_fit_square_independent_frames() {
        for pattern in [Pattern::Double, Pattern::Dashed, Pattern::Dotted] {
            let mut spec = FrameSpec::outline("pattern");
            spec.pattern = pattern;
            spec.set_outline("ink", 40).unwrap();
            assert_eq!(spec.pattern, pattern);
            assert_eq!(spec.validate(), Ok(()));
            let mut other = spec.clone();
            other.pattern = Pattern::Solid;
            assert_eq!(spec.validate_focus(&other), Err(FrameError::Geometry));
            assert!(matches!(
                crate::Columns::new().with_frames(spec.clone(), spec.clone()),
                Err(FrameError::PatternedColumns)
            ));
            spec.corners.top_left = Corner::Round(Radius(96));
            assert_eq!(spec.validate(), Err(FrameError::PatternedCorners));
        }
    }

    #[test]
    fn outline_changes_are_atomic_and_preserve_missing_sides() {
        let mut frame = FrameSpec::framed();
        frame.sides.bottom = None;
        let original = frame.clone();
        assert_eq!(frame.set_outline("other", 65), Err(FrameError::Width(65)));
        assert_eq!(frame, original);
        frame.set_outline("frame/focused", 24).unwrap();
        let mut expected = FrameSpec::focused();
        expected.sides.bottom = None;
        assert_eq!(frame, expected);
    }
}
