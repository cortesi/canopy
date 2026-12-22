//! Layout types for configuring node positioning and sizing.

use std::result::Result;

use thiserror::Error;

use crate::{
    core::render::Glyphs,
    geom::{Rect, Size},
};
pub use crate::{
    core::{
        context::{RevealAlign, ScrollDirection, ScrollOp},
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

/// Layout configuration for a node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// Stack direction for children.
    pub direction: Direction,

    /// Width sizing strategy (outer size).
    pub width: Sizing,
    /// Height sizing strategy (outer size).
    pub height: Sizing,

    /// Minimum outer width constraint (cells).
    pub min_width: Option<u32>,
    /// Maximum outer width constraint (cells).
    pub max_width: Option<u32>,
    /// Maximum outer width as a fraction of the parent's width budget.
    ///
    /// The budget is the parent's content width less the gaps between its
    /// displayed children in a row, or the screen width at the root. The bound
    /// joins `max_width` by taking the smaller, and `min_width` still wins.
    pub max_width_fraction: Option<Fraction>,

    /// Minimum outer height constraint (cells).
    pub min_height: Option<u32>,
    /// Maximum outer height constraint (cells).
    pub max_height: Option<u32>,

    /// Allow horizontal overflow during measurement.
    pub overflow_x: MeasureOverflow,
    /// Allow vertical overflow during measurement.
    pub overflow_y: MeasureOverflow,

    /// Structural padding inside the widget (cells).
    pub padding: Edges,

    /// Gap between children along the main axis (cells).
    pub gap: u32,

    /// Horizontal alignment of children within the content area.
    ///
    /// For rows this aligns the complete child group on the main axis. For
    /// columns it aligns each child on the cross axis. Stacks align each child.
    pub align_horizontal: Align,

    /// Vertical alignment of children within the content area.
    ///
    /// For columns this aligns the complete child group on the main axis. For
    /// rows it aligns each child on the cross axis. Stacks align each child.
    pub align_vertical: Align,

    /// Start each child where its natural width would sit centered, and
    /// extend it to the end of the content area.
    ///
    /// A child's natural width is its measured width under an unbounded
    /// width. Content at the child's left edge then reads centered, while the
    /// child still reaches the right edge of the content area, where its
    /// scrollbar sits. A child that measures zero, which has no natural
    /// width, and a child at least as wide as the content area fill it. This
    /// replaces `align_horizontal` in columns and stacks, and a row rejects it.
    pub center_natural: bool,
}

/// Persistent parent constraints applied after the widget's base layout.
///
/// `None` inherits a field. For optional bounds, `Some(None)` clears the bound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayoutOverride {
    /// Override for [`Layout::direction`].
    pub direction: Option<Direction>,
    /// Override for [`Layout::width`].
    pub width: Option<Sizing>,
    /// Override for [`Layout::height`].
    pub height: Option<Sizing>,
    /// Override for [`Layout::min_width`].
    pub min_width: Option<Option<u32>>,
    /// Override for [`Layout::max_width`].
    pub max_width: Option<Option<u32>>,
    /// Override for [`Layout::max_width_fraction`].
    pub max_width_fraction: Option<Option<Fraction>>,
    /// Override for [`Layout::min_height`].
    pub min_height: Option<Option<u32>>,
    /// Override for [`Layout::max_height`].
    pub max_height: Option<Option<u32>>,
    /// Override for [`Layout::overflow_x`].
    pub overflow_x: Option<MeasureOverflow>,
    /// Override for [`Layout::overflow_y`].
    pub overflow_y: Option<MeasureOverflow>,
    /// Override for [`Layout::padding`].
    pub padding: Option<Edges>,
    /// Override for [`Layout::gap`].
    pub gap: Option<u32>,
    /// Override for [`Layout::align_horizontal`].
    pub align_horizontal: Option<Align>,
    /// Override for [`Layout::align_vertical`].
    pub align_vertical: Option<Align>,
    /// Override for [`Layout::center_natural`].
    pub center_natural: Option<bool>,
}

impl LayoutOverride {
    /// Inherit every widget field.
    pub fn new() -> Self {
        Self::default()
    }

