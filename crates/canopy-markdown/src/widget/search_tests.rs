//! The search contract that every searchable view keeps, in one body that runs
//! over each of them.

use std::marker::PhantomData;

use canopy::{
    layout::LayoutOverride,
    testing::harness::{Harness, HarnessBuilder},
};
use canopy_widgets::{
    DiffView, SearchBar, TableReader,
    diff::DiffModel,
    editor::{EditorConfig, Interaction},
    table::TableData,
    view_search::SearchTarget,
};

use super::*;
use crate::executor::{ExecutorOptions, ManualExecutor, MarkdownExecutor};

/// A view of lines, each of which shows on a row of its own.
trait Subject: Searchable + Register + Sized + 'static {
    /// Construct a view of `lines`, and the executor that it waits for.
    fn of(lines: &[String]) -> (Self, Option<ManualExecutor>);

    /// Show `lines` from the top in place of what the view shows, and keep the
    /// place of the current match, as a host does when it loads a text again.
    fn show(&mut self, ctx: &mut dyn Context, lines: &[String]) -> Result<()>;

    /// Return the row of line `line`, as an offset that puts it at the top.
    fn row(line: u32) -> u32 {
        line
    }

    /// Scroll to `row`.
    fn scroll_to(&mut self, ctx: &mut dyn Context, row: u32) -> Result<()> {
        ctx.scroll(ScrollOp::To(Point::new(0, row)));
        Ok(())
    }

    /// Return the row at the top.
    fn top(&self, ctx: &dyn ViewContext) -> u32 {
        ctx.view().scroll.y
    }

    /// Return whether the view has published what it prepares.
    fn settled(&self) -> bool {
        true
    }
}

impl Subject for Editor {
    fn of(lines: &[String]) -> (Self, Option<ManualExecutor>) {
        let config = EditorConfig::new()
            .with_interaction(Interaction::Display)
            .with_wrap(WrapMode::None);
        (Self::new(lines.join("\n"), config), None)
    }

    fn show(&mut self, ctx: &mut dyn Context, lines: &[String]) -> Result<()> {
        self.set_text(lines.join("\n"));
        self.scroll_to(ctx, 0)
    }
}

/// Return a table of one column with a row for each of `lines`.
fn table(lines: &[String]) -> Arc<TableData> {
    let rows = lines.iter().enumerate();
    let table = rows.fold(
        TableData::builder("lines", 1, ["Text"]),
        |table, (index, line)| table.row(index.to_string(), [line.as_str()]),
    );
    Arc::new(table.build().unwrap())
}

impl Subject for TableReader {
    fn of(lines: &[String]) -> (Self, Option<ManualExecutor>) {
        (Self::new(table(lines)), None)
    }

    fn show(&mut self, ctx: &mut dyn Context, lines: &[String]) -> Result<()> {
        self.set_data(table(lines));
        self.scroll_to(ctx, 0)
    }
}

impl Subject for DiffView {
    fn of(lines: &[String]) -> (Self, Option<ManualExecutor>) {
        let text = lines.join("\n");
        (
            Self::new(DiffModel::from_texts(text.as_str(), text.as_str())),
            None,
        )
    }

    fn show(&mut self, ctx: &mut dyn Context, lines: &[String]) -> Result<()> {
        let text = lines.join("\n");
        self.set_model(DiffModel::from_texts(text.as_str(), text.as_str()));
        self.scroll_to(ctx, 0)
    }
}

impl Subject for Markdown {
    fn of(lines: &[String]) -> (Self, Option<ManualExecutor>) {
        let (executor, manual) = MarkdownExecutor::manual(ExecutorOptions::default());
        let options = MarkdownOptions {
            executor,
            coalesce: Duration::ZERO,
            ..MarkdownOptions::default()
        };
        let reader = Self::new(lines.join("\n\n"), options).unwrap();
        (reader, Some(manual))
    }

    fn show(&mut self, ctx: &mut dyn Context, lines: &[String]) -> Result<()> {
        let input = DocumentInput::Complete(lines.join("\n\n"));
        let start = ReaderPosition {
            epoch: self.replace(ctx, input, Keep::Place)?,
            view: ViewType::Rendered,
            source_byte: 0,
            reading: None,
            viewport_row: 0,
            horizontal: 0,
        };
        self.restore_position(ctx, start)
    }

    /// A blank row sets each paragraph apart.
    fn row(line: u32) -> u32 {
        line * 2
    }

    fn scroll_to(&mut self, ctx: &mut dyn Context, row: u32) -> Result<()> {
        self.scroll_view(ctx, ScrollOp::To(Point::new(0, row)))
    }

    fn top(&self, ctx: &dyn ViewContext) -> u32 {
        self.view_offset(ctx)
    }

