//! Image view benchmarks: a 1024×683 image in a 200×60 view, with a cache
//! that holds, a cache that misses, and a buffer fill of the same area to
//! compare a warm render with; and the two stages that prepare a preview of
//! a 1870×1332 PNG, its decode and its scale.

use std::hint::black_box;

use canopy::{
    CanopyBuilder,
    error::Result as CanopyResult,
    geom::{Point, Rect, Size},
    layout::{LayoutOverride, ScrollDirection},
    render::{GraphicsCapabilities, RenderBackend, TermBuf},
    style::{AttrSet, Color, ResolvedStyle},
    testing::harness::Harness,
};
use canopy_widgets::{DecodedImage, ImageView, ZoomDirection, mosaic::Tier};
use criterion::{Criterion, criterion_group, criterion_main};
use image::{Rgba, RgbaImage};

/// Columns of the view.
const COLS: u32 = 200;
/// Rows of the view.
const ROWS: u32 = 60;

/// A source image with gradients and a hard-edged disc.
fn image() -> RgbaImage {
    RgbaImage::from_fn(1024, 683, |x, y| {
        let (fx, fy) = (x as f32 / 1024.0, y as f32 / 683.0);
        let disc = ((fx - 0.5).powi(2) + (fy - 0.5).powi(2)).sqrt() < 0.3;
        if disc {
            Rgba([230, 90, 60, 255])
        } else {
            Rgba([(fx * 200.0) as u8, (fy * 150.0) as u8, 60, 255])
        }
    })
}

/// A harness with an image view of `tier` at the full size of the view.
fn harness(tier: Tier) -> Harness {
    let view = ImageView::new(&image()).with_tier(tier);
    let mut harness = Harness::builder(view)
        .size(COLS, ROWS)
        .build()
        .expect("harness");
    harness.render().expect("render");
    harness
}

/// Benchmark the decode and the scale of a preview of a screenshot-sized
/// PNG, the stages that a selection of an image waits on.
fn bench_preview(c: &mut Criterion) {
    let directory = tempfile::tempdir().expect("directory");
    let path = directory.path().join("source.png");
    RgbaImage::from_fn(1870, 1332, |x, y| {
        Rgba([(x % 256) as u8, (y % 256) as u8, ((x ^ y) % 256) as u8, 255])
    })
    .save(&path)
    .expect("save");
    c.bench_function("image_preview_decode", |b| {
        b.iter(|| black_box(DecodedImage::read(&path).expect("decode")));
    });
    let bounds = Size::new(1024, 1024);
    c.bench_function("image_preview_scale", |b| {
        b.iter_batched(
            || DecodedImage::read(&path).expect("decode"),
            |decoded| black_box(decoded.scale(bounds).expect("scale")),
            criterion::BatchSize::LargeInput,
        );
    });
}

/// Benchmark renders that hold the cache and renders that miss it.
fn bench(c: &mut Criterion) {
    for tier in [Tier::Blocks, Tier::Full] {
        let mut warm = harness(tier);
        c.bench_function(&format!("image_view_warm_{}", tier.name()), |b| {
            b.iter(|| {
                warm.render().expect("render");
                black_box(warm.buf());
            });
        });
        let mut cold = harness(tier);
        let mut flip = false;
        c.bench_function(&format!("image_view_cold_{}", tier.name()), |b| {
            b.iter(|| {
                // A change of tier misses the cache.
                flip = !flip;
                let next = if flip { Tier::Halves } else { tier };
                cold.with_unique(|view: &mut ImageView, _| {
                    view.set_tier(Some(next));
                    Ok(())
                })
                .expect("view");
                cold.render().expect("render");
                black_box(cold.buf());
            });
        });
    }
    let style = ResolvedStyle::new(Color::White, Color::Black, AttrSet::default());
    let mut buf = TermBuf::new(Size::new(COLS, ROWS), ' ', style).expect("buffer");
    c.bench_function("termbuf_fill_200x60", |b| {
        b.iter(|| {
            for y in 0..ROWS {
                for x in 0..COLS {
                    buf.fill(&style, Rect::new(x, y, 1, 1), '▀').expect("fill");
                }
            }
            black_box(&buf);
        });
    });
}

/// Minimal backend that counts cell text emissions during `TermBuf::emit_diff`.
#[derive(Default)]
struct DiffCounter {
    /// Total UTF-8 bytes emitted via `text`.
    cell_writes: usize,
}

