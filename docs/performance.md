# Performance and responsiveness tracking

Show the result of input in the first frame that can display it. Avoid
decorative fades and timers that postpone feedback or add work to the input
path. When an operation must run in the background, acknowledge the input
immediately and show the result as soon as it arrives.

Canopy tracks frame latency, diff size, widget rendering, and Kitty graphics behavior across three
layers: Criterion microbenchmarks, a release key-to-wire latency profiler, and real-terminal
invariance tests.

## Benchmark targets

Run Criterion microbenchmarks from the repository root:

```console
cargo bench -p canopy --bench core
cargo bench -p canopy-widgets --bench image_view
cargo bench -p canopy-widgets --bench editor
cargo bench -p canopy-widgets --bench rendering
cargo bench -p canopy-widgets --bench keyed
cargo bench -p canopy-markdown
cargo bench -p canopy-mosaic
```

What the key targets cover:

- `canopy::core`: tree layout, style resolution, `TermBuf` diffing, and input dispatch.
- `canopy-widgets::image_view`: Kitty `U=1` panning (`image_view_kitty_pan`), Kitty zooming
  (`image_view_kitty_zoom`), block-mosaic warm and cold renders, and PNG decode/scale stages.
  The Kitty benchmarks assert invariant `(cols, rows, src_width, src_height)`, zero pixel
  re-uploads (`revision`), and zero cell diff writes while panning.
- `canopy-widgets::editor`, `rendering`, `keyed`: text editing, widget painting, and key lookup.

## Key-to-frame latency profiler

`examples/gyms/src/tests/perf.rs` profiles end-to-end key-to-emitted-frame latency on a `200×60`
screen with a deterministic clock. It reports `mean`, `p50`, `p95`, `max`, emit time (all in
microseconds), frame count, average bytes per emitted frame, and startup time (in milliseconds).

Run all scenarios or filter with `GYMS_PERF` and `GYMS_PERF_ROUNDS`:

```console
cargo test --release -p gyms perf -- --ignored --nocapture
GYMS_PERF=help cargo test --release -p gyms perf -- --ignored --nocapture
GYMS_PERF=imgview_kitty,imgview_mosaic cargo test --release -p gyms perf -- --ignored --nocapture
GYMS_PERF=imgview_kitty GYMS_PERF_ROUNDS=5 cargo test --release -p gyms perf -- --ignored --nocapture
```

Watch both latency and `bytes` per frame. For `imgview_kitty`, pan frames should average under
100 bytes on the wire (one Mode 2026 synchronized `a=p,U=1` sequence and zero placeholder cell
rewrites).

## Tracking changes over time

Do not commit raw timing results. Compare baseline and candidate commits on the same idle machine:

```console
git checkout main
cargo bench -p canopy-widgets --bench image_view -- --save-baseline main

git checkout your-branch
cargo bench -p canopy-widgets --bench image_view -- --baseline main
```

For key-to-wire changes, run `GYMS_PERF=... cargo test --release -p gyms perf -- --ignored
--nocapture` on baseline and candidate checkouts under the same power and thermal state, and
compare `p50`, `p95`, `max`, `emit`, and `bytes`.

## Non-negotiable responsiveness invariants

Unit, integration, and real-terminal tests enforce these properties on every `ncode test` run:

- **Invariant Kitty pan crops**: panning a zoomed `ImageView` keeps `(cols, rows, src_width,
  src_height)` constant across every step, including edges, preventing aspect-fit zoom wobble.
- **Zero pixel re-uploads on zoom and pan**: `GraphicId` and `revision` stay unchanged until the
  image buffer itself changes.
- **Zero cell diffs on Kitty pan**: placeholder cells stay identical across pan steps, so
  `TermBuf::write_diff` emits no cell updates.
- **Atomic Mode 2026 frames**: `CrosstermRender` wraps every non-empty visual frame in
  `\x1b[?2026h` … `\x1b[?2026l` and skips empty flushes completely.
- **Immediate modal feedback**: the first synchronized frame contains both the
  dialog and the fully dimmed view. Opening a modal over a static view schedules
  no animation. Check the live terminal output since a snapshot at rest can
  hide intermediate frames.
- **Real-terminal end-to-end checks**: `examples/gyms/tests/terminal.rs` drives real `gyms
  imgview` through `pronk` and asserts zero destination-box or crop wobble across pan keystrokes.

## Adding a new responsiveness regression

When you diagnose a latency spike, redraw flash, or stutter:

1. Reproduce the defect in a unit test or real-terminal test (`canopy-term` / `gyms`) that asserts
   the structural invariant (wire bytes, cell diffs, placement box, or frame count).
2. Add or extend a Criterion benchmark or a `gyms` `perf.rs` scenario so future changes can measure
   the exact hot path and compare baselines.
3. Pair `canopy` measurements with `itty` (`cargo bench -p eguitty-bench`) and `gonsh` (`cargo
   xtask perf`) when the symptom crosses the PTY boundary.
