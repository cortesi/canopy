//! The terminal clears decorations on text writes and scrolls them with
//! lines. Compare its predicted state with the new frame only after those
//! operations have run.

use std::{
    collections::{BTreeMap, HashSet},
    hash::Hash,
};

use itty_protocol::{BorderSet, Change, Stroke};

use super::{Scroll, TermBuf};
use crate::{error::Result, geom::Point, render::RenderBackend};

/// Sparse border sets by row-major physical cell index.
pub(super) type BorderGrid = BTreeMap<usize, BorderSet>;

/// Move the previous sets with the line shift, dropping scrolled-off cells.
pub(super) fn predict(prev: &TermBuf, scroll: Option<Scroll>) -> BorderGrid {
    let Some(scroll) = scroll else {
        return prev.borders.clone();
    };
    let width = prev.size.w as usize;
    let rows = scroll.top..=scroll.bottom;
    prev.borders
        .iter()
        .filter_map(|(&index, &set)| {
            let y = (index / width) as u32;
            if !rows.contains(&y) {
                return Some((index, set));
            }
            let shifted = y.checked_add_signed(scroll.shift)?;
            rows.contains(&shifted)
                .then(|| (shifted as usize * width + index % width, set))
        })
        .collect()
}

/// Cells that must be reprinted to clear stored joint attributes. Squaring
/// alone leaves the outside color and radius in terminal storage.
pub(super) fn resets(predicted: &BorderGrid, desired: &BorderGrid) -> Vec<usize> {
    predicted
        .iter()
        .filter_map(|(&index, old)| {
            let new = desired.get(&index);
            let reset = (old.radius.is_some() && new.is_none_or(|set| set.radius.is_none()))
                || (old.outside.is_some() && new.is_none_or(|set| set.outside.is_none()));
            reset.then_some(index)
        })
        .collect()
}

/// Visit each distinct stroke and its combined mask, in segment order.
/// Only return segments that differ from the previous set.
pub(super) fn strokes(set: &BorderSet, old: &BorderSet, mut visit: impl FnMut(Stroke, u16)) {
    let mut seen = 0_u16;
    for (start, &segment) in set.segments.iter().enumerate() {
        let Some(stroke) = segment else {
            continue;
        };
        if seen & (1 << start) != 0 || old.segments[start] == segment {
            continue;
        }
        let mut mask = 0;
        for i in start..set.segments.len() {
            if set.segments[i] == segment && old.segments[i] != segment {
                mask |= 1 << i;
            }
        }
        seen |= mask;
        visit(stroke, mask);
    }
}

/// One horizontal or vertical rectangle operation.
pub(super) struct Strip<T> {
    /// Upper left cell.
    pub start: Point,
    /// Height in cells.
    pub rows: u16,
    /// Width in cells.
    pub cols: u16,
    /// Common operation or capture data.
    pub value: T,
}

/// Coalesce matching cells without crossing a line wrap. Input in row order
/// gives stable output even when several different strokes share a cell.
pub(super) fn strips<T: Hash + Copy + Eq>(
    width: u32,
    cells: Vec<(usize, T)>,
) -> impl Iterator<Item = Strip<T>> {
    let mut pending: HashSet<_> = cells.iter().copied().collect();
    let stride = width as usize;
    cells.into_iter().filter_map(move |(index, value)| {
        if !pending.remove(&(index, value)) {
            return None;
        }
        let x = index % stride;
        let mut cols = 1_u16;
        while cols < u16::MAX
            && x + usize::from(cols) < stride
            && pending.remove(&(index + usize::from(cols), value))
        {
            cols += 1;
        }
        let mut rows = 1_u16;
        if cols == 1 {
            while rows < u16::MAX && pending.remove(&(index + stride * usize::from(rows), value)) {
                rows += 1;
            }
        }
        Some(Strip {
            start: Point::new(x as u32, (index / stride) as u32),
            rows,
            cols,
            value,
        })
    })
}

/// Repair only changed halves and joints, removing stale decorations before
/// installing new ones. Every run uses absolute coordinates.
pub(super) fn repair(
    backend: &mut impl RenderBackend,
    width: u32,
    predicted: &BorderGrid,
    desired: &BorderGrid,
) -> Result<()> {
    if predicted == desired {
        return Ok(());
    }
    let empty = BorderSet::default();
    let mut clears = Vec::new();
    let mut squares = Vec::new();
    let mut sets = Vec::new();
    let mut rounds = Vec::new();
    for (&index, old) in predicted {
        let new = desired.get(&index).unwrap_or(&empty);
        let mut mask = 0;
        for (i, segment) in old.segments.iter().enumerate() {
            if segment.is_some() && new.segments[i].is_none() {
                mask |= 1 << i;
            }
        }
        if mask != 0 {
            clears.push((index, Change::Segments { mask, stroke: None }));
        }
        let mask = old.joints & !new.joints;
        if mask != 0 {
            squares.push((
                index,
                Change::Joints {
                    mask,
                    round: false,
                    radius: None,
                    outside: None,
                },
            ));
        }
    }
    for (&index, new) in desired {
        let old = predicted.get(&index).unwrap_or(&empty);
        strokes(new, old, |stroke, mask| {
            sets.push((
                index,
                Change::Segments {
                    mask,
                    stroke: Some(stroke),
                },
            ));
        });
        let mask = if old.radius != new.radius || old.outside != new.outside {
            new.joints
        } else {
            new.joints & !old.joints
        };
        if mask != 0 {
            rounds.push((
                index,
                Change::Joints {
                    mask,
                    round: true,
                    radius: new.radius,
                    outside: new.outside,
                },
            ));
        }
    }
    for changes in [clears, squares, sets, rounds] {
        for strip in strips(width, changes) {
            backend.border(strip.start, strip.value, strip.rows, strip.cols)?;
        }
    }
    Ok(())
}