    /// Apply constraints and validate both the widget and resulting layout.
    pub fn apply(self, base: Layout) -> Result<Layout, LayoutValidationError> {
        base.validate()?;
        let mut layout = base;
        if let Some(value) = self.direction {
            layout.direction = value;
        }
        if let Some(value) = self.width {
            layout.width = value;
        }
        if let Some(value) = self.height {
            layout.height = value;
        }
        if let Some(value) = self.min_width {
            layout.min_width = value;
        }
        if let Some(value) = self.max_width {
            layout.max_width = value;
        }
        if let Some(value) = self.max_width_fraction {
            layout.max_width_fraction = value;
        }
        if let Some(value) = self.min_height {
            layout.min_height = value;
        }
        if let Some(value) = self.max_height {
            layout.max_height = value;
        }
        if let Some(value) = self.overflow_x {
            layout.overflow_x = value;
        }
        if let Some(value) = self.overflow_y {
            layout.overflow_y = value;
        }
        if let Some(value) = self.padding {
            layout.padding = value;
        }
        if let Some(value) = self.gap {
            layout.gap = value;
        }
        if let Some(value) = self.align_horizontal {
            layout.align_horizontal = value;
        }
        if let Some(value) = self.align_vertical {
            layout.align_vertical = value;
        }
        if let Some(value) = self.center_natural {
            layout.center_natural = value;
        }
        layout.validate()?;
        Ok(layout)
    }

    /// Set width to flex with the provided weight.
    ///
    /// A zero weight is rejected when the override is applied.
    #[must_use]
    pub fn flex_horizontal(mut self, weight: u32) -> Self {
        self.width = Some(Sizing::Flex(weight));
        self
    }
    /// Set height to flex with the provided weight.
    ///
    /// A zero weight is rejected when the override is applied.
    #[must_use]
    pub fn flex_vertical(mut self, weight: u32) -> Self {
        self.height = Some(Sizing::Flex(weight));
        self
    }
    /// Fix the outer width at `value`: set both width bounds, and measure the
    /// width.
    ///
    /// A fixed axis is never a flex axis, so a flex parent gives it exactly
    /// `value`.
    #[must_use]
    pub fn fixed_width(mut self, value: u32) -> Self {
        self.width = Some(Sizing::Measure);
        self.min_width = Some(Some(value));
        self.max_width = Some(Some(value));
        self
    }
    /// Fix the outer height at `value`: set both height bounds, and measure the
    /// height.
    ///
    /// A fixed axis is never a flex axis, so a flex parent gives it exactly
    /// `value`.
    #[must_use]
    pub fn fixed_height(mut self, value: u32) -> Self {
        self.height = Some(Sizing::Measure);
        self.min_height = Some(Some(value));
        self.max_height = Some(Some(value));
        self
    }
    /// Set whether each child starts where its natural width would sit
    /// centered, as [`Layout::center_natural`] does.
    #[must_use]
    pub fn center_natural(mut self, center: bool) -> Self {
        self.center_natural = Some(center);
        self
    }
}

