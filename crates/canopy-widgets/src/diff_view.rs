//! Diff view widget over the [`Diff`] row model.
//!
//! [`DiffView`] renders two full texts in unified or side-by-side layout, with
//! whole-file or context scope. The host supplies the texts and, optionally,
//! one [`Highlighter`] per side, so parser state stays with its own version.
//! Unified code scrolls horizontally with pinned line numbers. Side-by-side
//! panes have equal widths and wrap their code to fit.
//!
//! A view can show several diffs one after the other, such as the files of a
//! change set. Each is a [`DiffSection`] under a title line of its own, and
//! the view scrolls, searches, and steps through them as one text.
//!
//! The view resolves these style names:
//!
//! - `diff_view/context`: unchanged lines.
//! - `diff_view/removed`: removed lines.
//! - `diff_view/added`: added lines.
//! - `diff_view/gap`: hidden context.
//! - `diff_view/header`: block headings.
//! - `diff_view/missing`: the empty half of a one-sided change.
//! - `diff_view/separator`: the side-by-side divider.
//! - `diff_view/title`: the line that names a section.
//! - `diff_view/message`: a message in place of a diff.
//! - `diff_view/text`: text in place of a diff.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    iter, mem,
    ops::Range,
    sync::{Arc, LazyLock},
    time::Duration,
};

use canopy::{
    Context, Register, Setup, ViewContext, Widget, derive_commands,
    error::Result,
    geom::{Line, Point, Rect, Size},
    layout::{CanvasContext, MeasureConstraints, Measurement, ScrollAxis, ScrollMark, ScrollOp},
    render::Render,
    runtime::{NodeWakeHandle, PollLifetime},
    text,
};

use crate::{
    Spinner,
    diff::{Diff, DiffRow, Scope},
    editor::{
        TextRange, WrapMode,
        layout::{LineLayout, Wrap, WrapSegment, layout_line},
    },
    highlight::{HighlightSpan, Highlighter, SpanWalk},
    regex_search::{CompiledQuery, SearchQuery, match_ranges},
    run_paint::{self, column},
    spinner::SpinnerRun,
    view_search::{self, Keep, SearchStatus, Searchable},
};

/// Tab stop a model built from texts assumes.
const DEFAULT_TAB_STOP: usize = 4;

/// How long a model may compute before the spinner shows.
const LOADING_DELAY: Duration = Duration::from_millis(150);

/// How a diff view arranges the two versions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffLayout {
    /// One column: removed lines above added lines.
    Unified,
    /// Two columns: the old version left, the new version right.
    SideBySide,
}

/// One side of a comparison.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Side {
    /// The old version.
    Old,
    /// The new version.
    New,
}

impl Side {
    /// Return the text of zero-based `line` on this side of `diff`.
    fn line(self, diff: &Diff, line: usize) -> &str {
        match self {
            Self::Old => diff.old_line(line),
            Self::New => diff.new_line(line),
        }
    }
}

/// A display row in side-by-side layout.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SideRow {
    /// One old line and one new line, either of which may be absent.
    Pair {
        /// Zero-based old line.
        old: Option<usize>,
        /// Zero-based new line.
        new: Option<usize>,
        /// Whether the pair belongs to a change rather than to shared text.
        changed: bool,
    },
    /// A run of unchanged lines the context scope hides.
    Gap,
    /// The heading that opens one change block in context scope.
    Header {
        /// Old lines the block shows.
        old: Range<usize>,
        /// New lines the block shows.
        new: Range<usize>,
    },
}

/// Column layout of one diff view body, which every section shares, so the
/// gutters of a view line up.
struct Geometry {
    /// The display layout the columns are for.
    layout: DiffLayout,
    /// Width of the view the columns fit.
    view: u32,
    /// Digits in the widest line number.
    digits: u32,
    /// Line-number gutter width, marker included.
    gutter: u32,
    /// Width of one side-by-side half, divider excluded.
    half: u32,
    /// Total canvas width.
    width: u32,
}

impl Geometry {
    /// Return the code width of one side-by-side half, gutter excluded.
    fn pane_code_width(&self) -> u32 {
        self.half.saturating_sub(self.gutter)
    }
}

/// Wrapped source lines and display offsets for the paired rows.
struct SideLayout {
    /// Code width used to wrap both versions.
    width: u32,
    /// Old and new line layouts, in paired row order.
    lines: Vec<(Option<LineLayout>, Option<LineLayout>)>,
    /// Each paired row's first display row, followed by the total height.
    offsets: Vec<usize>,
}

impl SideLayout {
    /// Return the wrapped source line that holds `found`.
    fn line(&self, found: &SearchMatch) -> &LineLayout {
        let (old, new) = &self.lines[found.row];
        match found.side {
            Side::Old => old,
            Side::New => new,
        }
        .as_ref()
        .expect("a match has a source line")
    }
}

/// The expensive parts of a diff view, ready to adopt without recomputation.
///
/// A host that computes diffs off the UI thread builds one of these there and
/// hands it to [`DiffView::new`] or [`DiffView::set_model`], so the UI thread
/// only moves data. Clones share the immutable diff and prepared rows.
#[derive(Clone)]
pub struct DiffModel {
    /// The line diff.
    diff: Arc<Diff>,
    /// Rows for `scope`, in unified order.
    rows: Arc<[DiffRow]>,
    /// Display width of the widest old line, tabs expanded.
    old_width: u32,
    /// Display width of the widest new line, tabs expanded.
    new_width: u32,
    /// The scope the rows were built for.
    scope: Scope,
    /// The tab stop the widths were built for.
    tab_stop: usize,
}

impl DiffModel {
    /// Compute every part of a view for `diff` at `scope` and `tab_stop`.
    ///
    /// Side-by-side pairing is deferred until a view needs it, because a
    /// unified view never does.
    #[must_use]
    pub fn new(diff: Diff, scope: Scope, tab_stop: usize) -> Self {
        let tab_stop = tab_stop.max(1);
        let old_width = widest_line(&diff, Side::Old, tab_stop);
        let new_width = widest_line(&diff, Side::New, tab_stop);
        let rows = diff.rows(scope).into();
        Self {
            diff: Arc::new(diff),
            rows,
            old_width,
            new_width,
            scope,
            tab_stop,
        }
    }

    /// Compute a whole-file model of `old` and `new` at the default tab stop.
    #[must_use]
    pub fn from_texts(old: impl Into<String>, new: impl Into<String>) -> Self {
        Self::new(Diff::new(old, new), Scope::WholeFile, DEFAULT_TAB_STOP)
    }

    /// Return the line diff.
    #[must_use]
    pub fn diff(&self) -> &Diff {
        &self.diff
    }
}

/// A match in one displayed source line.
struct SearchMatch {
    /// Section containing the match.
    section: usize,
    /// Version containing the match.
    side: Side,
    /// Zero-based source line within that version.
    line: usize,
    /// Character columns containing the matched text.
    columns: Range<usize>,
    /// Row in the section's body in the unified rows, whatever the layout.
    text_row: usize,
    /// Logical row in the section's body in the active layout, before
    /// wrapping.
    row: usize,
}

/// Where a match starts, in the order of [`DiffView::search_text`]: its
/// section, its unified row in the section's body, and its first column. The
/// rows of another section do not move it.
type Place = (usize, usize, usize);

impl SearchMatch {
    /// Return where the match starts.
    fn place(&self) -> Place {
        (self.section, self.text_row, self.columns.start)
    }
}

/// What a section shows.
enum Content {
    /// A model of a diff.
    Diff(DiffModel),
    /// A message in place of any diff.
    Message(String),
    /// Text in place of any diff, shown as it is written.
    Text(String),
}

impl Content {
    /// Return the lines of a body that is no diff, wrapped to `width`, and
    /// the style that draws them.
    fn prose(&self, width: u32) -> Option<(&'static str, Vec<String>)> {
        match self {
            Self::Diff(_) => None,
            Self::Message(message) => Some(("message", wrap_message(message, width))),
            Self::Text(written) => Some((
                "text",
                text::wrap_with(written, width, text::WrapOptions::PROSE),
            )),
        }
    }
}

/// The model that a section showing a message or text presents to its
/// queries: one with no lines.
static EMPTY_MODEL: LazyLock<DiffModel> = LazyLock::new(|| DiffModel::from_texts("", ""));

/// One diff of a [`DiffView`] that shows several, one after the other, such
/// as one file of a change set.
///
/// A section shows a diff model, a message, or text. A title names it on a
/// line of its own above its rows, which a blank row sets apart from the
/// section before.
pub struct DiffSection {
    /// The line that names the section.
    title: Option<String>,
    /// The diff, the message, or the text being shown.
    content: Content,
    /// Rows paired for side-by-side layout.
    side_rows: Vec<SideRow>,
    /// Paired wrapping, rebuilt when the pane width or model changes.
    side_layout: RefCell<Option<SideLayout>>,
    /// Highlighter for the old side.
    old_highlighter: Option<Box<dyn Highlighter>>,
    /// Highlighter for the new side.
    new_highlighter: Option<Box<dyn Highlighter>>,
    /// Whether both highlighters hold the current texts.
    prepared: bool,
}

impl DiffSection {
    /// Show `model`. Install highlighters with [`Self::with_highlighters`].
    #[must_use]
    pub fn new(model: DiffModel) -> Self {
        Self::of(Content::Diff(model))
    }

    /// Show `message` in place of a diff, such as for a binary file. The
    /// message wraps to the view width.
    #[must_use]
    pub fn message(message: impl Into<String>) -> Self {
        Self::of(Content::Message(message.into()))
    }

    /// Show `text` in place of a diff, as it is written, such as the
    /// message of a commit above the diffs of its files. Each of its lines
    /// starts a row, and wraps to the view width.
    ///
    /// A message says why the view shows no diff, and reads as one
    /// paragraph. Text is content of its own, so it keeps its lines. A
    /// search does not read it.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self::of(Content::Text(text.into()))
    }

    /// Construct an untitled section of `content`.
    fn of(content: Content) -> Self {
        Self {
            title: None,
            content,
            side_rows: Vec::new(),
            side_layout: RefCell::new(None),
            old_highlighter: None,
            new_highlighter: None,
            prepared: false,
        }
    }

    /// Name the section with `title`, such as a file's path.
    #[must_use]
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Install the highlighters for the old and new sides.
    #[must_use]
    pub fn with_highlighters(
        mut self,
        old: Option<Box<dyn Highlighter>>,
        new: Option<Box<dyn Highlighter>>,
    ) -> Self {
        self.set_highlighters(old, new);
        self
    }

    /// Replace the highlighters for the old and new sides.
    fn set_highlighters(
        &mut self,
        old: Option<Box<dyn Highlighter>>,
        new: Option<Box<dyn Highlighter>>,
    ) {
        self.old_highlighter = old;
        self.new_highlighter = new;
        self.prepared = false;
    }

    /// Return the model shown, or a model with no lines for a message or
    /// text.
    fn model(&self) -> &DiffModel {
        match &self.content {
            Content::Diff(model) => model,
            Content::Message(_) | Content::Text(_) => &EMPTY_MODEL,
        }
    }

    /// Pair the rows for side-by-side layout, once, when `layout` needs it.
    fn pair_rows(&mut self, layout: DiffLayout) {
        if layout == DiffLayout::SideBySide && self.side_rows.is_empty() {
            self.side_rows = side_rows(&self.model().rows);
        }
    }

    /// Drop what the rows derived, after the rows changed.
    fn reset_rows(&mut self, layout: DiffLayout) {
        self.side_rows = Vec::new();
        self.pair_rows(layout);
        self.side_layout.get_mut().take();
        self.prepared = false;
    }

    /// Prepare both highlighters for the current texts, once. A view calls
    /// this only for a section it draws, so a section out of view costs no
    /// parse.
    fn prepare_highlighters(&mut self) {
        if !self.prepared {
            let diff = &self.model().diff;
            if let Some(highlighter) = &self.old_highlighter {
                highlighter.prepare(diff.old_text());
            }
            if let Some(highlighter) = &self.new_highlighter {
                highlighter.prepare(diff.new_text());
            }
            self.prepared = true;
        }
    }

    /// Return highlight spans for one line of a side.
    fn highlight(&self, side: Side, line: usize, text: &str) -> Vec<HighlightSpan> {
        let highlighter = match side {
            Side::Old => &self.old_highlighter,
            Side::New => &self.new_highlighter,
        };
        highlighter.as_ref().map_or_else(Vec::new, |highlighter| {
            highlighter.highlight_line(line, text)
        })
    }

    /// Return the rows the section's body takes in the display.
    fn body_rows(&self, geometry: &Geometry) -> usize {
        if let Some((_, lines)) = self.content.prose(geometry.view) {
            return lines.len();
        }
        match geometry.layout {
            DiffLayout::Unified => self.model().rows.len(),
            DiffLayout::SideBySide => self.with_side_layout(geometry.pane_code_width(), |layout| {
                *layout.offsets.last().expect("layout has a total height")
            }),
        }
    }

    /// Return the change heads of the body, in its display rows.
    fn change_heads(&self, geometry: &Geometry) -> Vec<usize> {
        let model = self.model();
        match geometry.layout {
            DiffLayout::Unified => change_heads(
                model.rows.iter().map(|row| {
                    (
                        matches!(row, DiffRow::Header { .. }),
                        matches!(row, DiffRow::Removed { .. } | DiffRow::Added { .. }),
                    )
                }),
                model.scope,
            ),
            DiffLayout::SideBySide => {
                let heads = change_heads(
                    self.side_rows.iter().map(|row| {
                        (
                            matches!(row, SideRow::Header { .. }),
                            matches!(row, SideRow::Pair { changed: true, .. }),
                        )
                    }),
                    model.scope,
                );
                self.with_side_layout(geometry.pane_code_width(), |layout| {
                    heads.into_iter().map(|row| layout.offsets[row]).collect()
                })
            }
        }
    }

    /// Access wrapping shared by rendering, scrolling, and search navigation.
    fn with_side_layout<R>(&self, width: u32, f: impl FnOnce(&SideLayout) -> R) -> R {
        let mut cache = self.side_layout.borrow_mut();
        if cache.as_ref().is_none_or(|layout| layout.width != width) {
            let model = self.model();
            let wrap = Wrap::new(WrapMode::Soft, width as usize, model.tab_stop, false);
            let mut lines = Vec::with_capacity(self.side_rows.len());
            let mut offsets = vec![0usize];
            for row in &self.side_rows {
                let pair = match row {
                    SideRow::Pair { old, new, .. } => (
                        old.map(|line| layout_line(model.diff.old_line(line), wrap)),
                        new.map(|line| layout_line(model.diff.new_line(line), wrap)),
                    ),
                    _ => (None, None),
                };
                let height = pair
                    .0
                    .as_ref()
                    .map_or(1, LineLayout::display_lines)
                    .max(pair.1.as_ref().map_or(1, LineLayout::display_lines));
                offsets.push(offsets.last().copied().unwrap_or(0).saturating_add(height));
                lines.push(pair);
            }
            *cache = Some(SideLayout {
                width,
                lines,
                offsets,
            });
        }
        f(cache.as_ref().expect("side layout initialized"))
    }
}

