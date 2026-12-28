//! Tabbed pages beneath a tab bar, and a tab bar alone for an owner that
//! shows its own pages.

use canopy::{
    Child, Context, EventOutcome, NodeId, Register, Setup, TypedId, ViewContext, Widget,
    commands::{Callback, ToArgValue},
    derive_commands,
    error::{Error, Result},
    geom::{Line, Point, Rect, Size},
    icon::Icon,
    input::Event,
    layout::{
        Edges, FrameInsets, FrameMode, Layout, LayoutOverride, MeasureConstraints, Measurement,
        Sizing,
    },
    render::Render,
    runtime::WidgetSemantics,
    text::{self, SpanLine},
    tree::FocusScope,
};

use crate::{BoxGlyphs, FrameSpec, frame_paint::BoxPaint, rows::is_primary_click};

/// Columns left blank between tab labels.
const TAB_GAP: u32 = 1;

/// Style paths of a solid tab: inactive, active, and active while focus is
/// within the tabs.
const SOLID: [&str; 3] = ["tabs/tab", "tabs/tab/active", "tabs/tab/active/focused"];
/// Style paths of the label of a bordered tab, by state as in [`SOLID`].
const LABEL: [&str; 3] = [
    "tabs/box/label",
    "tabs/box/label/active",
    "tabs/box/label/active/focused",
];
/// Style paths of the border of a bordered tab, by state as in [`SOLID`].
const BORDER: [&str; 3] = [
    "tabs/box/border",
    "tabs/box/border/active",
    "tabs/box/border/active/focused",
];

/// How the tab bar draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TabsLook {
    /// Each label on a filled run of cells, in a bar one row tall.
    #[default]
    Solid,
    /// Each label in an outline, with a row above and below it.
    Bordered(BoxGlyphs),
}

impl TabsLook {
    /// Return the rows that the bar takes.
    pub fn rows(self, _mode: FrameMode) -> u32 {
        match self {
            Self::Solid => 1,
            Self::Bordered(_) => 3,
        }
    }

    /// Reserve both sides only when a complete outline and at least one
    /// padded character fit. Painting, scrolling and clicks share this width.
    fn columns(self, bar: Rect) -> u32 {
        if matches!(self, Self::Bordered(_)) && bar.h >= 3 && bar.w >= 5 {
            2
        } else {
            0
        }
    }
}

/// Default bindings exposed through `tabs.default_bindings()`.
const DEFAULT_BINDINGS: &str = r#"
canopy.keymap({
    path = "**/tabs/**/",
    { key = "ctrl-PageDown", description = "Next tab", action = command.tabs.cycle(1) },
    { key = "ctrl-PageUp", description = "Previous tab", action = command.tabs.cycle(-1) },
})
"#;

/// A row of tabs over a set of pages, one page visible at a time.
///
/// Each page is a child node. Tabs hides every page but the active one. When a
/// switch hides the page that held focus, the page remembers the node that
/// held it, and focus moves into the new page: to the node that it remembers,
/// or to its first focusable node when it remembers none, or when that node
/// can no longer take focus. Under an open modal, the page that would get the
/// focus back counts as the one that holds it, and the focus moves as the modal
/// closes. When nothing holds the focus, as after a page with no focusable
/// node, a page that remembers a node gives the focus back to it.
///
/// The bar occupies the top rows of padding, as many as its [`TabsLook`]
/// takes. A solid bar paints `tabs/bar`, each label `tabs/tab`, and the active
/// label `tabs/tab/active`, or `tabs/tab/active/focused` while focus is within
/// the tabs. A bordered bar paints `tabs/box`, and each tab
/// `tabs/box/label` and `tabs/box/border`, with the same `active` and
/// `active/focused` suffixes. A bar wider than its view scrolls to the active
/// tab, by no more than that takes.
///
/// An owner that follows the active tab, whether a command or a click changes
/// it, sets [`Tabs::with_on_select`].
///
/// `tabs.default_bindings()` binds Ctrl with Page Down and Page Up to the next
/// and the previous tab, while focus is within the tabs.
pub struct Tabs {
    /// The tabs, in bar order.
    tabs: Vec<Tab>,
    /// Index of the active tab.
    active: usize,
    /// How the bar draws, and where it is scrolled.
    bar: Bar,
    /// Takes the index of a tab that a command or a click made active.
    on_select: Option<Callback<usize>>,
}

/// One tab: its label, its page, and the node that held focus when the page
/// was last left.
struct Tab {
    /// Text of the label in the bar.
    label: String,
    /// The page node.
    page: NodeId,
    /// The node of the page that held focus, or was to get it back from a
    /// modal, when a switch hid the page.
    focus: Option<NodeId>,
}

/// Return each tab's index, padded label, optional active icon, first column,
/// and width, border included.
fn spans<'a>(
    border: u32,
    labels: impl IntoIterator<Item = &'a str>,
    icons: &'a [Option<Icon<'static>>],
    icons_active: bool,
) -> impl Iterator<Item = (usize, String, Option<&'a Icon<'static>>, u32, u32)> {
    let mut next = 0u32;
    labels.into_iter().enumerate().map(move |(index, label)| {
        let icon = icons_active
            .then(|| icons.get(index).and_then(Option::as_ref))
            .flatten();
        let text = format!(" {label} ");
        let icon_w = icon.map_or(0, |ic| u32::from(ic.cols()));
        let width = text::width(&text)
            .saturating_add(icon_w)
            .saturating_add(border);
        let start = next;
        next = next.saturating_add(width).saturating_add(TAB_GAP);
        (index, text, icon, start, width)
    })
}

/// Return the first column to show of a bar in `view` columns that started at
/// `offset`: the nearest one that shows the tab at `active` whole, or the start
/// of that tab when the view is narrower than it.
///
/// A bar that fits starts at its first column, and a longer one leaves no
/// blank after its last tab.
fn reveal<'a>(
    offset: u32,
    view: u32,
    border: u32,
    labels: impl IntoIterator<Item = &'a str>,
    icons: &'a [Option<Icon<'static>>],
    icons_active: bool,
    active: usize,
) -> u32 {
    let mut tab = 0..0;
    let mut end = 0u32;
    for (index, _, icon, start, width) in spans(border, labels, icons, icons_active) {
        end = start.saturating_add(width);
        if index == active {
            // In a single column show the first letter instead of padding.
            if view == 1 {
                return start.saturating_add(1 + icon.map_or(0, |ic| u32::from(ic.cols())));
            }
            tab = start..end;
        }
    }
    offset
        .min(end.saturating_sub(view))
        .max(tab.end.saturating_sub(view))
        .min(tab.start)
}

/// How a bar of tabs draws, and where it is scrolled.
#[derive(Default)]
struct Bar {
    /// How the bar draws.
    look: TabsLook,
    /// The first column of the bar that its last frame showed.
    offset: u32,
}

impl Bar {
    /// Derive the same visible bar for painting and a newly routed click.
    fn rect(&self, ctx: &dyn ViewContext, header: bool) -> Rect {
        let view = ctx.view();
        if let Some(frame) = view.frame
            && header
        {
            return frame.header;
        }
        let mut area = view.outer_rect_local();
        area.h = self.look.rows(ctx.frame_mode()).min(area.h);
        area
    }

