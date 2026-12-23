//! Keyed child reconciliation benchmarks for canopy-widgets.

use std::{hint::black_box, ops::Range, time::Duration};

use canopy::{Canopy, CanopyBuilder, TypedId, ViewContext, Widget, error::Result};
use canopy_widgets::{KeyedChildren, List, Selectable};
use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group, criterion_main};

/// Leaf row with no behavior.
struct Row;

impl Widget for Row {
    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }
}

impl Selectable for Row {
    fn set_selected(&mut self, _selected: bool) {}
}

/// Build an app around a list with one row for each key, whose selected row has
/// the focus.
fn build_list(keys: Range<usize>) -> Result<(Canopy, TypedId<List<Row, usize>>)> {
    let mut app = CanopyBuilder::new().build()?;
    let list = app.with_root_context(|ctx| {
        let list = ctx.add_child(ctx.node_id(), List::new())?;
        ctx.set_focus(list)?;
        Ok(list)
    })?;
    set_rows(&mut app, list, keys)?;
    Ok((app, list))
}

/// Give the list one row for each key, from inside a callback of the list.
fn set_rows(app: &mut Canopy, list: TypedId<List<Row, usize>>, keys: Range<usize>) -> Result<()> {
    app.with_root_context(|ctx| {
        ctx.with_widget_mut(list, |list: &mut List<Row, usize>, ctx| {
            list.reconcile(ctx, keys, |_| Ok(Row), |_, _, _| Ok(()))
                .map(drop)
        })
    })
}

/// Benchmark stable and rolling key sets against an existing 1,000-row tree.
fn bench_keyed_reconciliation(c: &mut Criterion) {
    for (name, step) in [
        ("keyed_reconcile_unchanged_1000", 0),
        ("keyed_reconcile_rolling_1000", 1),
    ] {
        let mut app = CanopyBuilder::new()
            .build()
            .expect("an empty application builds");
        let mut items = KeyedChildren::<usize, Row>::new();
        app.with_root_context(|ctx| items.reconcile(ctx, 0..1_000, |_| Ok(Row), |_, _, _| Ok(())))
            .expect("keyed benchmark tree should build");
        let mut start = 0;
        c.bench_function(name, |b| {
            b.iter(|| {
                start += step;
                app.with_root_context(|ctx| {
                    items.reconcile(
                        ctx,
                        black_box(start..start + 1_000),
                        |_| Ok(Row),
                        |_, _, _| Ok(()),
                    )
                })
                .expect("keyed reconciliation should succeed")
            });
        });
    }
}

/// Benchmark filling, emptying, and replacing the rows of a focused list.
fn bench_list_rows(c: &mut Criterion) {
    let mut group = c.benchmark_group("list");
    group
        .sample_size(10)
        .warm_up_time(Duration::from_millis(500))
        .measurement_time(Duration::from_secs(2));
    for count in [250, 1_000, 2_000] {
        for (name, before, after) in [
            ("fill", 0..0, 0..count),
            ("empty", 0..count, 0..0),
            ("replace", 0..count, count..2 * count),
        ] {
            group.bench_function(BenchmarkId::new(name, count), |b| {
                b.iter_batched(
                    || build_list(before.clone()).expect("list benchmark tree should build"),
                    |(mut app, list)| {
                        set_rows(&mut app, list, black_box(after.clone()))
                            .expect("list reconciliation should succeed");
                        app
                    },
                    BatchSize::PerIteration,
                );
            });
        }
    }
    group.finish();
}

criterion_group!(benches, bench_keyed_reconciliation, bench_list_rows);
criterion_main!(benches);