/// Where the sections lie in the display, for one view width.
struct Stack {
    /// The view width the rows were counted for.
    width: u32,
    /// Each section's first display row, followed by the total height.
    starts: Vec<usize>,
}

impl Stack {
    /// Return the sections that show rows in `rows`.
    fn visible(&self, rows: &Range<usize>) -> Range<usize> {
        let count = self.starts.len() - 1;
        let first = self
            .starts
            .partition_point(|&start| start <= rows.start)
            .saturating_sub(1)
            .min(count);
        let last = self.starts[..count].partition_point(|&start| start < rows.end);
        first..last.max(first)
    }
}

/// Default bindings exposed through `diff_view.default_bindings()`.
const DEFAULT_BINDINGS: &str = r#"
canopy.keymap({
    path = "**/diff_view/**/",
    { key = "]", description = "Next change", action = command.diff_view.next_change() },
    { key = "[", description = "Previous change", action = command.diff_view.prev_change() },
})
"#;

/// A line diff with a display layout, a scope, and optional highlighting, or
/// several such diffs in sections.
///
/// `diff_view.default_bindings()` binds `]` and `[` to the next and the
/// previous change.
pub struct DiffView {
    /// What the view shows, in display order. A view of one diff holds one
    /// untitled section.
    sections: Vec<DiffSection>,
    /// How the two sides are laid out.
    layout: DiffLayout,
    /// Where the sections lie, rebuilt when the view width or a section
    /// changes.
    stack: RefCell<Option<Stack>>,
    /// Whether the view waits for a model, and since when.
    loading: SpinnerRun,
    /// Wake handle that starts the polls of a wait, after the view mounts.
    wake: Option<NodeWakeHandle>,
    /// The change that the last change move went to, or `None` before the
    /// first move.
    change: Option<Visited>,
    /// Changes whenever the displayed text changes.
    revision: u64,
    /// Matches in display order, indexed by source line for painting.
    matches: Vec<SearchMatch>,
    /// The view width that the order of the matches is for.
    match_width: u32,
    /// Match indices for each source line of each section, including both
    /// halves of context rows, in the order of the matches in the line.
    match_lines: BTreeMap<(usize, Side, usize), Vec<usize>>,
    /// Match index selected for navigation and stronger highlighting.
    current_match: Option<usize>,
    /// Where the match that was current started, once a change of what the view
    /// shows dropped it. The next search takes it.
    place: Option<Place>,
    /// Why the last query cannot run, until the next search.
    error: Option<String>,
}

#[derive_commands]
impl DiffView {
    /// Show `model` in unified layout.
    ///
    /// Use [`Self::with_layout`] to change the layout, and install
    /// highlighters afterwards.
    #[must_use]
    pub fn new(model: DiffModel) -> Self {
        Self {
            sections: vec![DiffSection::new(model)],
            layout: DiffLayout::Unified,
            stack: RefCell::new(None),
            loading: SpinnerRun::Idle,
            wake: None,
            change: None,
            revision: 0,
            matches: Vec::new(),
            match_width: 0,
            match_lines: BTreeMap::new(),
            current_match: None,
            place: None,
            error: None,
        }
    }