    /// Draw the bar of `labels` across the top rows of `outer`, scrolled to
    /// the tab at `active`, which is marked, and lit while `focused`.
    fn draw<'a>(
        &mut self,
        rndr: &mut Render,
        outer: Rect,
        labels: impl Iterator<Item = &'a str> + Clone,
        icons: &'a [Option<Icon<'static>>],
        active: usize,
        focused: bool,
    ) -> Result<()> {
        if outer.w == 0 || outer.h == 0 {
            return Ok(());
        }
        let look = self.look;
        let border = look.columns(outer);
        let icons_active = rndr.icons_active();
        self.offset = reveal(
            self.offset,
            outer.w,
            border,
            labels.clone(),
            icons,
            icons_active,
            active,
        );
        let bar = outer;
        let state = |index| match (index == active, focused) {
            (false, _) => 0,
            (true, false) => 1,
            (true, true) => 2,
        };
        match look {
            TabsLook::Solid => {
                rndr.fill("tabs/bar", bar, ' ')?;
                for (index, text, icon, start, _) in spans(border, labels, icons, icons_active) {
                    self.tab_label(rndr, SOLID[state(index)], bar, start, 0, &text, icon)?;
                }
            }
            TabsLook::Bordered(glyphs) => {
                rndr.fill("tabs/box", bar, ' ')?;
                let row = (bar.h - 1) / 2;
                for (index, text, icon, start, width) in spans(border, labels, icons, icons_active)
                {
                    let (ink, label) = (BORDER[state(index)], LABEL[state(index)]);
                    if border > 0 {
                        self.outline_tab(rndr, bar, start, width, ink, glyphs)?;
                    }
                    self.tab_label(
                        rndr,
                        label,
                        bar,
                        start.saturating_add(border / 2),
                        row,
                        &text,
                        icon,
                    )?;
                }
            }
        }
        Ok(())
    }

    /// A clipped label has no new side at the cut. Keep its complete
    /// horizontal rules and only the original left and right edges.
    fn outline_tab(
        &self,
        render: &mut Render,
        bar: Rect,
        start: u32,
        width: u32,
        style: &str,
        glyphs: BoxGlyphs,
    ) -> Result<()> {
        let end = start.saturating_add(width);
        let left = start.max(self.offset);
        let right = end.min(self.offset.saturating_add(bar.w));
        if left >= right {
            return Ok(());
        }
        let area = Rect::new(
            bar.tl.x + (left - self.offset),
            bar.tl.y,
            right - left,
            bar.h,
        );
        let mut spec = FrameSpec::outline(style);
        spec.use_glyphs(glyphs);
        if start != left {
            spec.sides.left = None;
        }
        if end != right {
            spec.sides.right = None;
        }
        let insets = FrameInsets {
            force_glyphs: glyphs.custom(),
            ..spec.insets()
        };
        let mut layout = insets.resolve(area, Edges::default(), render.frame_mode());
        // The resolver keeps a body cell for a *narrow* box. Here a full
        // tab has already been laid out and the cut may leave only its side.
        if area.w == 1 {
            layout.left = insets.left;
            layout.right = insets.right;
        }
        BoxPaint::new(&spec, layout).paint(render)
    }

    /// Draw a tab's label, optionally prefixed with an inline icon right after
    /// its leading space when scrolled cleanly into view.
    #[allow(
        clippy::too_many_arguments,
        reason = "mirrors Bar::text with one optional icon"
    )]
    fn tab_label(
        &self,
        rndr: &mut Render,
        style: &str,
        bar: Rect,
        start: u32,
        row: u32,
        text: &str,
        icon: Option<&Icon<'static>>,
    ) -> Result<()> {
        let Some(icon) = icon else {
            return self.text(rndr, style, bar, start, row, text);
        };
        let icon_w = u32::from(icon.cols());
        let total = text::width(text).saturating_add(icon_w);
        let cut = self.offset.saturating_sub(start);
        let x = start.saturating_sub(self.offset);
        let visible_w = total.saturating_sub(cut);
        if visible_w == 0 || x >= bar.w {
            return Ok(());
        }
        let line = Line::new(bar.tl.x + x, bar.tl.y + row, visible_w.min(bar.w - x));
        if cut == 0 {
            let trimmed = text.strip_prefix(' ').unwrap_or(text);
            let mut span_line = SpanLine::new();
            span_line.push(style, " ");
            // The span pads its fallback to the columns of the icon.
            span_line.push_icon(style, icon.clone(), "");
            span_line.push(style, trimmed);
            rndr.spans(line, &span_line)?;
            return Ok(());
        }
        let shifted = format!("{}{}", " ".repeat(icon_w as usize), text);
        let (shown, _) = text::slice_by_columns(&shifted, cut as usize, line.w as usize);
        rndr.text(style, line, &shown)
    }

    /// Draw the part in view of `text`, which starts at column `start` of the
    /// bar, on row `row` of `bar`.
    fn text(
        &self,
        rndr: &mut Render,
        style: &str,
        bar: Rect,
        start: u32,
        row: u32,
        text: &str,
    ) -> Result<()> {
        // The columns of the text that lie before the view.
        let cut = self.offset.saturating_sub(start);
        let x = start.saturating_sub(self.offset);
        let width = text::width(text).saturating_sub(cut);
        if width == 0 || x >= bar.w {
            return Ok(());
        }
        let line = Line::new(bar.tl.x + x, bar.tl.y + row, width.min(bar.w - x));
        let (shown, _) = text::slice_by_columns(text, cut as usize, line.w as usize);
        rndr.text(style, line, &shown)
    }

    /// Return the tab that a left press on the bar of `labels` lands on, if
    /// any.
    fn clicked<'a>(
        &self,
        event: &Event,
        ctx: &dyn Context,
        labels: impl Iterator<Item = &'a str> + Clone,
        icons: &'a [Option<Icon<'static>>],
        active: usize,
        header: bool,
    ) -> Option<usize> {
        let Event::Mouse(m) = event else {
            return None;
        };
        if !is_primary_click(*m) {
            return None;
        }
        let area = self.rect(ctx, header);
        let point: Point = ctx
            .view()
            .outer_point(m.location)
            .filter(|point| area.contains_point(*point))?;
        let border = self.look.columns(area);
        let offset = reveal(
            self.offset,
            area.w,
            border,
            labels.clone(),
            icons,
            ctx.icons_active(),
            active,
        );
        let column = (point.x - area.tl.x).saturating_add(offset);
        spans(border, labels, icons, ctx.icons_active())
            .find(|(_, _, _, start, width)| {
                column >= *start && column < start.saturating_add(*width)
            })
            .map(|(index, ..)| index)
    }
}

/// Describe a bar whose active tab is at `active` and shows `label`, which is
/// `None` in a bar without tabs.
fn describe_bar(active: usize, label: Option<&str>) -> WidgetSemantics {
    WidgetSemantics {
        role: Some("tabs".into()),
        value: label.map(str::to_owned),
        selected_keys: Vec::from_iter(label.map(|_| active.to_arg_value())),
        ..WidgetSemantics::default()
    }
}

#[derive_commands]
impl Tabs {
    /// Construct tabs with no pages.
    pub fn new() -> Self {
        Self {
            tabs: Vec::new(),
            active: 0,
            bar: Bar::default(),
            on_select: None,
        }
    }

    /// Draw the bar in `look`.
    #[must_use]
    pub fn with_look(mut self, look: TabsLook) -> Self {
        self.bar.look = look;
        self
    }

    /// Post the index of the new tab to `callback` each time a click,
    /// [`Tabs::select`], or [`Tabs::cycle`] makes another tab active.
    ///
    /// [`Tabs::insert_tab`] and [`Tabs::remove_tab`] change the tabs for the
    /// owner, so they post nothing.
    #[must_use]
    pub fn with_on_select(mut self, callback: Callback<usize>) -> Self {
        self.set_on_select(callback);
        self
    }

    /// Replace what [`Tabs::with_on_select`] sets.
    pub fn set_on_select(&mut self, callback: Callback<usize>) {
        self.on_select = Some(callback);
    }

