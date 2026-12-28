//! The terminal clears decorations on text writes and scrolls them with
//! lines. Compare its predicted state with the new frame only after those
//! operations have run.

use std::{
    collections::{BTreeMap, HashSet},
    hash::Hash,
};

use itty_protocol::Junction;

use super::{Scroll, TermBuf};
use crate::{error::Result, geom::Point, render::RenderBackend};

/// One rule per decorated physical cell, in row order.
pub(super) type BorderGrid = BTreeMap<usize, Junction>;

/// Omit arm overrides that match the center in this frame. Do this only
/// for output and inspection. Animated colors can diverge on the next tick.
pub(super) fn canonical(mut rule: Junction) -> Junction {
    for arm in &mut rule.arm_colors {
        if *arm == Some(rule.color) {
            *arm = None;
        }
    }
    rule
}

/// Move the previous rules with the line shift, dropping scrolled-off cells.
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
/// gives stable output. Each index occurs at most once.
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

/// Clear removed rules first to release terminal storage, then replace
/// changed rules in full. Neither operation writes the text underneath.
pub(super) fn repair(
    backend: &mut impl RenderBackend,
    width: u32,
    predicted: &BorderGrid,
    desired: &BorderGrid,
) -> Result<()> {
    if predicted == desired {
        return Ok(());
    }
    let removed = predicted
        .keys()
        .filter(|&index| !desired.contains_key(index))
        .map(|&index| (index, ()))
        .collect();
    for strip in strips(width, removed) {
        backend.border(strip.start, None, strip.rows, strip.cols)?;
    }
    let changed = desired
        .iter()
        .filter_map(|(&index, &rule)| {
            let rule = canonical(rule);
            (predicted.get(&index).copied().map(canonical) != Some(rule)).then_some((index, rule))
        })
        .collect();
    for strip in strips(width, changed) {
        backend.border(strip.start, Some(strip.value), strip.rows, strip.cols)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use itty_protocol::{Color, Layer, Style};

    use super::*;
    use crate::backend::crossterm::CrosstermRender;

    #[test]
    fn coincident_arm_colors_share_a_strip_until_their_next_frame() -> Result<()> {
        let rule = Junction {
            arms: 768,
            x: 128,
            y: 128,
            width: 24,
            color: Color::Palette(4),
            style: Style::Solid,
            span: None,
            stem_width: None,
            arm_colors: [None; 4],
            layer: Layer::Above,
            overlay_fills: true,
            gap: None,
            radius: 0,
            fills: [None; 4],
        };
        let mut animated = rule;
        animated.arm_colors[1] = Some(rule.color);
        let mut backend = CrosstermRender::capturing();
        let frame = BorderGrid::from([(0, animated), (1, rule)]);
        repair(&mut backend, 2, &BorderGrid::new(), &frame)?;
        RenderBackend::flush(&mut backend)?;
        assert_eq!(
            backend.capture().bytes,
            b"\x1b[?2026h\x1b[1;1H\x1bP1+bcell-border;junction;768;128;128;24;p4;1;0;cell;cell;cell;cell;1;2;fills=over\x1b\\\x1b[?2026l"
        );
        backend.capture().bytes.clear();
        let uniform = BorderGrid::from([(0, rule), (1, rule)]);
        repair(&mut backend, 2, &uniform, &frame)?;
        RenderBackend::flush(&mut backend)?;
        assert!(backend.capture().bytes.is_empty());
        let mut next = frame.clone();
        next.get_mut(&0).unwrap().color = Color::Palette(5);
        repair(&mut backend, 2, &frame, &next)?;
        RenderBackend::flush(&mut backend)?;
        assert_eq!(
            backend.capture().bytes,
            b"\x1b[?2026h\x1b[1;1H\x1bP1+bcell-border;junction;768;128;128;24;p5;1;0;cell;cell;cell;cell;1;1;right=p4;fills=over\x1b\\\x1b[?2026l"
        );
        Ok(())
    }
}
