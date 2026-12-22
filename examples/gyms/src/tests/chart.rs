use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration, Instant},
};

use canopy::{
    Register,
    error::Result,
    geom::{Point, Size},
    testing::{ManualClock, harness::Harness},
};
use canopy_widgets::{BigFace, BigSize, BigText, Root};

use super::{Mount, root_harness};
use crate::{
    chart::{ChartGym, LADDER_SAMPLE, binding_setup},
    demo_canopy,
};

/// Time of one step of the gym's live data.
const STEP: Duration = Duration::from_millis(100);

/// Returns a harness of the chart gym at `width` × `height`.
fn chartgym(width: u32, height: u32) -> Result<Harness> {
    root_harness(
        ChartGym::new(),
        |builder| binding_setup(builder.configure(ChartGym::register)),
        Size::new(width, height),
        Mount::Wrap,
    )
}

/// Returns a harness of the chart gym whose time moves only when the test
/// moves it, and the clock that moves it.
fn clocked(width: u32, height: u32) -> Result<(Harness, Arc<ManualClock>)> {
    let clock = Arc::new(ManualClock::new());
    let mut canopy = binding_setup(demo_canopy().configure(ChartGym::register))
        .assemble(|canopy| {
            Root::new().install(canopy, ChartGym::new())?;
            Ok(())
        })
        .build()?;
    canopy.set_clock_for_testing(Arc::clone(&clock))?;
    let mut harness = Harness::from_canopy(canopy, Size::new(width, height))?;
    harness.render()?;
    Ok((harness, clock))
}

/// Moves the clock on `steps` steps, and runs the turns that each step makes
/// due.
fn step(harness: &mut Harness, clock: &ManualClock, steps: u32) -> Result<()> {
    for _ in 0..steps {
        clock.advance(STEP)?;
        // Run one more turn after the first, within a short window. On a
        // loaded host the first turn can outlast the window, which also
        // settles the step.
        let window = Duration::from_millis(50);
        let closes = Instant::now() + window;
        let mut checks = 0;
        harness.wait_until(window, |_| {
            checks += 1;
            Ok(checks > 1 || Instant::now() >= closes)
        })?;
    }
    harness.render()
}

/// Shows page `index` of the gym and renders it.
fn show_page(harness: &mut Harness, index: usize) -> Result<()> {
    harness.script(&format!("chart_gym.show_page({index})"))?;
    harness.render()
}

/// Sends one key and renders.
fn press(harness: &mut Harness, key: &str) -> Result<()> {
    harness.script(&format!("canopy.send_key('{key}')"))?;
    harness.render()
}

#[test]
fn the_widgets_page_shows_tiles_sparklines_and_meters() -> Result<()> {
    let harness = chartgym(110, 44)?;
    let text = harness.screen();
    for part in [
        "chart gym · default dark · live",
        "widgets",
        "tokens",
        "cache hit",
        "output",
        "context",
        "sparklines",
        "meters",
        "gradient",
    ] {
        assert!(text.contains(part), "{part} is on screen:\n{text}");
    }
    let row = harness.locate("bars, gaps").expect("the caption").tl.y;
    let gaps = &harness.tbuf().lines()[row as usize];
    assert!(gaps.contains('·'), "the sparkline shows its gaps: {gaps}");
    Ok(())
}

#[test]
fn the_text_page_draws_the_ladder() -> Result<()> {
    let mut harness = chartgym(110, 44)?;
    show_page(&mut harness, 1)?;
    let text = harness.screen();
    // The page opens on the bold ladder, smallest first.
    for face in [BigFace::Compact, BigFace::Tamzen5x9, BigFace::Tamzen6x12] {
        let sample = BigText::new(LADDER_SAMPLE).with_size(BigSize::Exact { face, scale: 1 });
        let rows = sample.rows_in(Size::new(110, 44));
        assert!(
            rows.iter().all(|row| text.contains(row.as_str())),
            "{face:?} draws in big text:\n{text}"
        );
    }
    Ok(())
}

