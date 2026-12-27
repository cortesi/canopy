//! The appearance and reservations of a framed widget.

use std::{error, fmt};

pub use canopy::render::Pattern;
use canopy::{
    error::Error,
    layout::{Edges, FrameInsets},
    text::Truncate,
};

use crate::BoxGlyphs;

/// A rejected frame specification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// Stroke widths run from 1 to 64.
    Width(u8),
    /// Priorities run from 0 to 15.
    Priority(u8),
    /// Corner radii run from 1 to 256.
    Radius(u16),
    /// A scrollbar reserves priorities 12 through 15.
    TrackPriority(u8),
    /// A plain border owns no scrollbar.
    BorderTrack,
    /// Columns owns only vertical scrollbars.
    HorizontalTrack,
    /// Columns supplies the captions for each pane separately.
    PaneCaption,
    /// Focus must preserve reservations.
    Geometry,
    /// Focus must preserve caption contents.
    Captions,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Width(v) => write!(f, "frame width {v} outside 1..=64"),
            Self::Priority(v) => write!(f, "frame priority {v} outside 0..=15"),
            Self::Radius(v) => write!(f, "frame radius {v} outside 1..=256"),
            Self::TrackPriority(v) => write!(f, "priority {v} reserved by scrollbar"),
            Self::BorderTrack => f.write_str("a border cannot have a scrollbar"),
            Self::HorizontalTrack => f.write_str("columns cannot have horizontal scrollbars"),
            Self::PaneCaption => f.write_str("set columns captions on individual panes"),
            Self::Geometry => f.write_str("focused frame changes layout"),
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
bounded!(
    /// Higher priority wins a shared edge, from 0 to 15.
    Priority,
    u8,
    0..=15
);

/// One side of an outline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stroke {
    /// Style path whose foreground colors the stroke.
    pub style: String,
    /// Requested width.
    pub width: Width,
    /// Line pattern.
    pub pattern: Pattern,
    /// Precedence on overlapping edges.
    pub priority: Priority,
}

