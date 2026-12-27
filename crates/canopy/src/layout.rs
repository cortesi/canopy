//! Layout types for configuring node positioning and sizing.

use std::result::Result;

use thiserror::Error;

use crate::{
    core::render::{Glyphs, GraphicsCapabilities},
    geom::{Rect, Size},
};
pub use crate::{
    core::{
        context::{RevealAlign, ScrollDirection, ScrollOp},
        frame::{CaptionPlacement, FrameInsets, FrameLayout, FrameMode},
        view::View,
    },
    widget::{ScrollAxis, ScrollMark},
};

/// Stack direction for children.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Direction {
    /// Stack children vertically (column).
    #[default]
    Column,
    /// Stack children horizontally (row).
    Row,
    /// Children overlap in the same space (painter's algorithm - last child on
    /// top).
    Stack,
}

/// Alignment along an axis.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    /// Align to the start of the axis.
    #[default]
    Start,
    /// Align to the center of the axis.
    Center,
    /// Align to the end of the axis.
    End,
}

impl Align {
    /// Return the offset of `content` aligned within `available`. Content
    /// that does not fit starts at zero.
    pub fn offset(self, content: u32, available: u32) -> u32 {
        let room = available.saturating_sub(content);
        match self {
            Self::Start => 0,
            Self::Center => room / 2,
            Self::End => room,
        }
    }
}

/// Sizing strategy for a single axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sizing {
    /// Size derives from `measure()` or wrapping children.
    Measure,
    /// Weighted share of remaining space along the axis.
    Flex(u32),
}

/// Per-axis policy for measurement beyond the available viewport.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MeasureOverflow {
    /// Use the enclosing layout's policy, bounded at the root.
    #[default]
    Inherit,
    /// Measure within the available space, even under an unbounded parent.
    Bounded,
    /// Allow measurement beyond the available space.
    Unbounded,
}

impl MeasureOverflow {
    /// Resolve this policy against an enclosing policy.
    fn resolve(self, parent: Self) -> Self {
        match self {
            Self::Inherit => parent,
            explicit => explicit,
        }
    }
}

/// Invalid layout configuration.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum LayoutValidationError {
    /// A minimum bound exceeds the corresponding maximum bound.
    #[error("{axis} minimum {min} exceeds maximum {max}")]
    MinExceedsMax {
        /// Layout axis name.
        axis: &'static str,
        /// Minimum bound.
        min: u32,
        /// Maximum bound.
        max: u32,
    },
    /// A flex sizing strategy has a zero weight.
    #[error("{axis} flex weight must be greater than zero")]
    ZeroFlexWeight {
        /// Layout axis name.
        axis: &'static str,
    },
    /// Padding on an axis overflows `u32`.
    #[error("{axis} padding overflows u32")]
    PaddingOverflow {
        /// Padding axis name.
        axis: &'static str,
    },
    /// A row centers its children's natural widths, which only a column or a
    /// stack can.
    #[error("a row cannot center its children's natural widths")]
    CenterNaturalRow,
    /// A fraction bound lies outside `(0, 1]`.
    #[error("{axis} fraction {numerator}/{denominator} must lie in (0, 1]")]
    InvalidFraction {
        /// Layout axis name.
        axis: &'static str,
        /// Fraction numerator.
        numerator: u32,
        /// Fraction denominator.
        denominator: u32,
    },
}

/// A proportion of a parent's width, such as one third.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Fraction {
    /// Parts taken.
    numerator: u32,
    /// Parts in the whole.
    denominator: u32,
}

impl Fraction {
    /// Construct `numerator / denominator`.
    ///
    /// [`Layout::validate`] rejects a fraction outside `(0, 1]`.
    pub const fn new(numerator: u32, denominator: u32) -> Self {
        Self {
            numerator,
            denominator,
        }
    }

