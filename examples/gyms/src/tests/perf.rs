//! Input latency profile of the gyms: the time from a key to its emitted
//! frame, turn and emission apart, on a large screen.
//!
//! Run in release with `cargo test --release -p gyms perf -- --ignored
//! --nocapture`. `GYMS_PERF` selects scenarios by name, and `GYMS_PERF_ROUNDS`
//! repeats each script in a fresh app, for a profiler.

use std::{
    collections::{HashMap, HashSet},
    env, iter,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use canopy::{
    error::Result,
    geom::{Point, Size},
    input::{Event, key::Key},
    render::{GraphicPlacement, GraphicsCapabilities, RenderBackend},
    runtime::TurnInput,
    style::ResolvedStyle,
    testing::ManualClock,
};

use crate::Demo;

/// Screen of a large terminal window.
const SCREEN: Size = Size { w: 200, h: 60 };

/// Metadata tracked per uploaded Kitty image by [`Counting`].
#[derive(Clone, Copy, PartialEq, Eq)]
struct TrackedGraphic {
    revision: u64,
    width: u32,
    height: u32,
    cols: u32,
    rows: u32,
    src_x: u32,
    src_y: u32,
    src_width: u32,
    src_height: u32,
}

/// Backend that estimates the bytes a terminal would read, and shifts as
/// the Crossterm backend does.
#[derive(Default)]
struct Counting {
    /// Estimated bytes written: text, Kitty graphics APCs, and the escapes
    /// that position, style, and shift cells.
    bytes: usize,
    /// Bytes accumulated in the current frame for Mode 2026 accounting.
    frame_bytes: usize,
    /// Kitty images currently held by the simulated terminal.
    uploaded: HashMap<u32, TrackedGraphic>,
}

impl RenderBackend for Counting {
    fn reset(&mut self) -> Result<()> {
        self.frame_bytes = 0;
        Ok(())
    }

    fn sync_graphics(&mut self, graphics: &[GraphicPlacement]) -> Result<()> {
        let mut active = HashSet::with_capacity(graphics.len());
        for placement in graphics {
            let id = placement.id.get();
            active.insert(id);
            let existing = self.uploaded.get(&id).copied();
            let needs_upload = existing.is_none_or(|prev| {
                prev.revision != placement.revision
                    || prev.width != placement.width
                    || prev.height != placement.height
            });
            if needs_upload {
                // Estimate zlib+base64 Kitty transmission size (~1/2 of raw
                // RGBA8).
                self.frame_bytes += 64 + placement.rgba.len() / 2;
            }
            let target = TrackedGraphic {
                revision: placement.revision,
                width: placement.width,
                height: placement.height,
                cols: placement.cols,
                rows: placement.rows,
                src_x: placement.src_x,
                src_y: placement.src_y,
                src_width: placement.src_width,
                src_height: placement.src_height,
            };
            if needs_upload || existing != Some(target) {
                // Typical `\x1b_Ga=p,U=1,i=...,c=...,r=...,x=...,y=...,w=...,
                // h=...,q=2\x1b\\`.
                self.frame_bytes += 54;
                self.uploaded.insert(id, target);
            }
        }
        let stale: Vec<u32> = self
            .uploaded
            .keys()
            .copied()
            .filter(|id| !active.contains(id))
            .collect();
        for id in stale {
            self.uploaded.remove(&id);
            self.frame_bytes += 24;
        }
        Ok(())
    }

    fn style(&mut self, _style: &ResolvedStyle) -> Result<()> {
        // A reset, and two true colors.
        self.frame_bytes += 42;
        Ok(())
    }

    fn text(&mut self, _loc: Point, text: &str) -> Result<()> {
        // A cursor move, and the text.
        self.frame_bytes += 8 + text.len();
        Ok(())
    }

    fn supports_char_shift(&self) -> bool {
        true
    }

    fn shift_chars(&mut self, _loc: Point, _count: i32) -> Result<()> {
        self.frame_bytes += 8;
        Ok(())
    }

    fn supports_line_shift(&self) -> bool {
        true
    }

    fn shift_lines(&mut self, _top: u32, _bottom: u32, _count: i32) -> Result<()> {
        self.frame_bytes += 16;
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        if self.frame_bytes > 0 {
            // Mode 2026 BSU + ESU wrapper (`\x1b[?2026h` + `\x1b[?2026l`).
            self.bytes += self.frame_bytes + 16;
            self.frame_bytes = 0;
        }
        Ok(())
    }
}

/// Return the path of a workspace file.
fn workspace_file(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

/// Return `count` copies of each key spec, in order.
fn keys(script: &[(&str, usize)]) -> Vec<Key> {
    script
        .iter()
        .flat_map(|(spec, count)| {
            let key = Key::parse_spec(spec).expect("key spec");
            iter::repeat_n(key, *count)
        })
        .collect()
}

/// Return the scenarios: a name, a demo, graphics capabilities, and the keys
/// to press.
fn scenarios() -> Vec<(&'static str, Demo, GraphicsCapabilities, Vec<Key>)> {
    let source = workspace_file("crates/canopy/src/core/script/base_api.rs");
    let photo = workspace_file(".assets/shyness.jpg");
    let plain = GraphicsCapabilities::default();
    let kitty = GraphicsCapabilities {
        kitty_placeholders: true,
        cell_pixels: Some((18, 38)),
    };
    vec![
        (
            "list",
            Demo::List,
            plain,
            keys(&[("Down", 200), ("PageDown", 20), ("Tab", 6), ("Up", 50)]),
        ),
        ("help", Demo::List, plain, keys(&[("Ctrl+g", 60)])),
        (
            "pager",
            Demo::Pager {
                file: source.clone(),
            },
            plain,
            keys(&[("Down", 200), ("PageDown", 30), ("Right", 20)]),
        ),
        (
            "cedit",
            Demo::Cedit { file: source },
            plain,
            keys(&[("j", 200), ("Ctrl+d", 20), ("i", 1), ("x", 100), ("Esc", 1)]),
        ),
        (
            "markdown",
            Demo::Markdown,
            plain,
            keys(&[("j", 150), ("PageDown", 20), ("k", 50)]),
        ),
        (
            "table",
            Demo::Table,
            plain,
            keys(&[("Down", 150), ("Right", 30), ("PageDown", 10)]),
        ),
        (
            "frame",
            Demo::Frame,
            plain,
            keys(&[("Down", 150), ("Tab", 10)]),
        ),
        (
            "text",
            Demo::Text,
            plain,
            keys(&[("Down", 100), ("Right", 30)]),
        ),
        ("editor", Demo::Editor, plain, keys(&[("i", 1), ("x", 150)])),
        (
            "focus",
            Demo::Focus,
            plain,
            keys(&[("Tab", 60), ("Right", 30)]),
        ),
        (
            "imgview_kitty",
            Demo::Imgview {
                file: photo.clone(),
            },
            kitty,
            keys(&[
                ("i", 5),
                ("l", 40),
                ("h", 40),
                ("j", 20),
                ("k", 20),
                ("o", 3),
            ]),
        ),
        (
            "imgview_mosaic",
            Demo::Imgview { file: photo },
            plain,
            keys(&[("i", 3), ("l", 20), ("h", 20), ("j", 10), ("k", 10)]),
        ),
    ]
}

/// Return the mean, median, 95th percentile, and maximum of `times`, in
/// microseconds.
fn stats(times: &mut [Duration]) -> (f64, f64, f64, f64) {
    times.sort_unstable();
    let micros = |d: Duration| d.as_secs_f64() * 1e6;
    let mean = times.iter().copied().map(micros).sum::<f64>() / times.len() as f64;
    let at = |q: f64| micros(times[((times.len() - 1) as f64 * q) as usize]);
    (mean, at(0.5), at(0.95), at(1.0))
}

#[test]
#[ignore = "a profile for release builds, not a check"]
fn input_latency() -> Result<()> {
    let only = env::var("GYMS_PERF").ok();
    let rounds: usize = env::var("GYMS_PERF_ROUNDS")
        .ok()
        .and_then(|rounds| rounds.parse().ok())
        .unwrap_or(1);
    println!(
        "{:<15} {:>6} {:>9} {:>9} {:>9} {:>9} {:>9} {:>9} {:>8} {:>8}",
        "scenario", "keys", "mean", "p50", "p95", "max", "emit", "frames", "bytes", "start"
    );
    for (name, demo, graphics, script) in scenarios() {
        if only
            .as_deref()
            .is_some_and(|only| !only.split(',').any(|n| n == name))
        {
            continue;
        }
        let mut backend = Counting::default();
        let mut totals = Vec::new();
        let mut emits = Duration::ZERO;
        let mut frames = 0;
        let mut starts = Duration::ZERO;
        // Each round presses the script in a fresh app.
        for _ in 0..rounds {
            let began = Instant::now();
            let mut canopy = demo.build(false)?;
            // A still clock keeps timed work out of the frames, so they
            // repeat.
            canopy.set_clock_for_testing(Arc::new(ManualClock::new()))?;
            canopy.set_graphics(graphics);
            canopy.set_screen_size(SCREEN)?;
            canopy.turn(TurnInput::Prepare)?;
            // Seed backend upload state on the initial frame so per-key byte
            // averages reflect interactive updates rather than initial upload.
            backend.uploaded.clear();
            canopy.emit_for_testing(&mut backend)?;
            backend.bytes = 0;
            starts += began.elapsed();
            for key in &script {
                let began = Instant::now();
                let outcome = canopy.turn(TurnInput::Events(vec![Event::Key(*key)]))?;
                let turned = Instant::now();
                if outcome.frame.is_some() {
                    frames += 1;
                    canopy.emit_for_testing(&mut backend)?;
                }
                let done = Instant::now();
                emits += done - turned;
                totals.push(done - began);
            }
        }
        let presses = totals.len();
        let (mean, p50, p95, max) = stats(&mut totals);
        println!(
            "{name:<15} {presses:>6} {mean:>9.1} {p50:>9.1} {p95:>9.1} {max:>9.1} {:>9.1} {frames:>9} {:>8} {:>8.1}",
            emits.as_secs_f64() * 1e6 / presses as f64,
            backend.bytes / frames.max(1),
            starts.as_secs_f64() * 1e3 / rounds as f64,
        );
    }
    Ok(())
}