#[test]
fn the_primitives_page_draws_every_section() -> Result<()> {
    let mut harness = chartgym(110, 44)?;
    show_page(&mut harness, 2)?;
    let lines = harness.tbuf().lines();
    let text = lines.join("\n");
    for heading in ["stacked bars", "eighths", "gradient", "columns", "braille"] {
        assert!(text.contains(heading), "{heading} is on screen:\n{text}");
    }
    let heading = harness.locate("eighths").expect("the heading").tl.y;
    let ramps = &lines[heading as usize + 1];
    assert!(ramps.contains("▏ ▎ ▍ ▌ ▋ ▊ ▉ █"), "{ramps}");
    assert!(ramps.contains("▁ ▂ ▃ ▄ ▅ ▆ ▇ █"), "{ramps}");
    Ok(())
}

#[test]
fn a_composition_bar_shows_three_tints() -> Result<()> {
    let mut harness = chartgym(110, 44)?;
    show_page(&mut harness, 2)?;
    let y = harness.locate("read ").expect("the bar").tl.y;
    let colors = (0..110)
        .filter_map(|x| harness.buf().get(Point { x, y }))
        .filter(|cell| "█▏▎▍▌▋▊▉".contains(cell.ch))
        .flat_map(|cell| [cell.style.fg, cell.style.bg])
        .map(|color| format!("{color:?}"))
        .collect::<BTreeSet<_>>();
    // The parts fill the bar, so no track shows.
    assert_eq!(colors.len(), 3, "read, write, and fresh: {colors:?}");
    Ok(())
}

#[test]
fn a_short_terminal_scrolls_to_the_end_of_each_page() -> Result<()> {
    let mut harness = chartgym(80, 24)?;
    show_page(&mut harness, 1)?;
    assert!(
        !harness.screen().contains("a live clock"),
        "the clock starts below"
    );
    press(&mut harness, "End")?;
    assert!(
        harness.screen().contains("a live clock"),
        "{}",
        harness.screen()
    );
    show_page(&mut harness, 2)?;
    assert!(
        !harness.screen().contains("braille"),
        "the braille line starts below"
    );
    press(&mut harness, "End")?;
    assert!(harness.screen().contains("braille"), "{}", harness.screen());
    Ok(())
}

#[test]
fn the_gym_draws_at_a_small_size() -> Result<()> {
    for (width, height) in [(24, 8), (4, 2)] {
        let mut harness = chartgym(width, height)?;
        for page in 0..3 {
            show_page(&mut harness, page)?;
        }
    }
    Ok(())
}

#[test]
fn the_data_moves_until_the_gym_pauses() -> Result<()> {
    let (mut harness, clock) = clocked(110, 44)?;
    let before = harness.screen();
    step(&mut harness, &clock, 3)?;
    assert_ne!(harness.screen(), before, "the data moves");
    harness.script("chart_gym.toggle_pause()")?;
    harness.render()?;
    let paused = harness.screen();
    assert!(paused.contains("· paused"), "{paused}");
    step(&mut harness, &clock, 5)?;
    assert_eq!(harness.screen(), paused, "a paused gym stands still");
    harness.script("chart_gym.toggle_pause()")?;
    harness.render()?;
    let resumed = harness.screen();
    assert!(resumed.contains("· live"), "{resumed}");
    step(&mut harness, &clock, 3)?;
    assert_ne!(harness.screen(), resumed, "the data moves again");
    Ok(())
}