    fn settled(&self) -> bool {
        self.ready() && !self.search_pending()
    }
}

/// The host of the view that a test drives, and of a closed search bar.
struct Host<V> {
    /// The view, until it mounts.
    view: Option<V>,
}

impl<V: Subject> Widget for Host<V> {
    fn layout(&self) -> Layout {
        Layout::fill().direction(Direction::Column)
    }

    fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if let Some(view) = self.view.take() {
            let node = ctx.add_child(ctx.node_id(), view)?;
            ctx.set_layout_override(node, LayoutOverride::fill())?;
            ctx.add_child(ctx.node_id(), SearchBar::new())?;
        }
        Ok(())
    }
}

impl<V: Subject> Register for Host<V> {
    fn register(setup: &mut Setup) -> Result<()> {
        SearchBar::register(setup)?;
        V::register(setup)
    }
}

/// A mounted view, and the target that names it.
struct Bench<V> {
    /// The application.
    harness: Harness,
    /// The executor that the view waits for.
    manual: Option<ManualExecutor>,
    /// The view.
    target: SearchTarget,
    /// The type of the view.
    view: PhantomData<V>,
}

impl<V: Subject> Bench<V> {
    /// Mount a view of `lines`.
    fn new(lines: &[String]) -> Self {
        let (view, manual) = V::of(lines);
        let builder: HarnessBuilder<_> = Harness::builder(Host { view: Some(view) });
        let mut harness = builder.register::<Host<V>>().size(40, 8).build().unwrap();
        let target = harness
            .with_root_widget_context(|_: &mut Host<V>, ctx| {
                let node = ctx.children_of(ctx.node_id())[0];
                Ok(SearchTarget::new(ctx.typed_id::<V>(node)?))
            })
            .unwrap();
        let mut bench = Self {
            harness,
            manual,
            target,
            view: PhantomData,
        };
        bench.settle();
        bench
    }

    /// Run `f` with the context of the host.
    fn host<R>(&mut self, f: impl FnOnce(&mut dyn Context) -> Result<R>) -> R {
        self.harness
            .with_root_widget_context(|_: &mut Host<V>, ctx| f(ctx))
            .unwrap()
    }

    /// Run `f` on the view.
    fn with<R>(&mut self, f: impl FnOnce(&mut V, &mut dyn Context) -> Result<R>) -> R {
        let node = self.target.node();
        self.host(|ctx| ctx.with_widget_mut(node, f))
    }

    /// Run `f` on the search bar, and render.
    fn bar(&mut self, f: impl FnOnce(&mut SearchBar, &mut dyn Context) -> Result<()>) {
        self.host(|ctx| {
            let node = ctx.children_of(ctx.node_id())[1];
            ctx.with_widget_mut(node, f)
        });
        self.harness.render().unwrap();
    }

    /// Render until the view shows what it was given.
    fn settle(&mut self) {
        for _ in 0..16 {
            self.harness.render().unwrap();
            if self.manual.is_some() {
                self.with(|view, ctx| Widget::poll(view, ctx).map(|_| ()));
                self.manual.as_ref().unwrap().run_until_idle();
                self.with(|view, ctx| Widget::poll(view, ctx).map(|_| ()));
                self.harness.render().unwrap();
            }
            if self.with(|view, _| Ok(view.settled())) {
                self.harness.render().unwrap();
                return;
            }
        }
        panic!("the view did not settle");
    }

    /// Search for `query`, and return the status once the view shows it.
    fn search(&mut self, query: SearchQuery, keep: Keep) -> SearchStatus {
        let target = self.target;
        self.host(|ctx| target.set_search(ctx, query, keep));
        self.settle();
        self.status()
    }

    /// Step `delta` matches, and return the position of the match.
    fn next(&mut self, delta: i32) -> usize {
        let target = self.target;
        self.host(|ctx| target.search_next(ctx, delta));
        self.settle();
        self.status().position
    }

    /// Return what the view shows of its search.
    fn status(&mut self) -> SearchStatus {
        let target = self.target;
        self.host(|ctx| target.search_status(ctx))
    }

    /// Show `lines` as a new content.
    fn show(&mut self, lines: &[String]) {
        self.with(|view, ctx| view.show(ctx, lines));
    }

    /// Scroll `line` to the top.
    fn scroll_to(&mut self, line: u32) {
        self.with(|view, ctx| view.scroll_to(ctx, V::row(line)));
        self.settle();
    }

    /// Return the row at the top.
    fn top(&mut self) -> u32 {
        self.with(|view, ctx| Ok(view.top(ctx)))
    }
}

/// Forty lines, of which three hold a needle.
fn lines() -> Vec<String> {
    (0..40)
        .map(|index| match index {
            5 => "needle a".to_owned(),
            20 => "needle b".to_owned(),
            30 => "needle c".to_owned(),
            _ => format!("line {index}"),
        })
        .collect()
}

