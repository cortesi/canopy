use thiserror::Error;

/// Geometry error type.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum Error {
    /// A point cannot be represented in the destination coordinate type.
    #[error("point ({x}, {y}) is outside the destination coordinate range")]
    CoordinateOutOfRange {
        /// Rejected x coordinate.
        x: i64,
        /// Rejected y coordinate.
        y: i64,
    },
}
