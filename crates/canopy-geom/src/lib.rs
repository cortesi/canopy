#![deny(unsafe_code)]
//! Geometry primitives used across canopy.
//!
//! Rectangles and line segments use half-open bounds: their near edge is
//! included and their far edge is excluded. A rectangle is empty when either
//! dimension is zero, contains no points, and never intersects another
//! rectangle. Empty rectangles retain an anchor: one is contained by another
//! rectangle when all of its (coincident) edges lie within the containing
//! rectangle's closed edge bounds.
//!
//! An operation never fails. It clamps its result to the range of the
//! coordinates, or returns an [`Option`] when there is no answer. Sums
//! saturate, so `i64::MIN` is a legal offset. Edge calculations widen before
//! adding, so a rectangle that extends beyond `u32::MAX` keeps its full
//! mathematical extent.
//!
//! Only a conversion between [`Point`] and [`PointI32`] can fail:
//! [`PointI32::to_point`] clamps; `TryFrom` returns an error.

/// Error types for geometry operations.
mod error;
/// Frame and padding helpers.
mod frame;
/// Horizontal line helpers.
mod line;
/// Line segment operations.
mod linesegment;
/// Point helpers.
mod point;
/// Signed point helpers.
mod point_i32;
/// Rectangle operations.
mod rect;
/// Signed rectangle operations.
mod rect_i32;
/// Width/height size type.
mod size;

pub use error::Error;
pub use frame::FrameRects;
pub use line::Line;
pub use linesegment::LineSegment;
pub use point::Point;
pub use point_i32::PointI32;
pub use rect::Rect;
pub use rect_i32::RectI32;
pub use size::Size;
