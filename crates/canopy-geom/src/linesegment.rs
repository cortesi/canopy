/// A half-open, directionless one-dimensional line segment.
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub struct LineSegment {
    /// The offset of this extent.
    pub off: u32,
    /// The length of this extent.
    pub len: u32,
}

impl LineSegment {
    /// The exclusive far edge of the extent using widened arithmetic.
    pub(crate) fn end(&self) -> u64 {
        u64::from(self.off) + u64::from(self.len)
    }

    /// Does other lie completely within this extent.
    pub fn contains(&self, other: Self) -> bool {
        self.off <= other.off && self.end() >= other.end()
    }

    /// Return the intersection between this line segment and other. The line
    /// segment returned will always have a non-zero length.
    pub(crate) fn intersection(&self, other: Self) -> Option<Self> {
        let off = self.off.max(other.off);
        let end = self.end().min(other.end());
        let len = end.checked_sub(u64::from(off)).filter(|len| *len > 0)?;
        Some(Self {
            off,
            len: u32::try_from(len).expect("an intersection is no longer than either segment"),
        })
    }

    /// Split this extent into (pre, active, post) extents, based on the
    /// position of a window within a view. The main use for this function is
    /// computation of the active indicator size and position in a scrollbar.
    ///
    /// Both ends of the active extent round to the nearest cell, so its
    /// position is never more than half a cell from the true proportion and
    /// the thumb moves near the midpoint of a cell instead of sticking at its
    /// start. The active extent keeps at least one cell, so a thumb stays
    /// visible and grabbable in a long document, and a track is never
    /// overrun.
    ///
    /// Returns `None` when the window is empty or lies outside the view.
    pub fn split_active(&self, window: Self, view: Self) -> Option<(Self, Self, Self)> {
        if window.len == 0 || !view.contains(window) {
            return None;
        }
        let track_len = u64::from(self.len);
        let view_len = u64::from(view.len);
        let leading = u64::from(window.off - view.off);
        let active = nearest(track_len * u64::from(window.len), view_len)
            .max(1)
            .min(track_len);
        let pre = nearest(track_len * leading, view_len).min(track_len - active);
        let post = track_len - pre - active;
        let pre = u32::try_from(pre).unwrap_or(u32::MAX);
        let active = u32::try_from(active).unwrap_or(u32::MAX);
        let post = u32::try_from(post).unwrap_or(u32::MAX);
        let active_off = self.off.saturating_add(pre);
        let post_off = active_off.saturating_add(active);

        Some((
            Self {
                off: self.off,
                len: pre,
            },
            Self {
                off: active_off,
                len: active,
            },
            Self {
                off: post_off,
                len: post,
            },
        ))
    }
}