impl RenderBackend for DiffCounter {
    fn style(&mut self, _style: &ResolvedStyle) -> CanopyResult<()> {
        Ok(())
    }

    fn text(&mut self, _loc: Point, text: &str) -> CanopyResult<()> {
        self.cell_writes += text.len();
        Ok(())
    }

    fn flush(&mut self) -> CanopyResult<()> {
        Ok(())
    }
}

/// Build a Kitty-enabled harness with a zoomed 1024×683 image on a 200×60
/// screen using Retina-style 18×38 pixel cells.
fn kitty_harness(zoom_steps: usize) -> Harness {
    let mut canopy = CanopyBuilder::new().build().expect("canopy");
    canopy
        .style_mut()
        .rules()
        .bg("background", Color::Black)
        .apply();
    canopy
        .with_root_context(|ctx| {
            ctx.set_layout_override(ctx.node_id(), LayoutOverride::fill())?;
            let _ = ctx.add_child(ctx.node_id(), ImageView::new(&image()))?;
            Ok(())
        })
        .expect("mount image view");
    canopy.set_graphics(GraphicsCapabilities {
        kitty_placeholders: true,
        cell_pixels: Some((18, 38)),
    });
    let mut harness = Harness::from_canopy(canopy, Size::new(COLS, ROWS)).expect("harness");
    harness.render().expect("initial render");
    harness
        .with_unique(|view: &mut ImageView, ctx| {
            for _ in 0..zoom_steps {
                view.zoom(ctx, ZoomDirection::In)?;
            }
            Ok(())
        })
        .expect("zoom");
    harness.render().expect("zoomed render");
    harness
}

/// Benchmark Kitty native image panning and zooming, enforcing crop-size
/// invariance, zero pixel re-uploads, and zero cell diffs during panning.
fn bench_kitty(c: &mut Criterion) {
    let mut pan = kitty_harness(5);
    let baseline = pan.buf().graphics()[0].clone();
    let mut prev_buf = pan.buf().clone();
    let mut step = 0usize;
    let mut diff_counter = DiffCounter::default();
    c.bench_function("image_view_kitty_pan", |b| {
        b.iter(|| {
            let dir = if (step / 20).is_multiple_of(2) {
                ScrollDirection::Right
            } else {
                ScrollDirection::Left
            };
            step = step.wrapping_add(1);
            pan.with_unique(|view: &mut ImageView, ctx| view.pan(ctx, dir))
                .expect("pan");
            pan.render().expect("render");
            let cur_buf = pan.buf();
            let placement = &cur_buf.graphics()[0];
            assert_eq!(
                (
                    placement.id,
                    placement.revision,
                    placement.cols,
                    placement.rows,
                    placement.src_width,
                    placement.src_height,
                    placement.src_y,
                ),
                (
                    baseline.id,
                    baseline.revision,
                    baseline.cols,
                    baseline.rows,
                    baseline.src_width,
                    baseline.src_height,
                    baseline.src_y,
                ),
                "Kitty horizontal pan must keep placement grid and crop size invariant"
            );
            cur_buf
                .emit_diff(&prev_buf, &mut diff_counter)
                .expect("diff");
            assert_eq!(
                diff_counter.cell_writes, 0,
                "Kitty pan must emit zero placeholder cell diffs"
            );
            prev_buf = cur_buf.clone();
            black_box(placement.src_x)
        });
    });

    let mut zoom = kitty_harness(4);
    let zoom_baseline = zoom.buf().graphics()[0].clone();
    let mut zoom_in = true;
    c.bench_function("image_view_kitty_zoom", |b| {
        b.iter(|| {
            let dir = if zoom_in {
                ZoomDirection::In
            } else {
                ZoomDirection::Out
            };
            zoom_in = !zoom_in;
            zoom.with_unique(|view: &mut ImageView, ctx| view.zoom(ctx, dir))
                .expect("zoom");
            zoom.render().expect("render");
            let placement = &zoom.buf().graphics()[0];
            assert_eq!(placement.id, zoom_baseline.id);
            assert_eq!(
                placement.revision, zoom_baseline.revision,
                "Kitty zoom must never re-upload pixel data"
            );
            black_box((placement.src_width, placement.src_height))
        });
    });
}

criterion_group! {
    name = benches;
    config = Criterion::default().sample_size(10);
    targets = bench, bench_kitty, bench_preview
}
criterion_main!(benches);
