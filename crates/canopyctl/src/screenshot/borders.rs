//! Reassemble the sparse cell attributes for the same pixel geometry as itty.

use std::collections::HashSet;

use canopy::{
    error::{Error, Result},
    geom::Size,
    render::{BorderRun, RenderLimits, ScreenCapture},
};
use itty_borders::{Paint, Rect, tessellate};
use itty_protocol::{BorderSet, Color, Outside};

use super::{Canvas, capture::Palette};

/// Each captured rule paints its regions, clearance and ink after the
/// backdrop text and image tiles have been drawn.
pub(super) fn draw(
    canvas: &mut Canvas,
    capture: &ScreenCapture,
    w: u32,
    h: u32,
    palette: &Palette,
) -> Result<()> {
    if capture.borders.is_empty() {
        return Ok(());
    }
    RenderLimits::default().cell_count(Size::new(capture.width, capture.height))?;
    let sets = validate(capture)?;
    let cells = capture
        .borders
        .iter()
        .zip(&sets)
        .flat_map(|(run, set)| points(run).map(move |(x, y)| (x, y, set)));
    let boundaries = |count: u32, pitch: u32| {
        (0..=count)
            .map(|i: u32| (i * pitch) as i32)
            .collect::<Vec<_>>()
    };
    tessellate(
        &boundaries(capture.width, w),
        &boundaries(capture.height, h),
        cells,
        |rect| paint(canvas, rect, palette),
    );
    Ok(())
}

/// Physical cells covered by a bounds-checked strip.
fn points(run: &BorderRun) -> impl Iterator<Item = (usize, usize)> {
    (0..run.len).map(move |delta| {
        let (x, y) = if run.vertical {
            (run.x, run.y + delta)
        } else {
            (run.x + delta, run.y)
        };
        (x as usize, y as usize)
    })
}

/// Check bounds before expanding. Share one terminal attribute per strip,
/// and reject a second assignment to any cell.
fn validate(capture: &ScreenCapture) -> Result<Vec<BorderSet>> {
    let mut occupied = HashSet::new();
    let mut sets = Vec::new();
    for run in &capture.borders {
        let room = if run.vertical {
            capture.height.saturating_sub(run.y)
        } else {
            capture.width.saturating_sub(run.x)
        };
        if run.x >= capture.width || run.y >= capture.height || !(1..=room).contains(&run.len) {
            return Err(Error::Invalid("invalid capture border run".into()));
        }
        let node = run.junction();
        if !node.is_valid() {
            return Err(Error::Invalid("invalid capture junction".into()));
        }
        if points(run).any(|point| !occupied.insert(point)) {
            return Err(Error::Invalid("overlapping capture junction".into()));
        }
        sets.push(BorderSet {
            junction: Some(node),
            ..BorderSet::default()
        });
    }
    Ok(sets)
}

/// Both defaults belong to the terminal. The cell's foreground can hold a
/// Kitty image ID and does not determine the color of a stroke.
fn paint(canvas: &mut Canvas, rect: Rect, palette: &Palette) {
    let color = match rect.paint {
        Paint::Outside(outside) | Paint::Overlay(outside) => match outside {
            Outside::Rgb(r, g, b) => [r, g, b],
            Outside::Palette(index) => palette.indexed(index),
            Outside::Default => palette.background(),
        },
        Paint::Stroke(stroke) => match stroke.color {
            Color::Rgb(r, g, b) => [r, g, b],
            Color::Palette(index) => palette.indexed(index),
            Color::Foreground => palette.foreground(),
        },
    };
    for y in rect.y..rect.y + rect.h {
        for x in rect.x..rect.x + rect.w {
            canvas.blend(x, y, color, rect.alpha);
        }
    }
}