    /// Add `page` under a new tab at the end of the bar and return its node, as
    /// [`Tabs::insert_tab`] does.
    pub fn add_tab<W: Widget + 'static>(
        &mut self,
        c: &mut dyn Context,
        label: impl Into<String>,
        page: impl Into<Child<W>>,
    ) -> Result<TypedId<W>> {
        self.insert_tab(c, self.tabs.len(), label, page)
    }

    /// Add `page` under a new tab at `index`, clamped to the end of the bar,
    /// and return its node.
    ///
    /// The first page added is active. A later page starts hidden, and the
    /// active page stays active, so its index grows by one when the new tab is
    /// at or before it. `page` is a widget, or a [`Child`] with a name or a
    /// layer.
    pub fn insert_tab<W: Widget + 'static>(
        &mut self,
        c: &mut dyn Context,
        index: usize,
        label: impl Into<String>,
        page: impl Into<Child<W>>,
    ) -> Result<TypedId<W>> {
        let id = c.add_child(c.node_id(), page)?;
        c.set_layout_override(id, LayoutOverride::fill())?;
        let index = index.min(self.tabs.len());
        if !self.tabs.is_empty() && index <= self.active {
            self.active += 1;
        }
        self.tabs.insert(
            index,
            Tab {
                label: label.into(),
                page: id.into(),
                focus: None,
            },
        );
        self.show_active(c)?;
        Ok(id)
    }

    /// Remove the tab at `index` and its page.
    ///
    /// When the tab was active, the tab that takes its index becomes active, or
    /// the last tab when there is none. Focus moves into that page when the
    /// removed page held it, or would get it back as an open modal closes.
    /// Tabs without a tab show an empty bar, and [`Tabs::active`] is zero.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::Invalid`] when no tab has this index, and with the
    /// error of the removal when the tree refuses it. A failure keeps the tab
    /// and its page. A page whose widget runs a callback cannot go, so a page
    /// that closes its own tab posts a call to the owner of the tabs.
    pub fn remove_tab(&mut self, c: &mut dyn Context, index: usize) -> Result<()> {
        let page = self.tab_mut(index)?.page;
        // A modal of the page goes with it, and the focus that the modal would
        // give back is the page's too.
        let had_focus = c.keeps_focus(page);
        c.remove_subtree(page)?;
        self.tabs.remove(index);
        if index < self.active {
            self.active -= 1;
        }
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        self.show_active(c)?;
        self.focus_active(c, had_focus)
    }

    /// Replace the label of the tab at `index`. Fails with [`Error::Invalid`]
    /// when no tab has this index.
    pub fn set_label(&mut self, index: usize, label: impl Into<String>) -> Result<()> {
        self.tab_mut(index)?.label = label.into();
        Ok(())
    }

    /// Borrow the tab at `index`, or fail when there is none.
    fn tab_mut(&mut self, index: usize) -> Result<&mut Tab> {
        let len = self.tabs.len();
        self.tabs
            .get_mut(index)
            .ok_or_else(|| Error::Invalid(format!("no tab {index} among {len} tabs")))
    }

    /// Return the index of the active tab.
    pub fn active(&self) -> usize {
        self.active
    }

    /// Activate the tab at `index`, clamped to the last tab.
    #[command]
    pub fn select(&mut self, c: &mut dyn Context, index: usize) -> Result<()> {
        let Some(last) = self.tabs.len().checked_sub(1) else {
            return Ok(());
        };
        let index = index.min(last);
        if index == self.active {
            return Ok(());
        }
        let left = &mut self.tabs[self.active];
        // Under a modal, the page holds the focus that the modal gives back.
        left.focus = c
            .returning_focus(left.page)
            .filter(|focus| c.is_within(*focus, left.page));
        let had_focus = left.focus.is_some();
        self.active = index;
        self.show_active(c)?;
        self.focus_active(c, had_focus)?;
        if let Some(callback) = &self.on_select {
            c.post(&callback.call(index))?;
        }
        Ok(())
    }

    /// Move the active tab by a signed offset, wrapping around.
    #[command]
    pub fn cycle(&mut self, c: &mut dyn Context, delta: i32) -> Result<()> {
        if self.tabs.is_empty() {
            return Ok(());
        }
        let len = self.tabs.len() as i64;
        let next = (self.active as i64 + i64::from(delta)).rem_euclid(len) as usize;
        self.select(c, next)
    }

    /// Show the active page, and hide the rest.
    fn show_active(&self, c: &mut dyn Context) -> Result<()> {
        for (index, tab) in self.tabs.iter().enumerate() {
            c.set_hidden(tab.page, index != self.active)?;
        }
        Ok(())
    }

    /// Move focus into the active page, which takes over from a page that is
    /// hidden or gone and that `had_focus`: to the node that the page
    /// remembers, or else to its first focusable node. Under a modal that
    /// refuses the page, the focus moves there as the modal closes.
    ///
    /// A page with no focusable node can leave the focus nowhere, and the next
    /// frame gives it to the first node of the app. So a page that remembers a
    /// node takes the focus also when nothing holds it.
    fn focus_active(&self, c: &mut dyn Context, had_focus: bool) -> Result<()> {
        let Some(tab) = self.tabs.get(self.active) else {
            return Ok(());
        };
        let remembered = tab
            .focus
            .filter(|node| c.is_attached(*node) && c.is_within(*node, tab.page));
        let unclaimed = remembered.is_some() && c.returning_focus(tab.page).is_none();
        if !had_focus && !unclaimed {
            return Ok(());
        }
        if !c.modal_admits(tab.page) {
            return c.focus_when_admitted(remembered.unwrap_or(tab.page));
        }
        // A page that was hidden has no view until the next layout, so the
        // target must not depend on one.
        let restored = match remembered {
            Some(node) => c.focus_first(FocusScope::Node(node))?.changed(),
            None => false,
        };
        if !restored {
            c.focus_first(FocusScope::Node(tab.page))?;
        }
        Ok(())
    }
}

impl Default for Tabs {
    fn default() -> Self {
        Self::new()
    }
}

impl Register for Tabs {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        setup.register_default_bindings("tabs", DEFAULT_BINDINGS)
    }
}

impl Widget for Tabs {
    fn semantics(&self, _ctx: &dyn ViewContext) -> Result<WidgetSemantics> {
        let label = self.tabs.get(self.active).map(|tab| tab.label.as_str());
        Ok(describe_bar(self.active, label))
    }

    fn layout(&self) -> Layout {
        match self.bar.look {
            TabsLook::Solid => Layout::fill().padding(Edges::new(1, 0, 0, 0)),
            TabsLook::Bordered(glyphs) => Layout::fill().frame(FrameInsets {
                header: true,
                bordered_header: true,
                force_glyphs: glyphs.custom(),
                ..FrameInsets::default()
            }),
        }
    }

    fn render(&mut self, rndr: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let focused = ctx.is_on_focus_path(ctx.node_id());
        let outer = self.bar.rect(ctx, true);
        let labels = self.tabs.iter().map(|tab| tab.label.as_str());
        self.bar
            .draw(rndr, outer, labels, &[], self.active, focused)
    }

    fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        let labels = self.tabs.iter().map(|tab| tab.label.as_str());
        match self.bar.clicked(event, ctx, labels, &[], self.active, true) {
            Some(index) => {
                self.select(ctx, index)?;
                Ok(EventOutcome::Handle)
            }
            None => Ok(EventOutcome::Ignore),
        }
    }
}

/// A row of tabs with no pages of its own.
///
/// An owner that keeps its pages elsewhere and shows them itself draws their
/// tabs with this bar. The owner sets the labels and the active tab with
/// [`TabBar::set_tabs`], and follows clicks through
/// [`TabBar::with_on_select`]. The bar draws as the bar of [`Tabs`] does,
/// with the same style paths. Its active label takes the focused style while
/// focus is within the node that [`TabBar::with_scope`] names.
#[derive(Default)]
pub struct TabBar {
    /// The labels, in bar order.
    labels: Vec<String>,
    /// Optional per-tab inline image icons, aligned by index with `labels`.
    icons: Vec<Option<Icon<'static>>>,
    /// Index of the active tab.
    active: usize,
    /// How the bar draws, and where it is scrolled.
    bar: Bar,
    /// The node whose focus lights the active label.
    scope: Option<NodeId>,
    /// Takes the index of a clicked tab that is not active.
    on_select: Option<Callback<usize>>,
}

impl TabBar {
    /// Construct a bar with no tabs.
    pub fn new() -> Self {
        Self::default()
    }

    /// Draw the bar in `look`.
    #[must_use]
    pub fn with_look(mut self, look: TabsLook) -> Self {
        self.bar.look = look;
        self
    }

    /// Light the active label while focus is within `scope`, such as the
    /// region that shows the pages.
    #[must_use]
    pub fn with_scope(mut self, scope: impl Into<NodeId>) -> Self {
        self.scope = Some(scope.into());
        self
    }

    /// Post the index of a clicked tab to `callback`, when that tab is not the
    /// active one. The owner then shows that tab and sets it active with
    /// [`TabBar::set_tabs`], which posts nothing.
    #[must_use]
    pub fn with_on_select(mut self, callback: Callback<usize>) -> Self {
        self.set_on_select(callback);
        self
    }

    /// Replace what [`TabBar::with_on_select`] sets.
    pub fn set_on_select(&mut self, callback: Callback<usize>) {
        self.on_select = Some(callback);
    }

    /// Show `labels`, with the tab at `active` marked, clamped to the last.
    pub fn set_tabs(&mut self, labels: Vec<String>, active: usize) {
        self.active = active.min(labels.len().saturating_sub(1));
        self.labels = labels;
        self.icons.clear();
    }