/// The query that finds each needle.
fn needle() -> SearchQuery {
    SearchQuery::literal("needle")
}

/// The status of a search that found `count` matches, with match `position`
/// current.
fn found(count: usize, position: usize) -> SearchStatus {
    SearchStatus {
        count,
        position,
        ..SearchStatus::default()
    }
}

/// Mount a view with the second needle current, and scroll it to the top.
fn on_the_second<V: Subject>() -> Bench<V> {
    let mut bench = Bench::<V>::new(&lines());
    bench.search(needle(), Keep::Nothing);
    assert_eq!(bench.next(1), 2);
    bench.scroll_to(0);
    bench
}

/// A new search takes the first match at or below the top, and steps wrap.
fn a_new_search_starts_in_view<V: Subject>() {
    let mut bench = Bench::<V>::new(&lines());
    assert_eq!(bench.status(), SearchStatus::default());
    assert_eq!(bench.next(1), 0, "with no search, a step does nothing");

    bench.scroll_to(10);
    assert_eq!(bench.search(needle(), Keep::Nothing), found(3, 2));
    assert!(bench.harness.tbuf().contains_text("needle b"));
    assert_eq!([bench.next(1), bench.next(1), bench.next(-1)], [3, 1, 3]);
    assert!(bench.harness.tbuf().contains_text("needle c"));

    // Below the last match, the search wraps to the first.
    bench.scroll_to(31);
    let position = bench.search(SearchQuery::regex("needle"), Keep::Nothing);
    assert_eq!(position, found(3, 1));
    assert!(bench.harness.tbuf().contains_text("needle a"));
}

/// A query that cannot run is a status, which stays until the next search.
fn an_error_stays_until_the_next_search<V: Subject>() {
    let mut bench = Bench::<V>::new(&lines());
    bench.search(needle(), Keep::Nothing);
    let failed = SearchStatus {
        error: Some("unclosed group".into()),
        ..SearchStatus::default()
    };
    let bad = || SearchQuery::regex("(");
    assert_eq!(bench.search(bad(), Keep::Nothing), failed);
    assert_eq!(bench.next(1), 0);
    bench.show(&lines());
    bench.settle();
    assert_eq!(bench.status(), failed, "a new content keeps the error");
    assert_eq!(bench.search(needle(), Keep::Nothing), found(3, 1));
    assert_eq!(bench.search(bad(), Keep::Place), failed);
    bench.search(SearchQuery::default(), Keep::Nothing);
    assert_eq!(bench.status(), SearchStatus::default());
}

/// An empty query clears the search, moves nothing, and leaves no place.
fn an_empty_query_clears<V: Subject>() {
    for keep in [Keep::Nothing, Keep::Place] {
        let mut bench = on_the_second::<V>();
        let cleared = bench.search(SearchQuery::default(), keep);
        assert_eq!(cleared, SearchStatus::default());
        assert_eq!(bench.top(), 0, "a clear moves nothing");
        assert_eq!(bench.search(needle(), Keep::Place), found(3, 0));

        // A place that waits goes too.
        let mut bench = on_the_second::<V>();
        bench.show(&lines());
        bench.search(SearchQuery::default(), keep);
        assert_eq!(bench.search(needle(), Keep::Place), found(3, 0));
        assert_eq!(bench.next(1), 1);
    }
}

/// A search that keeps the place does not move the view, and takes the match
/// that was current or the next one.
fn a_kept_place_does_not_move<V: Subject>() {
    let mut moved = lines();
    moved.insert(0, "a new line".to_owned());
    let without = |gone: &[&str]| {
        lines()
            .into_iter()
            .map(|line| match gone.contains(&line.as_str()) {
                true => "gone".to_owned(),
                false => line,
            })
            .collect::<Vec<_>>()
    };
    for (what, shown, expected) in [
        ("the match moved down", moved.clone(), found(3, 2)),
        ("the match is gone", without(&["needle b"]), found(2, 2)),
        (
            "none follows",
            without(&["needle b", "needle c"]),
            found(1, 1),
        ),
        ("no match is left", vec!["nothing".to_owned()], found(0, 0)),
    ] {
        let mut bench = on_the_second::<V>();
        bench.show(&shown);
        assert_eq!(bench.search(needle(), Keep::Place), expected, "{what}");
        assert_eq!(bench.top(), 0, "{what}");
    }

    // The place waits through a second change of the content.
    let mut bench = on_the_second::<V>();
    bench.show(&without(&["needle a"]));
    bench.show(&lines());
    assert_eq!(bench.search(needle(), Keep::Place), found(3, 2));

    // Another query takes the place of the current match.
    let other = SearchQuery::regex("needle [bc]");
    assert_eq!(bench.search(other, Keep::Place), found(2, 1));
    assert_eq!(bench.top(), 0);

    // With none current, none is, whatever the content does.
    let mut bench = Bench::<V>::new(&lines());
    assert_eq!(bench.search(needle(), Keep::Place), found(3, 0));
    bench.show(&moved);
    assert_eq!(bench.search(needle(), Keep::Place), found(3, 0));
    assert_eq!(bench.top(), 0);
}

