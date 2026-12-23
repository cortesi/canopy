//! Core layout, rendering, and terminal buffer benchmarks.

use std::{hint::black_box, time::Duration};

use canopy::{
    Canopy, CanopyBuilder, Context, NodeId, NodeName, ViewContext, Widget,
    commands::CommandTarget,
    derive_commands,
    error::Result,
    geom::{Line, Point, Rect, Size},
    layout::{
        CanvasContext, Direction, Edges, Layout, MeasureConstraints, MeasureOverflow, Measurement,
    },
    render::{Render, RenderBackend, TermBuf},
    runtime::TurnInput,
    style::{AttrSet, Color, ResolvedStyle},
};
use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group, criterion_main};

/// Viewport size used for tree layout and rendering.
const SCREEN: Size = Size { w: 120, h: 40 };
/// Depth used for the synthetic benchmark widget tree.
const TREE_DEPTH: usize = 4;
/// Fanout used for the synthetic benchmark widget tree.
const TREE_FANOUT: usize = 4;
/// Framed listings side by side in the file-browser tree.
const BROWSER_PANES: usize = 3;
/// Rows in each file-browser listing, more than one screen shows.
const BROWSER_ROWS: usize = 60;
/// Row counts of the row edit benchmarks.
const ROW_COUNTS: [usize; 3] = [250, 1_000, 2_000];

/// Widget used to build benchmark trees without depending on example apps.
struct BenchNode {
    /// Stable node name.
    name: NodeName,
    /// Layout returned by the widget.
    layout: Layout,
    /// Optional text rendered by leaf nodes.
    label: Option<&'static str>,
}

impl BenchNode {
    /// Build a container node.
    fn branch(index: usize) -> Self {
        Self {
            name: NodeName::convert(&format!("branch_{index}")),
            layout: Layout::column().gap(1),
            label: None,
        }
    }

    /// Build a leaf node.
    fn leaf(index: usize) -> Self {
        Self {
            name: NodeName::convert(&format!("leaf_{index}")),
            layout: Layout::default().fixed_width(18).fixed_height(1),
            label: Some("leaf \u{754c} \u{1f642}"),
        }
    }
}

impl Widget for BenchNode {
    fn layout(&self) -> Layout {
        self.layout
    }

    fn measure(&self, constraints: MeasureConstraints) -> Measurement {
        if self.label.is_some() {
            constraints.clamp(Size::new(18, 1))
        } else {
            constraints.wrap()
        }
    }

    fn render(&mut self, frame: &mut Render<'_>, _ctx: &dyn ViewContext) -> Result<()> {
        if let Some(label) = self.label {
            frame.text("default", Line::new(0, 0, 18), label)?;
        }
        Ok(())
    }

    fn name(&self) -> NodeName {
        self.name.clone()
    }
}

/// Command target placed after the synthetic tree to exercise full subtree
/// resolution.
struct CommandLeaf;

#[derive_commands]
impl CommandLeaf {
    /// No-op command used to measure target resolution.
    #[command]
    fn resolve(&self, _ctx: &mut dyn Context) {}
}

impl Widget for CommandLeaf {}

/// Render backend that counts output operations without touching a terminal.
#[derive(Default)]
struct CountingBackend {
    /// Number of bytes passed to text output.
    text_bytes: usize,
    /// Number of character shift operations.
    char_shifts: usize,
    /// Number of line shift operations.
    line_shifts: usize,
}

impl RenderBackend for CountingBackend {
    fn style(&mut self, _style: &ResolvedStyle) -> Result<()> {
        Ok(())
    }

    fn text(&mut self, _loc: Point, text: &str) -> Result<()> {
        self.text_bytes += text.len();
        Ok(())
    }

    fn supports_char_shift(&self) -> bool {
        true
    }

    fn shift_chars(&mut self, _loc: Point, _count: i32) -> Result<()> {
        self.char_shifts += 1;
        Ok(())
    }

    fn supports_line_shift(&self) -> bool {
        true
    }

