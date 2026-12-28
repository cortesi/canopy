//! Check content against the final composed frame. Only a gallery or a
//! test needs roles for a whole screen. Ordinary painting records none.

use std::result;

use itty_protocol::{Arms, Direction, Junction, SnappedBand};

use super::Canopy;
use crate::{
    Invalidation,
    core::{
        frame_session::REFERENCE_PITCH,
        termbuf::{FrameObservations, TermBuf},
    },
    error::{Error, Result},
    geom::Point,
    runtime::FrameContent,
};

impl Canopy {
    /// Collect content and decoration roles for clearance checks on later
    /// paints. A headless script checks each capture while this is active.
    pub fn set_frame_audit(&mut self, active: bool) {
        if self.core.frame_audit != active {
            self.core.frame_audit = active;
            self.core.invalidate(Invalidation::Paint);
        }
    }

    /// Check the last published frame without triggering another paint.
    /// Enable the audit before painting. Coordinates in errors are zero-based.
    pub fn check_frame_clearance(&self) -> Result<()> {
        let buf = self
            .published_buf()
            .ok_or_else(|| Error::Invalid("no published frame".into()))?;
        let roles = buf
            .observations()
            .filter(|_| self.core.frame_audit)
            .ok_or_else(|| {
                Error::Invalid("enable the frame audit and paint before checking clearance".into())
            })?;
        let pitch = self.frame_features().pitch.unwrap_or(REFERENCE_PITCH);
        let audit = Audit { buf, roles, pitch };
        for (index, rule) in buf.frame_rules() {
            let at = audit.point(index);
            audit.check_ends(
                at,
                rule.directions()
                    .ok_or_else(|| audit.failure(at, "invalid junction arms"))?,
            )?;
            let content = buf.frame_content(at).unwrap_or_default();
            if let Err(reason) = check_band(rule, pitch, content) {
                return Err(audit.failure(at, reason));
            }
        }
        for (&index, &arms) in &roles.glyphs {
            audit.check_ends(audit.point(index), arms)?;
        }
        Ok(())
    }
}

/// One physical frame and the origin of its visible cells.
struct Audit<'a> {
    /// Published screen cells.
    buf: &'a TermBuf,
    /// Decoration and retained backdrop classifications.
    roles: &'a FrameObservations,
    /// Column width and row height in pixels.
    pitch: (u16, u16),
}

impl Audit<'_> {
    /// Translate a row-major index to grid coordinates.
    fn point(&self, index: usize) -> Point {
        let width = self.buf.size.w as usize;
        Point::new((index % width) as u32, (index / width) as u32)
    }

    /// Include the exact geometry for reproduction.
    fn failure(&self, at: Point, reason: &str) -> Error {
        Error::Invalid(format!(
            "frame clearance at ({}, {}) on {}x{} cells, pitch {}x{}: {reason}",
            at.x, at.y, self.buf.size.w, self.buf.size.h, self.pitch.0, self.pitch.1
        ))
    }

    /// An exposed arm reaches its cell boundary. Never follow it through
    /// a clip or around a row. Retained backdrop text has its own gap.
    fn check_ends(&self, at: Point, arms: Arms) -> Result<()> {
        for direction in Direction::ALL {
            if !arms.contains(direction) {
                continue;
            }
            let (dx, dy) = match direction {
                Direction::Left => (-1, 0),
                Direction::Right => (1, 0),
                Direction::Up => (0, -1),
                Direction::Down => (0, 1),
            };
            let (Some(x), Some(y)) = (at.x.checked_add_signed(dx), at.y.checked_add_signed(dy))
            else {
                continue;
            };
            let Some(content) = self.buf.frame_content(Point::new(x, y)) else {
                continue;
            };
            let next = (y * self.buf.size.w + x) as usize;
            if !self.roles.overlay.contains_key(&next) && lettering(content) {
                return Err(self.failure(at, &format!("arm meets {content:?} at ({x}, {y})")));
            }
        }
        Ok(())
    }
}

/// Cells that must remain clear of line endpoints.
fn lettering(content: FrameContent) -> bool {
    matches!(
        content,
        FrameContent::Text
            | FrameContent::Continuation
            | FrameContent::Icon
            | FrameContent::Caption
    )
}