impl From<Layout> for LayoutOverride {
    /// Override every field of a complete layout.
    fn from(layout: Layout) -> Self {
        Self {
            direction: Some(layout.direction),
            width: Some(layout.width),
            height: Some(layout.height),
            min_width: Some(layout.min_width),
            max_width: Some(layout.max_width),
            max_width_fraction: Some(layout.max_width_fraction),
            min_height: Some(layout.min_height),
            max_height: Some(layout.max_height),
            overflow_x: Some(layout.overflow_x),
            overflow_y: Some(layout.overflow_y),
            padding: Some(layout.padding),
            gap: Some(layout.gap),
            align_horizontal: Some(layout.align_horizontal),
            align_vertical: Some(layout.align_vertical),
            center_natural: Some(layout.center_natural),
        }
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

    /// Set width to flex with the provided weight.
    ///
    /// A zero weight is rejected when the layout is applied.
    #[must_use]
    pub fn flex_horizontal(mut self, weight: u32) -> Self {
        self.width = Sizing::Flex(weight);
        self
    }

    /// Set height to flex with the provided weight.
    ///
    /// A zero weight is rejected when the layout is applied.
    #[must_use]
    pub fn flex_vertical(mut self, weight: u32) -> Self {
        self.height = Sizing::Flex(weight);
        self
    }

    /// Set the minimum outer width.
    #[must_use]
    pub fn min_width(mut self, n: u32) -> Self {
        self.min_width = Some(n);
        self
    }

    /// Set the maximum outer width.
    #[must_use]
    pub fn max_width(mut self, n: u32) -> Self {
        self.max_width = Some(n);
        self
    }

    /// Bound the outer width by a fraction of the parent's width budget.
    #[must_use]
    pub fn max_width_fraction(mut self, fraction: Fraction) -> Self {
        self.max_width_fraction = Some(fraction);
        self
    }

    /// Set the minimum outer height.
    #[must_use]
    pub fn min_height(mut self, n: u32) -> Self {
        self.min_height = Some(n);
        self
    }

    /// Set the maximum outer height.
    #[must_use]
    pub fn max_height(mut self, n: u32) -> Self {
        self.max_height = Some(n);
        self
    }

    /// Set the horizontal measurement overflow policy.
    #[must_use]
    pub fn overflow_x(mut self, policy: MeasureOverflow) -> Self {
        self.overflow_x = policy;
        self
    }

    /// Set the vertical measurement overflow policy.
    #[must_use]
    pub fn overflow_y(mut self, policy: MeasureOverflow) -> Self {
        self.overflow_y = policy;
        self
    }

    /// Resolve inherited policies without replacing explicit child policies.
    pub(crate) fn inherit_overflow(&mut self, x: MeasureOverflow, y: MeasureOverflow) {
        self.overflow_x = self.overflow_x.resolve(x);
        self.overflow_y = self.overflow_y.resolve(y);
    }

    /// Fix the outer width at `n`: set both width bounds, and measure the
    /// width.
    ///
    /// A fixed axis is never a flex axis, so a flex parent gives it exactly
    /// `n`.
    #[must_use]
    pub fn fixed_width(self, n: u32) -> Self {
        self.width(Sizing::Measure).min_width(n).max_width(n)
    }

    /// Fix the outer height at `n`: set both height bounds, and measure the
    /// height.
    ///
    /// A fixed axis is never a flex axis, so a flex parent gives it exactly
    /// `n`.
    #[must_use]
    pub fn fixed_height(self, n: u32) -> Self {
        self.height(Sizing::Measure).min_height(n).max_height(n)
    }

    /// Set padding edges.
    #[must_use]
    pub fn padding(mut self, edges: Edges) -> Self {
        self.padding = edges;
        self
    }

    /// Set the main-axis gap between children.
    #[must_use]
    pub fn gap(mut self, n: u32) -> Self {
        self.gap = n;
        self
    }

    /// Set horizontal alignment of children within content area.
    #[must_use]
    pub fn align_horizontal(mut self, align: Align) -> Self {
        self.align_horizontal = align;
        self
    }

    /// Set vertical alignment of children within content area.
    #[must_use]
    pub fn align_vertical(mut self, align: Align) -> Self {
        self.align_vertical = align;
        self
    }

    /// Set whether each child starts where its natural width would sit
    /// centered, and extends to the end, as the field of that name says.
    #[must_use]
    pub fn center_natural(mut self, center: bool) -> Self {
        self.center_natural = center;
        self
    }

    /// Center children both horizontally and vertically.
    #[must_use]
    pub fn align_center(self) -> Self {
        self.align_horizontal(Align::Center)
            .align_vertical(Align::Center)
    }

    /// Set the layout direction.
    #[must_use]
    pub fn direction(mut self, direction: Direction) -> Self {
        self.direction = direction;
        self
    }

    /// Set width sizing strategy directly.
    #[must_use]
    pub fn width(mut self, sizing: Sizing) -> Self {
        self.width = sizing;
        self
    }

    /// Set height sizing strategy directly.
    #[must_use]
    pub fn height(mut self, sizing: Sizing) -> Self {
        self.height = sizing;
        self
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
}

impl MeasureConstraints {
    /// Constraints on width and height, with the default glyphs.
    pub fn new(width: Constraint, height: Constraint) -> Self {
        Self {
            width,
            height,
            glyphs: Glyphs::default(),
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
}

impl<'a> CanvasContext<'a> {
    /// Construct a canvas context from a child slice and the terminal's
    /// glyphs.
    pub fn new(children: &'a [CanvasChild], glyphs: Glyphs) -> Self {
        Self { children, glyphs }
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
    fn a_width_fraction_override_inherits_replaces_or_clears() {
        let (third, half) = (Fraction::new(1, 3), Fraction::new(1, 2));
        let base = Layout::column().max_width_fraction(third);
        let apply = |overrides: LayoutOverride| {
            overrides
                .apply(base)
                .expect("valid override")
                .max_width_fraction
        };
        assert_eq!(apply(LayoutOverride::new()), Some(third));
        assert_eq!(
            apply(LayoutOverride {
                max_width_fraction: Some(Some(half)),
                ..LayoutOverride::new()
            }),
            Some(half)
        );
        assert_eq!(
            apply(LayoutOverride {
                max_width_fraction: Some(None),
                ..LayoutOverride::new()
            }),
            None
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
