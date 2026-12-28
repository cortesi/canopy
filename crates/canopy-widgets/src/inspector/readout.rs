//! A snapshot of Canopy's intended frame, independent of later log updates.

use std::{
    sync::{
        Arc,
        mpsc::{Receiver, TryRecvError},
    },
    time::Duration,
};

use canopy::{
    Context, NodeId, ViewContext, Widget,
    error::Result,
    geom::Point,
    layout::Layout,
    render::{Direction, Quadrant, Render, SnappedBand},
    runtime::{FrameCell, FrameSession},
};

/// A trace belongs to the successful paint that preceded this readout.
#[derive(Default)]
pub(super) struct Readout {
    /// Physical cell selected by the user.
    at: Point,
    /// One publication wakes this widget. Reading never schedules another.
    pending: Option<Receiver<Arc<FrameCell>>>,
    /// Keep the text even when further paints invalidate the runtime request.
    rows: Vec<String>,
    /// Show the current session instead of the saved cell.
    session: bool,
}

impl Readout {
    /// Request exactly one paint, leaving the inspector's geometry unchanged.
    pub(super) fn trace(&mut self, ctx: &mut dyn Context, point: Point) -> Result<()> {
        self.pending = Some(ctx.watch_frame_cell(point)?);
        self.at = point;
        Ok(())
    }

    /// Restrict keyboard motion to the visible screen.
    pub(super) fn step(&mut self, ctx: &mut dyn Context, dx: i32, dy: i32) -> Result<()> {
        let size = ctx.view_of(ctx.root_id()).unwrap_or_default().outer.size();
        if size.w == 0 || size.h == 0 {
            return Ok(());
        }
        self.trace(
            ctx,
            Point::new(
                self.at.x.saturating_add_signed(dx).min(size.w - 1),
                self.at.y.saturating_add_signed(dy).min(size.h - 1),
            ),
        )
    }

    /// Switch to the current probe or return to the last frozen trace.
    pub(super) fn cycle(&mut self) {
        self.session = !self.session;
    }
}

impl Widget for Readout {
    fn layout(&self) -> Layout {
        let height = if self.session {
            9
        } else {
            self.rows.len() as u32 + 1
        };
        Layout::fill().fixed_height(height)
    }

    fn poll(&mut self, ctx: &mut dyn Context) -> Result<Option<Duration>> {
        if let Some(rx) = &self.pending {
            self.rows = match rx.try_recv() {
                Ok(sample) => describe(ctx, &sample),
                Err(TryRecvError::Empty) => return Ok(None),
                Err(TryRecvError::Disconnected) => vec!["Trace superseded".into()],
            };
            self.pending = None;
            self.session = false;
        }
        Ok(None)
    }

    fn render(&mut self, r: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let area = ctx.view().view_rect_local();
        if area.is_empty() {
            return Ok(());
        }
        let header = if self.pending.is_some() {
            "Tracing next frame…"
        } else {
            "t Trace  ←→ ⇧↑↓ Move  i Details"
        };
        r.text("frame/title", area.line(0), header)?;
        let details;
        let rows = if self.session {
            details = session_rows(ctx.frame_session());
            &details
        } else {
            &self.rows
        };
        for (i, row) in rows
            .iter()
            .take(area.h.saturating_sub(1) as usize)
            .enumerate()
        {
            r.text("text", area.line(i as u32 + 1), row)?;
        }
        Ok(())
    }
}

