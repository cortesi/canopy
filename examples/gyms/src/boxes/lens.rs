//! A magnified 3 × 3 neighborhood copied from one completed frame.

use std::{iter, sync::Arc};

use canopy::{
    ViewContext, Widget,
    error::Result,
    geom::{Line, Point, Rect},
    layout::Layout,
    render::{CapturedJunction, Render},
    runtime::FrameCell,
    style::{Color, Mix, ResolvedStyle},
};
use itty_borders::{Paint, tessellate};
use itty_protocol::{BorderSet, Outside};

/// Nine columns per cell and eight half-blocks per row.
const W: usize = 27;
/// Each screen line shows two pixels.
const H: usize = 24;
/// Downsample before allocating, even when a host advertises a huge pitch.
type Pixels = [[Color; W]; H];

/// The overlay appears after the paint, so it cannot sample its own pixels.
#[derive(Default)]
pub(super) struct Lens {
    /// This remains stable while video plays.
    pub(super) sample: Option<Arc<FrameCell>>,
}

/// Wire colors with a neutral surrogate for terminal defaults.
fn ink(paint: Paint) -> Color {
    match paint {
        Paint::Outside(color) | Paint::Overlay(color) => match color {
            Outside::Rgb(r, g, b) => Color::Rgb { r, g, b },
            Outside::Palette(i) => Color::AnsiValue(i),
            Outside::Default => Color::Black,
        },
        Paint::Stroke(stroke) => match stroke.color {
            itty_protocol::Color::Rgb(r, g, b) => Color::Rgb { r, g, b },
            itty_protocol::Color::Palette(i) => Color::AnsiValue(i),
            itty_protocol::Color::Foreground => Color::White,
        },
    }
}

/// Center the sample even at a corner, with unused neighbors left empty.
fn tiles(cell: &FrameCell) -> impl Iterator<Item = (usize, usize, Option<CapturedJunction>, &str)> {
    iter::once((cell.point, cell.rule, cell.text.as_str()))
        .chain(
            cell.neighbors
                .iter()
                .map(|n| (n.point, n.rule, n.text.as_str())),
        )
        .map(|(p, rule, text)| {
            (
                (p.x + 1 - cell.point.x) as usize,
                (p.y + 1 - cell.point.y) as usize,
                rule,
                text,
            )
        })
}

/// Use itty's projection, including rounded joins, the outside colors and
/// arm-specific strokes. Scale emitted rectangles, preserving thin strokes.
fn simulate(cell: &FrameCell) -> Pixels {
    let mut pixels = [[Color::Black; W]; H];
    for row in &mut pixels[H / 3..2 * H / 3] {
        row[W / 3..2 * W / 3].fill(Color::DarkGrey);
    }
    let rules = tiles(cell)
        .filter_map(|(x, y, rule, _)| {
            Some((
                x,
                y,
                BorderSet {
                    junction: Some(rule?.into()),
                    ..BorderSet::default()
                },
            ))
        })
        .collect::<Vec<_>>();
    let (w, h) = cell.session.pitch.unwrap_or((17, 37));
    let w = i32::from(w.clamp(1, 512));
    let h = i32::from(h.clamp(1, 512));
    let bounds = |p| [0, p, p * 2, p * 3];
    let scale = |start: i32, len: i32, span: i32, max: usize| {
        let span = span as usize * 3;
        let first = (start.max(0) as usize * max / span).min(max);
        let end = ((start + len).max(0) as usize * max)
            .div_ceil(span)
            .min(max);
        first..end
    };
    tessellate(
        &bounds(w),
        &bounds(h),
        rules.iter().map(|(x, y, set)| (*x, *y, set)),
        |p| {
            let color = ink(p.paint);
            for row in &mut pixels[scale(p.y, p.h, h, H)] {
                for pixel in &mut row[scale(p.x, p.w, w, W)] {
                    *pixel = pixel.mix(color, f32::from(p.alpha) / 255.0, Mix::Rgb);
                }
            }
        },
    );
    pixels
}

impl Widget for Lens {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn accept_pointer(&self, _: &dyn ViewContext) -> bool {
        false
    }

    fn render(&mut self, r: &mut Render, c: &dyn ViewContext) -> Result<()> {
        let Some(cell) = &self.sample else {
            return Ok(());
        };
        let view = c.view().view_rect_local();
        let x = if cell.point.x < view.w / 2 {
            view.w.saturating_sub(W as u32 + 2)
        } else {
            0
        };
        let side = W as u32;
        let bottom = H as u32 / 2 + 2;
        r.fill("box/detail", Rect::new(x, 0, side + 2, bottom + 3), ' ')?;
        let line = |y| Line::new(x + 1, y, side);
        r.text(
            "box/detail",
            line(0),
            &format!("Simulated pixels · #{}", cell.frame_id.0),
        )?;
        r.text(
            "box/detail",
            line(1),
            &format!("({}, {}) · {:?}", cell.point.x, cell.point.y, cell.mode),
        )?;
        if cell.session.color {
            let pixels = simulate(cell);
            for (y, pair) in pixels.as_chunks::<2>().0.iter().enumerate() {
                for (col, (&fg, &bg)) in pair[0].iter().zip(&pair[1]).enumerate() {
                    let style = ResolvedStyle::new(fg, bg, Default::default());
                    r.put_cell(style, Point::new(x + 1 + col as u32, 2 + y as u32), '▀')?;
                }
            }
        }
        for (col, row, rule, text) in tiles(cell) {
            let at = Line::new(x + 5 + col as u32 * 9, 4 + row as u32 * 4, 2);
            if rule.is_none() && !text.is_empty() {
                r.text("box/label", at, text)?;
            } else if !cell.session.color
                && let Some(rule) = rule
            {
                r.text(
                    "box/label",
                    Line::new(at.tl.x - 1, at.tl.y, 4),
                    &format!("{:04x}", rule.arms),
                )?;
            }
        }
        r.text(
            "box/detail",
            line(bottom),
            &format!("{:?} over {:?}", cell.content, cell.under),
        )?;
        r.text(
            "box/detail",
            line(bottom + 1),
            &format!("Gap {}px · {:?}", cell.gap, cell.stem_role),
        )?;
        r.text("box/detail", line(bottom + 2), "a d ↑ ↓ move · i close")
    }
}