#[test]
fn muting_fades_every_other_attempt() -> Result<()> {
    let mut harness = chartgym(110, 44)?;
    harness.script("chart_gym.toggle_pause()")?;
    show_page(&mut harness, 2)?;
    // The bottom row of the input columns lies just above the axis, and the
    // columns start where the axis starts.
    let axis = harness.locate("──────────").expect("the axis").tl;
    let (x, y) = (axis.x + 10, axis.y - 1);
    let style = |harness: &Harness, x| harness.buf().get(Point { x, y }).map(|cell| cell.style);
    let before = (style(&harness, x), style(&harness, x + 1));
    harness.script("chart_gym.toggle_mute()")?;
    harness.render()?;
    let after = (style(&harness, x), style(&harness, x + 1));
    let changed = usize::from(before.0 != after.0) + usize::from(before.1 != after.1);
    assert_eq!(
        changed, 1,
        "one of two neighbors fades: {before:?} {after:?}"
    );
    Ok(())
}

#[test]
fn the_columns_page_charts_the_attempts_with_markers_and_the_window() -> Result<()> {
    let mut harness = chartgym(110, 44)?;
    show_page(&mut harness, 3)?;
    let text = harness.screen();
    assert!(text.contains("column chart"), "{text}");
    assert!(text.contains('◆'), "a compaction marker shows:\n{text}");
    assert!(text.contains('✕'), "a failure marker shows:\n{text}");
    assert!(text.contains('┄'), "the context window line shows:\n{text}");
    assert!(text.contains("#"), "the axis labels the attempts:\n{text}");
    assert!(
        text.contains("272k"),
        "the gutter shows the window:\n{text}"
    );
    assert!(
        text.contains("no attempt under the cursor"),
        "the inspector starts empty:\n{text}"
    );
    Ok(())
}

#[test]
fn keys_move_the_cursor_and_the_inspector_follows() -> Result<()> {
    let mut harness = chartgym(110, 44)?;
    show_page(&mut harness, 3)?;
    press(&mut harness, "p")?;
    press(&mut harness, "h")?;
    let first = harness.screen();
    assert!(first.contains("cursor #"), "{first}");
    assert!(first.contains('▲'), "the axis marks the cursor:\n{first}");
    press(&mut harness, "h")?;
    let second = harness.screen();
    assert_ne!(first, second, "the cursor moved");
    press(&mut harness, "[")?;
    let oldest = harness.screen();
    assert!(oldest.contains("cursor #"), "{oldest}");
    press(&mut harness, "L")?;
    let labelled = harness.screen();
    assert!(labelled.contains("cursor #"), "{labelled}");
    assert_ne!(oldest, labelled, "L moves to the next label");
    Ok(())
}

#[test]
fn the_cursor_follows_the_newest_attempt_as_attempts_arrive() -> Result<()> {
    let (mut harness, clock) = clocked(110, 44)?;
    show_page(&mut harness, 3)?;
    press(&mut harness, "]")?;
    let before = harness.screen();
    step(&mut harness, &clock, 4)?;
    let after = harness.screen();
    let line = |text: &str| {
        text.lines()
            .find(|line| line.contains("cursor #"))
            .map(str::to_owned)
    };
    assert!(line(&before).is_some(), "{before}");
    assert_ne!(
        line(&before),
        line(&after),
        "the inspector follows new attempts"
    );
    Ok(())
}

#[test]
fn z_fits_every_attempt_to_the_width_and_names_the_runs() -> Result<()> {
    let mut harness = chartgym(110, 44)?;
    show_page(&mut harness, 3)?;
    press(&mut harness, "p")?;
    press(&mut harness, "z")?;
    press(&mut harness, "h")?;
    let fitted = harness.screen();
    assert!(fitted.contains("fit · cursor #"), "{fitted}");
    assert!(
        fitted.contains('–'),
        "a cell names its run of attempts:\n{fitted}"
    );
    press(&mut harness, "z")?;
    let single = harness.screen();
    let line = single
        .lines()
        .find(|line| line.contains("one a cell · cursor #"))
        .unwrap_or_else(|| panic!("no inspector line:\n{single}"));
    assert!(!line.contains('–'), "one attempt a cell: {line}");
    Ok(())
}