    fn shift_lines(&mut self, _top: u32, _bottom: u32, _count: i32) -> Result<()> {
        self.line_shifts += 1;
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

/// Role of one node in the file-browser benchmark tree.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BrowserRole {
    /// Container that lays out its children.
    Container,
    /// Bordered pane around one listing.
    Pane,
    /// Scrolling listing whose canvas holds every row.
    Listing,
    /// One text cell of a row.
    Cell,
}

/// Widget used to build a tree shaped like a file browser: framed listings
/// of rows, each row holding a name and a size cell.
struct BrowserNode {
    /// Stable node name.
    name: &'static str,
    /// Role that selects layout, canvas, and painting.
    role: BrowserRole,
    /// Layout returned by the widget.
    layout: Layout,
    /// Text painted by a cell.
    text: String,
}

impl BrowserNode {
    /// Build a node with an empty text.
    fn new(name: &'static str, role: BrowserRole, layout: Layout) -> Self {
        Self {
            name,
            role,
            layout,
            text: String::new(),
        }
    }

    /// Build a text cell.
    fn cell(name: &'static str, layout: Layout, text: String) -> Self {
        Self {
            text,
            ..Self::new(name, BrowserRole::Cell, layout)
        }
    }
}

impl Widget for BrowserNode {
    fn layout(&self) -> Layout {
        self.layout
    }

    fn measure(&self, constraints: MeasureConstraints) -> Measurement {
        match self.role {
            BrowserRole::Cell => constraints.clamp(Size::new(self.text.len() as u32, 1)),
            _ => constraints.wrap(),
        }
    }

    fn canvas(&self, view: Size, ctx: &CanvasContext) -> Size {
        if self.role != BrowserRole::Listing {
            return view;
        }
        let height = ctx
            .children()
            .iter()
            .map(|child| child.canvas.h)
            .fold(0u32, u32::saturating_add);
        Size::new(view.w, height.max(view.h))
    }

    fn render(&mut self, frame: &mut Render<'_>, ctx: &dyn ViewContext) -> Result<()> {
        let area = ctx.view().outer_rect_local();
        match self.role {
            BrowserRole::Pane => {
                frame.fill("border", Rect::new(area.tl.x, area.tl.y, area.w, 1), '─')?;
                let bottom = area.tl.y + area.h.saturating_sub(1);
                frame.fill("border", Rect::new(area.tl.x, bottom, area.w, 1), '─')
            }
            BrowserRole::Cell => frame.text("default", Line::new(0, 0, area.w), &self.text),
            BrowserRole::Container | BrowserRole::Listing => Ok(()),
        }
    }