/// Check both margins even if the neighbor is blank. The same placement
/// must still work when the next paint puts text there.
fn check_band(
    rule: &Junction,
    pitch: (u16, u16),
    content: FrameContent,
) -> result::Result<(), &'static str> {
    let (column, row) = (i32::from(pitch.0), i32::from(pitch.1));
    let [width, height] = rule.band_thicknesses(column);
    let arms = rule.directions().ok_or("invalid junction arms")?;
    let horizontal = arms.contains(Direction::Left) || arms.contains(Direction::Right);
    let vertical = arms.contains(Direction::Up) || arms.contains(Direction::Down);
    if lettering(content) && (!horizontal || content == FrameContent::Icon || rule.gap.is_none()) {
        return Err("content under a rule without a text gap");
    }
    if content == FrameContent::Picture && rule.gap.is_some() {
        return Err("unexpected text gap over an image");
    }
    for (is_bar, present, span, position, thickness) in [
        (true, horizontal, row, rule.y, height),
        (false, vertical, column, rule.x, width),
    ] {
        if !present {
            continue;
        }
        let start = SnappedBand::new(span, thickness, position)
            .ok_or("stroke exceeds cell")?
            .start;
        if start == 0 || start + thickness >= span {
            return Err("stroke has no clearance on one side");
        }
        if is_bar && lettering(content) {
            // An elbow or T can have the same exposed strip as the rest
            // of the bar. A stem facing the exterior interrupts that strip.
            let [nw, ne, se, sw] = rule.fills;
            let exposed = match (nw, ne, se, sw) {
                (None, None, _, _) if !arms.contains(Direction::Up) => start,
                (_, _, None, None) if !arms.contains(Direction::Down) => span - start - thickness,
                _ => return Err("no uninterrupted exterior for text"),
            };
            if exposed <= thickness {
                return Err("exterior cannot fit text and its full gap");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use itty_protocol::{Layer, Outside, Style};

    use super::*;
    use crate::{
        geom::{Line, Rect, Size},
        render::EdgeRole,
        style::{AttrSet, Color, ResolvedStyle},
    };

    fn check_end(buf: &TermBuf, x: u32, arms: Arms) -> Result<()> {
        Audit {
            buf,
            roles: buf.observations().unwrap(),
            pitch: (17, 37),
        }
        .check_ends(Point::new(x, 0), arms)
    }

    #[test]
    fn ends_respect_roles_wide_spans_icons_and_clips() -> Result<()> {
        let style = ResolvedStyle::new(Color::White, Color::Black, AttrSet::default());
        let mut buf = TermBuf::new(Size::new(6, 2), ' ', style)?;
        buf.observe_frames(None, true);
        buf.text(&style, Line::new(0, 0, 6), "─A 界─")?;
        buf.observe_caption(Rect::new(1, 0, 1, 1), None, "separate", "separate");
        assert!(
            check_end(&buf, 0, Arms::RIGHT)
                .unwrap_err()
                .to_string()
                .contains("Caption")
        );
        assert!(
            check_end(&buf, 5, Arms::LEFT)
                .unwrap_err()
                .to_string()
                .contains("Continuation")
        );
        check_end(&buf, 5, Arms::RIGHT)?;
        // A box-drawing character in prose counts as text until its painter
        // identifies it as decoration.
        assert!(check_end(&buf, 1, Arms::LEFT).is_err());
        buf.observe_glyphs(Rect::new(0, 0, 1, 1), Arms::LEFT_RIGHT, EdgeRole::Frame);
        check_end(&buf, 1, Arms::LEFT)?;
        buf.put_placeholder(Point::new(2, 0), '\u{305}', '\u{305}', style)?;
        buf.set_icon_text(Point::new(2, 0), 1, "label");
        assert!(
            check_end(&buf, 1, Arms::RIGHT)
                .unwrap_err()
                .to_string()
                .contains("Icon")
        );
        buf.put(Point::new(2, 0), ' ', style)?;
        check_end(&buf, 1, Arms::RIGHT)
    }

    #[test]
    fn a_backdrop_needs_the_full_text_gap_but_an_image_does_not() {
        let pitch = (17, 37);
        let panel = Some(Outside::Default);
        let mut rule = Junction {
            arms: 768,
            overlay_fills: true,
            gap: panel,
            span: None,
            stem_width: None,
            arm_colors: [None; 4],
            x: 128,
            y: 128,
            width: 24,
            style: Style::Solid,
            color: itty_protocol::Color::Foreground,
            layer: Layer::Above,
            radius: 0,
            fills: [None, None, panel, panel],
        };
        assert!(check_band(&rule, pitch, FrameContent::Text).is_ok());
        for arms in [Arms::RIGHT_DOWN, Arms::LEFT_RIGHT_DOWN] {
            let mut top = rule;
            top.arms = arms.bits();
            if arms.is_elbow() {
                top.fills[itty_protocol::Quadrant::SouthWest.index()] = None;
            }
            assert!(check_band(&top, pitch, FrameContent::Text).is_ok());
        }
        assert!(check_band(&rule, pitch, FrameContent::Icon).is_err());
        rule.y = 15;
        assert!(check_band(&rule, pitch, FrameContent::Continuation).is_err());
        rule.gap = None;
        assert!(check_band(&rule, pitch, FrameContent::Picture).is_ok());
        rule.y = 128;
        assert!(check_band(&rule, pitch, FrameContent::Text).is_err());
        for pos in [0, 256] {
            rule.y = pos;
            assert!(check_band(&rule, pitch, FrameContent::Blank).is_err());
        }
    }
}