/// State what the host reported separately from what the widget requested.
fn session_rows(s: FrameSession) -> Vec<String> {
    let pitch = s
        .pitch
        .map_or_else(|| "unknown".into(), |(w, h)| format!("{w}×{h}"));
    let features = s.features.map_or_else(
        || ["none verified".to_owned(), String::new()],
        |f| {
            let verified = |items: &[(bool, &str)]| {
                items
                    .iter()
                    .filter_map(|&(on, name)| on.then_some(name))
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            [
                verified(&[
                    (f.style, "style"),
                    (f.round, "round"),
                    (f.priority, "priority"),
                    (f.outside, "outer"),
                    (f.radius, "radius"),
                    (f.offset, "offset"),
                ]),
                verified(&[
                    (f.junction, "join"),
                    (f.arm_colors, "arms"),
                    (f.overlay_fills, "fill"),
                    (f.overlay_gap, "gap"),
                    (f.junction_style, "join-style"),
                    (f.wide_junction, "wide"),
                    (f.junction_span, "span"),
                    (f.junction_stem, "stem"),
                ]),
            ]
        },
    );
    vec![
        format!(
            "{:?}  {:?}  {}",
            s.mode,
            s.preference,
            if s.headless { "headless" } else { "live" }
        ),
        format!("Pitch {pitch}  {:?}", s.pitch_source),
        format!("Mouse {:?}  color {}", s.mouse, s.color),
        format!(
            "Kitty {}  {:?}",
            s.graphics.kitty_placeholders, s.graphics_probe
        ),
        format!("Rules {:?}", s.borders_probe),
        features[0].clone(),
        features[1].clone(),
        s.fallback.map_or_else(
            || "Native rules".into(),
            |reason| format!("Fallback {reason:?}"),
        ),
    ]
}

/// Start pixel followed by the stroke thickness.
fn band(b: Option<SnappedBand>) -> String {
    b.map_or_else(|| "–".into(), |b| format!("{}+{}", b.start, b.thickness))
}

/// Resolve node names now, before the app can unmount the issuing widgets.
fn describe(ctx: &dyn ViewContext, cell: &FrameCell) -> Vec<String> {
    let name = |id: Option<NodeId>| {
        id.filter(|&n| ctx.is_attached(n)).map_or_else(
            || "–".into(),
            |n| {
                let path = ctx.path_of(ctx.root_id(), n).to_string();
                path.trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .unwrap_or("")
                    .to_string()
            },
        )
    };
    let mut rows = vec![
        format!(
            "Intent #{}  ({},{})  {:?}{}",
            cell.frame_id.0,
            cell.point.x,
            cell.point.y,
            cell.mode,
            if cell.local_fallback { " local" } else { "" }
        ),
        format!("{:?} over {:?}  {:?}", cell.content, cell.under, cell.text),
    ];
    if let Some(rule) = cell.rule {
        let [nw, ne, se, sw] = Quadrant::ALL.map(|q| {
            rule.fill(q)
                .map_or_else(|| "–".into(), |fill| fill.to_string())
        });
        let arms = Direction::ALL
            .into_iter()
            .zip(["←", "→", "↑", "↓"])
            .filter(|(d, _)| rule.directions().is_some_and(|arms| arms.contains(*d)))
            .map(|(d, glyph)| format!("{glyph}{}", rule.arm_color(d).unwrap_or(rule.color)))
            .collect::<Vec<_>>()
            .join(" ");
        rows.extend([
            format!("{:?}  w{} r{}", rule.style, rule.width, rule.radius),
            arms,
            format!(
                "X {}  Y {}  gap {}px",
                band(cell.vertical),
                band(cell.horizontal),
                cell.gap
            ),
            format!("NW {nw}  NE {ne}"),
            format!("SW {sw}  SE {se}"),
        ]);
    }
    if let Some(clearance) = cell.clearance {
        rows.push(format!("Clearance {clearance}/256"));
    }
    rows.push(format!(
        "Panel {}  hit {}",
        name(cell.panel),
        name(cell.hit)
    ));
    if cell.bar.is_some() || cell.stem.is_some() {
        rows.push(format!("Bar {}  stem {}", name(cell.bar), name(cell.stem)));
        rows.push(format!("{:?}  {:?}", cell.bar_role, cell.stem_role));
    }
    if let Some(c) = &cell.caption {
        rows.push(format!(
            "{} → {}  ({},{}) {}w",
            c.requested, c.effective, c.text.tl.x, c.text.tl.y, c.text.w
        ));
        if let Some(t) = c.tab {
            rows.push(format!(
                "Tab {}–{} on row {}",
                t.tl.x,
                t.right().saturating_sub(1),
                t.tl.y
            ));
        }
    }
    rows.extend(cell.omissions.iter().cloned());
    rows
}

#[cfg(test)]
mod tests {
    use canopy::{CanopyBuilder, Register, geom::Size, testing::harness::Harness};

    use super::*;
    use crate::{Container, Root};

    #[test]
    fn inspector_keeps_the_selected_publication_across_later_paints() -> Result<()> {
        let mut canopy = CanopyBuilder::new().configure(Root::register).build()?;
        Root::new()
            .with_inspector(true)
            .install(&mut canopy, Container::new(Layout::fill()))?;
        let mut h = Harness::from_canopy(canopy, Size::new(96, 24))?;
        h.with_unique(|panel: &mut Readout, c| panel.trace(c, Point::new(2, 4)))?;
        h.render()?;
        h.wait_until(Duration::from_secs(1), |h| {
            Ok(h.locate("Intent #").is_some())
        })?;
        let sample = h.screen();
        assert!(sample.contains("(2,4)"));
        assert!(sample.contains("Blank over Blank"));
        h.with_unique(|panel: &mut Readout, _| {
            panel.cycle();
            Ok(())
        })?;
        h.render()?;
        assert!(h.screen().contains("Pitch 17×37"));
        assert!(h.screen().contains("headless"));
        h.with_unique(|panel: &mut Readout, _| {
            panel.cycle();
            Ok(())
        })?;
        h.render()?;
        assert_eq!(sample, h.screen());
        assert!(
            h.with_unique(|panel: &mut Readout, c| panel.trace(c, Point::new(96, 0)))
                .is_err()
        );
        Ok(())
    }
}