    /// Return this fraction of `whole`, rounded down.
    pub fn of(self, whole: u32) -> u32 {
        let parts = u64::from(whole) * u64::from(self.numerator);
        parts
            .checked_div(u64::from(self.denominator))
            .map_or(0, |part| u32::try_from(part).unwrap_or(u32::MAX))
    }
}

/// Edge insets for padding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Edges {
    /// Top edge.
    pub top: u32,
    /// Right edge.
    pub right: u32,
    /// Bottom edge.
    pub bottom: u32,
    /// Left edge.
    pub left: u32,
}

impl Edges {
    /// Create edges with uniform length on all sides.
    pub fn all(v: u32) -> Self {
        Self {
            top: v,
            right: v,
            bottom: v,
            left: v,
        }
    }

    /// Create edges with symmetric vertical and horizontal lengths.
    pub fn symmetric(vertical: u32, horizontal: u32) -> Self {
        Self {
            top: vertical,
            right: horizontal,
            bottom: vertical,
            left: horizontal,
        }
    }

    /// Create edges from individual values.
    pub fn new(top: u32, right: u32, bottom: u32, left: u32) -> Self {
        Self {
            top,
            right,
            bottom,
            left,
        }
    }

    /// Total horizontal padding.
    pub fn horizontal(&self) -> u32 {
        self.left.saturating_add(self.right)
    }

    /// Total vertical padding.
    pub fn vertical(&self) -> u32 {
        self.top.saturating_add(self.bottom)
    }
}

impl Direction {
    /// Size along the main axis.
    pub fn main_size(&self, size: Size) -> u32 {
        match self {
            Self::Column | Self::Stack => size.h,
            Self::Row => size.w,
        }
    }

    /// Size along the cross axis.
    pub fn cross_size(&self, size: Size) -> u32 {
        match self {
            Self::Column | Self::Stack => size.w,
            Self::Row => size.h,
        }
    }

    /// Construct a size from main and cross axis values.
    pub fn size_from_main_cross(&self, main: u32, cross: u32) -> Size {
        match self {
            Self::Column | Self::Stack => Size::new(cross, main),
            Self::Row => Size::new(main, cross),
        }
    }
}