    /// Show `tabs` (label plus optional inline image icon), with `active`
    /// marked, clamped to the last.
    pub fn set_tabs_with_icons(
        &mut self,
        tabs: Vec<(String, Option<Icon<'static>>)>,
        active: usize,
    ) {
        self.active = active.min(tabs.len().saturating_sub(1));
        self.labels.clear();
        self.icons.clear();
        self.labels.reserve(tabs.len());
        self.icons.reserve(tabs.len());
        for (label, icon) in tabs {
            self.labels.push(label);
            self.icons.push(icon);
        }
    }

    /// Return the labels, in bar order.
    pub fn labels(&self) -> &[String] {
        &self.labels
    }

    /// Return the index of the active tab.
    pub fn active(&self) -> usize {
        self.active
    }
}

impl Widget for TabBar {
    fn semantics(&self, _ctx: &dyn ViewContext) -> Result<WidgetSemantics> {
        let label = self.labels.get(self.active).map(String::as_str);
        Ok(describe_bar(self.active, label))
    }

    fn layout(&self) -> Layout {
        let bar = Layout::row().flex_horizontal(1).height(Sizing::Measure);
        match self.bar.look {
            TabsLook::Solid => bar,
            TabsLook::Bordered(glyphs) => bar.frame(FrameInsets {
                top: true,
                bottom: true,
                force_glyphs: glyphs.custom(),
                ..FrameInsets::default()
            }),
        }
    }

    fn measure(&self, c: MeasureConstraints) -> Measurement {
        c.clamp(Size::new(0, 1))
    }

    fn render(&mut self, rndr: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let focused = self.scope.is_some_and(|scope| ctx.is_on_focus_path(scope));
        let outer = self.bar.rect(ctx, false);
        let labels = self.labels.iter().map(String::as_str);
        self.bar
            .draw(rndr, outer, labels, &self.icons, self.active, focused)
    }

    fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        let labels = self.labels.iter().map(String::as_str);
        let Some(index) = self
            .bar
            .clicked(event, ctx, labels, &self.icons, self.active, false)
        else {
            return Ok(EventOutcome::Ignore);
        };
        if let Some(callback) = &self.on_select
            && index != self.active
        {
            ctx.post(&callback.call(index))?;
        }
        Ok(EventOutcome::Handle)
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, mem, rc::Rc, sync::Arc};

    use canopy::{
        Register, Setup,
        geom::{PointI32, Size},
        icon::{IconProvider, IconRaster, IconRequest},
        input::{ModalOptions, ModalToken, key, mouse},
        render::{GraphicId, GraphicsCapabilities, PLACEHOLDER_CHAR},
        testing::harness::Harness,
    };

    use super::*;
    use crate::{Container, semantics_test_support::published};

    /// A page that accepts focus.
    struct Page;

