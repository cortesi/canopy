use crate::{Error, Point};

/// A signed 2D point in integer cell coordinates.
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, Default)]
pub struct PointI32 {
    /// X coordinate.
    pub x: i32,
    /// Y coordinate.
    pub y: i32,
}

impl TryFrom<Point> for PointI32 {
    type Error = Error;

    fn try_from(point: Point) -> Result<Self, Self::Error> {
        let error = Error::CoordinateOutOfRange {
            x: i64::from(point.x),
            y: i64::from(point.y),
        };
        Ok(Self {
            x: i32::try_from(point.x).map_err(|_| error.clone())?,
            y: i32::try_from(point.y).map_err(|_| error)?,
        })
    }
}

impl PointI32 {
    /// Origin point.
    pub const ZERO: Self = Self { x: 0, y: 0 };

    /// Construct a point from its coordinates.
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    /// Return the nearest point to widened coordinates.
    pub fn from_i64(x: i64, y: i64) -> Self {
        Self {
            x: x.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
            y: y.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        }
    }

    /// Return the nearest unsigned point: a negative coordinate becomes zero.
    pub fn to_point(self) -> Point {
        Point {
            x: u32::try_from(self.x).unwrap_or(0),
            y: u32::try_from(self.y).unwrap_or(0),
        }
    }

    /// Move the point. Each coordinate clamps to the range of `i32`.
    #[must_use]
    pub fn translate(self, dx: i64, dy: i64) -> Self {
        Self::from_i64(
            i64::from(self.x).saturating_add(dx),
            i64::from(self.y).saturating_add(dy),
        )
    }
}

impl TryFrom<PointI32> for Point {
    type Error = Error;

    fn try_from(point: PointI32) -> Result<Self, Self::Error> {
        let error = Error::CoordinateOutOfRange {
            x: i64::from(point.x),
            y: i64::from(point.y),
        };
        Ok(Self {
            x: u32::try_from(point.x).map_err(|_| error.clone())?,
            y: u32::try_from(point.y).map_err(|_| error)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn checked_points_preserve_values_and_reject_unrepresentable_coordinates() {
        let point = Point {
            x: i32::MAX as u32,
            y: 7,
        };
        assert_eq!(
            Point::try_from(PointI32::try_from(point).unwrap()).unwrap(),
            point
        );
        assert_eq!(
            PointI32::try_from(Point { x: u32::MAX, y: 7 }),
            Err(Error::CoordinateOutOfRange {
                x: i64::from(u32::MAX),
                y: 7
            }),
        );
        assert_eq!(
            Point::try_from(PointI32 { x: 7, y: -1 }),
            Err(Error::CoordinateOutOfRange { x: 7, y: -1 }),
        );
    }

    #[test]
    fn widened_coordinates_and_translations_clamp_at_both_ends() {
        let corner = PointI32::new(i32::MIN, i32::MAX);
        assert_eq!(
            PointI32::from_i64(i64::from(i32::MIN), i64::from(i32::MAX)),
            corner
        );
        assert_eq!(PointI32::from_i64(i64::MIN, i64::MAX), corner);
        assert_eq!(corner.translate(-1, 1), corner);
        assert_eq!(
            corner.translate(i64::MAX, i64::MIN),
            PointI32::new(i32::MAX, i32::MIN)
        );
        assert_eq!(PointI32::new(-1, 1).translate(1, -1), PointI32::ZERO);
    }

    #[test]
    fn the_nearest_unsigned_point_raises_negative_coordinates_to_zero() {
        assert_eq!(PointI32::new(-3, 7).to_point(), Point::new(0, 7));
        assert_eq!(
            PointI32::new(i32::MAX, i32::MIN).to_point(),
            Point::new(i32::MAX as u32, 0)
        );
    }

    proptest! {
        #[test]
        fn translation_there_and_back_is_the_identity(
            x in any::<i32>(),
            y in any::<i32>(),
            to_x in any::<i32>(),
            to_y in any::<i32>(),
        ) {
            let (dx, dy) = (i64::from(to_x) - i64::from(x), i64::from(to_y) - i64::from(y));
            let moved = PointI32::new(x, y).translate(dx, dy);
            prop_assert_eq!(moved, PointI32::new(to_x, to_y));
            prop_assert_eq!(moved.translate(-dx, -dy), PointI32::new(x, y));
        }
    }
}