/// A view that is detached, or hidden before its first layout, searches, and
/// reveals the match when it shows.
fn a_search_before_the_view_shows_waits<V: Subject>() {
    for detached in [true, false] {
        let mut bench = Bench::<V>::new(&lines());
        let old = bench.target.node();
        let (view, manual) = V::of(&lines());
        bench.manual = manual;
        bench.target = bench.host(|ctx| {
            ctx.remove_subtree(old)?;
            let parent = ctx.node_id();
            let node = ctx.create_detached(view)?;
            let target = SearchTarget::new(node);
            if !detached {
                ctx.attach(parent, node)?;
                ctx.set_hidden(node, true)?;
            }
            target.set_search(ctx, SearchQuery::literal("needle b"), Keep::Nothing)?;
            if detached {
                ctx.attach(parent, node)?;
            }
            ctx.set_layout_override(node, LayoutOverride::fill())?;
            Ok(target)
        });
        if !detached {
            bench.harness.render().unwrap();
            let node = bench.target.node();
            bench.host(|ctx| ctx.set_hidden(node, false).map(|_| ()));
        }
        bench.settle();
        assert_eq!(bench.status(), found(1, 1), "detached: {detached}");
        assert!(
            bench.harness.tbuf().contains_text("needle b"),
            "detached: {detached}"
        );
    }
}

/// A search bar searches the view, and follows it when it is asked to.
fn a_bar_follows_the_view<V: Subject>() {
    let mut bench = Bench::<V>::new(&lines());
    let target = bench.target;
    bench.bar(|bar, ctx| {
        bar.set_target(ctx, Some(target))?;
        bar.open(ctx, "")?;
        bar.search(ctx, "needle", Keep::Nothing)
    });
    // A reader publishes its matches later.
    bench.settle();
    bench.bar(SearchBar::refresh);
    assert!(bench.harness.tbuf().contains_text("1 of 3"));

    // The reader steps without the bar, and scrolls away.
    bench.next(1);
    bench.scroll_to(0);
    for _ in 0..2 {
        bench.bar(SearchBar::refresh);
        assert!(bench.harness.tbuf().contains_text("2 of 3"));
        assert_eq!(bench.status(), found(3, 2), "a refresh steps nowhere");
        assert_eq!(bench.top(), 0, "a refresh moves nothing");
    }

    bench.bar(|bar, ctx| bar.search_next(ctx, 1));
    assert!(bench.harness.tbuf().contains_text("3 of 3"));
    bench.bar(SearchBar::close);
    bench.settle();
    assert_eq!(bench.status(), SearchStatus::default());
}

/// A target names its node, and fails once the node is gone.
fn a_target_names_a_node<V: Subject>() {
    let mut bench = Bench::<V>::new(&lines());
    let target = bench.target;
    let node = target.node();
    bench.host(|ctx| {
        assert_eq!(SearchTarget::new(ctx.typed_id::<V>(node)?), target);
        ctx.remove_subtree(node)?;
        assert!(target.search_status(ctx).is_err());
        assert!(target.search_next(ctx, 1).is_err());
        assert!(target.set_search(ctx, needle(), Keep::Nothing).is_err());
        Ok(())
    });
}

/// Run the whole contract over a view.
macro_rules! searchable {
    ($($name:ident: $view:ty),* $(,)?) => {$(
        mod $name {
            use super::*;

            #[test]
            fn a_new_search_starts_in_view() {
                super::a_new_search_starts_in_view::<$view>();
            }

            #[test]
            fn an_error_stays_until_the_next_search() {
                super::an_error_stays_until_the_next_search::<$view>();
            }

            #[test]
            fn an_empty_query_clears() {
                super::an_empty_query_clears::<$view>();
            }

            #[test]
            fn a_kept_place_does_not_move() {
                super::a_kept_place_does_not_move::<$view>();
            }

            #[test]
            fn a_search_before_the_view_shows_waits() {
                super::a_search_before_the_view_shows_waits::<$view>();
            }

            #[test]
            fn a_bar_follows_the_view() {
                super::a_bar_follows_the_view::<$view>();
            }

            #[test]
            fn a_target_names_a_node() {
                super::a_target_names_a_node::<$view>();
            }
        }
    )*};
}

searchable! {
    editor: Editor,
    table: TableReader,
    diff: DiffView,
    markdown: Markdown,
}