    /// Show a message in place of any diff, such as before one is chosen.
    ///
    /// The view drops its model, as [`Self::set_message`] does, but unlike
    /// it keeps the highlighters installed so far.
    #[must_use]
    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        let (old, new) = self
            .sections
            .drain(..)
            .next()
            .map_or((None, None), |first| {
                (first.old_highlighter, first.new_highlighter)
            });
        self.show(vec![
            DiffSection::message(message).with_highlighters(old, new),
        ]);
        self
    }

    /// Replace the diff with an already computed model, keeping the layout.
    ///
    /// This clears any message and loading state, drops the highlighters,
    /// and restarts change movement from the rows in view.
    pub fn set_model(&mut self, model: DiffModel) {
        self.set_sections(vec![DiffSection::new(model)]);
    }

    /// Show `sections` one after the other, in place of what the view shows,
    /// keeping the layout.
    ///
    /// This clears the loading state and restarts change movement from the
    /// rows in view. Search, change movement, and scrolling take the
    /// sections as one text.
    pub fn set_sections(&mut self, sections: Vec<DiffSection>) {
        self.show(sections);
        self.revision = self.revision.wrapping_add(1);
    }

    /// Replace the section at `index`, such as when its diff arrives, and
    /// return whether the view holds such a section. The other sections keep
    /// their state, so the view prepares no highlighter again.
    ///
    /// As [`Self::set_sections`] does, this clears the loading state, drops
    /// the search ranges, and restarts change movement from the rows in view.
    pub fn set_section(&mut self, index: usize, mut section: DiffSection) -> bool {
        let Some(slot) = self.sections.get_mut(index) else {
            return false;
        };
        section.pair_rows(self.layout);
        *slot = section;
        self.reset();
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Return the canvas row each section starts at, in a view `width`
    /// columns wide: the row of its title, or its first row without one.
    #[must_use]
    pub fn section_starts(&self, width: u32) -> Vec<u32> {
        self.with_stack(width, |stack| {
            (0..self.sections.len())
                .map(|index| column(stack.starts[index] + self.lead(index).0))
                .collect()
        })
    }

    /// Replace the sections, and reset what the old ones derived.
    fn show(&mut self, mut sections: Vec<DiffSection>) {
        for section in &mut sections {
            section.pair_rows(self.layout);
        }
        self.sections = sections;
        self.reset();
    }

    /// Reset what the view derives from its sections: where they lie, the
    /// change position, the matches, and the loading state.
    fn reset(&mut self) {
        self.stack.get_mut().take();
        self.loading.set(false);
        self.change = None;
        self.drop_matches();
    }

    /// Return the model of the first section, or a model with no lines for
    /// a message or a view without sections.
    fn model(&self) -> &DiffModel {
        self.sections
            .first()
            .map_or(&EMPTY_MODEL, DiffSection::model)
    }

    /// Replace the highlighters for the old and new sides of the first
    /// section.
    pub fn set_highlighters(
        &mut self,
        old: Option<Box<dyn Highlighter>>,
        new: Option<Box<dyn Highlighter>>,
    ) {
        if let Some(first) = self.sections.first_mut() {
            first.set_highlighters(old, new);
        }
    }

    /// Show `message` in place of the diff, such as for a binary file.
    ///
    /// This drops the model and the highlighters, and clears the loading
    /// state.
    pub fn set_message(&mut self, message: impl Into<String>) {
        self.set_sections(vec![DiffSection::message(message)]);
    }

    /// Note that a model is computing. After a short delay the view shows a
    /// spinner until [`Self::set_model`] or [`Self::set_message`] arrives.
    ///
    /// The view repaints itself to turn the spinner while motion is active.
    /// At rest, as in headless runs, the spinner shows its first frame.
    pub fn set_loading(&mut self) {
        if self.loading.set(true)
            && let Some(wake) = &self.wake
        {
            // An expired handle means that the view left the tree, and its
            // next mount takes a new one.
            let _outcome = wake.wake();
        }
    }

    /// Return the message of a view that shows one in place of a diff: the
    /// message of its first section.
    #[must_use]
    pub fn message(&self) -> Option<&str> {
        match &self.sections.first()?.content {
            Content::Diff(_) | Content::Text(_) => None,
            Content::Message(message) => Some(message),
        }
    }

    /// Return the revision of the diff text and its display layout.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Return the rows above the body of the section at `index`: the blank
    /// row that sets a titled section apart from the one before, and its
    /// title.
    fn lead(&self, index: usize) -> (usize, usize) {
        match self.sections[index].title {
            Some(_) => (usize::from(index > 0), 1),
            None => (0, 0),
        }
    }

    /// Return the displayed source text in unified row order.
    ///
    /// Hidden context is omitted. Headers, gaps, and the rows above a
    /// section's body contribute empty lines, and a message or text
    /// contributes none. In a view of one diff, each text line then has the
    /// same index as its unified display row.
    fn search_text(&self) -> String {
        let mut lines = Vec::new();
        for (index, section) in self.sections.iter().enumerate() {
            let (gap, title) = self.lead(index);
            lines.extend(iter::repeat_n("", gap + title));
            let model = section.model();
            lines.extend(model.rows.iter().map(|row| match row {
                DiffRow::Unchanged { old, .. } | DiffRow::Removed { old } => {
                    model.diff.old_line(*old)
                }
                DiffRow::Added { new } => model.diff.new_line(*new),
                _ => "",
            }));
        }
        lines.join("\n")
    }

    /// Return the section and the row of its body that line `line` of
    /// [`Self::search_text`] reads.
    fn search_row(&self, line: usize) -> Option<(usize, usize)> {
        let mut start = 0usize;
        for (index, section) in self.sections.iter().enumerate() {
            let (gap, title) = self.lead(index);
            let body = start + gap + title;
            let end = body + section.model().rows.len();
            if line < end {
                return line.checked_sub(body).map(|row| (index, row));
            }
            start = end;
        }
        None
    }

    /// Hold the matches that lie at `ranges` of [`Self::search_text`], in the
    /// order of their rows in a view `width` columns wide.
    fn place_matches(&mut self, ranges: Vec<TextRange>, width: u32) {
        // The paired row of each source line, for each section with a match.
        let mut paired: HashMap<usize, BTreeMap<(Side, usize), usize>> = HashMap::new();
        for range in ranges {
            let Some((section, body_row)) = self.search_row(range.start.line) else {
                continue;
            };
            let held = &self.sections[section];
            let source = match held.model().rows.get(body_row) {
                Some(DiffRow::Unchanged { old, .. } | DiffRow::Removed { old }) => {
                    (Side::Old, *old)
                }
                Some(DiffRow::Added { new }) => (Side::New, *new),
                _ => continue,
            };
            let row = if self.layout == DiffLayout::SideBySide {
                let rows = paired
                    .entry(section)
                    .or_insert_with(|| source_rows(&held.side_rows));
                rows.get(&source).copied().unwrap_or(body_row)
            } else {
                body_row
            };
            self.matches.push(SearchMatch {
                section,
                side: source.0,
                line: source.1,
                columns: range.start.column..range.end.column,
                text_row: body_row,
                row,
            });
        }
        self.order_matches(width);
    }

    /// Put the matches in the order of their rows in a view `width` columns
    /// wide, and keep the current one. Side-by-side layout pairs a row of each
    /// side, so the matches of the two alternate, and the width decides which
    /// of a pair wraps onto the higher row.
    fn order_matches(&mut self, width: u32) {
        let rows = self.match_rows(&self.geometry(width));
        let current = self.current_match.take();
        let mut matches = mem::take(&mut self.matches)
            .into_iter()
            .zip(rows)
            .enumerate()
            .collect::<Vec<_>>();
        matches.sort_by_key(|(_, (found, row))| (*row, found.side, found.columns.start));
        self.current_match =
            current.and_then(|current| matches.iter().position(|(index, _)| *index == current));
        self.matches = matches.into_iter().map(|(_, (found, _))| found).collect();
        self.match_width = width;
        self.match_lines.clear();
        for (index, found) in self.matches.iter().enumerate() {
            self.match_lines
                .entry((found.section, found.side, found.line))
                .or_default()
                .push(index);
            // Context is drawn on both sides but counted once.
            if self.layout == DiffLayout::SideBySide
                && found.side == Side::Old
                && let Some(SideRow::Pair {
                    new: Some(new),
                    changed: false,
                    ..
                }) = self.sections[found.section].side_rows.get(found.row)
            {
                self.match_lines
                    .entry((found.section, Side::New, *new))
                    .or_default()
                    .push(index);
            }
        }
        // The rows of a line's matches ascend, unless one is inside a
        // character that measures less as a whole than cut there.
        for line in self.match_lines.values_mut() {
            line.sort_by_key(|&index| self.matches[index].columns.start);
        }
    }

    /// Make another match current, wrapping at either end, and reveal it.
    /// @param delta Matches to move; negative values move backward.
    #[command]
    pub fn search_next(&mut self, ctx: &mut dyn Context, delta: i32) -> Result<()> {
        self.current_match = view_search::step(self.current_match, self.matches.len(), delta);
        self.reveal_match(ctx);
        Ok(())
    }

    /// Remove the search and its highlights without moving the view.
    #[command]
    pub fn clear_search(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.set_search(ctx, SearchQuery::default(), Keep::Nothing)
    }

    /// Return the number of displayed search matches.
    #[command]
    pub fn search_matches(&self) -> usize {
        self.matches.len()
    }

    /// Return the one-based position of the current search match.
    /// @return The position, or 0 when there is no current match.
    #[command]
    pub fn search_position(&self) -> usize {
        self.current_match.map_or(0, |index| index + 1)
    }

    /// Return where the current match starts, or else where the one that a
    /// change dropped did.
    fn search_place(&self) -> Option<Place> {
        self.current_match
            .and_then(|index| self.matches.get(index))
            .map(SearchMatch::place)
            .or(self.place)
    }

    /// Drop the matches, as the rows that they lie in change. The place of the
    /// current one and an error wait for the next search.
    fn drop_matches(&mut self) {
        self.place = self.search_place();
        self.matches.clear();
        self.match_lines.clear();
        self.current_match = None;
    }

    /// Reveal the current match near the middle of the view, once layout has
    /// settled the width that its code wraps in.
    fn reveal_match(&self, ctx: &mut dyn Context) {
        if self.current_match.is_some() {
            ctx.reveal_anchor(view_search::REVEAL);
        }
    }

    /// Return the display row that each match starts on, as
    /// [`Self::match_area`] finds it.
    ///
    /// The matches of one source line cost one pass over it, however many it
    /// holds.
    fn match_rows(&self, geometry: &Geometry) -> Vec<u32> {
        let body = |found: &SearchMatch| self.body_start(found.section, geometry.view);
        if self.layout == DiffLayout::Unified {
            return self
                .matches
                .iter()
                .map(|found| column(body(found) + found.row))
                .collect();
        }
        // The matches of a pair of lines can alternate, so collect those of
        // each line.
        let line = |index: usize| {
            let found = &self.matches[index];
            (found.section, found.side, found.line)
        };
        let start = |index: usize| self.matches[index].columns.start;
        let mut order = (0..self.matches.len()).collect::<Vec<_>>();
        order.sort_by_key(|&index| (line(index), start(index)));
        let mut rows = vec![0; self.matches.len()];
        for run in order.chunk_by(|&a, &b| line(a) == line(b)) {
            let found = &self.matches[run[0]];
            let section = &self.sections[found.section];
            let model = section.model();
            let starts = prefix_widths(
                found.side.line(&model.diff, found.line),
                run.iter().map(|&index| start(index)),
                model.tab_stop,
            );
            let body = body(found);
            section.with_side_layout(geometry.pane_code_width(), |layout| {
                let first = body + layout.offsets[found.row];
                let line = layout.line(found);
                for (&index, start) in run.iter().zip(starts) {
                    rows[index] = column(first + line.segment_for_column(start as usize));
                }
            });
        }
        rows
    }

    /// Map a source match through the wrapping that `geometry` gives.
    ///
    /// This reads the source line up to the match, so a caller that maps many
    /// matches takes [`Self::match_rows`].
    fn match_area(&self, found: &SearchMatch, geometry: &Geometry) -> Rect {
        let section = &self.sections[found.section];
        let body = self.body_start(found.section, geometry.view);
        let model = section.model();
        let source = found.side.line(&model.diff, found.line);
        let prefix = source.chars().take(found.columns.start).collect::<String>();
        let start = text::width(&text::expand_tabs(&prefix, model.tab_stop));
        let through = source.chars().take(found.columns.end).collect::<String>();
        let end = text::width(&text::expand_tabs(&through, model.tab_stop));
        if self.layout == DiffLayout::Unified {
            return Rect::new(
                geometry.gutter + start,
                column(body + found.row),
                end.saturating_sub(start).max(1),
                1,
            );
        }
        section.with_side_layout(geometry.pane_code_width(), |layout| {
            let line = layout.line(found);
            let index = line.segment_for_column(start as usize);
            let last = line.segment_for_column(end.saturating_sub(1).max(start) as usize);
            let segment = &line.segments[index];
            let local = start.saturating_sub(column(segment.start_col));
            let half = if found.side == Side::New {
                geometry.width - geometry.half
            } else {
                0
            };
            Rect::new(
                half + geometry.gutter + local.min(layout.width.saturating_sub(1)),
                column(body + layout.offsets[found.row] + index),
                end.saturating_sub(start)
                    .max(1)
                    .min(layout.width.saturating_sub(local).max(1)),
                column(last - index + 1),
            )
        })
    }

    /// Scroll to the next change: the one after the last change visited, or,
    /// once the view has moved, the first one below the view. A change in view
    /// counts as seen.
    #[command]
    pub fn next_change(&mut self, c: &mut dyn Context) {
        self.step_change(c, 1);
    }

    /// Scroll to the previous change: the one before the last change visited,
    /// or, once the view has moved, the last one above the view.
    #[command]
    pub fn prev_change(&mut self, c: &mut dyn Context) {
        self.step_change(c, -1);
    }

    /// Scroll one change on, or one back when `step` is negative, stopping at
    /// either end.
    ///
    /// While the view is where the last step put it, the step counts from the
    /// change that it went to. Else it starts from the view.
    fn step_change(&mut self, c: &mut dyn Context, step: isize) {
        let view = c.view();
        let heads = self.change_heads(view.view_rect().w);
        let Some(last) = heads.len().checked_sub(1) else {
            return;
        };
        let rests = |visited: &Visited| {
            let row = column(visited.row);
            view.clamp_scroll(Point { x: 0, y: row }).y == view.scroll.y
        };
        let index = match self.change.filter(rests) {
            Some(visited) => Some(visited.index.saturating_add_signed(step).min(last)),
            None => {
                let top = view.scroll.y as usize;
                change_from_view(&heads, &(top..top + view.content.h as usize), step)
            }
        };
        let Some(index) = index else {
            return;
        };
        let row = heads[index];
        self.change = Some(Visited { index, row });
        c.scroll(ScrollOp::To(Point {
            x: 0,
            y: column(row),
        }));
    }

    /// Change the display layout without replacing the model or highlighters.
    ///
    /// Search ranges need to be applied again because their display rows
    /// changed. The revision advances so a host can refresh its held query.
    /// Messages and loading state remain in place.
    pub fn set_layout(&mut self, layout: DiffLayout) {
        if self.layout == layout {
            return;
        }
        self.layout = layout;
        self.pair_rows();
        self.stack.get_mut().take();
        self.change = None;
        self.revision = self.revision.wrapping_add(1);
        self.drop_matches();
    }

    /// Return the current display layout.
    #[must_use]
    pub fn layout(&self) -> DiffLayout {
        self.layout
    }

    /// Set the display layout while constructing a view.
    #[must_use]
    pub fn with_layout(mut self, layout: DiffLayout) -> Self {
        self.layout = layout;
        self.pair_rows();
        self.stack.get_mut().take();
        self
    }

    /// Set the amount of unchanged text the rows show. On a view that shows
    /// a message, which has no model, this does nothing.
    #[must_use]
    pub fn with_scope(mut self, scope: Scope) -> Self {
        for section in &mut self.sections {
            if let Content::Diff(model) = &mut section.content {
                model.scope = scope;
            }
        }
        self.rebuild_rows();
        self
    }

    /// Set the tab stop width in columns. On a view that shows a message,
    /// which has no model, this does nothing.
    #[must_use]
    pub fn with_tab_stop(mut self, tab_stop: usize) -> Self {
        for section in &mut self.sections {
            if let Content::Diff(model) = &mut section.content {
                model.tab_stop = tab_stop.max(1);
                model.old_width = widest_line(&model.diff, Side::Old, model.tab_stop);
                model.new_width = widest_line(&model.diff, Side::New, model.tab_stop);
            }
        }
        self.rebuild_rows();
        self
    }

    /// Install a highlighter for the old side of the first section.
    #[must_use]
    pub fn with_old_highlighter(mut self, highlighter: Box<dyn Highlighter>) -> Self {
        if let Some(first) = self.sections.first_mut() {
            first.old_highlighter = Some(highlighter);
            first.prepared = false;
        }
        self
    }

    /// Install a highlighter for the new side of the first section.
    #[must_use]
    pub fn with_new_highlighter(mut self, highlighter: Box<dyn Highlighter>) -> Self {
        if let Some(first) = self.sections.first_mut() {
            first.new_highlighter = Some(highlighter);
            first.prepared = false;
        }
        self
    }

    /// Return the diff being shown: the first section's.
    #[must_use]
    pub fn diff(&self) -> &Diff {
        &self.model().diff
    }

    /// Return the first section's rows for the current scope.
    #[must_use]
    pub fn rows(&self) -> &[DiffRow] {
        &self.model().rows
    }

    /// Return the display scope.
    #[must_use]
    pub fn scope(&self) -> Scope {
        self.model().scope
    }

    /// Pair the rows of each section for side-by-side layout, when that
    /// layout needs it.
    fn pair_rows(&mut self) {
        for section in &mut self.sections {
            section.pair_rows(self.layout);
        }
    }

    /// Return every change head in the active layout's display coordinates.
    ///
    /// A titled section stops the movement at its title when its first
    /// change opens its body, or when it has no change to stop at, as a
    /// message has none. A step through the changes then names each
    /// section it enters.
    fn change_heads(&self, width: u32) -> Vec<usize> {
        let geometry = self.geometry(width);
        let mut heads = Vec::new();
        for (index, section) in self.sections.iter().enumerate() {
            let body = self.body_start(index, width);
            let titled = section.title.is_some();
            let local = section.change_heads(&geometry);
            if titled && local.first().is_none_or(|&first| first == 0) {
                heads.push(body - 1);
            }
            heads.extend(
                local
                    .into_iter()
                    .filter(|&head| !(titled && head == 0))
                    .map(|head| body + head),
            );
        }
        heads
    }

    /// Rebuild the rows of each section for its scope.
    fn rebuild_rows(&mut self) {
        for section in &mut self.sections {
            if let Content::Diff(model) = &mut section.content {
                model.rows = model.diff.rows(model.scope).into();
            }
            section.reset_rows(self.layout);
        }
        self.stack.get_mut().take();
        self.revision = self.revision.wrapping_add(1);
        self.drop_matches();
    }

    /// Return the digits of the widest line number, and the width of the
    /// widest line with the cell after it, over every section.
    fn extents(&self) -> (u32, u32) {
        let models = || self.sections.iter().map(DiffSection::model);
        let lines = models()
            .map(|model| model.diff.old_len().max(model.diff.new_len()))
            .max()
            .unwrap_or(0);
        let widest = models()
            .map(|model| model.old_width.max(model.new_width))
            .max()
            .unwrap_or(0);
        (digits(lines), widest + 1)
    }

    /// Return the column layout for a view of `view_w` columns.
    fn geometry(&self, view_w: u32) -> Geometry {
        let (digits, line_width) = self.extents();
        let gutter = digits + 2;
        match self.layout {
            DiffLayout::Unified => Geometry {
                layout: self.layout,
                view: view_w,
                digits,
                gutter,
                half: 0,
                width: (gutter + line_width).max(view_w),
            },
            DiffLayout::SideBySide => {
                let half = view_w.saturating_sub(1) / 2;
                Geometry {
                    layout: self.layout,
                    view: view_w,
                    digits,
                    gutter: gutter.min(half),
                    half,
                    width: view_w,
                }
            }
        }
    }

    /// Access where the sections lie in a view `width` columns wide.
    fn with_stack<R>(&self, width: u32, f: impl FnOnce(&Stack) -> R) -> R {
        let mut cache = self.stack.borrow_mut();
        if cache.as_ref().is_none_or(|stack| stack.width != width) {
            let geometry = self.geometry(width);
            let mut starts = Vec::with_capacity(self.sections.len() + 1);
            let mut row = 0usize;
            for (index, section) in self.sections.iter().enumerate() {
                starts.push(row);
                let (gap, title) = self.lead(index);
                row = row
                    .saturating_add(gap + title)
                    .saturating_add(section.body_rows(&geometry));
            }
            starts.push(row);
            *cache = Some(Stack { width, starts });
        }
        f(cache.as_ref().expect("stack initialized"))
    }

    /// Return the display row of the first body row of the section at
    /// `index`.
    fn body_start(&self, index: usize, width: u32) -> usize {
        let (gap, title) = self.lead(index);
        self.with_stack(width, |stack| stack.starts[index]) + gap + title
    }

    /// Return the number of display rows for the current layout.
    fn display_rows(&self, width: u32) -> usize {
        self.with_stack(width, |stack| {
            *stack.starts.last().expect("a stack has a total height")
        })
    }

    /// Draw one line-number gutter cell run.
    #[expect(clippy::too_many_arguments, reason = "one render step")]
    fn draw_number(
        rndr: &mut Render,
        x: u32,
        y: u32,
        width: u32,
        marker: char,
        number: Option<usize>,
        digits: u32,
        style: &str,
    ) -> Result<()> {
        let cell = match number {
            Some(number) => format!("{marker}{:>width$} ", number + 1, width = digits as usize),
            None => format!("{marker}{:>width$} ", "", width = digits as usize),
        };
        rndr.text(style, Line::new(x, y, width), &cell)
    }

    /// Draw code scrolled horizontally or from a wrapped segment.
    #[expect(clippy::too_many_arguments, reason = "one render step")]
    fn draw_code(
        &self,
        rndr: &mut Render,
        section: usize,
        view_rect: Rect,
        origin: Point,
        x: u32,
        width: u32,
        style: &str,
        side: Side,
        line: usize,
        y: u32,
        segment: Option<&WrapSegment>,
    ) -> Result<()> {
        let scroll = view_rect.tl.x;
        let base = rndr.resolve_style(style);
        let held = &self.sections[section];
        let model = held.model();
        let text = side.line(&model.diff, line);
        let spans = held.highlight(side, line, text);
        // The matches of the line that end past the start of the grapheme.
        let mut matches = self
            .match_lines
            .get(&(section, side, line))
            .map_or(&[][..], Vec::as_slice);
        let search_current = rndr.resolve_style(view_search::CURRENT);
        let search_match = rndr.resolve_style(view_search::MATCH);
        let mut span_walk = SpanWalk::new(&spans);
        let line_rect = Rect::new(origin.x, y, width, 1);
        let wrapped;
        let (code, tab_col, start_char, scroll) = if let Some(segment) = segment {
            wrapped = text
                .chars()
                .skip(segment.start_char)
                .take(segment.end_char - segment.start_char)
                .collect::<String>();
            (
                wrapped.as_str(),
                column(segment.start_col),
                segment.start_char,
                0,
            )
        } else {
            (text, 0, 0, scroll)
        };
        run_paint::paint_run(
            rndr,
            code,
            tab_col,
            0,
            start_char,
            model.tab_stop,
            scroll,
            width,
            x,
            y,
            line_rect,
            |render, g_start, g_end| {
                let columns = |index: usize| &self.matches[index].columns;
                while let Some((&first, rest)) = matches.split_first()
                    && columns(first).end <= g_start
                {
                    matches = rest;
                }
                // Of the matches that share a grapheme, the first one shows.
                let over = matches.iter().copied();
                let over = over.take_while(|&index| columns(index).start < g_end);
                if let Some(index) = over.min() {
                    return if Some(index) == self.current_match {
                        search_current.clone()
                    } else {
                        search_match.clone()
                    };
                }
                span_walk.style(render, &base, g_start, g_end)
            },
        )
    }

    /// Draw the rows of one section that lie in `rows`, a range of display
    /// rows in view. `start` is the section's first display row.
    #[expect(clippy::too_many_arguments, reason = "one render step")]
    fn draw_section(
        &self,
        rndr: &mut Render,
        geom: &Geometry,
        view_rect: Rect,
        origin: Point,
        index: usize,
        start: usize,
        rows: &Range<usize>,
    ) -> Result<()> {
        let section = &self.sections[index];
        let (gap, title) = self.lead(index);
        let y_of = |row: usize| origin.y + column(row - rows.start);
        let title_row = start + gap;
        if let Some(text) = &section.title
            && rows.contains(&title_row)
        {
            // The title keeps its place while the code scrolls sideways.
            let y = y_of(title_row);
            rndr.fill("title", Rect::new(origin.x, y, view_rect.w, 1), ' ')?;
            rndr.text(
                "title",
                Line::new(origin.x + 1, y, view_rect.w.saturating_sub(1)),
                text,
            )?;
        }
        let body = title_row + title;
        let height = section.body_rows(geom);
        let first = rows.start.max(body);
        let last = rows.end.min(body + height);
        if first >= last {
            return Ok(());
        }
        let local = first - body..last - body;
        let y = y_of(first);
        if let Some((style, lines)) = section.content.prose(view_rect.w) {
            for (offset, line) in (0..).zip(&lines[local]) {
                rndr.text(style, Line::new(origin.x, y + offset, view_rect.w), line)?;
            }
            return Ok(());
        }
        match self.layout {
            DiffLayout::Unified => {
                self.draw_unified(rndr, geom, view_rect, origin, index, local, y)
            }
            DiffLayout::SideBySide => {
                self.draw_side_by_side(rndr, geom, view_rect, origin, index, local, y)
            }
        }
    }

    /// Draw the rows `rows` of a section's unified body from screen row `y`.
    #[expect(clippy::too_many_arguments, reason = "one render step")]
    fn draw_unified(
        &self,
        rndr: &mut Render,
        geom: &Geometry,
        view_rect: Rect,
        origin: Point,
        section: usize,
        rows: Range<usize>,
        y: u32,
    ) -> Result<()> {
        let model = self.sections[section].model();
        for (offset, index) in (0..).zip(rows) {
            let y = y + offset;
            let (marker, style, side, line) = match &model.rows[index] {
                DiffRow::Unchanged { old, .. } => (' ', "context", Side::Old, *old),
                DiffRow::Removed { old } => ('-', "removed", Side::Old, *old),
                DiffRow::Added { new } => ('+', "added", Side::New, *new),
                DiffRow::Gap { .. } => {
                    rndr.fill("gap", Rect::new(origin.x, y, geom.width, 1), ' ')?;
                    Self::draw_number(
                        rndr,
                        origin.x,
                        y,
                        geom.gutter,
                        '…',
                        None,
                        geom.digits,
                        "gap",
                    )?;
                    continue;
                }
                DiffRow::Header { old, new } => {
                    rndr.fill("header", Rect::new(origin.x, y, geom.width, 1), ' ')?;
                    rndr.text(
                        "header",
                        Line::new(origin.x + geom.gutter, y, geom.width - geom.gutter),
                        &header_text(old, new),
                    )?;
                    continue;
                }
            };
            Self::draw_number(
                rndr,
                origin.x,
                y,
                geom.gutter,
                marker,
                Some(line),
                geom.digits,
                style,
            )?;
            self.draw_code(
                rndr,
                section,
                view_rect,
                origin,
                origin.x + geom.gutter,
                geom.width - geom.gutter,
                style,
                side,
                line,
                y,
                None,
            )?;
        }
        Ok(())
    }

    /// Draw the display rows `rows` of a section's side-by-side body from
    /// screen row `y`.
    #[expect(clippy::too_many_arguments, reason = "one render step")]
    fn draw_side_by_side(
        &self,
        rndr: &mut Render,
        geom: &Geometry,
        view_rect: Rect,
        origin: Point,
        section: usize,
        rows: Range<usize>,
        y: u32,
    ) -> Result<()> {
        let held = &self.sections[section];
        let left = origin.x;
        let right = origin.x + geom.width - geom.half;
        let first = rows.start;
        held.with_side_layout(geom.pane_code_width(), |layout| -> Result<()> {
            let mut index = layout
                .offsets
                .partition_point(|&row| row <= first)
                .saturating_sub(1);
            for display in rows {
                while layout.offsets[index + 1] <= display {
                    index += 1;
                }
                let continuation = display - layout.offsets[index];
                let pair = &layout.lines[index];
                let y = y + column(display - first);
                match &held.side_rows[index] {
                    SideRow::Pair { old, new, changed } => {
                        let (left_style, right_style) = if *changed {
                            ("removed", "added")
                        } else {
                            ("context", "context")
                        };
                        let left_marker = if *changed { '-' } else { ' ' };
                        let right_marker = if *changed { '+' } else { ' ' };
                        self.draw_pair_side(
                            rndr,
                            section,
                            view_rect,
                            origin,
                            geom,
                            *old,
                            Side::Old,
                            left,
                            left_marker,
                            left_style,
                            y,
                            pair.0.as_ref().and_then(|line| line.segment(continuation)),
                        )?;
                        self.draw_pair_side(
                            rndr,
                            section,
                            view_rect,
                            origin,
                            geom,
                            *new,
                            Side::New,
                            right,
                            right_marker,
                            right_style,
                            y,
                            pair.1.as_ref().and_then(|line| line.segment(continuation)),
                        )?;
                    }
                    SideRow::Gap => {
                        rndr.fill("gap", Rect::new(left, y, geom.half, 1), ' ')?;
                        rndr.fill("gap", Rect::new(right, y, geom.half, 1), ' ')?;
                        Self::draw_number(
                            rndr,
                            left,
                            y,
                            geom.gutter,
                            '…',
                            None,
                            geom.digits,
                            "gap",
                        )?;
                        Self::draw_number(
                            rndr,
                            right,
                            y,
                            geom.gutter,
                            '…',
                            None,
                            geom.digits,
                            "gap",
                        )?;
                    }
                    SideRow::Header { old, new } => {
                        rndr.fill("header", Rect::new(left, y, geom.width, 1), ' ')?;
                        rndr.text(
                            "header",
                            Line::new(left + geom.gutter, y, geom.width - geom.gutter),
                            &header_text(old, new),
                        )?;
                    }
                }
            }
            Ok(())
        })
    }

    /// Draw one half of a side-by-side pair row.
    #[expect(clippy::too_many_arguments, reason = "one render step")]
    fn draw_pair_side(
        &self,
        rndr: &mut Render,
        section: usize,
        view_rect: Rect,
        origin: Point,
        geom: &Geometry,
        line: Option<usize>,
        side: Side,
        x: u32,
        marker: char,
        style: &str,
        y: u32,
        segment: Option<&WrapSegment>,
    ) -> Result<()> {
        let Some((line, segment)) = line.zip(segment) else {
            return rndr.fill("missing", Rect::new(x, y, geom.half, 1), ' ');
        };
        rndr.fill(style, Rect::new(x, y, geom.half, 1), ' ')?;
        Self::draw_number(
            rndr,
            x,
            y,
            geom.gutter,
            if segment.start_char == 0 { marker } else { ' ' },
            (segment.start_char == 0).then_some(line),
            geom.digits,
            style,
        )?;
        self.draw_code(
            rndr,
            section,
            view_rect,
            origin,
            x + geom.gutter,
            geom.pane_code_width(),
            style,
            side,
            line,
            y,
            Some(segment),
        )
    }

    /// Draw the divider between the panes of each side-by-side diff in
    /// `visible`, over the rows of its body in view. Below the last diff of
    /// the view, the divider runs on to the end of the view. A title, a
    /// message, and text span the whole view, so none of them has one.
    fn draw_dividers(
        &self,
        rndr: &mut Render,
        geom: &Geometry,
        view_rect: Rect,
        origin: Point,
        visible: Range<usize>,
        starts: &[usize],
    ) -> Result<()> {
        let top = view_rect.tl.y as usize;
        let bottom = top.saturating_add(view_rect.h as usize);
        for index in visible {
            if !matches!(self.sections[index].content, Content::Diff(_)) {
                continue;
            }
            let (gap, title) = self.lead(index);
            let first = (starts[index] + gap + title).max(top);
            let last = if index + 1 == self.sections.len() {
                bottom
            } else {
                starts[index + 1].min(bottom)
            };
            if first >= last {
                continue;
            }
            let y = origin.y + column(first - top);
            let height = column(last - first);
            // Even viewport widths leave two central cells so the panes
            // remain exactly equal. Only one carries the divider glyph.
            rndr.fill(
                "separator",
                Rect::new(origin.x + geom.half, y, view_rect.w - geom.half * 2, height),
                ' ',
            )?;
            rndr.fill(
                "separator",
                Rect::new(origin.x + geom.half, y, 1, height),
                '│',
            )?;
        }
        Ok(())
    }
}