/// Write [`Layout`] and [`LayoutOverride`] from one list of fields.
///
/// A layout always has each value, and a bound can be absent from it. An
/// override holds each field as an option, and nothing in it lifts a bound.
macro_rules! layout_fields {
    (
        values { $($(#[$value_doc:meta])* $value:ident: $value_type:ty,)* }
        bounds { $($(#[$bound_doc:meta])* $bound:ident: $bound_type:ty,)* }
    ) => {
        /// Layout configuration for a node.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub struct Layout {
            /// Frame reservations the widget requests in addition to padding.
            pub frame: Option<FrameInsets>,
            $($(#[$value_doc])* pub $value: $value_type,)*
            $($(#[$bound_doc])* pub $bound: Option<$bound_type>,)*
        }

        impl Layout {
            /// Reserve a frame according to the session's input and display capabilities.
            #[must_use]
            pub fn frame(mut self, frame: FrameInsets) -> Self {
                self.frame = Some(frame);
                self
            }

            $(
                #[doc = concat!("Set the field `", stringify!($value), "`.")]
                #[must_use]
                pub fn $value(mut self, value: $value_type) -> Self {
                    self.$value = value;
                    self
                }
            )*
            $(
                #[doc = concat!("Set the bound `", stringify!($bound), "`.")]
                #[must_use]
                pub fn $bound(mut self, value: $bound_type) -> Self {
                    self.$bound = Some(value);
                    self
                }
            )*
        }

        /// Persistent parent constraints applied after the widget's base layout.
        ///
        /// Each setter sets one field of the widget's [`Layout`]. The widget
        /// keeps every field that is not set. A bound can be set, but not
        /// lifted.
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        pub struct LayoutOverride {
            $(
                #[doc = concat!("Override of `", stringify!($value), "`.")]
                $value: Option<$value_type>,
            )*
            $(
                #[doc = concat!("Override of the bound `", stringify!($bound), "`.")]
                $bound: Option<$bound_type>,
            )*
        }

        impl LayoutOverride {
            $(
                #[doc = concat!("Set the field `", stringify!($value), "`.")]
                #[must_use]
                pub fn $value(mut self, value: $value_type) -> Self {
                    self.$value = Some(value);
                    self
                }
            )*
            $(
                #[doc = concat!("Set the bound `", stringify!($bound), "`.")]
                #[must_use]
                pub fn $bound(mut self, value: $bound_type) -> Self {
                    self.$bound = Some(value);
                    self
                }
            )*

            /// Write the fields that this override sets into `layout`.
            fn set(self, layout: &mut Layout) {
                $(
                    if let Some(value) = self.$value {
                        layout.$value = value;
                    }
                )*
                $(
                    if self.$bound.is_some() {
                        layout.$bound = self.$bound;
                    }
                )*
            }
        }

        #[cfg(test)]
        impl LayoutOverride {
            /// Override every value, and each bound that `layout` has.
            ///
            /// Tests use it to give a node a layout that its widget does not
            /// have.
            pub(crate) fn replace(layout: Layout) -> Self {
                Self {
                    $($value: Some(layout.$value),)*
                    $($bound: layout.$bound,)*
                }
            }
        }
    };
}

layout_fields! {
    values {
        /// Stack direction for children.
        direction: Direction,

        /// Width sizing strategy (outer size).
        width: Sizing,
        /// Height sizing strategy (outer size).
        height: Sizing,

        /// Allow horizontal overflow during measurement.
        overflow_x: MeasureOverflow,
        /// Allow vertical overflow during measurement.
        overflow_y: MeasureOverflow,

        /// Structural padding inside the widget (cells).
        padding: Edges,

        /// Gap between children along the main axis (cells).
        gap: u32,

        /// Horizontal alignment of children within the content area.
        ///
        /// For rows this aligns the complete child group on the main axis. For
        /// columns it aligns each child on the cross axis. Stacks align each child.
        align_horizontal: Align,

        /// Vertical alignment of children within the content area.
        ///
        /// For columns this aligns the complete child group on the main axis. For
        /// rows it aligns each child on the cross axis. Stacks align each child.
        align_vertical: Align,

        /// Start each child where its natural width would sit centered, and
        /// extend it to the end of the content area.
        ///
        /// A child's natural width is its measured width under an unbounded
        /// width, kept within its width bounds. Content at the child's left edge
        /// then reads centered, while the child still reaches the right edge of
        /// the content area, where its scrollbar sits, unless a bound ends it
        /// earlier. A child that measures zero, which has no natural width, and a
        /// child at least as wide as the content area fill it. This replaces
        /// `align_horizontal` in columns and stacks, and a row rejects it.
        center_natural: bool,

        /// Take no part in the parent's layout: no room, no share of the flex
        /// space, and no gap.
        ///
        /// A widget sets this while it has nothing to show, as a key hint does
        /// while no key reaches its action. The node mounts and polls as any
        /// other, and its subtree has an empty size. A command still reaches the
        /// node, so one can bring it back. A modal inside it stays open, so do not
        /// collapse a node that can hold one. `Context::set_hidden` is the switch
        /// of the host, and neither one changes the other.
        collapsed: bool,
    }
    bounds {
        /// Minimum outer width constraint (cells).
        min_width: u32,
        /// Maximum outer width constraint (cells).
        max_width: u32,
        /// Maximum outer width as a fraction of the parent's width budget.
        ///
        /// The budget is the parent's content width less the gaps between its
        /// displayed children in a row, or the screen width at the root. The bound
        /// joins `max_width` by taking the smaller, and `min_width` still wins.
        max_width_fraction: Fraction,

        /// Minimum outer height constraint (cells).
        min_height: u32,
        /// Maximum outer height constraint (cells).
        max_height: u32,
    }
}

/// Write the shorthands that set several fields, or one in a short form.
macro_rules! layout_shorthands {
    ($($builder:ty),*) => {
        $(impl $builder {
            /// Set width to flex with the provided weight.
            ///
            /// A zero weight is rejected when the layout is applied.
            #[must_use]
            pub fn flex_horizontal(self, weight: u32) -> Self {
                self.width(Sizing::Flex(weight))
            }

            /// Set height to flex with the provided weight.
            ///
            /// A zero weight is rejected when the layout is applied.
            #[must_use]
            pub fn flex_vertical(self, weight: u32) -> Self {
                self.height(Sizing::Flex(weight))
            }

            /// Fix the outer width at `n`: set both width bounds, and measure
            /// the width.
            ///
            /// A fixed axis is never a flex axis, so a flex parent gives it
            /// exactly `n`.
            #[must_use]
            pub fn fixed_width(self, n: u32) -> Self {
                self.width(Sizing::Measure).min_width(n).max_width(n)
            }

            /// Fix the outer height at `n`: set both height bounds, and measure
            /// the height.
            ///
            /// A fixed axis is never a flex axis, so a flex parent gives it
            /// exactly `n`.
            #[must_use]
            pub fn fixed_height(self, n: u32) -> Self {
                self.height(Sizing::Measure).min_height(n).max_height(n)
            }

            /// Center children both horizontally and vertically.
            #[must_use]
            pub fn align_center(self) -> Self {
                self.align_horizontal(Align::Center)
                    .align_vertical(Align::Center)
            }
        })*
    };
}

layout_shorthands!(Layout, LayoutOverride);

impl LayoutOverride {
    /// Inherit every field from the widget.
    pub fn new() -> Self {
        Self::default()
    }

    /// Fill the space that the parent gives, with a flex weight of 1 on both
    /// axes.
    ///
    /// The child keeps its own direction, padding, gap, alignment, overflow,
    /// and bounds.
    pub fn fill() -> Self {
        Self::new().flex_horizontal(1).flex_vertical(1)
    }

    /// Apply constraints and validate both the widget and resulting layout.
    pub fn apply(self, base: Layout) -> Result<Layout, LayoutValidationError> {
        base.validate()?;
        let mut layout = base;
        self.set(&mut layout);
        layout.validate()?;
        Ok(layout)
    }
}

impl Default for Layout {
    fn default() -> Self {
        Self::column()
    }
}

impl Layout {
    /// Column layout with measured sizing on both axes.
    pub fn column() -> Self {
        Self {
            frame: None,
            direction: Direction::Column,
            width: Sizing::Measure,
            height: Sizing::Measure,
            min_width: None,
            max_width: None,
            max_width_fraction: None,
            min_height: None,
            max_height: None,
            overflow_x: MeasureOverflow::Inherit,
            overflow_y: MeasureOverflow::Inherit,
            padding: Edges::all(0),
            gap: 0,
            align_horizontal: Align::Start,
            align_vertical: Align::Start,
            center_natural: false,
            collapsed: false,
        }
    }

    /// Row layout with measured sizing on both axes.
    pub fn row() -> Self {
        Self {
            direction: Direction::Row,
            ..Self::column()
        }
    }

    /// Fill available space with flex sizing on both axes.
    pub fn fill() -> Self {
        Self {
            width: Sizing::Flex(1),
            height: Sizing::Flex(1),
            ..Self::column()
        }
    }

    /// Resolve inherited policies without replacing explicit child policies.
    pub(crate) fn inherit_overflow(&mut self, x: MeasureOverflow, y: MeasureOverflow) {
        self.overflow_x = self.overflow_x.resolve(x);
        self.overflow_y = self.overflow_y.resolve(y);
    }

    /// Validate this layout configuration.
    pub fn validate(&self) -> Result<(), LayoutValidationError> {
        validate_bounds("width", self.min_width, self.max_width)?;
        validate_bounds("height", self.min_height, self.max_height)?;
        validate_sizing("width", self.width)?;
        validate_sizing("height", self.height)?;
        validate_padding("horizontal", self.padding.left, self.padding.right)?;
        validate_padding("vertical", self.padding.top, self.padding.bottom)?;
        validate_fraction("width", self.max_width_fraction)?;
        if self.center_natural && self.direction == Direction::Row {
            return Err(LayoutValidationError::CenterNaturalRow);
        }
        Ok(())
    }
}

/// Validate that a fraction bound lies in `(0, 1]`.
fn validate_fraction(
    axis: &'static str,
    fraction: Option<Fraction>,
) -> Result<(), LayoutValidationError> {
    match fraction {
        Some(Fraction {
            numerator,
            denominator,
        }) if numerator == 0 || numerator > denominator => {
            Err(LayoutValidationError::InvalidFraction {
                axis,
                numerator,
                denominator,
            })
        }
        _ => Ok(()),
    }
}

/// Validate min/max bounds for one axis.
fn validate_bounds(
    axis: &'static str,
    min: Option<u32>,
    max: Option<u32>,
) -> Result<(), LayoutValidationError> {
    if let (Some(min), Some(max)) = (min, max)
        && min > max
    {
        return Err(LayoutValidationError::MinExceedsMax { axis, min, max });
    }
    Ok(())
}

/// Validate one sizing strategy.
fn validate_sizing(axis: &'static str, sizing: Sizing) -> Result<(), LayoutValidationError> {
    if matches!(sizing, Sizing::Flex(0)) {
        return Err(LayoutValidationError::ZeroFlexWeight { axis });
    }
    Ok(())
}

/// Validate padding arithmetic for one axis.
fn validate_padding(
    axis: &'static str,
    first: u32,
    second: u32,
) -> Result<(), LayoutValidationError> {
    first
        .checked_add(second)
        .ok_or(LayoutValidationError::PaddingOverflow { axis })?;
    Ok(())
}

/// Content-box measurement constraints.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Constraint {
    /// No constraint on this axis.
    Unbounded,
    /// The engine guarantees at most n cells on this axis.
    AtMost(u32),
    /// The engine guarantees exactly n cells on this axis.
    Exact(u32),
}

impl Constraint {
    /// Clamp a value to this constraint.
    fn clamp(self, value: u32) -> u32 {
        match self {
            Self::Unbounded => value,
            Self::AtMost(n) => value.min(n),
            Self::Exact(n) => n,
        }
    }

    /// Return the bound of `AtMost` or `Exact`, or `None` when unbounded.
    pub fn limit(self) -> Option<u32> {
        match self {
            Self::Unbounded => None,
            Self::AtMost(n) | Self::Exact(n) => Some(n),
        }
    }

    /// Return true if this constraint is exact.
    pub fn is_exact(self) -> bool {
        matches!(self, Self::Exact(_))
    }
}

/// Constraints for measuring a widget's content box.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MeasureConstraints {
    /// Width constraint.
    pub width: Constraint,
    /// Height constraint.
    pub height: Constraint,
    /// The block mosaic characters that the terminal draws well. A widget
    /// whose size depends on its symbols, such as big text, reads them here,
    /// so that it measures as it renders.
    pub glyphs: Glyphs,
    /// How the session lays out frames and scroll tracks.
    pub frame_mode: FrameMode,
}

impl MeasureConstraints {
    /// Constraints on width and height, with the default glyphs.
    pub fn new(width: Constraint, height: Constraint) -> Self {
        Self {
            width,
            height,
            glyphs: Glyphs::default(),
            frame_mode: FrameMode::default(),
        }
    }

    /// Leaf widgets: clamp a content size to these constraints and return
    /// Fixed.
    pub fn clamp(&self, content: Size) -> Measurement {
        Measurement::Fixed(self.clamp_size(content))
    }

    /// Containers: request wrapping.
    pub fn wrap(&self) -> Measurement {
        Measurement::Wrap
    }

    /// Clamp a size to these constraints.
    pub fn clamp_size(&self, content: Size) -> Size {
        Size::new(self.width.clamp(content.w), self.height.clamp(content.h))
    }

    /// Return the main axis constraint.
    pub fn main(&self, direction: Direction) -> Constraint {
        match direction {
            Direction::Column | Direction::Stack => self.height,
            Direction::Row => self.width,
        }
    }

    /// Return the cross axis constraint.
    pub fn cross(&self, direction: Direction) -> Constraint {
        match direction {
            Direction::Column | Direction::Stack => self.width,
            Direction::Row => self.height,
        }
    }
}

/// Result of measuring a widget's content box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Measurement {
    /// Fixed content size for leaf widgets.
    Fixed(Size),
    /// Wrap children: engine computes content size from children.
    Wrap,
}

/// Canvas context for computing scrollable extents.
pub struct CanvasContext<'a> {
    /// Child layout results in this node's content coordinate space.
    children: &'a [CanvasChild],
    /// The block mosaic characters that the terminal draws well.
    glyphs: Glyphs,
    /// Native terminal graphics capabilities for the active session.
    graphics: GraphicsCapabilities,
}

impl<'a> CanvasContext<'a> {
    /// Construct a canvas context from a child slice and the terminal's
    /// glyphs.
    pub fn new(children: &'a [CanvasChild], glyphs: Glyphs) -> Self {
        Self {
            children,
            glyphs,
            graphics: GraphicsCapabilities::default(),
        }
    }

    /// Attach native terminal graphics capabilities to this canvas context.
    #[must_use]
    pub fn with_graphics(mut self, graphics: GraphicsCapabilities) -> Self {
        self.graphics = graphics;
        self
    }

    /// Child layout results in this node's content coordinate space.
    pub fn children(&self) -> &[CanvasChild] {
        self.children
    }

    /// The block mosaic characters that the terminal draws well, as
    /// [`MeasureConstraints::glyphs`] carries them. A widget whose canvas
    /// depends on its symbols reads them here, so that its canvas matches
    /// what it renders.
    pub fn glyphs(&self) -> Glyphs {
        self.glyphs
    }

    /// Native terminal graphics capabilities probed or configured for this
    /// session.
    pub fn graphics(&self) -> GraphicsCapabilities {
        self.graphics
    }

    /// Extent of children outer rects.
    pub fn children_extent(&self) -> Size {
        let mut max_x = 0u32;
        let mut max_y = 0u32;
        for child in self.children {
            max_x = max_x.max(child.rect.right());
            max_y = max_y.max(child.rect.bottom());
        }
        Size::new(max_x, max_y)
    }
}

/// Child layout results for canvas computations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CanvasChild {
    /// Child outer rect relative to this node's content origin.
    pub rect: Rect,
    /// Child canvas size in the child's content coordinates.
    pub canvas: Size,
}

impl CanvasChild {
    /// Construct a new canvas child.
    pub fn new(rect: Rect, canvas: Size) -> Self {
        Self { rect, canvas }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::geom::Rect;

    proptest! {
        #[test]
        fn a_centered_rectangle_sits_where_center_alignment_puts_it(
            (w, h) in (0u32..60, 0u32..60),
            (inner_w, inner_h) in (0u32..80, 0u32..80),
        ) {
            let inner = Rect::new(3, 4, w, h).centered(Size::new(inner_w, inner_h));
            prop_assert_eq!(inner.tl.x, 3 + Align::Center.offset(inner_w, w));
            prop_assert_eq!(inner.tl.y, 4 + Align::Center.offset(inner_h, h));
        }
    }

    #[test]
    fn a_row_rejects_center_natural() {
        assert!(Layout::row().center_natural(true).validate().is_err());
        assert!(Layout::column().center_natural(true).validate().is_ok());
    }

    #[test]
    fn clamp_size_unbounded() {
        let c = MeasureConstraints::new(Constraint::Unbounded, Constraint::Unbounded);
        let size = Size::new(12, 7);
        assert_eq!(c.clamp_size(size), size);
    }

    #[test]
    fn clamp_size_at_most() {
        let c = MeasureConstraints::new(Constraint::AtMost(3), Constraint::AtMost(0));
        let size = Size::new(10, 4);
        assert_eq!(c.clamp_size(size), Size::new(3, 0));
    }

    #[test]
    fn clamp_size_exact() {
        let c = MeasureConstraints::new(Constraint::Exact(0), Constraint::Exact(5));
        let size = Size::new(3, 3);
        assert_eq!(c.clamp_size(size), Size::new(0, 5));
    }

    #[test]
    fn edges_saturating_add() {
        let edges = Edges::new(u32::MAX, u32::MAX, 1, 1);
        assert_eq!(edges.horizontal(), u32::MAX);
        assert_eq!(edges.vertical(), u32::MAX);
    }

    #[test]
    fn children_extent_empty() {
        let ctx = CanvasContext::new(&[], Glyphs::default());
        assert_eq!(ctx.children_extent(), Size::ZERO);
    }

    #[test]
    fn children_extent_max_corner() {
        let children = [
            CanvasChild::new(Rect::new(0, 0, 5, 3), Size::new(1, 1)),
            CanvasChild::new(Rect::new(6, 2, 4, 2), Size::new(100, 100)),
        ];
        let ctx = CanvasContext::new(&children, Glyphs::default());
        assert_eq!(ctx.children_extent(), Size::new(10, 4));
    }

    #[test]
    fn layout_width_height_methods() {
        let layout = Layout::column()
            .width(Sizing::Flex(2))
            .height(Sizing::Flex(3));
        assert_eq!(layout.width, Sizing::Flex(2));
        assert_eq!(layout.height, Sizing::Flex(3));

        let layout = Layout::fill().width(Sizing::Measure);
        assert_eq!(layout.width, Sizing::Measure);
        assert_eq!(layout.height, Sizing::Flex(1));
    }

    #[test]
    fn override_helpers_set_only_their_fields_and_reject_zero_weights() {
        let base = Layout::column().padding(Edges::all(1)).gap(2);
        let layout = LayoutOverride::new()
            .flex_horizontal(2)
            .flex_vertical(3)
            .fixed_height(4)
            .apply(base)
            .expect("valid override");
        assert_eq!(layout.width, Sizing::Flex(2));
        // A fixed axis is measured, whatever came before.
        assert_eq!(layout.height, Sizing::Measure);
        assert_eq!((layout.min_height, layout.max_height), (Some(4), Some(4)));
        assert_eq!((layout.padding, layout.gap), (base.padding, base.gap));
        assert!(matches!(
            LayoutOverride::new().flex_vertical(0).apply(base),
            Err(LayoutValidationError::ZeroFlexWeight { axis: "height" })
        ));
    }

    #[test]
    fn width_fractions_must_lie_in_the_unit_interval() {
        for (numerator, denominator, valid) in [
            (0, 3, false),
            (4, 3, false),
            (1, 0, false),
            (3, 3, true),
            (1, 3, true),
        ] {
            let layout = Layout::column().max_width_fraction(Fraction::new(numerator, denominator));
            assert_eq!(
                layout.validate().is_ok(),
                valid,
                "{numerator}/{denominator}"
            );
        }
        assert_eq!(Fraction::new(1, 3).of(u32::MAX), u32::MAX / 3);
        assert_eq!(Fraction::new(1, 3).of(2), 0);
    }

    #[test]
    fn a_bound_override_replaces_the_bound_or_inherits_it() {
        let base = Layout::column()
            .max_width_fraction(Fraction::new(1, 3))
            .max_height(9);
        let layout = LayoutOverride::new()
            .max_width_fraction(Fraction::new(1, 2))
            .apply(base)
            .expect("valid override");
        assert_eq!(layout.max_width_fraction, Some(Fraction::new(1, 2)));
        assert_eq!(layout.max_height, Some(9));
    }

    #[test]
    fn fill_changes_the_size_of_the_child_and_nothing_else() {
        let base = Layout::row()
            .fixed_width(4)
            .max_width_fraction(Fraction::new(1, 2))
            .min_height(2)
            .max_height(6)
            .overflow_x(MeasureOverflow::Unbounded)
            .overflow_y(MeasureOverflow::Bounded)
            .padding(Edges::new(1, 2, 3, 4))
            .gap(5)
            .align_horizontal(Align::End)
            .align_vertical(Align::Center);
        assert_eq!(
            LayoutOverride::fill().apply(base),
            Ok(Layout {
                width: Sizing::Flex(1),
                height: Sizing::Flex(1),
                ..base
            })
        );
        let centered = Layout::column().center_natural(true);
        assert!(
            LayoutOverride::fill()
                .apply(centered)
                .expect("valid override")
                .center_natural
        );
    }

    /// Assert that each setter gives a layout and an override the same fields.
    macro_rules! assert_same_setters {
        ($base:expr; $($setter:ident($value:expr)),* $(,)?) => {
            $(
                let direct = $base.$setter($value);
                assert_ne!(direct, $base, "{} sets nothing", stringify!($setter));
                assert_eq!(
                    LayoutOverride::new().$setter($value).apply($base),
                    Ok(direct),
                    "{}",
                    stringify!($setter)
                );
            )*
        };
    }

    #[test]
    fn each_setter_does_the_same_to_a_layout_and_through_an_override() {
        let base = Layout::column();
        assert_same_setters!(
            base;
            direction(Direction::Stack),
            width(Sizing::Flex(2)),
            height(Sizing::Flex(3)),
            overflow_x(MeasureOverflow::Unbounded),
            overflow_y(MeasureOverflow::Bounded),
            padding(Edges::new(1, 2, 3, 4)),
            gap(5),
            align_horizontal(Align::End),
            align_vertical(Align::Center),
            center_natural(true),
            min_width(6),
            max_width(7),
            max_width_fraction(Fraction::new(1, 2)),
            min_height(8),
            max_height(9),
            flex_horizontal(4),
            flex_vertical(5),
            fixed_width(10),
            fixed_height(11),
        );
        assert_eq!(
            LayoutOverride::new().align_center().apply(base),
            Ok(base.align_center())
        );
    }

    #[test]
    fn validate_accepts_fixed_helpers() {
        let layout = Layout::row().fixed_width(10).fixed_height(3);
        assert!(layout.validate().is_ok());
    }

    #[test]
    fn validate_rejects_inverted_bounds() {
        let layout = Layout::column().min_width(10).max_width(4);
        assert!(matches!(
            layout.validate(),
            Err(LayoutValidationError::MinExceedsMax {
                axis: "width",
                min: 10,
                max: 4,
            })
        ));
    }

    #[test]
    fn validate_rejects_zero_flex_weight() {
        let layout = Layout::column().width(Sizing::Flex(0));
        assert!(matches!(
            layout.validate(),
            Err(LayoutValidationError::ZeroFlexWeight { axis: "width" })
        ));
    }

    #[test]
    fn validate_rejects_padding_overflow() {
        let layout = Layout::column().padding(Edges::symmetric(0, u32::MAX));
        assert!(matches!(
            layout.validate(),
            Err(LayoutValidationError::PaddingOverflow { axis: "horizontal" })
        ));
    }
}