    fn name(&self) -> NodeName {
        NodeName::convert(self.name)
    }
}

/// Build a file-browser tree: framed listings side by side, each listing
/// holding rows of a name and a size cell.
fn build_browser() -> Result<Canopy> {
    let mut app = CanopyBuilder::new().build()?;
    app.with_root_context(|context| {
        let browser: NodeId = context
            .create_detached(BrowserNode::new(
                "browser",
                BrowserRole::Container,
                Layout::fill().direction(Direction::Row),
            ))?
            .into();
        context.set_children(context.node_id(), vec![browser])?;
        let mut panes = Vec::with_capacity(BROWSER_PANES);
        for pane_index in 0..BROWSER_PANES {
            let pane: NodeId = context
                .create_detached(BrowserNode::new(
                    "pane",
                    BrowserRole::Pane,
                    Layout::fill().padding(Edges::all(1)),
                ))?
                .into();
            let listing: NodeId = context
                .create_detached(BrowserNode::new(
                    "listing",
                    BrowserRole::Listing,
                    Layout::fill().overflow_x(MeasureOverflow::Unbounded),
                ))?
                .into();
            let mut rows = Vec::with_capacity(BROWSER_ROWS);
            for row_index in 0..BROWSER_ROWS {
                let row: NodeId = context
                    .create_detached(BrowserNode::new(
                        "row",
                        BrowserRole::Container,
                        Layout::row().flex_horizontal(1).fixed_height(1),
                    ))?
                    .into();
                let name: NodeId = context
                    .create_detached(BrowserNode::cell(
                        "name",
                        Layout::column().flex_horizontal(1).fixed_height(1),
                        format!("entry-{pane_index}-{row_index:03}.rs"),
                    ))?
                    .into();
                let size: NodeId = context
                    .create_detached(BrowserNode::cell(
                        "size",
                        Layout::column().fixed_width(8).fixed_height(1),
                        format!("{}K", row_index * 7),
                    ))?
                    .into();
                context.set_children(row, vec![name, size])?;
                rows.push(row);
            }
            context.set_children(listing, rows)?;
            context.set_children(pane, vec![listing])?;
            panes.push(pane);
        }
        context.set_children(browser, panes)
    })?;
    app.set_screen_size(SCREEN)?;
    app.turn(TurnInput::Prepare)?;
    Ok(app)
}

/// Build a deterministic tree for layout and render benchmarks.
fn build_tree() -> Result<Canopy> {
    let mut app = CanopyBuilder::new().build()?;
    populate_tree(&mut app)?;
    app.set_screen_size(SCREEN)?;
    Ok(app)
}

/// Populate an app with the deterministic benchmark tree and return its top
/// node.
fn populate_tree(app: &mut Canopy) -> Result<NodeId> {
    let mut next_index = 1;
    app.with_root_context(|context| {
        let root_child: NodeId = context.create_detached(BenchNode::branch(0))?.into();
        context.set_children(context.node_id(), vec![root_child])?;
        add_children(context, root_child, TREE_DEPTH, &mut next_index)?;
        Ok(root_child)
    })
}

/// Build a benchmark tree whose command target is visited after the main
/// subtree.
fn build_command_tree() -> Result<Canopy> {
    let mut app = CanopyBuilder::new()
        .configure(|setup| setup.add_commands::<CommandLeaf>())
        .build()?;
    let root_child = populate_tree(&mut app)?;
    app.with_context(root_child, |context| {
        let command_leaf: NodeId = context.create_detached(CommandLeaf)?.into();
        context.attach(root_child, command_leaf)
    })?;
    app.set_screen_size(SCREEN)?;
    Ok(app)
}

/// Add a fixed fanout subtree below `parent`.
fn add_children(
    context: &mut dyn Context,
    parent: NodeId,
    depth: usize,
    next_index: &mut usize,
) -> Result<()> {
    let mut children = Vec::with_capacity(TREE_FANOUT);

    for _ in 0..TREE_FANOUT {
        let index = *next_index;
        *next_index += 1;
        let child = if depth == 1 {
            context.create_detached(BenchNode::leaf(index))
        } else {
            context.create_detached(BenchNode::branch(index))
        }?
        .into();

        if depth > 1 {
            add_children(context, child, depth - 1, next_index)?;
        }

        children.push(child);
    }

    context.set_children(parent, children)
}

/// Build one row of the row edit benchmarks.
fn row() -> BrowserNode {
    BrowserNode::new(
        "row",
        BrowserRole::Container,
        Layout::row().flex_horizontal(1).fixed_height(1),
    )
}

/// Build an app with a column of `count` rows, and return the column and the
/// rows in order.
fn build_rows(count: usize) -> Result<(Canopy, NodeId, Vec<NodeId>)> {
    let mut app = CanopyBuilder::new().build()?;
    let (column, rows) = app.with_root_context(|context| {
        let column = context.add_child(context.node_id(), BenchNode::branch(0))?;
        let rows = (0..count)
            .map(|_| context.create_detached(row()).map(NodeId::from))
            .collect::<Result<Vec<_>>>()?;
        context.set_children(column, rows.clone())?;
        Ok((column.into(), rows))
    })?;
    Ok((app, column, rows))
}

/// Return the solid style used in terminal buffer benchmarks.
fn style() -> ResolvedStyle {
    ResolvedStyle::new(Color::White, Color::Black, AttrSet::default())
}

/// Return a populated terminal buffer for diff benchmarks.
fn filled_buffer() -> TermBuf {
    let style = style();
    let mut buf = TermBuf::new((160, 60), ' ', style).expect("test render target should allocate");
    for y in 0..60 {
        let text = format!("row {y:02} abc \u{754c} \u{1f642}");
        buf.text(&style, Line::new(0, y, 160), &text)
            .expect("test buffer mutation should succeed");
    }
    buf
}

/// Benchmark one layout pass over a large tree, without painting.
fn bench_layout(c: &mut Criterion) {
    c.bench_function("layout_large_tree", |b| {
        let mut app = build_tree().expect("benchmark tree should build");
        app.turn(TurnInput::Prepare)
            .expect("first frame should prepare");
        b.iter(|| {
            app.layout_for_testing().expect("layout should succeed");
        });
    });
}

/// Benchmark the per-turn cost of each invalidation level on a file-browser
/// tree.
///
/// Every poll and mutable callback invalidates layout. The layout turn
/// measures that cost; the paint turn invalidates paint only; the layout pass
/// times layout alone.
fn bench_turn_invalidation(c: &mut Criterion) {
    c.bench_function("browser_turn_layout", |b| {
        let mut app = build_browser().expect("browser tree should build");
        b.iter(|| {
            app.with_root_context(|_| Ok(()))
                .expect("callback should succeed");
            black_box(
                app.turn(TurnInput::Prepare)
                    .expect("turn should succeed")
                    .frame,
            );
        });
    });
    c.bench_function("browser_turn_paint", |b| {
        let mut app = build_browser().expect("browser tree should build");
        b.iter(|| {
            app.style_mut();
            black_box(
                app.turn(TurnInput::Prepare)
                    .expect("turn should succeed")
                    .frame,
            );
        });
    });
    c.bench_function("browser_layout_pass", |b| {
        let mut app = build_browser().expect("browser tree should build");
        b.iter(|| {
            app.layout_for_testing().expect("layout should succeed");
        });
    });
}

/// Benchmark one transactional tree attachment against an established tree.
fn bench_tree_edit(c: &mut Criterion) {
    c.bench_function("tree_edit_attach", |b| {
        b.iter_batched(
            || {
                let mut app = build_tree().expect("benchmark tree should build");
                let child = app
                    .with_root_context(|ctx| ctx.create_detached(BenchNode::leaf(usize::MAX)))
                    .expect("detached benchmark node should build");
                (app, child)
            },
            |(mut app, child)| {
                let root = app.root_id();
                app.with_root_context(|context| {
                    context.edit_structure(|context| context.attach(root, child))
                })
                .expect("tree edit should succeed");
                black_box(app)
            },
            BatchSize::SmallInput,
        );
    });
}

/// Edit of one row in the row edit benchmarks.
type RowEdit = fn(&mut dyn Context, Option<NodeId>) -> Result<()>;

/// Benchmark edits that add, remove, or replace every row of a column one by
/// one, inside one outer edit and as an edit for each row.
fn bench_row_edits(c: &mut Criterion) {
    let add: RowEdit = |context, _| context.add_child(context.node_id(), row()).map(drop);
    let remove: RowEdit = |context, old| old.map_or(Ok(()), |old| context.remove_subtree(old));
    let replace: RowEdit = |context, old| {
        if let Some(old) = old {
            context.remove_subtree(old)?;
        }
        context.add_child(context.node_id(), row()).map(drop)
    };
    let mut group = c.benchmark_group("rows");
    group
        .sample_size(10)
        .warm_up_time(Duration::from_millis(500))
        .measurement_time(Duration::from_secs(2));
    for (name, filled, edit) in [
        ("add", false, add),
        ("remove", true, remove),
        ("replace", true, replace),
    ] {
        for (scope, nested) in [("one_edit", true), ("edit_per_row", false)] {
            for count in ROW_COUNTS {
                let id = BenchmarkId::new(format!("{name}_{scope}"), count);
                group.bench_function(id, |b| {
                    b.iter_batched(
                        || {
                            let (app, column, rows) = build_rows(if filled { count } else { 0 })
                                .expect("benchmark rows should build");
                            let mut rows: Vec<_> = rows.into_iter().map(Some).collect();
                            rows.resize(count, None);
                            (app, column, rows)
                        },
                        |(mut app, column, rows)| {
                            app.with_context(column, |context| {
                                let each = |context: &mut dyn Context| {
                                    rows.iter().try_for_each(|old| edit(context, *old))
                                };
                                if nested {
                                    context.edit_structure(each)
                                } else {
                                    each(context)
                                }
                            })
                            .expect("row edits should succeed");
                            app
                        },
                        BatchSize::PerIteration,
                    );
                });
            }
        }
    }
    group.finish();
}

/// Benchmark diff rendering from an empty buffer to a populated buffer.
fn bench_render_diffing(c: &mut Criterion) {
    c.bench_function("render_diffing", |b| {
        let previous =
            TermBuf::new((160, 60), '\0', style()).expect("test render target should allocate");
        let current = filled_buffer();
        let mut backend = CountingBackend::default();
        b.iter(|| {
            current
                .emit_diff(black_box(&previous), black_box(&mut backend))
                .expect("diff render should succeed");
            black_box((backend.text_bytes, backend.char_shifts, backend.line_shifts));
        });
    });
}

/// Benchmark the short style runs used by image previews and color gradients.
fn bench_render_color_cells(c: &mut Criterion) {
    let mut current =
        TermBuf::new((160, 60), ' ', style()).expect("benchmark buffer should allocate");
    for y in 0..60 {
        for x in 0..160 {
            let mut cell_style = style();
            cell_style.fg = Color::Rgb {
                r: x as u8,
                g: y as u8,
                b: 128,
            };
            current
                .text(&cell_style, Line::new(x, y, 1), "▀")
                .expect("benchmark cell should fit");
        }
    }
    let previous = TermBuf::new((160, 60), ' ', style()).expect("benchmark buffer should allocate");
    let mut backend = CountingBackend::default();
    c.bench_function("render_color_cells_full", |b| {
        b.iter(|| {
            current
                .emit(black_box(&mut backend))
                .expect("full render should succeed");
            black_box(backend.text_bytes);
        });
    });
    c.bench_function("render_color_cells_diff", |b| {
        b.iter(|| {
            current
                .emit_diff(black_box(&previous), black_box(&mut backend))
                .expect("diff render should succeed");
            black_box(backend.text_bytes);
        });
    });
}

/// Benchmark command target resolution through the synthetic subtree.
fn bench_command_resolution(c: &mut Criterion) {
    c.bench_function("command_resolution", |b| {
        let app = build_command_tree().expect("command benchmark tree should build");
        b.iter(|| {
            black_box(app.command_availability(CommandTarget::From(black_box(app.root_id()))))
        });
    });
}

/// Benchmark first-run startup script finalization, compilation, and execution.
fn bench_script_startup(c: &mut Criterion) {
    c.bench_function("script_startup", |b| {
        b.iter(|| {
            let mut app = CanopyBuilder::new()
                .configure(|setup| {
                    setup.register_startup_script(
                        "benchmark",
                        "function setup() local values = { 1, 2, 3, 4 }; assert(#values == 4) end",
                    )
                })
                .build()
                .expect("startup script should finalize");
            black_box(
                app.turn(TurnInput::Prepare)
                    .expect("startup script should execute"),
            );
        });
    });
}

/// Benchmark writing wide graphemes into terminal buffers.
fn bench_text_buffer(c: &mut Criterion) {
    c.bench_function("text_buffer_wide_lines", |b| {
        b.iter_batched(
            || {
                let style = style();
                let text = "abc \u{754c} \u{1f642} xyz ".repeat(16);
                (
                    TermBuf::new((160, 60), ' ', style)
                        .expect("benchmark render target should allocate"),
                    style,
                    text,
                )
            },
            |(mut buf, style, text)| {
                for y in 0..60 {
                    buf.text(&style, Line::new(0, y, 160), black_box(&text))
                        .expect("benchmark text write should succeed");
                }
                black_box(buf)
            },
            BatchSize::SmallInput,
        );
    });
}

/// Benchmark rendering a large widget tree into a backend.
fn bench_large_tree_render(c: &mut Criterion) {
    c.bench_function("large_tree_render", |b| {
        let mut app = build_tree().expect("benchmark tree should build");
        let mut backend = CountingBackend::default();
        b.iter(|| {
            app.render(black_box(&mut backend))
                .expect("render should succeed");
            black_box((backend.text_bytes, backend.char_shifts, backend.line_shifts));
        });
    });
}

criterion_group!(
    benches,
    bench_tree_edit,
    bench_row_edits,
    bench_layout,
    bench_turn_invalidation,
    bench_render_diffing,
    bench_render_color_cells,
    bench_command_resolution,
    bench_script_startup,
    bench_text_buffer,
    bench_large_tree_render
);
criterion_main!(benches);