/// Round `numerator / denominator` to the nearest integer, halves up.
fn nearest(numerator: u64, denominator: u64) -> u64 {
    let quotient = numerator / denominator;
    let remainder = numerator % denominator;
    quotient + u64::from(remainder * 2 >= denominator)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn segment_strategy() -> impl Strategy<Value = LineSegment> {
        (0u32..200, 0u32..100).prop_map(|(off, len)| LineSegment { off, len })
    }

    #[test]
    fn end() {
        let s = LineSegment { off: 5, len: 5 };
        assert_eq!(s.end(), 10);
    }

    #[test]
    fn end_widens() {
        let s = LineSegment {
            off: u32::MAX - 1,
            len: 10,
        };
        assert_eq!(s.end(), u64::from(u32::MAX) + 9);
    }

    proptest! {
        #[test]
        fn intersection_is_commutative_and_contained(a in segment_strategy(), b in segment_strategy()) {
            let ab = a.intersection(b);
            let ba = b.intersection(a);
            prop_assert_eq!(ab, ba);
            if let Some(intersection) = ab {
                prop_assert!(a.contains(intersection));
                prop_assert!(b.contains(intersection));
                prop_assert!(intersection.len > 0);
            }
        }

    }

    #[test]
    fn intersect() {
        let l = LineSegment { off: 5, len: 5 };

        assert_eq!(
            l.intersection(LineSegment { off: 6, len: 2 }),
            Some(LineSegment { off: 6, len: 2 })
        );
        assert_eq!(l.intersection(LineSegment { off: 1, len: 10 }), Some(l));
        assert_eq!(
            l.intersection(LineSegment { off: 6, len: 8 }),
            Some(LineSegment { off: 6, len: 4 })
        );
        assert_eq!(
            l.intersection(LineSegment { off: 0, len: 8 }),
            Some(LineSegment { off: 5, len: 3 })
        );
        assert_eq!(l.intersection(l), Some(l));
        assert_eq!(l.intersection(LineSegment { off: 0, len: 2 }), None);
        assert_eq!(l.intersection(LineSegment { off: 10, len: 2 }), None);
        assert_eq!(l.intersection(LineSegment { off: 5, len: 0 }), None);
        assert_eq!(l.intersection(LineSegment { off: 0, len: 5 }), None);
    }

    #[test]
    fn intersect_widens() {
        let far = LineSegment {
            off: u32::MAX - 1,
            len: u32::MAX,
        };
        let whole = LineSegment {
            off: 0,
            len: u32::MAX,
        };
        assert_eq!(far.intersection(far), Some(far));
        assert_eq!(
            far.intersection(whole),
            Some(LineSegment {
                off: u32::MAX - 1,
                len: 1,
            })
        );
        assert_eq!(
            far.intersection(LineSegment {
                off: u32::MAX,
                len: 10,
            }),
            Some(LineSegment {
                off: u32::MAX,
                len: 10,
            })
        );
        assert_eq!(
            whole.intersection(LineSegment {
                off: u32::MAX,
                len: 1,
            }),
            None
        );
    }

    #[test]
    fn contains() {
        let v = LineSegment { off: 1, len: 3 };
        assert!(v.contains(LineSegment { off: 1, len: 3 }));
        assert!(!v.contains(LineSegment { off: 1, len: 4 }));
        assert!(!v.contains(LineSegment { off: 2, len: 3 }));
        assert!(!v.contains(LineSegment { off: 0, len: 2 }));
    }

    #[test]
    fn split_active() {
        let v = LineSegment { off: 10, len: 10 };
        assert_eq!(
            v.split_active(
                LineSegment { off: 100, len: 50 },
                LineSegment { off: 100, len: 100 }
            )
            .unwrap(),
            (
                LineSegment { off: 10, len: 0 },
                LineSegment { off: 10, len: 5 },
                LineSegment { off: 15, len: 5 },
            )
        );
        assert_eq!(
            v.split_active(
                LineSegment { off: 150, len: 50 },
                LineSegment { off: 100, len: 100 }
            )
            .unwrap(),
            (
                LineSegment { off: 10, len: 5 },
                LineSegment { off: 15, len: 5 },
                LineSegment { off: 20, len: 0 },
            )
        );
        assert_eq!(
            v.split_active(
                LineSegment { off: 130, len: 40 },
                LineSegment { off: 100, len: 100 }
            )
            .unwrap(),
            (
                LineSegment { off: 10, len: 3 },
                LineSegment { off: 13, len: 4 },
                LineSegment { off: 17, len: 3 },
            )
        );
        assert_eq!(
            v.split_active(
                LineSegment { off: 100, len: 100 },
                LineSegment { off: 100, len: 100 }
            )
            .unwrap(),
            (
                LineSegment { off: 10, len: 0 },
                LineSegment { off: 10, len: 10 },
                LineSegment { off: 20, len: 0 },
            )
        );
    }

    #[test]
    fn split_active_keeps_a_thumb_that_rounds_to_zero_at_one_cell() {
        let track = LineSegment { off: 0, len: 10 };
        let view = LineSegment { off: 0, len: 1000 };
        // A window of 1 in 1000 is 0.01 cells of a 10 cell track.
        let at = |off| track.split_active(LineSegment { off, len: 1 }, view);
        assert_eq!(
            at(0).unwrap(),
            (
                LineSegment { off: 0, len: 0 },
                LineSegment { off: 0, len: 1 },
                LineSegment { off: 1, len: 9 },
            )
        );
        assert_eq!(
            at(999).unwrap(),
            (
                LineSegment { off: 0, len: 9 },
                LineSegment { off: 9, len: 1 },
                LineSegment { off: 10, len: 0 },
            )
        );
    }

    #[test]
    fn split_active_handles_extreme_extents() {
        let track = LineSegment {
            off: u32::MAX - 1,
            len: u32::MAX,
        };
        let (pre, active, post) = track
            .split_active(
                LineSegment {
                    off: u32::MAX - 1,
                    len: 1,
                },
                LineSegment {
                    off: 0,
                    len: u32::MAX,
                },
            )
            .unwrap();
        assert_eq!(pre.len, u32::MAX - 1);
        assert_eq!(active.len, 1);
        assert_eq!(post.len, 0);
        assert_eq!(
            pre.len.saturating_add(active.len).saturating_add(post.len),
            track.len
        );
    }

    #[test]
    fn split_active_has_no_answer_without_a_window_in_the_view() {
        let track = LineSegment { off: 0, len: 10 };
        let view = LineSegment { off: 5, len: 20 };
        for (off, len) in [(5, 0), (4, 5), (20, 6), (30, 1)] {
            assert_eq!(track.split_active(LineSegment { off, len }, view), None);
        }
    }
}
