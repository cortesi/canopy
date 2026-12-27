//! Reassemble the sparse cell attributes for the same pixel geometry as itty.

use std::collections::HashMap;

use canopy::{
    error::{Error, Result},
    geom::Size,
    render::{RenderLimits, ScreenCapture},
    style::Color as Ansi,
};
use itty_borders::{Paint, Rect, tessellate};
use itty_protocol::{BorderSet, Change, Color, Layer, Outside, Placement, Style};

use super::Canvas;

/// Paint background fills immediately. Preserve the order of overlay fills
/// and strokes in the upper layer, which the caller draws after images.
pub(super) fn prepare(
    canvas: &mut Canvas,
    capture: &ScreenCapture,
    w: u32,
    h: u32,
) -> Result<(Vec<Rect>, Vec<Rect>)> {
    if capture.borders.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    RenderLimits::default().cell_count(Size::new(capture.width, capture.height))?;
    let cells = expand(capture)?;
    let boundaries = |count: u32, pitch: u32| {
        (0..=count)
            .map(|i: u32| (i * pitch) as i32)
            .collect::<Vec<_>>()
    };
    let mut below = Vec::new();
    let mut above = Vec::new();
    tessellate(
        &boundaries(capture.width, w),
        &boundaries(capture.height, h),
        cells.iter().map(|(&(x, y), set)| (x, y, set)),
        |rect| match rect.paint {
            Paint::Outside(_) => paint(canvas, rect),
            Paint::Overlay(_) => above.push(rect),
            Paint::Stroke(stroke) => match stroke.layer {
                Layer::Below => below.push(rect),
                Layer::Above => above.push(rect),
            },
        },
    );
    Ok((below, above))
}

/// Combine the segments that different strips contribute to the same cell.
/// A junction occupies its own cell. No run can overwrite another run's
/// attributes, so even malformed captures have at most twelve contributions
/// per physical cell.
fn expand(capture: &ScreenCapture) -> Result<HashMap<(usize, usize), BorderSet>> {
    let mut cells = HashMap::new();
    for run in &capture.borders {
        let room = if run.vertical {
            capture.height.saturating_sub(run.y)
        } else {
            capture.width.saturating_sub(run.x)
        };
        if run.x >= capture.width
            || run.y >= capture.height
            || !(1..=room).contains(&run.len)
            || !(1..=0xfff).contains(&run.mask)
            || !(1..=64).contains(&run.stroke.width)
            || run.stroke.priority > 15
            || run.stroke.offset > 256
            || (run.stroke.offset > 0
                && (run.mask > 255
                    || run.stroke.placement != Placement::Inside
                    || run.stroke.style != Style::Solid))
            || run.radius.is_some_and(|r| !(1..=256).contains(&r))
        {
            return Err(Error::Invalid("invalid capture border run".into()));
        }
        let junction = run.junction();
        if let Some(node) = junction
            && (!node.is_valid()
                || run.joints != 0
                || run.outside.is_some()
                || run.stroke.placement != Placement::Inside
                || run.stroke.style != Style::Solid
                || run.stroke.priority != 0
                || run.stroke.offset != 0)
        {
            return Err(Error::Invalid("invalid capture junction".into()));
        }
        for delta in 0..run.len {
            let (x, y) = if run.vertical {
                (run.x, run.y + delta)
            } else {
                (run.x + delta, run.y)
            };
            let at = (x as usize, y as usize);
            if let Some(node) = junction {
                let set = BorderSet {
                    junction: Some(node),
                    ..BorderSet::default()
                };
                if cells.insert(at, set).is_some() {
                    return Err(Error::Invalid("overlapping capture junction".into()));
                }
                continue;
            }
            let set = cells.entry(at).or_insert_with(|| BorderSet {
                joints: run.joints,
                radius: run.radius,
                outside: run.outside,
                ..BorderSet::default()
            });
            if set.junction.is_some()
                || set.joints != run.joints
                || set.radius != run.radius
                || set.outside != run.outside
                || set
                    .segments
                    .iter()
                    .enumerate()
                    .any(|(i, slot)| slot.is_some() && run.mask & (1 << i) != 0)
            {
                return Err(Error::Invalid("overlapping capture border segments".into()));
            }
            set.apply(Change::Segments {
                mask: run.mask,
                stroke: Some(run.stroke),
            });
        }
    }
    Ok(cells)
}

/// Both defaults belong to the terminal. The cell's foreground can hold a
/// Kitty image ID and does not determine the color of a stroke.
pub(super) fn paint(canvas: &mut Canvas, rect: Rect) {
    let palette = |index| Ansi::AnsiValue(index).rgb().into();
    let color = match rect.paint {
        Paint::Outside(outside) | Paint::Overlay(outside) => match outside {
            Outside::Rgb(r, g, b) => [r, g, b],
            Outside::Palette(index) => palette(index),
            Outside::Default => Ansi::Black.rgb().into(),
        },
        Paint::Stroke(stroke) => match stroke.color {
            Color::Rgb(r, g, b) => [r, g, b],
            Color::Palette(index) => palette(index),
            Color::Foreground => Ansi::White.rgb().into(),
        },
    };
    for y in rect.y..rect.y + rect.h {
        for x in rect.x..rect.x + rect.w {
            canvas.blend(x, y, color, rect.alpha);
        }
    }
}