/// The sides to draw. A missing side claims no edge.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sides {
    /// Top edge.
    pub top: Option<Stroke>,
    /// Right edge.
    pub right: Option<Stroke>,
    /// Bottom edge.
    pub bottom: Option<Stroke>,
    /// Left edge.
    pub left: Option<Stroke>,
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameSpec {
    /// Present sides and their ink.
    pub sides: Sides,
    /// Elbow shapes.
    pub corners: Corners,
    /// Extra space between the frame and the body, in whole cells.
    pub padding: Edges,
    /// Requested space from the body side of each rule cell to the ink,
    /// in 256ths of a cell width on both axes. The default is 128. The
    /// renderer clamps this to leave at least one pixel on both sides
    /// of the ink where supported. Zero asks for the smallest safe gap.
    /// Shared dividers stay centered. Glyphs use their font's geometry.
    pub clearance: u16,
    /// Style path for the ground throughout the box.
    pub fill: Option<String>,
    /// Reserved top row.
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
        let stroke = Stroke {
            style: style.into(),
            width: Width(24),
            pattern: Pattern::Solid,
            priority: Priority(0),
        };
        Self {
            sides: Sides {
                top: Some(stroke.clone()),
                right: Some(stroke.clone()),
                bottom: Some(stroke.clone()),
                left: Some(stroke),
            },
            corners: Corners::default(),
            padding: Edges::default(),
            clearance: 128,
            fill: None,
            header: None,
            footer: None,
            vertical: Track::Off,
            horizontal: Track::Off,
            fallback: BoxGlyphs::SINGLE,
            junctions: None,
        }
    }

    /// The rounded stock frame with a ground and both scrollbars.
    pub fn framed() -> Self {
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
        for stroke in spec.strokes_mut() {
            stroke.style = "frame/focused".into();
            stroke.priority = Priority(8);
        }
        spec
    }

    /// Force ASCII rules, corners and junctions even on an edge terminal.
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

    /// Replace the ink of every present side, preserving its pattern.
    pub fn set_outline(
        &mut self,
        style: impl Into<String>,
        width: u8,
        priority: u8,
    ) -> Result<(), FrameError> {
        let width = Width::new(width)?;
        let priority = Priority::new(priority)?;
        self.check_priority(priority)?;
        let style = style.into();
        for stroke in self.strokes_mut() {
            stroke.style.clone_from(&style);
            stroke.width = width;
            stroke.priority = priority;
        }
        Ok(())
    }

    /// Map legacy box glyphs to the matching edge look.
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
        for stroke in self.strokes_mut() {
            stroke.width = Width(width);
            stroke.pattern = pattern;
        }
    }

    /// The look of a pane with stock style paths.
    pub(crate) fn pane(glyphs: BoxGlyphs, marked: bool) -> Self {
        let mut spec = Self::outline(if marked {
            "columns/divider/focused"
        } else {
            "columns/divider"
        });
        spec.fill = Some(
            if marked {
                "pane/focused/background"
            } else {
                "pane/background"
            }
            .into(),
        );
        if marked {
            for stroke in spec.strokes_mut() {
                stroke.priority = Priority(8);
            }
        }
        spec.vertical = Track::RuleAndThumb;
        spec.use_glyphs(glyphs);
        spec
    }

    /// Verify values which depend on the whole specification.
    pub(crate) fn validate(&self) -> Result<(), FrameError> {
        let Sides {
            top,
            right,
            bottom,
            left,
        } = &self.sides;
        for side in [top, right, bottom, left].into_iter().flatten() {
            self.check_priority(side.priority)?;
        }
        Ok(())
    }

    /// Check that focus can change the ink without moving a child.
    pub(crate) fn validate_focus(&self, focused: &Self) -> Result<(), FrameError> {
        focused.validate()?;
        if self.insets() != focused.insets()
            || self.padding != focused.padding
            || self.clearance != focused.clearance
        {
            return Err(FrameError::Geometry);
        }
        if self.header != focused.header || self.footer != focused.footer {
            return Err(FrameError::Captions);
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
            footer: self.footer.is_some(),
            vertical: self.vertical != Track::Off,
            horizontal: self.horizontal != Track::Off,
            force_glyphs: self.fallback == BoxGlyphs::ASCII,
            ..FrameInsets::default()
        }
    }

    /// Walk the present sides in clockwise order.
    fn strokes_mut(&mut self) -> impl Iterator<Item = &mut Stroke> {
        let Sides {
            top,
            right,
            bottom,
            left,
        } = &mut self.sides;
        [top, right, bottom, left].into_iter().flatten()
    }

    /// Scrollbar ink sits above all of the frame's sides.
    fn check_priority(&self, priority: Priority) -> Result<(), FrameError> {
        if priority.get() > 11 && (self.vertical != Track::Off || self.horizontal != Track::Off) {
            return Err(FrameError::TrackPriority(priority.get()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_values_enforce_their_wire_ranges() {
        assert_eq!(Width::new(0), Err(FrameError::Width(0)));
        assert_eq!(Width::new(65), Err(FrameError::Width(65)));
        assert_eq!(Width::new(64).unwrap().get(), 64);
        assert_eq!(Radius::new(0), Err(FrameError::Radius(0)));
        assert_eq!(Radius::new(257), Err(FrameError::Radius(257)));
        assert_eq!(Radius::new(256).unwrap().get(), 256);
        assert_eq!(Priority::new(16), Err(FrameError::Priority(16)));
        assert_eq!(Priority::new(0).unwrap().get(), 0);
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
    fn outline_changes_are_atomic_and_preserve_missing_sides() {
        let mut frame = FrameSpec::framed();
        frame.sides.bottom = None;
        let original = frame.clone();
        assert_eq!(
            frame.set_outline("other", 48, 12),
            Err(FrameError::TrackPriority(12))
        );
        assert_eq!(frame, original);
        frame.set_outline("frame/focused", 24, 8).unwrap();
        let mut expected = FrameSpec::focused();
        expected.sides.bottom = None;
        assert_eq!(frame, expected);
    }
}