impl Searchable for DiffView {
    fn set_search(&mut self, ctx: &mut dyn Context, query: SearchQuery, keep: Keep) -> Result<()> {
        self.drop_matches();
        let place = self.place.take();
        self.error = None;
        if query.text.is_empty() {
            return Ok(());
        }
        let query = match CompiledQuery::new(&query) {
            Ok(query) => query,
            Err(error) => {
                self.error = Some(error.to_string());
                return Ok(());
            }
        };
        let view = ctx.view().view_rect();
        self.place_matches(match_ranges(&query, &self.search_text()), view.w);
        match keep {
            Keep::Nothing => {
                let geometry = self.geometry(view.w);
                self.current_match =
                    view_search::first_at_or_below(self.match_rows(&geometry), view.tl.y);
                self.reveal_match(ctx);
            }
            Keep::Place => {
                self.current_match = place.and_then(|place| {
                    view_search::first_at_or_after(
                        self.matches.iter().map(SearchMatch::place),
                        &place,
                    )
                });
            }
        }
        Ok(())
    }

    fn search_next(&mut self, ctx: &mut dyn Context, delta: i32) -> Result<()> {
        // The method of the widget, which its command runs too.
        Self::search_next(self, ctx, delta)
    }

    fn search_status(&self) -> SearchStatus {
        SearchStatus {
            count: self.search_matches(),
            position: self.search_position(),
            pending: false,
            error: self.error.clone(),
        }
    }
}

impl Register for DiffView {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        setup.register_default_bindings("diff_view", DEFAULT_BINDINGS)
    }
}

impl Widget for DiffView {
    fn render(&mut self, rndr: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        rndr.push_layer("diff_view");
        let view = ctx.view();
        let origin = view.content_origin();
        let view_rect = view.view_rect();
        let width = view_rect.w;
        let geom = self.geometry(width);
        let top = view_rect.tl.y as usize;
        let rows = top..top.saturating_add(view_rect.h as usize);
        let (visible, starts) =
            self.with_stack(width, |stack| (stack.visible(&rows), stack.starts.clone()));
        // Only a section in view parses its texts.
        for section in &mut self.sections[visible.clone()] {
            section.prepare_highlighters();
        }
        for index in visible.clone() {
            self.draw_section(rndr, &geom, view_rect, origin, index, starts[index], &rows)?;
        }
        if self.layout == DiffLayout::SideBySide && width > 0 {
            self.draw_dividers(rndr, &geom, view_rect, origin, visible, &starts)?;
        }
        // A model that takes a while to compute shows a spinner in the top
        // right corner, over whatever the view showed before. A view at rest
        // dates the wait when it paints, as no poll does.
        self.loading.turn(ctx.now());
        if let SpinnerRun::Running { since: Some(since) } = self.loading
            && let waited = ctx.now().saturating_duration_since(since)
            && waited >= LOADING_DELAY
        {
            let frame = if ctx.motion_active() {
                Spinner::LINE.frame(waited)
            } else {
                Spinner::LINE.step(0)
            };
            let label = format!("{frame} diffing");
            let label_width = text::width(&label).min(width);
            let x = origin.x + width.saturating_sub(label_width);
            rndr.text("loading", Line::new(x, origin.y, label_width), &label)?;
        }
        Ok(())
    }

    fn reveal_anchor(&self, content: Size) -> Option<Rect> {
        let found = self.matches.get(self.current_match?)?;
        Some(self.match_area(found, &self.geometry(content.w)))
    }

    fn scroll_marks(&self, axis: ScrollAxis, content: Size) -> Vec<ScrollMark> {
        if axis != ScrollAxis::Vertical {
            return Vec::new();
        }
        let geometry = self.geometry(content.w);
        // Matches sort by the row they wrap onto, and the poll after a layout
        // sorts them again for a new width, so their rows ascend.
        view_search::marks(self.match_rows(&geometry))
    }

    fn poll(&mut self, ctx: &mut dyn Context) -> Result<Option<Duration>> {
        // A hidden view has no width, and keeps the order that it had.
        let width = ctx.view().view_rect().w;
        if self.layout == DiffLayout::SideBySide && width != self.match_width && width > 0 {
            self.order_matches(width);
        }
        // A waiting view repaints to turn its spinner, while motion shows it.
        if !ctx.motion_active() || !self.loading.turn(ctx.now()) {
            return Ok(None);
        }
        Ok(Some(Spinner::LINE.period()))
    }

    fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.wake = Some(ctx.wake_handle(PollLifetime::Node)?);
        ctx.observe_layout(ctx.node_id())
    }

    fn measure(&self, c: MeasureConstraints) -> Measurement {
        let width = c.width.limit().unwrap_or_else(|| {
            let (digits, line_width) = self.extents();
            let half = digits + 2 + line_width;
            if self.layout == DiffLayout::Unified {
                half
            } else {
                half * 2 + 1
            }
        });
        let height = c
            .height
            .limit()
            .unwrap_or_else(|| column(self.display_rows(width)));
        c.clamp(Size::new(width.max(1), height.max(1)))
    }

    fn canvas(&self, view: Size, _ctx: &CanvasContext) -> Size {
        let geom = self.geometry(view.w);
        let rows = self.display_rows(view.w);
        Size::new(geom.width, column(rows))
    }
}

/// A change that a step went to.
#[derive(Clone, Copy)]
struct Visited {
    /// Its index into the change heads.
    index: usize,
    /// The display row where it started then, which the step scrolled to.
    row: usize,
}

/// Return the index of the change that a step from a view of `rows` goes to:
/// one on, or one back when `step` is negative.
///
/// A change in view counts as seen. A step on goes to the first change below
/// the view, or else to the last one in it, and a step back goes to the last
/// change above the view. No step goes against its direction, so a view past
/// the last change, or before the first one, has none.
fn change_from_view(heads: &[usize], rows: &Range<usize>, step: isize) -> Option<usize> {
    if step < 0 {
        return heads.iter().rposition(|&head| head < rows.start);
    }
    heads
        .iter()
        .position(|&head| head >= rows.end)
        .or_else(|| heads.iter().rposition(|&head| head >= rows.start))
}

/// Return each change head's index from its header and changed-row flags.
///
/// Context scope opens each block with a header. Whole-file scope has no
/// headers, so the head of a change is its first removed or added row.
fn change_heads(rows: impl IntoIterator<Item = (bool, bool)>, scope: Scope) -> Vec<usize> {
    let mut heads = Vec::new();
    let mut in_change = false;
    for (index, (header, changed)) in rows.into_iter().enumerate() {
        if header || (scope == Scope::WholeFile && changed && !in_change) {
            heads.push(index);
        }
        in_change = header || changed;
    }
    heads
}

/// Return the number of decimal digits in `value`, at least one.
fn digits(value: usize) -> u32 {
    let mut digits = 1u32;
    let mut value = value / 10;
    while value > 0 {
        digits += 1;
        value /= 10;
    }
    digits
}

/// Return the display width of the widest line on one side.
fn widest_line(diff: &Diff, side: Side, tab_stop: usize) -> u32 {
    let len = match side {
        Side::Old => diff.old_len(),
        Side::New => diff.new_len(),
    };
    (0..len)
        .map(|line| text::width(&text::expand_tabs(side.line(diff, line), tab_stop)))
        .max()
        .unwrap_or(0)
}

/// Return the cells that the first `count` characters of `line` take, for each
/// `count` in `counts`, which ascend.
///
/// Each is the [`text::width`] of those characters alone with their tabs
/// expanded, at the cost of one pass over the line for all of them.
fn prefix_widths(line: &str, counts: impl IntoIterator<Item = usize>, tab_stop: usize) -> Vec<u32> {
    let mut counts = counts.into_iter().peekable();
    // The line with its tabs expanded, and the byte in it where each prefix
    // ends. A tab ends at a tab stop, so the text after it expands as it does
    // at the start of a line.
    let mut expanded = String::with_capacity(line.len());
    let mut ends = Vec::new();
    let mut before = 0;
    for piece in line.split_inclusive('\t') {
        for (at, _) in piece.char_indices() {
            while counts.next_if_eq(&before).is_some() {
                ends.push(expanded.len() + at);
            }
            before += 1;
        }
        expanded.push_str(&text::expand_tabs(piece, tab_stop));
    }
    ends.extend(counts.map(|_| expanded.len()));

    let mut graphemes = text::grapheme_indices(&expanded).peekable();
    let mut cells = 0;
    ends.into_iter()
        .map(|end| {
            while let Some((_, grapheme)) =
                graphemes.next_if(|(at, grapheme)| at + grapheme.len() <= end)
            {
                cells += text::grapheme_width(grapheme);
            }
            // A prefix can end inside a grapheme, and then shows a part of it.
            let part = graphemes.peek().map_or("", |&(at, _)| &expanded[at..end]);
            column(cells + text::grapheme_width(part))
        })
        .collect()
}

/// Pair unified rows into side-by-side rows.
fn side_rows(rows: &[DiffRow]) -> Vec<SideRow> {
    let mut out = Vec::new();
    let mut index = 0usize;
    while index < rows.len() {
        match &rows[index] {
            DiffRow::Unchanged { old, new } => {
                out.push(SideRow::Pair {
                    old: Some(*old),
                    new: Some(*new),
                    changed: false,
                });
                index += 1;
            }
            DiffRow::Gap { .. } => {
                out.push(SideRow::Gap);
                index += 1;
            }
            DiffRow::Header { old, new } => {
                out.push(SideRow::Header {
                    old: old.clone(),
                    new: new.clone(),
                });
                index += 1;
            }
            DiffRow::Removed { .. } | DiffRow::Added { .. } => {
                let mut removed = Vec::new();
                let mut added = Vec::new();
                while let Some(DiffRow::Removed { old }) = rows.get(index) {
                    removed.push(*old);
                    index += 1;
                }
                while let Some(DiffRow::Added { new }) = rows.get(index) {
                    added.push(*new);
                    index += 1;
                }
                for pair in 0..removed.len().max(added.len()) {
                    out.push(SideRow::Pair {
                        old: removed.get(pair).copied(),
                        new: added.get(pair).copied(),
                        changed: true,
                    });
                }
            }
        }
    }
    out
}

/// Return the heading text for one change block. As in a unified diff, a range
/// names its first line, counted from one, or the line before it when it holds
/// no line.
fn header_text(old: &Range<usize>, new: &Range<usize>) -> String {
    let first = |range: &Range<usize>| range.start + usize::from(!range.is_empty());
    format!(
        "@@ -{},{} +{},{} @@",
        first(old),
        old.len(),
        first(new),
        new.len()
    )
}

/// Wrap a message at word boundaries, so a narrow pane shows all of it
/// rather than a clipped first line.
fn wrap_message(message: &str, width: u32) -> Vec<String> {
    text::wrap_with(message, width, text::WrapOptions::PLAIN)
}

/// Return the paired row that shows each source line.
fn source_rows(rows: &[SideRow]) -> BTreeMap<(Side, usize), usize> {
    let mut sources = BTreeMap::new();
    for (row, pair) in rows.iter().enumerate() {
        if let SideRow::Pair { old, new, .. } = pair {
            if let Some(line) = old {
                sources.insert((Side::Old, *line), row);
            }
            if let Some(line) = new {
                sources.insert((Side::New, *line), row);
            }
        }
    }
    sources
}

#[cfg(test)]
mod tests {
    use std::{
        fmt::Write as _,
        ptr,
        sync::Arc,
        time::{Duration, Instant},
    };

    use canopy::{
        Widget,
        error::Result,
        geom::{Point, Size},
        layout::{LayoutOverride, ScrollAxis, ScrollOp},
        testing::{ManualClock, harness::Harness},
    };
    use proptest::prelude::*;

    use super::{
        DiffLayout, DiffModel, DiffRow, DiffSection, DiffView, LOADING_DELAY, Scope, Side, SideRow,
        header_text, side_rows,
    };
    use crate::{
        Container, Spinner,
        editor::{TextPosition, TextRange},
        regex_search::{CompiledQuery, SearchQuery, match_ranges},
        view_search::{self, Keep, Searchable},
    };

    /// Return the spinner frame of the loading label, if it shows.
    fn loading_frame(harness: &Harness) -> Option<char> {
        let top = harness.tbuf().lines()[0].trim_end().to_string();
        top.strip_suffix(" diffing")?.chars().last()
    }

    /// Build a view of a small diff on `clock`, with motion or at rest.
    fn loading_harness(clock: &Arc<ManualClock>, motion: bool) -> Result<Harness> {
        let model = DiffModel::from_texts("old\n", "new\n");
        let mut harness = Harness::builder(DiffView::new(model))
            .size(30, 3)
            .clock(Arc::clone(clock))
            .motion(motion)
            .build()?;
        harness.render()?;
        Ok(harness)
    }

    #[test]
    fn with_motion_the_loading_spinner_turns_on_the_driver_clock() -> Result<()> {
        let clock = Arc::new(ManualClock::new());
        let mut harness = loading_harness(&clock, true)?;
        harness.with_root_widget(DiffView::set_loading);
        harness.render()?;
        assert_eq!(loading_frame(&harness), None, "a short wait shows nothing");
        // The view polls itself: no host ticks it.
        harness.wait_until(Duration::from_secs(10), |harness| {
            clock.advance(Spinner::LINE.period())?;
            Ok(loading_frame(harness) == Some(Spinner::LINE.step(3)))
        })?;
        harness.with_root_widget(|view: &mut DiffView| {
            view.set_model(DiffModel::from_texts("a\n", "b\n"));
        });
        harness.render()?;
        assert_eq!(loading_frame(&harness), None, "a model ends the wait");
        Ok(())
    }

    #[test]
    fn at_rest_the_loading_spinner_shows_its_first_frame_and_never_polls() -> Result<()> {
        let clock = Arc::new(ManualClock::new());
        let mut harness = loading_harness(&clock, false)?;
        harness.with_root_widget(DiffView::set_loading);
        harness.render()?;
        let poll = harness.with_root_widget_context(|view: &mut DiffView, ctx| view.poll(ctx))?;
        assert_eq!(poll, None, "a view at rest schedules no repaint");
        assert_eq!(loading_frame(&harness), None);
        clock.advance(LOADING_DELAY * 3)?;
        harness.render()?;
        assert_eq!(loading_frame(&harness), Some(Spinner::LINE.step(0)));
        Ok(())
    }