    impl Widget for Page {
        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            true
        }
    }

    /// Root that mounts tabs over two focusable pages.
    struct Scene {
        /// The tabs node, then each page node.
        nodes: Rc<RefCell<Vec<NodeId>>>,
    }

    impl Widget for Scene {
        fn layout(&self) -> Layout {
            Layout::fill()
        }

        fn on_mount(&mut self, c: &mut dyn Context) -> Result<()> {
            let tabs = c.add_child(c.node_id(), Tabs::new())?;
            c.set_layout_override(tabs, LayoutOverride::fill())?;
            let pages = c.with_widget_mut(tabs, |tabs: &mut Tabs, c| {
                let one = tabs.add_tab(c, "One", Page)?;
                let two = tabs.add_tab(c, "Two", Page)?;
                Ok([NodeId::from(one), NodeId::from(two)])
            })?;
            *self.nodes.borrow_mut() = vec![tabs.into(), pages[0], pages[1]];
            Ok(())
        }
    }

    #[test]
    fn a_page_takes_the_name_that_its_host_gives() -> Result<()> {
        let mut harness = Harness::builder(Tabs::new()).size(20, 5).build()?;
        let page = harness.with_root_widget_context(|tabs: &mut Tabs, c| {
            tabs.add_tab(c, "One", Page.named("side"))
        })?;
        assert_eq!(harness.find_nodes("tabs/side")?, [page.into()]);
        Ok(())
    }

    #[test]
    fn a_frame_names_the_active_tab() -> Result<()> {
        let empty = WidgetSemantics {
            role: Some("tabs".into()),
            ..WidgetSemantics::default()
        };
        let active = |index: usize, label: &str| WidgetSemantics {
            value: Some(label.into()),
            selected_keys: vec![index.to_arg_value()],
            ..empty.clone()
        };

        let mut harness = Harness::builder(Tabs::new()).size(20, 5).build()?;
        assert_eq!(published(&mut harness, "tabs")?, empty, "no tabs");
        harness.with_root_widget_context(|tabs: &mut Tabs, c| {
            tabs.add_tab(c, "One", Page)?;
            tabs.add_tab(c, "Two", Page).map(drop)
        })?;
        assert_eq!(published(&mut harness, "tabs")?, active(0, "One"));
        harness.with_root_widget_context(|tabs: &mut Tabs, c| tabs.select(c, 1))?;
        assert_eq!(published(&mut harness, "tabs")?, active(1, "Two"));

        let mut harness = Harness::builder(TabBar::new()).size(20, 5).build()?;
        assert_eq!(published(&mut harness, "tabs")?, empty, "no tabs");
        harness.with_root_widget(|bar: &mut TabBar| {
            bar.set_tabs(vec!["One".into(), "Two".into()], 1);
        });
        assert_eq!(published(&mut harness, "tabs")?, active(1, "Two"));
        Ok(())
    }

    #[test]
    fn switching_away_from_the_focused_page_focuses_the_new_page() -> Result<()> {
        let nodes = Rc::new(RefCell::new(Vec::new()));
        let scene = Scene {
            nodes: Rc::clone(&nodes),
        };
        let mut harness = Harness::builder(scene).size(20, 5).build()?;
        harness.render()?;
        let [tabs, one, two] = nodes.borrow().clone()[..] else {
            panic!("the scene mounts tabs and two pages");
        };
        let focused = |harness: &Harness| harness.canopy.with_root_view(|c| c.focused_node());
        assert_eq!(focused(&harness), Some(one));

        // The second page has never been laid out, so it has no view yet.
        let tabs = |index| {
            move |c: &mut dyn Context| {
                c.with_widget_mut(tabs, |tabs: &mut Tabs, c| tabs.select(c, index))
            }
        };
        harness.canopy.with_root_context(tabs(1))?;
        assert_eq!(focused(&harness), Some(two));
        harness.render()?;
        assert_eq!(focused(&harness), Some(two));

        harness.canopy.with_root_context(tabs(0))?;
        harness.render()?;
        assert_eq!(focused(&harness), Some(one));
        Ok(())
    }

    /// Root that mounts tabs over a page of two focusable fields and a
    /// focusable page.
    struct Fields {
        /// The tabs node, the two fields of the first page, and the second
        /// page.
        nodes: Rc<RefCell<Vec<NodeId>>>,
    }

    impl Widget for Fields {
        fn layout(&self) -> Layout {
            Layout::fill()
        }

        fn on_mount(&mut self, c: &mut dyn Context) -> Result<()> {
            let tabs = c.add_child(c.node_id(), Tabs::new())?;
            c.set_layout_override(tabs, LayoutOverride::fill())?;
            let nodes = c.with_widget_mut(tabs, |tabs: &mut Tabs, c| {
                let one = tabs.add_tab(c, "One", Container::new(Layout::column()))?;
                let first = c.add_child(one, Page)?;
                let second = c.add_child(one, Page)?;
                // Each field takes a row, so each has a view to keep focus.
                for field in [first, second] {
                    c.set_layout_override(field, LayoutOverride::fill())?;
                }
                let two = tabs.add_tab(c, "Two", Page)?;
                Ok([first.into(), second.into(), two.into()])
            })?;
            *self.nodes.borrow_mut() = vec![tabs.into(), nodes[0], nodes[1], nodes[2]];
            Ok(())
        }
    }

    #[test]
    fn a_page_gets_back_the_focus_that_it_had_when_it_was_left() -> Result<()> {
        let nodes = Rc::new(RefCell::new(Vec::new()));
        let mut harness = Harness::builder(Fields {
            nodes: Rc::clone(&nodes),
        })
        .size(20, 5)
        .build()?;
        harness.render()?;
        let [tabs, first, second, two] = nodes.borrow().clone()[..] else {
            panic!("the scene mounts tabs, two fields, and a page");
        };
        let focused = |harness: &Harness| harness.canopy.with_root_view(|c| c.focused_node());
        let select = |harness: &mut Harness, index| -> Result<()> {
            harness.canopy.with_root_context(|c| {
                c.with_widget_mut(tabs, |tabs: &mut Tabs, c| tabs.select(c, index))
            })?;
            harness.render()
        };
        harness
            .canopy
            .with_root_context(|c| c.set_focus(second).map(|_| ()))?;
        select(&mut harness, 1)?;
        assert_eq!(focused(&harness), Some(two));
        select(&mut harness, 0)?;
        assert_eq!(focused(&harness), Some(second), "the field that was left");

        // A remembered node that can no longer take focus gives way to the
        // first focusable node of the page.
        select(&mut harness, 1)?;
        harness
            .canopy
            .with_root_context(|c| c.set_hidden(second, true).map(|_| ()))?;
        select(&mut harness, 0)?;
        assert_eq!(focused(&harness), Some(first));

        // A page that goes gives its focus to the node that the next page
        // remembers.
        harness.canopy.with_root_context(|c| {
            c.set_hidden(second, false)?;
            c.set_focus(second)
        })?;
        select(&mut harness, 1)?;
        harness.with_unique(|tabs: &mut Tabs, c| tabs.remove_tab(c, 1))?;
        assert_eq!(focused(&harness), Some(second));
        Ok(())
    }

    /// A call of the host on its tabs.
    type Change = fn(&mut Tabs, &mut dyn Context) -> Result<()>;

    #[test]
    fn a_page_gets_back_its_focus_after_a_page_that_takes_none() -> Result<()> {
        // Regression: nothing had the focus on the page between, so the next
        // frame gave it to the first field.
        let nodes = Rc::new(RefCell::new(Vec::new()));
        let mut harness = Harness::builder(Fields {
            nodes: Rc::clone(&nodes),
        })
        .size(20, 5)
        .build()?;
        harness.render()?;
        let second = nodes.borrow()[2];
        harness.with_unique(|tabs: &mut Tabs, c| {
            tabs.insert_tab(c, 0, "Idle", Container::new(Layout::fill()))?;
            c.set_focus(second).map(drop)
        })?;
        let focused = |harness: &Harness| harness.canopy.with_root_view(|c| c.focused_node());
        // The page of the field takes over by a switch, and by a removal.
        let changes: [Change; 2] = [|tabs, c| tabs.select(c, 1), |tabs, c| tabs.remove_tab(c, 0)];
        for change in changes {
            harness.with_unique(|tabs: &mut Tabs, c| tabs.select(c, 0))?;
            harness.render()?;
            assert_eq!(focused(&harness), None, "nothing can take it");
            harness.with_unique(|tabs: &mut Tabs, c| change(tabs, c))?;
            harness.render()?;
            assert_eq!(focused(&harness), Some(second), "the field that was left");
        }
        Ok(())
    }

    /// A page that shows its name and takes focus.
    struct Named {
        /// The name, which the page shows.
        name: &'static str,
        /// Whether the page refuses to go.
        stays: bool,
    }

    impl Named {
        /// Construct a page that goes when its tab does.
        fn new(name: &'static str) -> Self {
            Self { name, stays: false }
        }
    }

    impl Widget for Named {
        fn layout(&self) -> Layout {
            Layout::fill()
        }

        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            true
        }

        fn pre_remove(&mut self, _ctx: &mut dyn Context) -> Result<()> {
            if self.stays {
                return Err(Error::Invalid(format!("{} stays", self.name)));
            }
            Ok(())
        }

        fn render(&mut self, rndr: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
            rndr.text("text", ctx.view().view_rect_local().line(0), self.name)
        }
    }

    /// Root that mounts tabs over a page beside them, and records what the
    /// tabs post.
    struct Board {
        /// The name of the page of each tab, which is its label too.
        pages: &'static [&'static str],
        /// The page beside the tabs.
        side: Option<NodeId>,
        /// Indexes that the tabs posted, in order.
        selections: Vec<usize>,
    }

    #[derive_commands]
    impl Board {
        /// Records a tab that became active.
        /// @param tab The new tab.
        #[command]
        fn selected(&mut self, tab: usize) {
            self.selections.push(tab);
        }
    }

    impl Widget for Board {
        fn layout(&self) -> Layout {
            Layout::fill()
        }

        fn on_mount(&mut self, c: &mut dyn Context) -> Result<()> {
            let selected = Self::callback_selected(c);
            let tabs = c.add_child(c.node_id(), Tabs::new().with_on_select(selected))?;
            c.set_layout_override(tabs, LayoutOverride::fill())?;
            c.with_widget_mut(tabs, |tabs: &mut Tabs, c| {
                for page in self.pages {
                    tabs.add_tab(c, *page, Named::new(page))?;
                }
                Ok(())
            })?;
            let side = c.add_child(c.node_id(), Named::new("side"))?;
            c.set_layout_override(side, LayoutOverride::new().fixed_height(1))?;
            self.side = Some(side.into());
            Ok(())
        }
    }

    impl Register for Board {
        fn register(setup: &mut Setup) -> Result<()> {
            Tabs::register(setup)?;
            setup.add_commands::<Self>()
        }
    }

    /// Returns a harness of tabs over `pages` with the tab at `active` active,
    /// and focus in its page, or beside the tabs.
    fn board(pages: &'static [&'static str], active: usize, beside: bool) -> Result<Harness> {
        let mut harness = Harness::builder(Board {
            pages,
            side: None,
            selections: Vec::new(),
        })
        .register::<Board>()
        .size(20, 5)
        .build()?;
        harness.render()?;
        harness.with_unique(|tabs: &mut Tabs, c| tabs.select(c, active))?;
        if beside {
            harness.with_root_widget_context(|board: &mut Board, c| {
                c.set_focus(board.side.expect("mounted")).map(drop)
            })?;
        }
        harness.with_root_widget(|board: &mut Board| board.selections.clear());
        Ok(harness)
    }

    /// What tabs show: the bar, the index of the active tab, the page below
    /// the bar, and the page that holds focus.
    type Shown = (String, usize, String, Option<&'static str>);

    /// Renders, and returns what the tabs of a board show. Fails the test when
    /// the tabs posted anything.
    fn shown(harness: &mut Harness) -> Result<Shown> {
        harness.render()?;
        let lines = harness.tbuf().lines();
        let row = |row: usize| lines[row].trim().to_owned();
        let (bar, page) = (row(0), row(1));
        let selections = harness.with_root_widget(|board: &mut Board| board.selections.clone());
        assert!(selections.is_empty(), "the owner made the change");
        let active = harness.with_unique(|tabs: &mut Tabs, _| Ok(tabs.active()))?;
        let focus = harness.canopy.with_root_view(|c| {
            c.focused_node()
                .map(|node| c.with_widget(node, |page: &Named| Ok(page.name)))
                .transpose()
        })?;
        Ok((bar, active, page, focus))
    }

    #[test]
    fn a_new_tab_leaves_the_active_page_active() -> Result<()> {
        for (index, bar, active) in [
            (0, "n   a   b   c", 2),
            (1, "a   n   b   c", 2),
            (2, "a   b   n   c", 1),
            (3, "a   b   c   n", 1),
            (9, "a   b   c   n", 1),
        ] {
            let mut harness = board(&["a", "b", "c"], 1, false)?;
            let page = harness.with_unique(|tabs: &mut Tabs, c| {
                tabs.insert_tab(c, index, "n", Named::new("n").named("added"))
            })?;
            assert_eq!(harness.find_nodes("**/added")?, [page.into()]);
            let expected = (bar.to_owned(), active, "b".to_owned(), Some("b"));
            assert_eq!(shown(&mut harness)?, expected, "a tab at {index}");
        }

        let mut harness = board(&[], 0, false)?;
        harness.with_unique(|tabs: &mut Tabs, c| {
            tabs.insert_tab(c, 0, "b", Named::new("b"))?;
            tabs.insert_tab(c, 0, "a", Named::new("a"))
        })?;
        let (bar, active, page, _) = shown(&mut harness)?;
        assert_eq!(
            (bar.as_str(), active, page.as_str()),
            ("a   b", 1, "b"),
            "the first page added is active"
        );
        Ok(())
    }

    #[test]
    fn the_tab_after_a_removed_active_one_takes_over() -> Result<()> {
        const PAGES: &[&str] = &["a", "b", "c"];
        for (pages, active, index, bar, next, page) in [
            (PAGES, 0, 0, "b   c", 0, "b"),
            (PAGES, 1, 1, "a   c", 1, "c"),
            (PAGES, 2, 2, "a   b", 1, "b"),
            (PAGES, 2, 0, "b   c", 1, "c"),
            (PAGES, 0, 2, "a   b", 0, "a"),
            (&["a"], 0, 0, "", 0, ""),
        ] {
            for beside in [false, true] {
                let mut harness = board(pages, active, beside)?;
                harness.with_unique(|tabs: &mut Tabs, c| tabs.remove_tab(c, index))?;
                // The page beside the tabs takes the focus of the last page.
                let focus = if beside || page.is_empty() {
                    "side"
                } else {
                    page
                };
                assert_eq!(
                    shown(&mut harness)?,
                    (bar.to_owned(), next, page.to_owned(), Some(focus)),
                    "{index} out of {pages:?} with {active} active"
                );
            }
        }
        Ok(())
    }

    /// Renders on a screen of `width` columns, and returns the bar without its
    /// blank end.
    fn bar_at(harness: &mut Harness, width: u32) -> Result<String> {
        harness.canopy.set_screen_size(Size::new(width, 5))?;
        harness.render()?;
        Ok(harness.tbuf().lines()[0].trim_end().to_owned())
    }

    #[test]
    fn a_bar_wider_than_its_view_scrolls_to_the_active_tab() -> Result<()> {
        // Each tab is five columns wide, with a blank column between two, so
        // the bar takes 23 columns.
        let mut harness = board(&["one", "two", "six", "ten"], 0, false)?;
        for (active, width, bar) in [
            (0, 20, " one   two   six   t"),
            (1, 20, " one   two   six   t"),
            (3, 20, "e   two   six   ten"),
            (1, 20, "e   two   six   ten"),
            (0, 20, " one   two   six   t"),
            // The view shrinks and grows around the active tab, and a wider
            // view leaves no blank after the last one.
            (2, 20, " one   two   six   t"),
            (2, 11, " two   six"),
            (2, 5, " six"),
            (3, 5, " ten"),
            (3, 12, "  six   ten"),
            (3, 23, " one   two   six   ten"),
            (3, 40, " one   two   six   ten"),
            // A tab wider than the view shows its start.
            (1, 3, " tw"),
            (3, 3, " te"),
            (2, 1, "s"),
            (2, 12, "  six   ten"),
        ] {
            harness.with_unique(|tabs: &mut Tabs, c| tabs.select(c, active))?;
            let shown = bar_at(&mut harness, width)?;
            assert_eq!(shown, bar, "tab {active} in {width} columns");
        }
        Ok(())
    }

    #[test]
    fn a_click_on_a_scrolled_bar_takes_the_tab_under_it() -> Result<()> {
        let mut harness = board(&["one", "two", "six", "ten"], 3, false)?;
        assert_eq!(bar_at(&mut harness, 12)?, "  six   ten");
        harness.click_text("six")?;
        assert_eq!(
            harness.with_unique(|tabs: &mut Tabs, _| Ok(tabs.active()))?,
            2
        );

        let mut harness = Harness::builder(BarOwner::default())
            .register::<BarOwner>()
            .size(12, 5)
            .build()?;
        assert_eq!(bar_at(&mut harness, 12)?, " view   term");
        harness.click_text("term")?;
        assert_eq!(bar_at(&mut harness, 12)?, "   terminal");
        // The last column of the first tab is still in view.
        harness.mouse(mouse::MouseEvent {
            offset: None,
            action: mouse::Action::Down,
            button: mouse::Button::Left,
            modifiers: key::Empty,
            location: PointI32 { x: 0, y: 0 },
        })?;
        assert_eq!(bar_at(&mut harness, 12)?, " view   term");
        Ok(())
    }

    #[test]
    fn scrolling_can_leave_only_one_side_of_a_custom_tab() -> Result<()> {
        let look = TabsLook::Bordered(BoxGlyphs {
            vertical: '!',
            ..BoxGlyphs::ROUND
        });
        let mut bar = TabBar::new().with_look(look);
        bar.set_tabs(vec!["One".into(), "Two".into()], 1);
        let mut harness = Harness::builder(bar)
            .size(9, 3)
            .frame_mode(FrameMode::Precise)
            .build()?;
        harness.render()?;
        assert_eq!(
            harness.tbuf().lines(),
            ["╮ ╭─────╮", "! ! Two !", "╯ ╰─────╯"]
        );
        assert!(harness.buf().borders().is_empty());
        Ok(())
    }

    #[test]
    fn a_scrolled_bar_cuts_a_box_and_a_wide_character_at_its_start() -> Result<()> {
        let mut harness =
            Harness::builder(Tabs::new().with_look(TabsLook::Bordered(BoxGlyphs::ROUND)))
                .size(12, 5)
                .frame_mode(FrameMode::Glyphs)
                .build()?;
        harness.with_root_widget_context(|tabs: &mut Tabs, c| {
            for label in ["界x", "Two"] {
                tabs.add_tab(c, label, Page)?;
            }
            tabs.select(c, 1)
        })?;
        harness.render()?;
        let lines = harness.tbuf().lines();
        // The view starts at the second column of the wide character.
        assert_eq!(lines[..3], ["───╮ ╭─────╮", " x │ │ Two │", "───╯ ╰─────╯"]);
        for mode in [FrameMode::Gutters, FrameMode::Precise] {
            harness.canopy.set_frame_mode(mode);
            harness.render()?;
            assert_eq!(harness.tbuf().lines()[1], " x     Two  ");
            assert!(!harness.buf().borders().is_empty());
        }
        Ok(())
    }

    /// Opens a modal over the board, owned by the node that `owner` picks
    /// from the root and the page that holds focus.
    fn open_over(
        harness: &mut Harness,
        owner: impl FnOnce(NodeId, NodeId) -> NodeId,
    ) -> Result<ModalToken> {
        harness.canopy.with_root_context(|c| {
            let page = c.focused_node().expect("a page holds focus");
            let owner = owner(c.node_id(), page);
            c.with_widget_dyn_mut(owner, |_, c| {
                let modal = c.add_modal(Named::new("modal"))?;
                c.open_modal(ModalOptions::new(owner, modal, modal))
            })
        })
    }

    #[test]
    fn a_page_removed_under_a_modal_leaves_its_focus_to_the_next_page() -> Result<()> {
        // The modal of the page goes with the page.
        let mut harness = board(&["a", "b", "c"], 1, false)?;
        open_over(&mut harness, |_, page| page)?;
        harness.with_unique(|tabs: &mut Tabs, c| tabs.remove_tab(c, 1))?;
        let expected = ("a   c".to_owned(), 1, "c".to_owned(), Some("c"));
        let of_page = shown(&mut harness)?;

        // The modal of the host stays, and gives the focus back as it closes.
        let mut harness = board(&["a", "b", "c"], 1, false)?;
        let token = open_over(&mut harness, |board, _| board)?;
        harness.with_unique(|tabs: &mut Tabs, c| tabs.remove_tab(c, 1))?;
        harness.with_root_widget_context(|_: &mut Board, c| c.close_modal(token))?;
        let of_host = shown(&mut harness)?;
        assert_eq!((of_page, of_host), (expected.clone(), expected));
        Ok(())
    }

    #[test]
    fn a_page_gets_back_its_focus_as_the_modal_over_the_tabs_closes() -> Result<()> {
        // Regression: a switch under a modal forgot the field of the page that
        // it left, and the page that it showed took the focus at its first
        // field.
        let nodes = Rc::new(RefCell::new(Vec::new()));
        let mut harness = Harness::builder(Fields {
            nodes: Rc::clone(&nodes),
        })
        .size(20, 5)
        .build()?;
        harness.render()?;
        let [_, _, second, two] = nodes.borrow().clone()[..] else {
            panic!("the scene mounts tabs, two fields, and a page");
        };
        // Changes the tabs under a modal of the host, and returns the focus
        // that is left once the modal closes.
        let under_a_modal = |harness: &mut Harness,
                             change: &dyn Fn(&mut Tabs, &mut dyn Context) -> Result<()>|
         -> Result<Option<NodeId>> {
            let token = open_over(harness, |root, _| root)?;
            let modal = harness.canopy.with_root_view(|c| c.focused_node());
            harness.with_unique(|tabs: &mut Tabs, c| change(tabs, c))?;
            harness.render()?;
            let focused = harness.canopy.with_root_view(|c| c.focused_node());
            assert_eq!(focused, modal, "the modal keeps the keys while it is open");
            harness.canopy.with_root_context(|c| c.close_modal(token))?;
            harness.render()?;
            Ok(harness.canopy.with_root_view(|c| c.focused_node()))
        };

        harness
            .canopy
            .with_root_context(|c| c.set_focus(second).map(drop))?;
        let focused = under_a_modal(&mut harness, &|tabs, c| tabs.select(c, 1))?;
        assert_eq!(focused, Some(two), "the page that the switch shows");
        let focused = under_a_modal(&mut harness, &|tabs, c| tabs.select(c, 0))?;
        assert_eq!(focused, Some(second), "the field that was left");
        // Two switches under one modal end where they began.
        let focused = under_a_modal(&mut harness, &|tabs, c| {
            tabs.select(c, 1)?;
            tabs.select(c, 0)
        })?;
        assert_eq!(focused, Some(second), "the field that was left twice");
        harness.with_unique(|tabs: &mut Tabs, c| tabs.select(c, 1))?;
        let focused = under_a_modal(&mut harness, &|tabs, c| tabs.remove_tab(c, 1))?;
        assert_eq!(focused, Some(second), "the page after a removed one");
        Ok(())
    }

    #[test]
    fn a_page_that_refuses_to_go_keeps_its_tab() -> Result<()> {
        let mut harness = board(&["a", "b"], 0, false)?;
        harness.with_unique(|tabs: &mut Tabs, c| {
            let mut page = Named::new("c");
            page.stays = true;
            tabs.insert_tab(c, 1, "c", page)?;
            tabs.select(c, 1)
        })?;
        harness.with_root_widget(|board: &mut Board| board.selections.clear());
        let refused = harness.with_unique(|tabs: &mut Tabs, c| tabs.remove_tab(c, 1));
        assert!(refused.is_err(), "{refused:?}");
        let expected = ("a   c   b".to_owned(), 1, "c".to_owned(), Some("c"));
        assert_eq!(shown(&mut harness)?, expected);

        // The labels and the pages still name the same tabs.
        harness.with_unique(|tabs: &mut Tabs, c| tabs.remove_tab(c, 0))?;
        let expected = ("c   b".to_owned(), 0, "c".to_owned(), Some("c"));
        assert_eq!(shown(&mut harness)?, expected);
        Ok(())
    }

    #[test]
    fn a_label_changes_and_an_index_without_a_tab_is_invalid() -> Result<()> {
        let mut harness = board(&["a", "b"], 0, false)?;
        harness.with_unique(|tabs: &mut Tabs, c| {
            tabs.set_label(1, "wide")?;
            for refused in [tabs.set_label(2, "x"), tabs.remove_tab(c, 2)] {
                assert!(matches!(refused, Err(Error::Invalid(_))), "{refused:?}");
            }
            Ok(())
        })?;
        let expected = ("a   wide".to_owned(), 0, "a".to_owned(), Some("a"));
        assert_eq!(shown(&mut harness)?, expected);
        Ok(())
    }

    /// Root that mounts tabs and records each change that they post.
    #[derive(Default)]
    struct Owner {
        /// How the bar draws.
        look: TabsLook,
        /// Indexes that the tabs posted, in order.
        changes: Vec<usize>,
        /// Indexes that a later callback took, in order.
        later: Vec<usize>,
    }

    #[derive_commands]
    impl Owner {
        /// Records one change of the active tab.
        /// @param index The new tab.
        #[command]
        fn changed(&mut self, index: usize) {
            self.changes.push(index);
        }

        /// Records one change that a later callback takes.
        /// @param tab The new tab.
        #[command]
        fn changed_later(&mut self, tab: usize) {
            self.later.push(tab);
        }
    }

    impl Widget for Owner {
        fn layout(&self) -> Layout {
            Layout::fill()
        }

        fn on_mount(&mut self, c: &mut dyn Context) -> Result<()> {
            let tabs = c.add_child(
                c.node_id(),
                Tabs::new()
                    .with_look(self.look)
                    .with_on_select(Self::callback_changed(c)),
            )?;
            c.set_layout_override(tabs, LayoutOverride::fill())?;
            c.with_widget_mut(tabs, |tabs: &mut Tabs, c| {
                tabs.add_tab(c, "One", Page)?;
                tabs.add_tab(c, "Two", Page)?;
                Ok(())
            })
        }
    }

    impl Register for Owner {
        fn register(setup: &mut Setup) -> Result<()> {
            Tabs::register(setup)?;
            setup.add_commands::<Self>()
        }
    }

    #[test]
    fn a_change_by_command_or_by_click_posts_the_new_index() -> Result<()> {
        let mut harness = Harness::builder(Owner::default())
            .register::<Owner>()
            .size(20, 5)
            .build()?;
        harness.render()?;
        let changes = |harness: &mut Harness| {
            harness.with_root_widget(|owner: &mut Owner| owner.changes.clone())
        };

        harness.script("tabs.select(1)")?;
        assert_eq!(changes(&mut harness), [1]);
        // A tab that already shows changes nothing.
        harness.script("tabs.select(1)")?;
        assert_eq!(changes(&mut harness), [1]);

        harness.render()?;
        harness.mouse(mouse::MouseEvent {
            offset: None,
            action: mouse::Action::Down,
            button: mouse::Button::Left,
            modifiers: key::Empty,
            location: PointI32 { x: 1, y: 0 },
        })?;
        assert_eq!(
            changes(&mut harness),
            [1, 0],
            "a click on a label posts too"
        );
        harness.script("tabs.cycle(-1)")?;
        assert_eq!(changes(&mut harness), [1, 0, 1]);

        harness.with_root_widget_context(|_: &mut Owner, c| {
            let later = Owner::callback_changed_later(c);
            c.with_unique_descendant(|tabs: &mut Tabs, _| {
                tabs.set_on_select(later);
                Ok(())
            })
        })?;
        harness.script("tabs.cycle(1)")?;
        assert_eq!(changes(&mut harness), [1, 0, 1]);
        let later = harness.with_root_widget(|owner: &mut Owner| owner.later.clone());
        assert_eq!(later, [0], "a set callback replaces the one before it");
        Ok(())
    }

    #[test]
    fn a_short_bar_drops_the_outline_and_keeps_labels_clickable() -> Result<()> {
        for mode in [FrameMode::Glyphs, FrameMode::Precise, FrameMode::Gutters] {
            let owner = Owner {
                look: TabsLook::Bordered(BoxGlyphs::ROUND),
                ..Owner::default()
            };
            let mut harness = Harness::builder(owner)
                .register::<Owner>()
                .size(12, 3)
                .frame_mode(mode)
                .build()?;
            harness.render()?;
            assert_eq!(harness.tbuf().lines()[0].trim_end(), " One   Two");
            assert!(harness.buf().borders().is_empty());
            harness.click_text("Two")?;
            harness.canopy.set_screen_size(Size::new(12, 4))?;
            harness.render()?;
            assert_eq!(harness.locate("Two").unwrap().tl, Point::new(7, 1));
            harness.click_text("ne")?;
            let changes = harness.with_root_widget(|o: &mut Owner| mem::take(&mut o.changes));
            assert_eq!(changes, [1, 0]);
        }
        Ok(())
    }

    #[test]
    fn a_bordered_bar_boxes_each_label_and_a_click_in_a_box_selects_it() -> Result<()> {
        let owner = Owner {
            look: TabsLook::Bordered(BoxGlyphs::ROUND),
            ..Owner::default()
        };
        let mut harness = Harness::builder(owner)
            .register::<Owner>()
            .size(20, 5)
            .frame_mode(FrameMode::Glyphs)
            .build()?;
        harness.render()?;
        let lines = harness.tbuf().lines();
        let bar = lines[..3]
            .iter()
            .map(|line| line.trim_end())
            .collect::<Vec<_>>();
        assert_eq!(
            bar,
            ["╭─────╮ ╭─────╮", "│ One │ │ Two │", "╰─────╯ ╰─────╯"]
        );

        harness.mouse(mouse::MouseEvent {
            offset: None,
            action: mouse::Action::Down,
            button: mouse::Button::Left,
            modifiers: key::Empty,
            location: PointI32 { x: 10, y: 2 },
        })?;
        let changes = harness.with_root_widget(|owner: &mut Owner| owner.changes.clone());
        assert_eq!(changes, [1], "a click on the border of a box selects it");
        Ok(())
    }

    /// Root that mounts a bar over two focusable pages that it shows itself.
    #[derive(Default)]
    struct BarOwner {
        /// The look to measure on the bar.
        look: TabsLook,
        /// The bar, the page its scope names, and the other page.
        nodes: Vec<NodeId>,
        /// Indexes that the bar posted, in order.
        selections: Vec<usize>,
        /// Indexes that a later callback took, in order.
        later: Vec<usize>,
    }

    #[derive_commands]
    impl BarOwner {
        /// Records a click on a tab, and makes that tab active.
        /// @param index The clicked tab.
        #[command]
        fn selected(&mut self, c: &mut dyn Context, index: usize) -> Result<()> {
            self.selections.push(index);
            c.update(self.nodes[0], |bar: &mut TabBar| {
                let labels = bar.labels().to_vec();
                bar.set_tabs(labels, index);
            })
        }

        /// Records a click that a later callback takes.
        /// @param tab The clicked tab.
        #[command]
        fn selected_later(&mut self, tab: usize) {
            self.later.push(tab);
        }
    }

    impl Widget for BarOwner {
        fn layout(&self) -> Layout {
            Layout::column()
        }

        fn on_mount(&mut self, c: &mut dyn Context) -> Result<()> {
            let scope = c.add_child(c.node_id(), Page)?;
            let other = c.add_child(c.node_id(), Page)?;
            let mut bar = TabBar::new()
                .with_look(self.look)
                .with_scope(scope)
                .with_on_select(Self::callback_selected(c));
            bar.set_tabs(vec!["view".into(), "terminal".into()], 0);
            let bar = c.add_child(c.node_id(), bar)?;
            c.set_children(c.node_id(), vec![bar.into(), scope.into(), other.into()])?;
            for page in [scope, other] {
                c.set_layout_override(page, LayoutOverride::new().fixed_height(1))?;
            }
            self.nodes = vec![bar.into(), scope.into(), other.into()];
            Ok(())
        }
    }

    impl Register for BarOwner {
        fn register(setup: &mut Setup) -> Result<()> {
            setup.add_commands::<Self>()
        }
    }

    #[test]
    fn adaptive_tabs_and_bar_reveal_and_click_the_same_labels() -> Result<()> {
        let look = TabsLook::Bordered(BoxGlyphs::ROUND);
        let owner = Owner {
            look,
            ..Owner::default()
        };
        let relay = BarOwner {
            look,
            ..BarOwner::default()
        };
        let mut tabs = Harness::builder(owner)
            .register::<Owner>()
            .size(24, 6)
            .build()?;
        let mut bar = Harness::builder(relay)
            .register::<BarOwner>()
            .size(24, 6)
            .build()?;
        let nodes = bar.with_root_widget(|o: &mut BarOwner| o.nodes.clone());
        for mode in [FrameMode::Glyphs, FrameMode::Precise, FrameMode::Gutters] {
            for (harness, first, last) in
                [(&mut tabs, "One", "Two"), (&mut bar, "view", "terminal")]
            {
                harness.canopy.set_frame_mode(mode);
                harness.render()?;
                assert_eq!(harness.locate(first).unwrap().tl, Point::new(2, 1));
                harness.click_text(last)?;
                harness.canopy.set_screen_size(Size::new(12, 5))?;
                harness.render()?;
                assert!(harness.locate(last).is_some(), "{mode:?} {last}");
                harness.canopy.set_screen_size(Size::new(24, 6))?;
                harness.render()?;
                harness.click_text(first)?;
                assert_eq!(
                    harness.buf().borders().is_empty(),
                    mode == FrameMode::Glyphs
                );
            }
            bar.canopy
                .with_root_context(|c| c.set_focus(nodes[2]).map(drop))?;
            bar.render()?;
            assert_eq!(
                bar.canopy
                    .with_root_view(|c| c.view_of(nodes[0]).unwrap().outer.h),
                look.rows(mode)
            );
            assert_eq!(
                tabs.with_root_widget(|o: &mut Owner| mem::take(&mut o.changes)),
                [1, 0]
            );
            assert_eq!(
                bar.with_root_widget(|o: &mut BarOwner| mem::take(&mut o.selections)),
                [1, 0]
            );
        }
        Ok(())
    }

    /// An icon set that draws every icon as one opaque square.
    struct Squares;

    impl IconProvider for Squares {
        fn resolve(&mut self, _: IconRequest<'_>) -> Option<IconRaster> {
            Some(IconRaster {
                id: GraphicId::new(1).expect("an id above zero"),
                revision: 1,
                width: 1,
                height: 1,
                rgba: Arc::new(vec![255; 4]),
            })
        }
    }

    #[test]
    fn a_tab_gives_its_icon_the_columns_that_the_icon_takes() -> Result<()> {
        for cols in [1_u8, 2] {
            let mut bar = TabBar::new();
            let icon = Icon::new("file").with_cols(cols);
            bar.set_tabs_with_icons(vec![("One".into(), Some(icon)), ("Two".into(), None)], 0);
            let mut harness = Harness::builder(bar).size(20, 1).build()?;
            harness.canopy.set_icon_provider(Some(Box::new(Squares)));
            harness.canopy.set_graphics(GraphicsCapabilities {
                kitty_placeholders: true,
                cell_pixels: Some((8, 16)),
            });
            harness.render()?;
            let cells: String = (0..20)
                .map(|x| harness.buf().get(Point { x, y: 0 }).expect("cell").ch)
                .map(|ch| if ch == PLACEHOLDER_CHAR { '#' } else { ch })
                .collect();
            let icon = "#".repeat(usize::from(cols));
            assert_eq!(cells.trim_end(), format!(" {icon}One   Two"));
        }
        Ok(())
    }

    #[test]
    fn a_bar_draws_its_labels_lit_by_its_scope_and_posts_a_click() -> Result<()> {
        let mut harness = Harness::builder(BarOwner::default())
            .register::<BarOwner>()
            .size(20, 5)
            .build()?;
        harness.render()?;
        let nodes = harness.with_root_widget(|owner: &mut BarOwner| owner.nodes.clone());
        assert_eq!(harness.tbuf().lines()[0].trim_end(), " view   terminal");

        // The active label takes the focused style only while its scope holds
        // focus.
        let active_style = |harness: &mut Harness, focus: NodeId| -> Result<_> {
            harness
                .canopy
                .with_root_context(|c| c.set_focus(focus).map(|_| ()))?;
            harness.render()?;
            Ok(harness.buf().get(Point { x: 1, y: 0 }).expect("cell").style)
        };
        let lit = active_style(&mut harness, nodes[1])?;
        let unlit = active_style(&mut harness, nodes[2])?;
        assert_ne!(lit, unlit);
        let inactive = harness.buf().get(Point { x: 9, y: 0 }).expect("cell").style;
        assert_ne!(unlit, inactive, "the active label stands out without focus");

        harness.click_text("terminal")?;
        harness.click_text("terminal")?;
        let selections = harness.with_root_widget(|owner: &mut BarOwner| owner.selections.clone());
        assert_eq!(selections, [1], "a click on the active tab posts nothing");

        harness.with_root_widget_context(|_: &mut BarOwner, c| {
            let later = BarOwner::callback_selected_later(c);
            c.update(nodes[0], |bar: &mut TabBar| bar.set_on_select(later))
        })?;
        harness.click_text("view")?;
        let posted = harness.with_root_widget(|owner: &mut BarOwner| {
            (owner.selections.clone(), owner.later.clone())
        });
        assert_eq!(
            posted,
            (vec![1], vec![0]),
            "a set callback replaces the one before it"
        );
        Ok(())
    }
}
