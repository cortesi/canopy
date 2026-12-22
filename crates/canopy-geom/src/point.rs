/// A 2D point in integer cell coordinates.
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, Default)]
pub struct Point {
    /// X coordinate.
    pub x: u32,
    /// Y coordinate.
    pub y: u32,
}

impl Point {
    /// Origin point.
    pub const ZERO: Self = Self { x: 0, y: 0 };

    /// Construct a point from its coordinates.
    pub const fn new(x: u32, y: u32) -> Self {
        Self { x, y }
    }

    /// Move the point. Each coordinate clamps to `0..=u32::MAX`.
    #[must_use]
    pub fn translate(self, dx: i64, dy: i64) -> Self {
        Self {
            x: moved(self.x, dx),
            y: moved(self.y, dy),
        }
    }
}

/// Return `value` moved by `delta`, clamped to `0..=u32::MAX`.
fn moved(value: u32, delta: i64) -> u32 {
    let value = i64::from(value).saturating_add(delta).max(0);
    u32::try_from(value).unwrap_or(u32::MAX)
}

impl From<(u32, u32)> for Point {
    #[inline]
    fn from(v: (u32, u32)) -> Self {
        Self { x: v.0, y: v.1 }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn translation_clamps_at_both_ends() {
        let point = Point::new(5, u32::MAX - 5);
        assert_eq!(point.translate(-2, 2), Point::new(3, u32::MAX - 3));
        assert_eq!(point.translate(-6, 6), Point::new(0, u32::MAX));
        assert_eq!(point.translate(i64::MIN, i64::MAX), Point::new(0, u32::MAX));
        assert_eq!(point.translate(i64::MAX, i64::MIN), Point::new(u32::MAX, 0));
    }

    proptest! {
        #[test]
        fn translation_there_and_back_is_the_identity(
            x in any::<u32>(),
            y in any::<u32>(),
            to_x in any::<u32>(),
            to_y in any::<u32>(),
        ) {
            let (dx, dy) = (i64::from(to_x) - i64::from(x), i64::from(to_y) - i64::from(y));
            let moved = Point::new(x, y).translate(dx, dy);
            prop_assert_eq!(moved, Point::new(to_x, to_y));
            prop_assert_eq!(moved.translate(-dx, -dy), Point::new(x, y));
        }
    }
}