    #[test]
    fn paired_panes_wrap_equally_and_keep_the_divider_through_empty_rows() -> Result<()> {
        for width in [31, 32] {
            let view = DiffView::new(DiffModel::from_texts(
                "abcdefghijklmnopqrstuvwx\nshared\n",
                "ABCDEFGHIJKLMNOPQRSTUVWXtail\nshared\n",
            ))
            .with_layout(DiffLayout::SideBySide);
            let mut harness = Harness::builder(view).size(width, 8).build()?;
            harness.render()?;
            let rows = harness.tbuf().lines();
            let separator = if width == 31 { "│" } else { "│ " };
            assert_eq!(
                rows[0],
                format!("-1 abcdefghijkl{separator}+1 ABCDEFGHIJKL")
            );
            assert_eq!(
                rows[1],
                format!("   mnopqrstuvwx{separator}   MNOPQRSTUVWX")
            );
            assert_eq!(
                rows[2],
                format!("               {separator}   tail        ")
            );
            assert!(
                rows[3].contains("shared"),
                "paired lines stay aligned after wrapping"
            );
            for y in 0..8 {
                assert_eq!(
                    harness.buf().get(Point::new(15, y)).expect("divider").ch,
                    '│'
                );
            }
            harness.with_root_widget_context(|_: &mut DiffView, ctx| {
                assert_eq!(
                    ctx.view().canvas.w,
                    width,
                    "paired code never scrolls horizontally"
                );
                Ok(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn wrapped_search_and_hunks_follow_width_changes() -> Result<()> {
        let old = format!(
            "{}old needle\nshared\nold last\n{}",
            "a".repeat(48),
            "tail\n".repeat(10)
        );
        let new = format!(
            "{}new needle\nshared\nnew last\n{}",
            "b".repeat(48),
            "tail\n".repeat(10)
        );
        let view =
            DiffView::new(DiffModel::from_texts(old, new)).with_layout(DiffLayout::SideBySide);
        let mut harness = Harness::builder(view).size(33, 4).build()?;
        harness.render()?;
        harness.with_root_widget_context(|view: &mut DiffView, ctx| {
            view.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)?;
            view.search_next(ctx, 1)
        })?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("needle"));
        let current = harness.canopy.style().resolve(view_search::CURRENT);
        let point = harness.with_root_widget_context(|view: &mut DiffView, ctx| {
            let geometry = view.geometry(ctx.view().view_rect().w);
            let area = view.match_area(&view.matches[1], &geometry);
            Ok(Point::new(area.tl.x, area.tl.y - ctx.view().scroll.y))
        })?;
        assert_eq!(
            harness.buf().get(point).expect("wrapped match").style.bg,
            current.bg.solid_color().expect("solid search style"),
            "wrapped match at {point:?}: {:?}",
            harness.tbuf().lines()
        );
        harness.canopy.set_screen_size(Size::new(25, 4))?;
        harness.render()?;
        harness.with_root_widget_context(|view: &mut DiffView, ctx| {
            view.search_next(ctx, 0)?;
            assert_eq!(view.change_heads(25), [0, 9]);
            Ok(())
        })?;
        harness.render()?;
        assert!(
            harness.tbuf().contains_text("needle"),
            "a held match reveals its new wrapped row"
        );
        harness.with_root_widget_context(|view: &mut DiffView, ctx| {
            assert_eq!(ctx.view().scroll.x, 0);
            view.next_change(ctx);
            Ok(())
        })?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("new last"));
        harness.with_root_widget_context(|_: &mut DiffView, ctx| {
            assert_eq!(ctx.view().scroll.y, 9);
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn matches_keep_the_order_of_their_rows_when_the_width_changes() -> Result<()> {
        // In a narrow view the old line shows its match below that of the new
        // line, and in a wide view beside it.
        let old = format!("{}needle\n", "a".repeat(48));
        let view = DiffView::new(DiffModel::from_texts(old, "needle\n"))
            .with_layout(DiffLayout::SideBySide);
        let mut harness = Harness::builder(view).size(33, 8).build()?;
        harness.render()?;
        let sides = |view: &DiffView| -> Vec<Side> {
            view.matches.iter().map(|found| found.side).collect()
        };
        harness.with_root_widget_context(|view: &mut DiffView, ctx| {
            view.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)?;
            view.search_next(ctx, 1)?;
            assert_eq!(sides(view), [Side::New, Side::Old]);
            assert_eq!(view.search_position(), 2);
            Ok(())
        })?;
        for (width, order, position) in [
            (160, [Side::Old, Side::New], 1),
            (33, [Side::New, Side::Old], 2),
        ] {
            harness.canopy.set_screen_size(Size::new(width, 8))?;
            harness.render()?;
            let area = harness.with_root_widget_context(|view: &mut DiffView, ctx| {
                assert_eq!(sides(view), order, "at {width}");
                assert_eq!(
                    view.search_position(),
                    position,
                    "the same match is current"
                );
                let current = &view.matches[position - 1];
                assert_eq!(current.side, Side::Old);
                let rows = view.scroll_marks(ScrollAxis::Vertical, Size::new(width, 8));
                assert!(rows.is_sorted_by_key(|mark| mark.start));
                Ok(view.match_area(current, &view.geometry(ctx.view().view_rect().w)))
            })?;
            let style = harness.canopy.style().resolve(view_search::CURRENT);
            let cell = harness.buf().get(area.tl).expect("the current match");
            assert_eq!(cell.style.bg, style.bg.solid_color().expect("a colour"));
        }
        // A step goes to the match beside it, and not back up.
        harness.canopy.set_screen_size(Size::new(160, 8))?;
        harness.render()?;
        harness.with_root_widget_context(|view: &mut DiffView, ctx| view.search_next(ctx, 1))?;
        harness.with_root_widget(|view: &mut DiffView| {
            assert_eq!(view.search_position(), 2);
            assert_eq!(view.matches[1].side, Side::New);
        });
        Ok(())
    }

    /// Lines of the characters that measure in a way of their own: alone, in a
    /// cluster that a match can cut, or after a tab.
    fn lines_strategy() -> impl Strategy<Value = Vec<String>> {
        let piece = prop::sample::select(vec![
            "a",
            "word",
            " ",
            "\t",
            "\r",
            "漢",
            "e\u{301}",
            "\u{301}",
            "\u{93e}\u{93e}",
            "👩\u{200d}💻",
        ]);
        let line = prop::collection::vec(piece, 0..16).prop_map(|pieces| pieces.concat());
        prop::collection::vec(line, 1..4)
    }

    proptest! {
        #[test]
        fn the_rows_of_all_matches_agree_with_the_area_of_each(
            shared in lines_strategy(),
            old in lines_strategy(),
            new in lines_strategy(),
            layout in prop::sample::select(vec![DiffLayout::Unified, DiffLayout::SideBySide]),
            starts in prop::collection::vec((0usize..10, 0usize..50), 0..40),
            widths in (0u32..40, 0u32..40),
        ) {
            let text = |own: &[String]| [&shared, own].concat().join("\n");
            let model = DiffModel::from_texts(text(&old), text(&new));
            let mut view = DiffView::new(model).with_layout(layout);
            let starts = starts.into_iter().map(|(line, column)| TextPosition::new(line, column));
            view.place_matches(starts.map(|start| TextRange::new(start, start)).collect(), widths.0);
            let geometry = view.geometry(widths.1);
            let areas = view.matches.iter().map(|found| view.match_area(found, &geometry));
            let each: Vec<_> = areas.map(|area| area.tl.y).collect();
            prop_assert_eq!(view.match_rows(&geometry), each);
        }
    }

    #[test]
    fn a_search_in_one_long_line_takes_one_pass() {
        // A minified file holds all of its text on one line.
        let old = "{\"a\":1,".repeat(9_000);
        let model = DiffModel::from_texts(old.as_str(), format!("{old}}}"));
        let query = CompiledQuery::new(&SearchQuery::literal("a")).expect("a literal query");
        for (layout, rows) in [(DiffLayout::Unified, 2), (DiffLayout::SideBySide, 1_000)] {
            let mut view = DiffView::new(model.clone()).with_layout(layout);
            let started = Instant::now();
            view.place_matches(match_ranges(&query, &view.search_text()), 120);
            let marks = view.scroll_marks(ScrollAxis::Vertical, Size::new(120, 24));
            // A pass for each match takes a minute, and one pass milliseconds.
            assert!(started.elapsed() < Duration::from_secs(2), "{layout:?}");
            assert_eq!(view.search_matches(), 18_000);
            assert!(marks.len() >= rows, "a mark on each row: {}", marks.len());
        }
    }

    /// Return the code cells of `row`, one character for each, and what each
    /// shows: `c` for the current match, `m` for another match, or `.`. A `<`
    /// holds the second half of a wide character.
    fn painted(harness: &Harness, row: u32) -> (String, String) {
        let [current, other] = [view_search::CURRENT, view_search::MATCH].map(|path| {
            let style = harness.canopy.style().resolve(path);
            style.bg.solid_color().expect("a colour")
        });
        (3..harness.buf().size().w)
            .map(|x| {
                let cell = harness.buf().get(Point { x, y: row }).expect("a cell");
                let shown = match cell.style.bg {
                    ground if ground == current => 'c',
                    ground if ground == other => 'm',
                    _ => '.',
                };
                (if cell.continuation { '<' } else { cell.ch }, shown)
            })
            .unzip()
    }

    #[test]
    fn matches_paint_the_cells_in_view_at_either_edge() -> Result<()> {
        let needles = "ab needle cd needle ef";
        let wide = "漢字漢字abcdefghij";
        let tabs = "\tab\tcd efghijkl";
        let marks = "xe\u{301}e\u{301}\u{301}yyyyyyyyy";
        // The view shows six columns of code from `scroll` on.
        for (line, query, step, scroll, cells, shown) in [
            // A match.
            (needles, "needle", 0, 3, "needle", "cccccc"),
            // A match cut by the left edge.
            (needles, "needle", 0, 5, "edle c", "cccc.."),
            // A match cut by the right edge.
            (needles, "needle", 0, 10, "cd nee", "...mmm"),
            // A match past both edges.
            (needles, "needle cd", 0, 4, "eedle ", "cccccc"),
            // Two matches.
            (needles, "e", 1, 3, "needle", ".mc..m"),
            // A wide character cut by the left edge.
            (wide, "字", 0, 3, " 漢<字<a", "c..mm."),
            // A wide character cut by the right edge.
            (wide, "字", 0, 1, " 字<漢< ", ".cc..."),
            // A tab across the left edge.
            (tabs, "\t", 0, 2, "  ab  ", "cc..mm"),
            // A tab across the right edge.
            (tabs, "\t", 1, 1, "   ab ", "mmm..c"),
            // Matches inside characters.
            (marks, "\u{301}", 0, 0, "xeeyyy", ".cm..."),
            // The first match of a character.
            (marks, "\u{301}", 1, 0, "xeeyyy", ".mc..."),
            // The second match of a character.
            (marks, "\u{301}", 2, 0, "xeeyyy", ".mm..."),
        ] {
            let view = DiffView::new(DiffModel::from_texts(line, line));
            let mut harness = Harness::builder(view).size(9, 2).build()?;
            harness.render()?;
            harness.with_root_widget_context(|view: &mut DiffView, ctx| {
                view.set_search(ctx, SearchQuery::literal(query), Keep::Nothing)?;
                view.search_next(ctx, step)
            })?;
            harness.render()?;
            harness.with_root_widget_context(|_: &mut DiffView, ctx| {
                ctx.scroll(ScrollOp::To(Point { x: scroll, y: 0 }));
                assert_eq!(ctx.view().scroll.x, scroll);
                Ok(())
            })?;
            harness.render()?;
            let expected = (cells.into(), shown.into());
            assert_eq!(painted(&harness, 0), expected, "{line:?} from {scroll}");
        }
        Ok(())
    }

    #[test]
    fn matches_in_a_character_that_narrows_paint_in_the_order_of_the_line() -> Result<()> {
        // Without its variation selector, the watch takes two columns, so the
        // match of the selector lies a row below that of what follows it.
        for (line, pattern, shown) in [
            ("⌚\u{fe0e}ab", "\u{fe0e}|a", "mc."),
            ("⌚\u{fe0e}\u{301}ab", "\u{fe0e}|\u{301}", "c.."),
        ] {
            let view = DiffView::new(DiffModel::from_texts(line, line))
                .with_layout(DiffLayout::SideBySide);
            let mut harness = Harness::builder(view).size(9, 3).build()?;
            harness.render()?;
            harness.with_root_widget_context(|view: &mut DiffView, ctx| {
                view.set_search(ctx, SearchQuery::regex(pattern), Keep::Nothing)?;
                let starts = view.matches.iter().map(|found| found.columns.start);
                assert_eq!(starts.collect::<Vec<_>>(), [2, 1]);
                Ok(())
            })?;
            harness.render()?;
            let rows = (0..3).map(|row| painted(&harness, row).1.remove(0));
            assert_eq!(rows.collect::<String>(), shown);
        }
        Ok(())
    }

    #[test]
    fn a_long_line_renders_its_matches_in_one_pass() -> Result<()> {
        let line = "{\"a\":1,".repeat(18_000);
        let view = DiffView::new(DiffModel::from_texts("", line));
        let mut harness = Harness::builder(view).size(40, 4).build()?;
        harness.render()?;
        harness.with_root_widget_context(|view: &mut DiffView, ctx| {
            view.set_search(ctx, SearchQuery::literal("a"), Keep::Nothing)
        })?;
        let started = Instant::now();
        harness.render()?;
        // A scan of the matches for each character takes many seconds, and one
        // pass milliseconds.
        assert!(started.elapsed() < Duration::from_secs(2));
        let (cells, shown) = painted(&harness, 0);
        assert!(cells.starts_with("{\"a\":1,{\"a\""), "{cells}");
        assert!(shown.starts_with("..c......m"), "{shown}");
        Ok(())
    }

    #[test]
    fn wrapped_panes_preserve_tabs_wide_graphemes_and_combining_marks() -> Result<()> {
        let source = "abc\t界e\u{301}fghijklmnopqrst\n";
        let view = DiffView::new(DiffModel::from_texts(source, source))
            .with_layout(DiffLayout::SideBySide);
        let mut harness = Harness::builder(view).size(33, 10).build()?;
        harness.render()?;
        for start in [3, 20] {
            let mut text = String::new();
            for y in 0..10 {
                for x in start..start + 13 {
                    let cell = harness.buf().get(Point::new(x, y)).expect("code cell");
                    if !cell.continuation && cell.ch != '\0' && !cell.ch.is_whitespace() {
                        text.push(cell.ch);
                        text.push_str(&cell.suffix);
                    }
                }
            }
            assert_eq!(text, source.replace(['\t', '\n'], ""));
        }
        Ok(())
    }

    #[test]
    fn switching_layout_keeps_the_model_and_refreshes_search_rows() -> Result<()> {
        let model = DiffModel::from_texts("old needle\n", "new needle\n");
        let mut harness = Harness::builder(DiffView::new(model.clone()))
            .size(50, 5)
            .build()?;
        harness.render()?;
        harness.with_root_widget_context(|view: &mut DiffView, ctx| {
            view.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)?;
            view.search_next(ctx, 1)?;
            view.set_loading();
            view.set_layout(DiffLayout::Unified);
            assert_eq!(view.revision(), 0, "the current layout is a no-op");
            assert_eq!((view.search_matches(), view.search_position()), (2, 2));

            view.set_layout(DiffLayout::SideBySide);
            assert_eq!(view.layout(), DiffLayout::SideBySide);
            assert!(ptr::eq(view.diff(), model.diff()));
            assert!(ptr::eq(view.rows(), model.rows.as_ref()));
            assert!(view.loading.running());
            assert_eq!(view.revision(), 1);
            assert_eq!(view.search_matches(), 0, "the host refreshes its query");
            view.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)?;
            assert_eq!((view.search_matches(), view.search_position()), (2, 1));
            assert!(view.matches.iter().all(|found| found.row == 0));

            view.set_layout(DiffLayout::Unified);
            assert_eq!(view.revision(), 2);
            assert!(ptr::eq(view.diff(), model.diff()));
            view.set_model(model.clone());
            assert_eq!(view.layout(), DiffLayout::Unified);
            view.set_message("binary file");
            view.set_layout(DiffLayout::SideBySide);
            assert_eq!(view.message(), Some("binary file"));
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn regression_a_built_message_hides_the_model() -> Result<()> {
        let same = "same\n".repeat(20);
        let old = format!("{same}old\n{same}");
        let new = format!("{same}new\n{same}");
        let model = || DiffModel::from_texts(old.clone(), new.clone());
        let canvas = |view: DiffView| -> Result<(Size, u32)> {
            let mut harness = Harness::builder(view).size(20, 5).build()?;
            harness.render()?;
            harness.with_root_widget_context(|view: &mut DiffView, ctx| {
                view.next_change(ctx);
                view.next_change(ctx);
                Ok(())
            })?;
            harness.render()?;
            let root = harness.root;
            let view = harness
                .canopy
                .with_root_view(|ctx| ctx.view_of(root).expect("view"));
            Ok((view.canvas, view.scroll.y))
        };
        let mut set = DiffView::new(model());
        set.set_message("Choose a file");
        let built = DiffView::new(model()).with_message("Choose a file");
        assert!(built.rows().is_empty(), "the message hides the model");
        assert_eq!(built.search_text(), "");
        let (built, scroll) = canvas(built)?;
        assert_eq!(built, canvas(set)?.0, "the canvas of the message");
        assert_eq!(scroll, 0, "a message has no changes to step through");
        Ok(())
    }

    #[test]
    fn a_message_wraps_to_the_view_width() -> Result<()> {
        let mut view = DiffView::new(DiffModel::from_texts("a\n", "b\n"));
        view.set_message("Unresolved conflict: deleted by them. The worktree matches HEAD.");
        let mut harness = Harness::builder(view).size(25, 6).build()?;
        harness.render()?;
        let lines = harness.tbuf().lines();
        assert_eq!(
            lines.iter().map(|line| line.trim_end()).collect::<Vec<_>>(),
            [
                "Unresolved conflict:",
                "deleted by them. The",
                "worktree matches HEAD.",
                "",
                "",
                ""
            ]
        );
        Ok(())
    }

    #[test]
    fn a_side_by_side_message_has_no_divider() -> Result<()> {
        let view = DiffView::new(DiffModel::from_texts("a\n", "b\n"))
            .with_layout(DiffLayout::SideBySide)
            .with_message("Unresolved conflict: deleted by them.");
        let mut harness = Harness::builder(view).size(25, 3).build()?;
        harness.render()?;
        let lines = harness.tbuf().lines();
        assert_eq!(
            lines.iter().map(|line| line.trim_end()).collect::<Vec<_>>(),
            ["Unresolved conflict:", "deleted by them.", ""]
        );
        Ok(())
    }

    #[test]
    fn hunk_navigation_uses_display_rows_in_both_layouts() -> Result<()> {
        let shared = (0..10)
            .map(|index| format!("shared {index}\n"))
            .collect::<String>();
        let tail = (0..6)
            .map(|index| format!("tail {index}\n"))
            .collect::<String>();
        let old = format!("{}{}old last\n{}", "old\n".repeat(8), shared, tail);
        let new = format!("new\n{shared}new last\n{tail}");
        for (scope, unified_head, paired_head) in
            [(Scope::WholeFile, 19, 18), (Scope::Context(0), 11, 10)]
        {
            for (mode, head) in [
                (DiffLayout::Unified, unified_head),
                (DiffLayout::SideBySide, paired_head),
            ] {
                let view = DiffView::new(DiffModel::from_texts(&old, &new))
                    .with_scope(scope)
                    .with_layout(mode);
                let mut harness = Harness::builder(view).size(80, 2).build()?;
                harness.render()?;
                harness.with_root_widget_context(|view: &mut DiffView, ctx| {
                    assert_eq!(view.change_heads(80), [0, head]);
                    view.next_change(ctx);
                    Ok(())
                })?;
                harness.render()?;
                harness.with_root_widget_context(|view: &mut DiffView, ctx| {
                    assert_eq!(
                        ctx.view().scroll.y,
                        u32::try_from(head).expect("a short fixture")
                    );
                    view.prev_change(ctx);
                    Ok(())
                })?;
                harness.render()?;
                harness.with_root_widget_context(|_: &mut DiffView, ctx| {
                    assert_eq!(ctx.view().scroll.y, 0);
                    Ok(())
                })?;
            }
        }
        Ok(())
    }

    #[test]
    fn the_first_next_change_goes_to_a_first_change_below_the_view() -> Result<()> {
        let shared = (0..10)
            .map(|index| format!("shared {index}\n"))
            .collect::<String>();
        let old = format!("{shared}old one\n{shared}old two\n{shared}");
        let new = format!("{shared}new one\n{shared}new two\n{shared}");
        let view = DiffView::new(DiffModel::from_texts(&old, &new));
        let mut harness = Harness::builder(view).size(80, 4).build()?;
        harness.render()?;
        harness.with_root_widget_context(|view: &mut DiffView, ctx| {
            assert_eq!(view.change_heads(80), [10, 22]);
            view.next_change(ctx);
            Ok(())
        })?;
        harness.render()?;
        harness.with_root_widget_context(|view: &mut DiffView, ctx| {
            assert_eq!(ctx.view().scroll.y, 10, "the first change");
            view.next_change(ctx);
            Ok(())
        })?;
        harness.render()?;
        harness.with_root_widget_context(|_: &mut DiffView, ctx| {
            assert_eq!(ctx.view().scroll.y, 22, "the second change");
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn the_previous_change_stays_put_above_the_first_change() -> Result<()> {
        let shared = "shared\n".repeat(10);
        let old = format!("{shared}old\n{shared}");
        let new = format!("{shared}new\n{shared}");
        let view = DiffView::new(DiffModel::from_texts(&old, &new));
        let mut harness = Harness::builder(view).size(80, 4).build()?;
        harness.render()?;
        for (step, row) in [(-1, 0), (1, 10), (-1, 10)] {
            harness.with_root_widget_context(|view: &mut DiffView, ctx| {
                assert_eq!(view.change_heads(80), [10]);
                if step < 0 {
                    view.prev_change(ctx);
                } else {
                    view.next_change(ctx);
                }
                Ok(())
            })?;
            harness.render()?;
            harness.with_root_widget_context(|_: &mut DiffView, ctx| {
                assert_eq!(ctx.view().scroll.y, row, "after a step of {step}");
                Ok(())
            })?;
        }
        Ok(())
    }

    /// Lines that a fixture shares, and the lines that it changes.
    fn changed_text(shared: &[usize]) -> (String, String) {
        let (mut old, mut new) = (String::new(), String::new());
        for (index, &count) in shared.iter().enumerate() {
            if index > 0 {
                writeln!(old, "old {index}").expect("a string takes text");
                writeln!(new, "new {index}").expect("a string takes text");
            }
            for text in [&mut old, &mut new] {
                text.push_str(&"shared\n".repeat(count));
            }
        }
        (old, new)
    }

    /// Scrolls to `row` when there is one, takes a step, and returns the row of
    /// the view after it.
    fn step_from(harness: &mut Harness, row: Option<u32>, step: isize) -> Result<u32> {
        harness.with_root_widget_context(|view: &mut DiffView, ctx| {
            if let Some(y) = row {
                ctx.scroll(ScrollOp::To(Point { x: 0, y }));
            }
            view.step_change(ctx, step);
            Ok(())
        })?;
        harness.render()?;
        harness.with_root_widget_context(|_: &mut DiffView, ctx| Ok(ctx.view().scroll.y))
    }

    #[test]
    fn a_step_starts_from_a_view_that_moved_since_the_last_one() -> Result<()> {
        let (old, new) = changed_text(&[10, 10, 10, 10, 20]);
        let view = DiffView::new(DiffModel::from_texts(old, new));
        let mut harness = Harness::builder(view).size(80, 4).build()?;
        harness.render()?;
        harness.with_root_widget(|view: &mut DiffView| {
            assert_eq!(view.change_heads(80), [10, 22, 34, 46]);
        });
        for (row, step, reached, why) in [
            (None, 1, 10, "the first change"),
            (Some(27), 1, 34, "on from a view that moved down"),
            (None, 1, 46, "on from the last step"),
            (Some(12), 1, 22, "on from a view that moved up"),
            (Some(40), -1, 34, "back from a view that moved down"),
            (None, -1, 22, "back from the last step"),
            (Some(47), 1, 47, "no change is left below"),
            (None, -1, 46, "back to the last change"),
            (Some(4), -1, 4, "no change is above"),
        ] {
            assert_eq!(step_from(&mut harness, row, step)?, reached, "{why}");
        }
        Ok(())
    }

    #[test]
    fn a_step_counts_changes_that_the_end_of_the_view_holds() -> Result<()> {
        // The last two changes start past the last row that the view scrolls
        // to, so the steps to them leave the view in one place.
        let (old, new) = changed_text(&[10, 10, 1, 1]);
        let view = DiffView::new(DiffModel::from_texts(old, new));
        let mut harness = Harness::builder(view).size(80, 10).build()?;
        harness.render()?;
        harness.with_root_widget(|view: &mut DiffView| {
            assert_eq!(view.change_heads(80), [10, 22, 25]);
        });
        for (step, reached) in [(1, 10), (1, 18), (1, 18), (-1, 18), (-1, 10)] {
            assert_eq!(step_from(&mut harness, None, step)?, reached);
        }
        Ok(())
    }

    #[test]
    fn model_clones_share_storage_while_view_builders_replace_only_their_rows() {
        let model = DiffModel::from_texts(
            "alpha\tone\nold needle\nshared\n",
            "alpha\tone\nnew needle\nshared\n",
        );
        let cloned = model.clone();
        assert!(ptr::eq(model.diff(), cloned.diff()));

        let mut view = DiffView::new(cloned);
        let other = DiffView::new(model.clone()).with_layout(DiffLayout::SideBySide);
        assert!(ptr::eq(view.diff(), other.diff()));
        assert!(ptr::eq(view.rows(), other.rows()));
        let original_rows = other.rows().to_vec();
        let original_widths = (other.model().old_width, other.model().new_width);

        view = view.with_scope(Scope::Context(0));
        assert!(ptr::eq(view.diff(), model.diff()));
        assert!(!ptr::eq(view.rows(), other.rows()));
        assert!(!view.search_text().contains("shared"));
        assert_eq!(other.rows(), original_rows);
        assert_eq!(other.scope(), Scope::WholeFile);
        assert_eq!(other.revision(), 0);

        let scoped_rows = view.model().rows.clone();
        view = view.with_tab_stop(16);
        assert!(!ptr::eq(view.rows(), scoped_rows.as_ref()));
        assert_eq!(view.rows(), scoped_rows.as_ref());
        assert_ne!(
            (view.model().old_width, view.model().new_width),
            original_widths
        );
        assert!(ptr::eq(view.diff(), model.diff()));
        assert_eq!(other.rows(), original_rows);
        assert_eq!(
            (other.model().old_width, other.model().new_width),
            original_widths
        );
        assert_eq!(other.model().tab_stop, super::DEFAULT_TAB_STOP);

        let original = DiffView::new(model);
        assert!(ptr::eq(original.rows(), other.rows()));
        assert_eq!(original.rows(), original_rows);
        assert_eq!(original.scope(), Scope::WholeFile);
        assert_eq!(
            (original.model().old_width, original.model().new_width),
            original_widths
        );
    }

    #[test]
    fn views_from_model_clones_keep_search_and_loading_state_independent() -> Result<()> {
        let model = DiffModel::from_texts("old needle\n", "new needle\n");
        let mut first = Harness::builder(DiffView::new(model.clone()))
            .size(50, 5)
            .build()?;
        let mut second =
            Harness::builder(DiffView::new(model.clone()).with_layout(DiffLayout::SideBySide))
                .size(50, 5)
                .build()?;
        first.render()?;
        second.render()?;
        for harness in [&mut first, &mut second] {
            harness.with_root_widget_context(|view: &mut DiffView, ctx| {
                view.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)
            })?;
        }
        first.with_root_widget_context(|view: &mut DiffView, ctx| {
            view.search_next(ctx, 1)?;
            view.set_loading();
            assert_eq!((view.search_matches(), view.search_position()), (2, 2));
            view.set_model(model.clone());
            assert!(ptr::eq(view.diff(), model.diff()));
            assert_eq!(view.revision(), 1);
            assert_eq!((view.search_matches(), view.search_position()), (0, 0));
            assert!(!view.loading.running());
            assert!(!view.sections[0].prepared);
            Ok(())
        })?;
        second.with_root_widget_context(|view: &mut DiffView, _| {
            assert!(ptr::eq(view.diff(), model.diff()));
            assert_eq!(view.layout, DiffLayout::SideBySide);
            assert!(!view.sections[0].side_rows.is_empty());
            assert_eq!(view.revision(), 0);
            assert_eq!((view.search_matches(), view.search_position()), (2, 1));
            assert!(!view.loading.running());
            assert!(view.sections[0].prepared);
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn search_highlights_both_versions_and_wraps_in_each_layout() -> Result<()> {
        for mode in [DiffLayout::Unified, DiffLayout::SideBySide] {
            let view = DiffView::new(DiffModel::from_texts(
                "alpha\nold needle\nsame needle\n",
                "alpha\nnew needle\nsame needle\n",
            ))
            .with_layout(mode);
            let mut harness = Harness::builder(view).size(50, 5).build()?;
            harness.render()?;
            harness.with_root_widget_context(|view: &mut DiffView, ctx| {
                assert_eq!(
                    view.search_text(),
                    "alpha\nold needle\nnew needle\nsame needle"
                );
                view.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)?;
                assert_eq!((view.search_matches(), view.search_position()), (3, 1));
                Ok(())
            })?;
            harness.render()?;
            let current = harness.canopy.style().resolve(view_search::CURRENT);
            let cell = harness.buf().get(Point::new(7, 1)).expect("first match");
            assert_eq!(
                cell.style.bg,
                current.bg.solid_color().unwrap(),
                "the removed text is highlighted"
            );
            harness.with_root_widget_context(|view: &mut DiffView, ctx| {
                view.search_next(ctx, 1)?;
                assert_eq!(view.search_position(), 2);
                Ok(())
            })?;
            harness.render()?;
            let point = match mode {
                DiffLayout::Unified => Point::new(7, 2),
                DiffLayout::SideBySide => Point::new(33, 1),
            };
            assert_eq!(
                harness.buf().get(point).expect("added match").style.bg,
                current.bg.solid_color().unwrap()
            );
            harness.with_root_widget_context(|view: &mut DiffView, ctx| {
                view.search_next(ctx, -2)?;
                assert_eq!(view.search_position(), 3, "backwards navigation wraps");
                let revision = view.revision();
                view.set_model(DiffModel::from_texts("", "replacement\n"));
                assert_ne!(view.revision(), revision);
                assert_eq!(
                    view.search_matches(),
                    0,
                    "old matches leave with their model"
                );
                Ok(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn scripts_step_through_read_and_clear_the_search() -> Result<()> {
        let view = DiffView::new(DiffModel::from_texts(
            "old needle\nneedle\n",
            "new needle\nneedle\n",
        ));
        let mut harness = Harness::builder(view)
            .register::<DiffView>()
            .size(30, 5)
            .build()?;
        harness.render()?;
        harness.with_root_widget_context(|view: &mut DiffView, ctx| {
            view.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)
        })?;
        harness.script(
            r#"
            canopy.assert(diff_view.search_matches() == 3, "the matches of both versions")
            canopy.assert(diff_view.search_position() == 1, "the first match is current")
            canopy.run(command.diff_view.search_next(1))
            canopy.assert(diff_view.search_position() == 2, "the next match")
            canopy.run(command.diff_view.search_next(-2))
            canopy.assert(diff_view.search_position() == 3, "a step back wraps")
            diff_view.clear_search()
            canopy.assert(diff_view.search_matches() == 0, "no match is left")
            canopy.assert(diff_view.search_position() == 0, "no match is current")
            "#,
        )
    }

    #[test]
    fn an_empty_query_drops_the_matches_and_the_error() -> Result<()> {
        let view = DiffView::new(DiffModel::from_texts("needle\n", "needles\n"));
        let mut harness = Harness::builder(view).size(30, 5).build()?;
        harness.render()?;
        harness.with_root_widget_context(|view: &mut DiffView, ctx| {
            for (query, matches) in [
                (SearchQuery::literal("needle"), 2),
                (SearchQuery::regex("("), 0),
            ] {
                view.set_search(ctx, query, Keep::Nothing)?;
                assert_eq!(view.search_matches(), matches);
                view.set_search(ctx, SearchQuery::default(), Keep::Place)?;
                let status = view.search_status();
                assert_eq!((status.count, status.position), (0, 0));
                assert_eq!(status.error, None);
            }
            Ok(())
        })
    }

    #[test]
    fn search_omits_hidden_context() {
        let view = DiffView::new(DiffModel::from_texts(
            "alpha\nold\nshared\n",
            "alpha\nnew\nshared\n",
        ))
        .with_scope(Scope::Context(0));
        let text = view.search_text();
        assert!(text.contains("old\nnew"));
        assert!(!text.contains("alpha"));
        assert!(!text.contains("shared"));
    }

    #[test]
    fn side_rows_pair_removed_and_added_runs() {
        let rows = vec![
            DiffRow::Unchanged { old: 0, new: 0 },
            DiffRow::Removed { old: 1 },
            DiffRow::Removed { old: 2 },
            DiffRow::Added { new: 1 },
            DiffRow::Unchanged { old: 3, new: 2 },
        ];
        assert_eq!(
            side_rows(&rows),
            vec![
                SideRow::Pair {
                    old: Some(0),
                    new: Some(0),
                    changed: false
                },
                SideRow::Pair {
                    old: Some(1),
                    new: Some(1),
                    changed: true
                },
                SideRow::Pair {
                    old: Some(2),
                    new: None,
                    changed: true
                },
                SideRow::Pair {
                    old: Some(3),
                    new: Some(2),
                    changed: false
                },
            ]
        );
    }

    #[test]
    fn side_rows_pair_a_lone_addition_with_an_empty_old_side() {
        let rows = vec![
            DiffRow::Unchanged { old: 0, new: 0 },
            DiffRow::Added { new: 1 },
            DiffRow::Added { new: 2 },
        ];
        assert_eq!(
            side_rows(&rows),
            vec![
                SideRow::Pair {
                    old: Some(0),
                    new: Some(0),
                    changed: false
                },
                SideRow::Pair {
                    old: None,
                    new: Some(1),
                    changed: true
                },
                SideRow::Pair {
                    old: None,
                    new: Some(2),
                    changed: true
                },
            ]
        );
    }

    #[test]
    fn headers_name_both_ranges_one_based() {
        assert_eq!(header_text(&(0..3), &(0..2)), "@@ -1,3 +1,2 @@");
        assert_eq!(header_text(&(9..12), &(9..12)), "@@ -10,3 +10,3 @@");
    }

    #[test]
    fn a_header_names_the_line_before_an_empty_range() {
        assert_eq!(header_text(&(0..0), &(0..3)), "@@ -0,0 +1,3 @@");
        assert_eq!(header_text(&(4..6), &(4..4)), "@@ -5,2 +4,0 @@");
    }

    /// Build a view of three titled sections: a diff, a message, and an
    /// added file.
    fn sectioned(layout: DiffLayout) -> DiffView {
        let mut view = DiffView::new(DiffModel::from_texts("", "")).with_layout(layout);
        view.set_sections(vec![
            DiffSection::new(DiffModel::from_texts(
                "alpha\nold needle\n",
                "alpha\nnew needle\n",
            ))
            .with_title("a.txt"),
            DiffSection::message("Binary file").with_title("b.bin"),
            DiffSection::new(DiffModel::from_texts("", "added needle\n")).with_title("c.txt"),
        ]);
        view
    }

    /// Return the screen rows without their trailing blanks.
    fn trimmed(harness: &Harness) -> Vec<String> {
        harness
            .tbuf()
            .lines()
            .iter()
            .map(|line| line.trim_end().to_owned())
            .collect()
    }

    #[test]
    fn a_text_section_shows_its_lines_as_written() -> Result<()> {
        let mut view = DiffView::new(DiffModel::from_texts("", ""));
        view.set_sections(vec![
            DiffSection::text("Fix the long thing\n\nA body line that wraps.\nSigned: me\n")
                .with_title("Message"),
            DiffSection::new(DiffModel::from_texts("", "added needle\n")).with_title("c.txt"),
        ]);
        assert_eq!(view.message(), None, "text is no message");
        assert_eq!(
            view.search_text(),
            "\n\n\nadded needle",
            "text has no lines to search"
        );
        let mut harness = Harness::builder(view).size(20, 10).build()?;
        harness.render()?;
        assert_eq!(
            trimmed(&harness),
            [
                " Message",
                "Fix the long thing",
                "",
                "A body line that",
                "wraps.",
                "Signed: me",
                "",
                " c.txt",
                "+1 added needle",
                ""
            ],
            "each line starts a row, and wraps to the view"
        );
        let text = harness.canopy.style().resolve("diff_view/text");
        assert_eq!(
            harness.buf().get(Point::new(0, 1)).expect("text").style.fg,
            text.fg.solid_color().expect("a solid colour"),
        );
        let message = harness.canopy.style().resolve("diff_view/message");
        assert_ne!(text.fg, message.fg, "text does not read as a message");
        harness.with_root_widget(|view: &mut DiffView| {
            assert_eq!(view.section_starts(20), [0, 7]);
        });
        Ok(())
    }

    #[test]
    fn sections_show_one_after_the_other_under_their_titles() -> Result<()> {
        let mut harness = Harness::builder(sectioned(DiffLayout::Unified))
            .size(30, 11)
            .build()?;
        harness.render()?;
        assert_eq!(
            trimmed(&harness),
            [
                " a.txt",
                " 1 alpha",
                "-2 old needle",
                "+2 new needle",
                "",
                " b.bin",
                "Binary file",
                "",
                " c.txt",
                "+1 added needle",
                ""
            ]
        );
        let title = harness.canopy.style().resolve("diff_view/title");
        for row in [0, 5, 8] {
            assert_eq!(
                harness
                    .buf()
                    .get(Point::new(29, row))
                    .expect("a title")
                    .style
                    .bg,
                title.bg.solid_color().expect("a solid band"),
                "the title of row {row} is a band across the view"
            );
        }
        harness.with_root_widget(|view: &mut DiffView| {
            assert_eq!(view.section_starts(30), [0, 5, 8]);
            assert_eq!(
                view.rows().len(),
                3,
                "the queries of one diff read the first"
            );
        });
        Ok(())
    }

    #[test]
    fn paired_sections_keep_the_divider_to_the_rows_of_their_diffs() -> Result<()> {
        let mut harness = Harness::builder(sectioned(DiffLayout::SideBySide))
            .size(31, 11)
            .build()?;
        harness.render()?;
        assert_eq!(
            trimmed(&harness),
            [
                " a.txt",
                " 1 alpha       │ 1 alpha",
                "-2 old needle  │+2 new needle",
                "",
                " b.bin",
                "Binary file",
                "",
                " c.txt",
                "               │+1 added needle",
                "               │",
                "               │"
            ]
        );
        harness.with_root_widget(|view: &mut DiffView| {
            assert_eq!(view.section_starts(31), [0, 4, 7]);
        });
        Ok(())
    }

    #[test]
    fn search_and_change_movement_take_the_sections_as_one_text() -> Result<()> {
        for (mode, heads, found) in [
            (DiffLayout::Unified, [2, 5, 8], Point::new(9, 9)),
            (DiffLayout::SideBySide, [2, 4, 7], Point::new(25, 8)),
        ] {
            let mut harness = Harness::builder(sectioned(mode)).size(31, 11).build()?;
            harness.render()?;
            harness.with_root_widget_context(|view: &mut DiffView, ctx| {
                assert_eq!(
                    view.search_text(),
                    "\nalpha\nold needle\nnew needle\n\n\n\n\nadded needle",
                    "a title reads as an empty line, and a message as none"
                );
                assert_eq!(
                    view.change_heads(31),
                    heads,
                    "a change, a message's title, and the title over a first change"
                );
                view.set_search(ctx, SearchQuery::literal("bin"), Keep::Nothing)?;
                assert_eq!(view.search_matches(), 0, "a title holds no match");
                view.set_search(ctx, SearchQuery::regex("(old|added) needle"), Keep::Nothing)?;
                assert_eq!((view.search_matches(), view.search_position()), (2, 1));
                view.search_next(ctx, 1)
            })?;
            harness.render()?;
            let current = harness.canopy.style().resolve(view_search::CURRENT);
            assert_eq!(
                harness.buf().get(found).expect("the match").style.bg,
                current.bg.solid_color().expect("solid search style"),
                "{mode:?}: the match in the last section, at {found:?}: {:?}",
                harness.tbuf().lines()
            );
        }
        Ok(())
    }

    #[test]
    fn a_kept_match_stays_through_a_layout_and_an_earlier_section() -> Result<()> {
        let texts = |old: &str, new: &str| DiffModel::from_texts(old, new);
        let mut harness = Harness::builder(DiffView::new(texts("", "")))
            .size(50, 8)
            .build()?;
        harness.render()?;
        harness.with_root_widget_context(|view: &mut DiffView, ctx| {
            let needle = || SearchQuery::literal("needle");
            view.set_sections(vec![
                DiffSection::message("waits").with_title("a"),
                DiffSection::new(texts("needle 1\nneedle 2\n", "needle one\nneedle two\n"))
                    .with_title("b"),
            ]);
            view.set_search(ctx, needle(), Keep::Nothing)?;
            // Unified rows show the two removed lines before the two added.
            view.search_next(ctx, 2)?;
            assert_eq!((view.search_matches(), view.search_position()), (4, 3));

            // Side by side, the added line pairs with the first removed one.
            view.set_layout(DiffLayout::SideBySide);
            view.set_search(ctx, needle(), Keep::Place)?;
            assert_eq!(view.search_position(), 2, "the match on the same line");

            // The diff of the section above arrives with matches of its own,
            // and a second change comes before the host searches again.
            assert!(view.set_section(0, DiffSection::new(texts("", "needle\nneedle\n"))));
            view.set_layout(DiffLayout::Unified);
            view.set_search(ctx, needle(), Keep::Place)?;
            assert_eq!((view.search_matches(), view.search_position()), (6, 5));
            Ok(())
        })
    }

    #[test]
    fn a_search_before_the_first_layout_reveals_the_match_in_wrapped_rows() -> Result<()> {
        let line = |index: usize| format!("line {index} {}\n", "word ".repeat(12));
        let text = (0..60).map(line).collect::<String>();
        let model = DiffModel::from_texts(text.as_str(), text.replace("line 30", "needle 30"));
        let mut harness = Harness::builder(Container::column()).size(60, 8).build()?;
        harness.render()?;
        harness.with_root_widget_context(|_: &mut Container, ctx| {
            let view = DiffView::new(model).with_layout(DiffLayout::SideBySide);
            let view = ctx.create_detached(view)?;
            ctx.with_widget_mut(view, |view: &mut DiffView, ctx| {
                view.set_search(ctx, SearchQuery::literal("needle"), Keep::Nothing)
            })?;
            ctx.attach(ctx.node_id(), view)?;
            ctx.set_layout_override(view, LayoutOverride::fill())
        })?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("needle 30"));
        Ok(())
    }

    #[test]
    fn a_section_prepares_its_highlighters_only_in_view() -> Result<()> {
        let mut harness = Harness::builder(sectioned(DiffLayout::Unified))
            .size(30, 4)
            .build()?;
        harness.render()?;
        let prepared = |harness: &mut Harness| {
            harness.with_root_widget(|view: &mut DiffView| {
                view.sections
                    .iter()
                    .map(|section| section.prepared)
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(prepared(&mut harness), [true, false, false]);
        harness.with_root_widget_context(|view: &mut DiffView, ctx| {
            view.next_change(ctx);
            view.next_change(ctx);
            Ok(())
        })?;
        harness.render()?;
        assert_eq!(prepared(&mut harness), [true, true, true]);
        Ok(())
    }

    #[test]
    fn replacing_a_section_keeps_the_others() -> Result<()> {
        let mut harness = Harness::builder(sectioned(DiffLayout::Unified))
            .size(30, 11)
            .build()?;
        harness.render()?;
        harness.with_root_widget(|view: &mut DiffView| {
            let revision = view.revision();
            let arrived =
                DiffSection::new(DiffModel::from_texts("one\n", "one\ntwo\n")).with_title("b.txt");
            assert!(view.set_section(1, arrived));
            assert_ne!(view.revision(), revision, "the text changed");
            assert!(
                view.sections[0].prepared,
                "the first section keeps its state"
            );
            assert!(!view.sections[1].prepared);
            assert_eq!(view.section_starts(30), [0, 5, 9]);
            assert!(
                !view.set_section(3, DiffSection::message("none")),
                "the view holds three sections"
            );
        });
        harness.render()?;
        assert_eq!(
            trimmed(&harness)[5..8],
            [" b.txt", " 1 one", "+2 two"],
            "the section shows its diff"
        );
        Ok(())
    }
}
