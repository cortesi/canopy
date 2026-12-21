//! A modal list of items, filtered and chosen with the keyboard.
//!
//! [`Picker`] is the modal subtree: it centres a titled frame over whatever it
//! covers, and holds a [`PickerList`] of items above an [`Input`] filter field.
//! The host opens it with Canopy's modal, which gives the list the
//! keyboard and dims the application behind it.
//!
//! The widget owns the list and the filter, and nothing else. It never reads
//! or writes what it shows, so a host can back it with bookmarks, a history, or
//! anything else that renders as one line. A host that needs more than
//! choosing, such as a question before a row is removed, opens its own modal
//! in the overlay layer (`ContextExt::add_modal`) with the picker as its
//! owner: the list keeps its filter and selection under it, and takes the
//! keyboard back when the overlay closes.

use std::{iter, mem, ops::Range};

use canopy::{
    Context, ContextExt, EventOutcome, Mount, NodeId, NodeName, Register, Setup, TypedId,
    ViewContext, ViewContextExt, Widget,
    commands::CommandCall,
    derive_commands,
    error::Result,
    geom::{Line, Point, Rect, Size},
    input::{
        BindingAction, BindingOptions, BindingPhase, BindingTier, Event, FrameworkBindingGroup,
        IntentName, NavIntent,
        key::{self, Key, KeyCode},
    },
    layout::{
        CanvasContext, Direction, Edges, Layout, MeasureConstraints, Measurement, RevealAlign,
        ScrollOp, Sizing,
    },
    render::Render,
    style::roles,
    text::{self, Truncate},
};

use crate::{
    Dialog, ItemLabel, ItemVisibility,
    frame::Frame,
    input::{Input, register_clear_intent},
    row_cursor::{CursorMove, RowCursor, label_rows},
};

/// Columns a row spends on its blank lead column and a trailing gutter.
const ROW_PADDING: u32 = 2;
/// What sets an item in a group in from its heading.
const GROUP_INDENT: &str = "  ";
/// Narrowest the modal frame gets, so a short list still reads as a dialog.
const MIN_FRAME_WIDTH: u32 = 32;
/// Rows and columns left around the frame, so the view shows through.
const FRAME_MARGIN: u32 = 1;
/// Rows the filter field occupies.
const FILTER_ROWS: u32 = 1;
/// The prompt before the filter, naming the key that opened it.
const FILTER_PROMPT: &str = " / ";

/// A centred modal holding a filtered list of items.
///
/// The widget draws nothing of its own. It centres its dialog and swallows
/// mouse input that lands on the margin around it. The root is a stack, so an
/// overlay a host opens with `ContextExt::add_modal`, with the picker as its
/// owner, draws over the dialog within the same margin.
pub struct Picker<T>
where
    T: ItemLabel,
{
    /// Which end a row drops when it does not fit, and the list and the
    /// filter field once mounted.
    parts: Mount<Truncate, Parts<T>>,
    /// Call that accepting the selection posts.
    on_accept: Option<CommandCall>,
    /// Call that closing the picker posts.
    on_cancel: Option<CommandCall>,
}

/// The children a picker builds when it mounts.
struct Parts<T>
where
    T: ItemLabel,
{
    /// The list of items. The list titles the frame itself, so the frame
    /// needs no second owner.
    list: TypedId<PickerList<T>>,
    /// The filter field under the list.
    field: TypedId<Input>,
}

impl<T> Default for Picker<T>
where
    T: ItemLabel + 'static,
{
    fn default() -> Self {
        Self::new()
    }
}

#[derive_commands]
impl<T> Picker<T>
where
    T: ItemLabel + 'static,
{
    /// Build an empty picker.
    #[must_use]
    pub fn new() -> Self {
        Self {
            parts: Mount::new(Truncate::default()),
            on_accept: None,
            on_cancel: None,
        }
    }

    /// Build a picker whose rows drop the given end when they do not fit.
    ///
    /// This is read when the list mounts, so set it before the picker is added
    /// to the tree.
    #[must_use]
    pub fn with_truncate(mut self, truncate: Truncate) -> Self {
        *self.parts.pending_mut() = truncate;
        self
    }

    /// Show `items` under `title`, with `placeholder` in place of an empty
    /// list.
    ///
    /// The filter is dropped, so a picker always opens on the whole list.
    pub fn set_items(
        &mut self,
        context: &mut dyn Context,
        title: impl Into<String>,
        placeholder: &'static str,
        items: Vec<T>,
    ) -> Result<()> {
        let list = self.typed_list()?;
        let title = title.into();
        context.with_widget_mut(list, |list: &mut PickerList<T>, context| {
            list.set_items(context, title, placeholder, items)
        })
    }

    /// Show `items` in place of the current items, and keep the filter and
    /// the selected item. See [`PickerList::update_items`].
    pub fn update_items(
        &mut self,
        context: &mut dyn Context,
        title: impl Into<String>,
        placeholder: &'static str,
        items: Vec<T>,
        same: impl Fn(&T, &T) -> bool,
    ) -> Result<()> {
        let list = self.typed_list()?;
        let title = title.into();
        context.with_widget_mut(list, |list: &mut PickerList<T>, context| {
            list.update_items(context, title, placeholder, items, same)
        })
    }

    /// Show the item count in the title, or the label alone. A picker counts
    /// its items until it is told otherwise.
    pub fn set_counted(&mut self, context: &mut dyn Context, counted: bool) -> Result<()> {
        let list = self.typed_list()?;
        context.with_widget_mut(list, |list: &mut PickerList<T>, context| {
            list.set_counted(context, counted)
        })
    }

    /// Show `note` in the title after the count. See
    /// [`PickerList::set_note`].
    pub fn set_note(&mut self, context: &mut dyn Context, note: String) -> Result<()> {
        let list = self.typed_list()?;
        context.with_widget_mut(list, |list: &mut PickerList<T>, context| {
            list.set_note(context, note)
        })
    }

    /// Return the selected item of the list, cloned.
    ///
    /// # Errors
    ///
    /// Returns an error before the picker mounts.
    pub fn selected(&self, context: &dyn ViewContext) -> Result<Option<T>>
    where
        T: Clone,
    {
        let list = self.typed_list()?;
        context.with_widget(list, |list: &PickerList<T>| Ok(list.selected().cloned()))
    }

    /// The framework group a picker's modal admits.
    ///
    /// The arrows, `j` and `k`, the page keys, and Home and End offer the
    /// navigation intents, `/` opens the filter, Enter accepts, and Esc
    /// closes. A host admits it beside its own group, which carries keys such
    /// as a delete.
    pub const BINDINGS: FrameworkBindingGroup = FrameworkBindingGroup::new("picker");

    /// Set what accepting the selection posts.
    ///
    /// The call, and the one of [`Self::set_on_cancel`], usually target the
    /// host, which reads the selection and closes the modal. The picker posts
    /// them with [`Context::post`], so they run once the picker's command has
    /// returned, and the host may read, change, or close the picker. The
    /// accept call carries no selection: the host reads the list as it is
    /// when the call runs.
    pub fn set_on_accept(&mut self, accept: CommandCall) {
        self.on_accept = Some(accept);
    }

    /// Set what closing the picker posts. See [`Self::set_on_accept`].
    pub fn set_on_cancel(&mut self, cancel: CommandCall) {
        self.on_cancel = Some(cancel);
    }

    /// Accept the selection by posting the host's accept call.
    #[command]
    pub fn accept(&mut self, context: &mut dyn Context) -> Result<()> {
        if let Some(call) = &self.on_accept {
            context.post(call)?;
        }
        Ok(())
    }

    /// Close the picker by posting the host's cancel call.
    #[command]
    pub fn cancel(&mut self, context: &mut dyn Context) -> Result<()> {
        if let Some(call) = &self.on_cancel {
            context.post(call)?;
        }
        Ok(())
    }

    /// Return the list, which takes the keyboard while the modal is open, or
    /// an error before the picker mounts.
    pub fn list(&self) -> Result<NodeId> {
        self.typed_list().map(Into::into)
    }

    /// Return the filter field, or an error before the picker mounts.
    pub fn field(&self) -> Result<TypedId<Input>> {
        Ok(self.parts.mounted()?.field)
    }

    /// Return the typed list, or an error before the picker mounts.
    fn typed_list(&self) -> Result<TypedId<PickerList<T>>> {
        Ok(self.parts.mounted()?.list)
    }
}

impl<T> Widget for Picker<T>
where
    T: ItemLabel + 'static,
{
    fn layout(&self) -> Layout {
        // A stack centres the dialog over the dimmed application, with any
        // overlay over that, and the margin keeps the view visible around
        // them.
        Layout::fill()
            .direction(Direction::Stack)
            .align_center()
            .padding(Edges::all(FRAME_MARGIN))
    }

    fn on_mount(&mut self, context: &mut dyn Context) -> Result<()> {
        let root = context.node_id();
        self.parts.mount(|&mut truncate| {
            // The dialog fits its contents rather than filling the view, so
            // a short list is a small dialog. The picker's own margin caps a
            // long one, which then nearly fills the view. The width a narrow
            // dialog holds comes from the list's own measurement, which the
            // view bounds, rather than from a minimum here that a narrow
            // terminal could not honour. The list and the field are siblings
            // in a column, so the field sits outside whatever the list
            // scrolls. However many items the list holds, the field keeps its
            // row at the bottom of the frame.
            let (dialog, body) = Dialog::new()
                .with_margin(Edges::all(0))
                .add(context, root, PickerBody)?;
            let dialog: NodeId = dialog.into();
            let frame: NodeId = Dialog::frame(context, dialog)?.into();
            let list = context.add_child(body, PickerList::<T>::new())?;
            // The field takes no focus and no keys of its own: the list owns
            // the keyboard while the modal is open, writes what it holds
            // there, and lights it up while it takes filter text.
            let filter = context.add_child(body, Input::new("").with_prompt(FILTER_PROMPT))?;
            // The list takes whatever height is left, and the field keeps its
            // one measured row, so a list too tall to fit scrolls instead of
            // pushing the field off the bottom.
            let rows: NodeId = list.into();
            let field: NodeId = filter.into();
            context.set_layout_override(rows, Layout::fill().into())?;
            context.set_layout_override(
                field,
                Layout::fill()
                    .height(Sizing::Measure)
                    .fixed_height(FILTER_ROWS)
                    .into(),
            )?;
            context.update(list, |list: &mut PickerList<T>| {
                list.truncate = truncate;
                list.chrome = Some(Chrome { frame, field });
            })?;
            Ok(Parts {
                list,
                field: filter,
            })
        })
    }

    fn on_unmount(&mut self, _context: &mut dyn Context) {
        self.parts.unmount();
    }

    fn on_event(&mut self, event: &Event, _context: &mut dyn Context) -> Result<EventOutcome> {
        // A click on the margin belongs to the modal, not to what it covers.
        match event {
            Event::Mouse(_) => Ok(EventOutcome::Handle),
            _ => Ok(EventOutcome::Ignore),
        }
    }

    fn name(&self) -> NodeName {
        NodeName::convert("picker")
    }
}

/// The body of a picker's dialog, which carries the picker's style layer.
///
/// The layer is pushed here rather than at the picker's root, so an overlay a
/// host adds beside the dialog is styled as its own widget rather than as a
/// part of the picker, and the dialog's frame takes the shared dialog rules.
struct PickerBody;

impl Widget for PickerBody {
    fn layout(&self) -> Layout {
        Layout::fill().direction(Direction::Column)
    }

    fn render(&mut self, render: &mut Render, _context: &dyn ViewContext) -> Result<()> {
        render.push_layer("picker");
        Ok(())
    }

    fn name(&self) -> NodeName {
        NodeName::convert("picker_body")
    }
}

/// One row of a picker's list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    /// The heading of the group that opens with the item at this position in
    /// `items`.
    Heading(usize),
    /// The item at this position in `shown`.
    Item(usize),
}

/// The text of a filter, with the words it matches. A host whose list needs
/// a layout of its own filters it as [`Picker`] does, through
/// [`PickerFilter`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PickerQuery {
    /// The text as typed, which the field shows.
    text: String,
    /// The words of the text, in lower case. No words is no filter.
    words: Vec<String>,
}

impl PickerQuery {
    /// Normalize `text` into its words.
    fn new(text: String) -> Self {
        let words = text.split_whitespace().map(str::to_lowercase).collect();
        Self { text, words }
    }

    /// Return whether the query has no words, and so filters nothing.
    fn is_blank(&self) -> bool {
        self.words.is_empty()
    }
}

/// The filter of a list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PickerFilter {
    /// No filter: every item shows, and the field is hidden.
    #[default]
    Off,
    /// The field takes filter text.
    Editing(PickerQuery),
    /// A filter given with Enter, which the field shows. Its query has words.
    Applied(PickerQuery),
}

impl PickerFilter {
    /// Return the filter that opens the field, keeping the query.
    #[must_use]
    pub fn edit(self) -> Self {
        match self {
            Self::Off => Self::Editing(PickerQuery::default()),
            Self::Editing(query) | Self::Applied(query) => Self::Editing(query),
        }
    }

    /// Return the filter with `text` in place of its query. The field stays
    /// open or closed; a closed field with no words has no filter.
    #[must_use]
    pub fn with_text(self, text: String) -> Self {
        let query = PickerQuery::new(text);
        match self {
            Self::Editing(_) => Self::Editing(query),
            Self::Off | Self::Applied(_) => Self::apply(query),
        }
    }

    /// Return the filter that closes the field and keeps its query.
    #[must_use]
    pub fn give(self) -> Self {
        match self {
            Self::Off => Self::Off,
            Self::Editing(query) | Self::Applied(query) => Self::apply(query),
        }
    }

    /// Return the applied filter of `query`, or none for a blank query.
    fn apply(query: PickerQuery) -> Self {
        if query.is_blank() {
            Self::Off
        } else {
            Self::Applied(query)
        }
    }

    /// Return the query, if there is one.
    fn query(&self) -> Option<&PickerQuery> {
        match self {
            Self::Off => None,
            Self::Editing(query) | Self::Applied(query) => Some(query),
        }
    }

    /// Return the text the field shows.
    pub fn text(&self) -> &str {
        self.query().map_or("", |query| query.text.as_str())
    }

    /// Return the words that each shown item contains.
    pub fn words(&self) -> &[String] {
        self.query().map_or(&[], |query| query.words.as_slice())
    }

    /// Return whether the field takes filter text.
    pub fn editing(&self) -> bool {
        matches!(self, Self::Editing(_))
    }
}

/// A list of items, scrolled by its own view.
///
/// The list shows the items its filter passes, one per row, trimmed to the
/// width it is given. An item in a group shows indented under its group's
/// heading, which takes no selection. It titles the frame around it with its
/// label and the item count, and writes the filter into the field below it.
pub struct PickerList<T>
where
    T: ItemLabel,
{
    /// Every item the host supplied.
    items: Vec<T>,
    /// Positions in `items` that the filter passes, in order.
    shown: Vec<usize>,
    /// The rows the list shows: each shown item, after its group's heading
    /// where a group starts.
    rows: Vec<Row>,
    /// Cursor over `shown`, giving a position within it, not within `items`.
    cursor: RowCursor,
    /// The filter, and whether the field takes its text.
    filter: PickerFilter,
    /// What the frame's title calls this list.
    label: String,
    /// Text shown in place of an empty list.
    placeholder: &'static str,
    /// The frame this list titles and the field it writes, once the picker
    /// that holds the list gives them.
    chrome: Option<Chrome>,
    /// Which end a row drops when it does not fit.
    truncate: Truncate,
    /// Width that shows the widest label unclipped.
    fitted_width: u32,
    /// Whether the title counts the items.
    counted: bool,
    /// Text the title shows after the count, or an empty string.
    note: String,
}

/// The parts of a picker that its list writes: the frame it titles and the
/// field that shows its filter.
#[derive(Clone, Copy)]
struct Chrome {
    /// The frame around the dialog.
    frame: NodeId,
    /// The filter field under the list.
    field: NodeId,
}

#[derive_commands]
impl<T> PickerList<T>
where
    T: ItemLabel + 'static,
{
    /// Build an empty list.
    #[must_use]
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            shown: Vec::new(),
            rows: Vec::new(),
            cursor: RowCursor::new(0),
            filter: PickerFilter::Off,
            label: String::new(),
            placeholder: "",
            chrome: None,
            truncate: Truncate::default(),
            fitted_width: 0,
            counted: true,
            note: String::new(),
        }
    }

    /// Select the first item.
    #[command]
    pub fn select_first(&mut self, context: &mut dyn Context) -> Result<()> {
        self.cursor.select_first();
        self.refresh(context)
    }

    /// Select the last item.
    #[command]
    pub fn select_last(&mut self, context: &mut dyn Context) -> Result<()> {
        self.cursor.select_last();
        self.refresh(context)
    }

    /// Select the item at `item` in the items the list holds, and return
    /// whether the filter shows it. An item that the filter hides leaves the
    /// selection alone.
    pub fn select_item(&mut self, context: &mut dyn Context, item: usize) -> Result<bool> {
        let Some(shown) = self.shown.iter().position(|&index| index == item) else {
            return Ok(false);
        };
        self.cursor.set_index(shown);
        self.refresh(context)?;
        Ok(true)
    }

    /// Move the selection by a signed row count, saturating at both ends.
    /// @param delta Negative values move up; positive values move down.
    #[command]
    pub fn select_by(&mut self, context: &mut dyn Context, delta: i32) -> Result<()> {
        self.cursor.select_by(delta);
        self.refresh(context)
    }

    /// Move the selection by whole pages.
    /// @param delta Negative values move up; positive values move down.
    #[command]
    pub fn page(&mut self, context: &mut dyn Context, delta: i32) -> Result<()> {
        let items = self.page_items(delta, context.view().view_rect().h);
        self.cursor.select_by(items);
        self.refresh(context)
    }

    /// Return the selected item's row, counting group headings.
    fn selected_row(&self) -> Option<usize> {
        let selected = self.cursor.index()?;
        self.rows.iter().position(|row| *row == Row::Item(selected))
    }

    /// Return how many items `delta` pages of `height` rows pass from the
    /// selected item, signed as `delta` is.
    ///
    /// The rows hold group headings as well as items, so a page counts the
    /// items among its rows. Each page passes at least one item, so a page
    /// of one row still moves past a heading.
    fn page_items(&self, delta: i32, height: u32) -> i32 {
        let Some(row) = self.selected_row() else {
            return 0;
        };
        let span = (height.max(1) as usize).saturating_mul(delta.unsigned_abs() as usize);
        let passed = if delta < 0 {
            row.saturating_sub(span)..row
        } else {
            let end = row.saturating_add(span).saturating_add(1);
            row + 1..end.min(self.rows.len())
        };
        let items = self.rows[passed]
            .iter()
            .filter(|row| matches!(row, Row::Item(_)))
            .count()
            .max(usize::from(delta != 0));
        let items = i32::try_from(items).unwrap_or(i32::MAX);
        if delta < 0 { -items } else { items }
    }

    /// Open the filter field. Typed text narrows the list to the items that
    /// match it.
    #[command]
    pub fn start_filter(&mut self, context: &mut dyn Context) -> Result<()> {
        self.filter = mem::replace(&mut self.filter, PickerFilter::Off).edit();
        self.refresh(context)
    }

    /// Show only the items that match `text`. The filter splits `text` at
    /// spaces, and an item matches when each word is in its search text or
    /// its group, ignoring case.
    /// @param text Words an item must contain. Empty text shows every item.
    #[command]
    pub fn set_filter(&mut self, context: &mut dyn Context, text: String) -> Result<()> {
        self.filter = mem::replace(&mut self.filter, PickerFilter::Off).with_text(text);
        self.apply_filter();
        self.refresh(context)
    }

    /// Close the filter field and show every item again.
    #[command]
    pub fn clear_filter(&mut self, context: &mut dyn Context) -> Result<()> {
        let words = !self.filter.words().is_empty();
        self.filter = PickerFilter::Off;
        if words {
            self.apply_filter();
        }
        self.refresh(context)
    }

    /// Return the selected item's label, for automation.
    /// @return The label, or an empty string when the list shows none.
    #[command]
    #[must_use]
    pub fn selected_name(&self) -> String {
        self.selected()
            .map(|item| item.label().to_string())
            .unwrap_or_default()
    }

    /// Return the number of items the filter passes, for automation.
    #[command]
    #[must_use]
    pub fn shown_count(&self) -> usize {
        self.shown.len()
    }

    /// Return the filter text, for automation.
    /// @return The filter, or an empty string when every item shows.
    #[command]
    #[must_use]
    pub fn filter(&self) -> String {
        self.filter.text().to_string()
    }

    /// Show `items` under `title`, dropping any filter.
    pub fn set_items(
        &mut self,
        context: &mut dyn Context,
        title: impl Into<String>,
        placeholder: &'static str,
        items: Vec<T>,
    ) -> Result<()> {
        self.items = items;
        self.label = title.into();
        self.placeholder = placeholder;
        self.filter = PickerFilter::Off;
        self.apply_filter();
        // The list is new, so it opens at its first row rather than wherever
        // the last one was left.
        self.cursor = RowCursor::new(self.shown.len());
        context.scroll(ScrollOp::To(Point { x: 0, y: 0 }));
        self.refresh(context)
    }

    /// Show `items` under `title` in place of the current items, and keep
    /// the filter and the selected item, which `same` finds among the new
    /// items. A selected item that left the list leaves the selection at its
    /// row.
    pub fn update_items(
        &mut self,
        context: &mut dyn Context,
        title: impl Into<String>,
        placeholder: &'static str,
        items: Vec<T>,
        same: impl Fn(&T, &T) -> bool,
    ) -> Result<()> {
        let row = self.cursor.index();
        let kept = self
            .selected()
            .and_then(|old| items.iter().position(|new| same(old, new)));
        self.items = items;
        self.label = title.into();
        self.placeholder = placeholder;
        self.apply_filter();
        match kept.and_then(|item| self.shown.iter().position(|&shown| shown == item)) {
            Some(shown) => self.cursor.set_index(shown),
            None => {
                if let Some(row) = row.filter(|_| !self.shown.is_empty()) {
                    self.cursor.set_index(row.min(self.shown.len() - 1));
                }
            }
        }
        self.refresh(context)
    }

    /// Show the item count in the title, or the label alone.
    pub fn set_counted(&mut self, context: &mut dyn Context, counted: bool) -> Result<()> {
        self.counted = counted;
        self.apply_filter();
        self.republish(context)
    }

    /// Show `note` in the title after the count, such as the number of
    /// items that the host leaves out. An empty note shows nothing. New
    /// items keep the note.
    pub fn set_note(&mut self, context: &mut dyn Context, note: String) -> Result<()> {
        self.note = note;
        self.apply_filter();
        self.republish(context)
    }

    /// Return the selected item.
    #[must_use]
    pub fn selected(&self) -> Option<&T> {
        self.cursor
            .index()
            .and_then(|row| self.shown.get(row))
            .and_then(|&item| self.items.get(item))
    }

    /// Drop the selected item from the list.
    ///
    /// The host removes it from its own storage, and asks first if it wants
    /// to. The selection stays on the row, which now holds the item below, so
    /// repeated removals work without moving the hand.
    pub fn remove_selected(&mut self, context: &mut dyn Context) -> Result<()> {
        let Some(&item) = self.cursor.index().and_then(|row| self.shown.get(row)) else {
            return self.republish(context);
        };
        self.items.remove(item);
        self.apply_filter();
        self.refresh(context)
    }

    /// Rebuild the shown rows from the filter.
    ///
    /// A group's text passes all its items, so a filter can name a group.
    fn apply_filter(&mut self) {
        let words = self.filter.words();
        self.shown = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| matches_words(words, *item))
            .map(|(index, _)| index)
            .collect();
        self.rows.clear();
        let mut group = None;
        let mut widest = text::width(self.placeholder);
        for (position, &index) in self.shown.iter().enumerate() {
            let item = &self.items[index];
            let width = text::width(item.label());
            if let Some(heading) = item.group() {
                if group != Some(heading) {
                    self.rows.push(Row::Heading(index));
                    widest = widest.max(text::width(heading));
                }
                widest = widest.max(width.saturating_add(text::width(GROUP_INDENT)));
            } else {
                widest = widest.max(width);
            }
            group = item.group();
            self.rows.push(Row::Item(position));
        }
        // The frame draws the title with a space on each side, and one
        // border cell beyond it shows that the title ends.
        let title = text::width(&self.title()).saturating_add(3);
        self.fitted_width = widest.saturating_add(ROW_PADDING).max(title);
        // A filter that hides the selected row pulls the selection back into
        // range rather than leaving it past the end.
        self.cursor.set_len(self.shown.len());
    }

    /// Redraw the title and the field, re-measure, and reveal the selection.
    fn refresh(&self, context: &mut dyn Context) -> Result<()> {
        context.reveal_anchor(RevealAlign::Nearest);
        self.republish(context)
    }

    /// Write the current state into the frame's title and the filter field.
    fn republish(&self, context: &mut dyn Context) -> Result<()> {
        // A list outside a picker has nothing to write.
        let Some(Chrome { frame, field }) = self.chrome else {
            return Ok(());
        };
        {
            let text = self.filter.text().to_string();
            let active = self.filter.editing();
            // The field is part of the dialog only while there is a search to
            // show: one being typed, or one left standing after it was given.
            // Hidden, it leaves the layout entirely, so the frame gives the row
            // back to the list.
            context.set_hidden(field, self.filter == PickerFilter::Off)?;
            context.update(field, |field: &mut Input| {
                field.set_value(text);
                field.set_active(Some(active));
            })?;
        }
        let title = self.title();
        context.update(frame, |frame: &mut Frame| frame.set_title(title))
    }

    /// Return the title the frame shows: the label, and the item count
    /// unless the list does not count.
    ///
    /// The filter is not named here, because the field below the list shows it.
    fn title(&self) -> String {
        let mut title = self.label.clone();
        if self.counted {
            // The count leaves out the items that show only with a filter, or
            // only without one, whichever does not apply now.
            let filtered = !self.filter.words().is_empty();
            let total = self
                .items
                .iter()
                .filter(|item| visible(item.visibility(), filtered))
                .count();
            if filtered {
                title.push_str(&format!(" · {} of {total}", self.shown.len()));
            } else {
                title.push_str(&format!(" · {total}"));
            }
        }
        if !self.note.is_empty() {
            title.push_str(" · ");
            title.push_str(&self.note);
        }
        title
    }

    /// Edit the open filter with one event.
    ///
    /// Enter keeps the filter and closes the field, and escape drops it.
    /// Every character is filter text, `j` and `k` too, and the arrows, the
    /// page keys, Home, and End move the selection. Other keys pass on.
    fn filter_event(&mut self, event: &Event, context: &mut dyn Context) -> Result<EventOutcome> {
        let mut text = self.filter.text().to_string();
        match event {
            Event::Key(key) => match self.filter_command(*key) {
                Some(FilterCommand::Accept) => {
                    // A blank query matches as no filter does, so the shown
                    // items stay as they are.
                    self.filter = mem::replace(&mut self.filter, PickerFilter::Off).give();
                    self.refresh(context)?;
                    return Ok(EventOutcome::Handle);
                }
                Some(FilterCommand::Clear) => {
                    self.clear_filter(context)?;
                    return Ok(EventOutcome::Handle);
                }
                Some(FilterCommand::Backspace) => {
                    let _ = text.pop();
                }
                Some(FilterCommand::Push(character)) => text.push(character),
                Some(FilterCommand::Move(movement)) => {
                    self.apply_move(context, movement)?;
                    return Ok(EventOutcome::Handle);
                }
                None => return Ok(EventOutcome::Ignore),
            },
            Event::Paste(pasted) => {
                text.extend(pasted.chars().filter(|character| !character.is_control()));
            }
            _ => return Ok(EventOutcome::Ignore),
        }
        self.set_filter(context, text)?;
        Ok(EventOutcome::Handle)
    }

    /// Classify one key while the filter is open.
    ///
    /// `None` means the key passes on to bindings, matching
    /// [`PickerList::filter_event`].
    fn filter_command(&self, key: key::Key) -> Option<FilterCommand> {
        match key.key {
            KeyCode::Enter => Some(FilterCommand::Accept),
            KeyCode::Esc => Some(FilterCommand::Clear),
            KeyCode::Backspace if self.filter.text().is_empty() => Some(FilterCommand::Clear),
            KeyCode::Backspace => Some(FilterCommand::Backspace),
            KeyCode::Char(_) => key.text_char().map(FilterCommand::Push),
            KeyCode::Up => Some(FilterCommand::Move(CursorMove::By(-1))),
            KeyCode::Down => Some(FilterCommand::Move(CursorMove::By(1))),
            KeyCode::PageUp => Some(FilterCommand::Move(CursorMove::Page(-1))),
            KeyCode::PageDown => Some(FilterCommand::Move(CursorMove::Page(1))),
            KeyCode::Home => Some(FilterCommand::Move(CursorMove::First)),
            KeyCode::End => Some(FilterCommand::Move(CursorMove::Last)),
            _ => None,
        }
    }

    /// Moves the selection by `movement`.
    fn apply_move(&mut self, context: &mut dyn Context, movement: CursorMove) -> Result<()> {
        match movement {
            CursorMove::By(delta) => self.select_by(context, delta),
            CursorMove::Page(delta) => self.page(context, delta),
            CursorMove::First => self.select_first(context),
            CursorMove::Last => self.select_last(context),
        }
    }

    /// Return the row count: one per item and heading, or one placeholder
    /// row.
    fn row_count(&self) -> u32 {
        u32::try_from(self.rows.len().max(1)).unwrap_or(u32::MAX)
    }
}

/// Return the parts of `runs` within the byte range `kept` of the text that
/// the runs join to, each with its role. A run outside the range drops out.
fn cut_runs<'a>(runs: &[(&'a str, &'a str)], kept: Range<usize>) -> Vec<(&'a str, &'a str)> {
    let mut start = 0;
    let mut cut = Vec::new();
    for (role, text) in runs {
        let end = start + text.len();
        let (from, to) = (kept.start.max(start), kept.end.min(end));
        if from < to {
            cut.push((*role, &text[from - start..to - start]));
        }
        start = end;
    }
    cut
}

/// Return whether an item of `visibility` can show while a filter is set,
/// when `filtered` says so, or without one.
fn visible(visibility: ItemVisibility, filtered: bool) -> bool {
    match visibility {
        ItemVisibility::Always => true,
        ItemVisibility::WithoutFilter => !filtered,
        ItemVisibility::WithFilter => filtered,
    }
}

/// Return whether `item` shows under the filter `words`, which are in lower
/// case: each word is in its search text or its group, ignoring case.
fn matches_words<T: ItemLabel>(words: &[String], item: &T) -> bool {
    if !visible(item.visibility(), !words.is_empty()) {
        return false;
    }
    if words.is_empty() {
        return true;
    }
    let text = item.search_text().to_lowercase();
    let group = item.group().map(str::to_lowercase).unwrap_or_default();
    words
        .iter()
        .all(|word| text.contains(word.as_str()) || group.contains(word.as_str()))
}

/// One open-filter action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FilterCommand {
    /// Keep the filter and close the field.
    Accept,
    /// Drop the filter and close the field.
    Clear,
    /// Delete one character from the filter.
    Backspace,
    /// Append one character to the filter.
    Push(char),
    /// Move the selection, for a navigation key that is not text.
    Move(CursorMove),
}

impl<T> Register for PickerList<T>
where
    T: ItemLabel + 'static,
{
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        setup.add_commands::<Picker<T>>()?;
        register_clear_intent(setup)?;
        let nav = |intent: NavIntent| -> Result<BindingAction> {
            Ok(BindingAction::Intent(IntentName::new(intent.name())?))
        };
        let bindings: [(&str, &str, BindingAction); 11] = [
            ("Up", "Previous entry", nav(NavIntent::Up)?),
            ("k", "Previous entry", nav(NavIntent::Up)?),
            ("Down", "Next entry", nav(NavIntent::Down)?),
            ("j", "Next entry", nav(NavIntent::Down)?),
            ("PageUp", "Page up", nav(NavIntent::PageUp)?),
            ("PageDown", "Page down", nav(NavIntent::PageDown)?),
            ("Home", "First entry", nav(NavIntent::First)?),
            ("End", "Last entry", nav(NavIntent::Last)?),
            (
                "/",
                "PickerFilter the list",
                BindingAction::Command(Self::call_start_filter()),
            ),
            (
                "Enter",
                "Accept the selected entry",
                BindingAction::Command(Picker::<T>::call_accept()),
            ),
            (
                "Esc",
                "Close the picker",
                BindingAction::Command(Picker::<T>::call_cancel()),
            ),
        ];
        for (key, description, action) in bindings {
            // Intents always run before the widget; commands run after it, so
            // typed filter text reaches the list first.
            let mut options =
                BindingOptions::new(BindingTier::Framework(Picker::<T>::BINDINGS), description)
                    .with_path("**/picker/**/".parse()?);
            if !matches!(action, BindingAction::Intent(_)) {
                options = options.with_phase(BindingPhase::AfterWidget);
            }
            setup.bind(Key::parse_spec(key)?, options, action)?;
        }
        Ok(())
    }
}

impl<T> Default for PickerList<T>
where
    T: ItemLabel + 'static,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Widget for PickerList<T>
where
    T: ItemLabel + 'static,
{
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn measure(&self, c: MeasureConstraints) -> Measurement {
        c.clamp(Size::new(
            self.fitted_width.max(MIN_FRAME_WIDTH),
            self.row_count(),
        ))
    }

    fn canvas(&self, view: Size, _context: &CanvasContext) -> Size {
        // Rows are trimmed to the view rather than scrolled sideways, so only
        // the row count can exceed it.
        Size::new(view.w, self.row_count().max(view.h))
    }

    fn reveal_anchor(&self, content: Size) -> Option<Rect> {
        // The filter can take a row in this turn. Include the heading only
        // when the final view can show it and the selected item together.
        let row = self.selected_row()?;
        let y = u32::try_from(row).ok()?;
        if content.h > 1 && row > 0 && matches!(self.rows[row - 1], Row::Heading(_)) {
            Some(Rect::new(0, y - 1, 1, 2))
        } else {
            Some(Rect::new(0, y, 1, 1))
        }
    }

    fn render(&mut self, render: &mut Render, context: &dyn ViewContext) -> Result<()> {
        let view = context.view();
        let area = view.view_rect_local();
        render.fill("background", area, ' ')?;
        if area.w == 0 || area.h == 0 {
            return Ok(());
        }
        if self.shown.is_empty() {
            return render.text(
                "placeholder",
                area.line(0)?,
                &format!(" {}", self.placeholder),
            );
        }

        let budget = (area.w as usize).saturating_sub(ROW_PADDING as usize);
        for (offset, row) in label_rows(self.rows.len(), view.scroll.y, area.h) {
            let line = Line::new(area.tl.x, area.tl.y.saturating_add(offset), area.w);
            let position = match self.rows[row] {
                Row::Heading(index) => {
                    let heading = self.items[index].group().unwrap_or_default();
                    let shown = self.truncate.apply(heading, budget);
                    render.text("group", line, &format!(" {shown}"))?;
                    continue;
                }
                Row::Item(position) => position,
            };
            let item = &self.items[self.shown[position]];
            // A filter taking keys leaves the list holding its place rather
            // than driving it, so the selection dims until the keys come back.
            let style = if self.cursor.index() == Some(position) {
                roles::selection(context.is_focused() && !self.filter.editing())
            } else if item.muted() {
                "muted"
            } else {
                "text"
            };
            let indent = if item.group().is_some() {
                GROUP_INDENT
            } else {
                ""
            };
            let lead = format!(" {indent}");
            let budget = budget.saturating_sub(indent.len());
            let label = item.label();
            // Runs that join to the label paint beneath the style of the row,
            // cut to the budget at the end of the truncation. Other runs paint
            // as one run.
            match item.runs().filter(|runs| {
                runs.iter()
                    .flat_map(|(_, text)| text.chars())
                    .eq(label.chars())
            }) {
                Some(runs) => {
                    let (before, kept, after) = match self.truncate {
                        Truncate::End => {
                            let (kept, marker) = text::split_end(label, budget);
                            ("", 0..kept.len(), marker)
                        }
                        Truncate::Start => {
                            let (marker, kept) = text::split_start(label, budget);
                            (marker, label.len() - kept.len()..label.len(), "")
                        }
                    };
                    render.fill(style, line.rect(), ' ')?;
                    let styled = cut_runs(&runs, kept)
                        .into_iter()
                        .map(|(role, text)| (format!("{style}/{role}"), text))
                        .collect::<Vec<_>>();
                    let runs = styled.iter().map(|(role, text)| (role.as_str(), *text));
                    let lead =
                        iter::once((style, lead.as_str())).chain(iter::once((style, before)));
                    render.runs(
                        line,
                        style,
                        lead.chain(runs).chain(iter::once((style, after))),
                    )?;
                }
                None => {
                    let shown = self.truncate.apply(label, budget);
                    render.text(style, line, &format!("{lead}{shown}"))?;
                }
            }
        }
        Ok(())
    }

    fn accept_focus(&self, _context: &dyn ViewContext) -> bool {
        true
    }

    fn on_event(&mut self, event: &Event, context: &mut dyn Context) -> Result<EventOutcome> {
        if self.filter.editing() {
            return self.filter_event(event, context);
        }
        Ok(EventOutcome::Ignore)
    }

    fn key_outcome(&self, key: key::Key, _context: &dyn ViewContext) -> EventOutcome {
        if self.filter.editing() && self.filter_command(key).is_some() {
            EventOutcome::Handle
        } else {
            EventOutcome::Ignore
        }
    }

    fn accepts_intent(&self, intent: &str, _context: &dyn ViewContext) -> bool {
        // While the filter is open, a navigation intent could come from a
        // letter such as `j`, which is filter text. The filter moves the
        // selection for the navigation keys itself.
        if self.filter.editing() {
            intent == crate::CLEAR_INTENT
        } else {
            !self.shown.is_empty() && CursorMove::of(intent).is_some()
        }
    }

    fn on_intent(&mut self, intent: &str, context: &mut dyn Context) -> Result<EventOutcome> {
        if let Some(movement) = CursorMove::of(intent) {
            self.apply_move(context, movement)?;
            return Ok(EventOutcome::Handle);
        }
        if !self.filter.editing() || intent != crate::CLEAR_INTENT {
            return Ok(EventOutcome::Ignore);
        }
        // The filter stays open, so the next key narrows the list again.
        self.set_filter(context, String::new())?;
        Ok(EventOutcome::Handle)
    }

    fn on_unmount(&mut self, _context: &mut dyn Context) {
        self.chrome = None;
    }

    fn name(&self) -> NodeName {
        NodeName::convert("picker_list")
    }
}

#[cfg(test)]
mod tests {
    use canopy::{
        commands::CommandTarget, error::Error, geom::Size, render::cursor,
        testing::harness::Harness,
    };

    use super::*;
    use crate::{Confirm, ConfirmRequest, remount_test_support::attach_and_roll_back};

    /// Build a picker showing `items`, rendered once.
    fn picker(items: &[&str], width: u32, height: u32) -> Result<Harness> {
        build(items, width, height, Truncate::default())
    }

    /// Build a picker with an explicit truncation end, rendered once.
    fn build(items: &[&str], width: u32, height: u32, truncate: Truncate) -> Result<Harness> {
        let mut harness = Harness::builder(Picker::<String>::new().with_truncate(truncate))
            .size(width, height)
            .build()?;
        harness.render()?;
        let items: Vec<String> = items.iter().map(|item| (*item).to_string()).collect();
        harness.with_root_widget_context(|picker: &mut Picker<String>, context| {
            picker.set_items(context, "Bookmarks", "<no bookmarks>", items)
        })?;
        harness.render()?;
        Ok(harness)
    }

    /// Run `command` against the list inside the picker.
    fn on_list(
        harness: &mut Harness,
        command: impl FnOnce(&mut PickerList<String>, &mut dyn Context) -> Result<()>,
    ) -> Result<()> {
        harness.with_root_widget_context(|picker: &mut Picker<String>, context| {
            let list = picker.list()?;
            context.with_widget_mut(list, command)
        })?;
        harness.render()?;
        Ok(())
    }

    /// Return a value read from the list inside the picker.
    fn from_list<R>(harness: &mut Harness, read: impl FnOnce(&PickerList<String>) -> R) -> R {
        harness
            .with_root_widget_context(|picker: &mut Picker<String>, context| {
                let list = picker.list()?;
                context.update(list, |list: &mut PickerList<String>| read(list))
            })
            .expect("the picker is mounted")
    }

    /// Where one part of the picker sits: its top row, and the rows it spans.
    type Span = (i32, u32);

    /// Where the picker's frame, list, and filter field sit on screen.
    struct Geometry {
        /// The frame around the whole dialog.
        frame: Span,
        /// The scrolling list of items.
        list: Span,
        /// The filter field under the list.
        field: Span,
    }

    /// Return where the picker's frame, list, and filter field sit.
    fn parts(harness: &mut Harness) -> Result<Geometry> {
        let (list, filter) =
            harness.with_root_widget_context(|picker: &mut Picker<String>, _| {
                Ok((picker.list()?, NodeId::from(picker.field()?)))
            })?;
        let frame = harness
            .find_nodes("**/picker/**/frame")?
            .first()
            .copied()
            .expect("the picker is framed");
        let span = |node| {
            harness.canopy.with_root_view(|context| {
                let outer = context.view_of(node).expect("live node").outer;
                (outer.tl.y, outer.h)
            })
        };
        Ok(Geometry {
            frame: span(frame),
            list: span(list),
            field: span(filter),
        })
    }

    /// Holds a picker, and records the selection each accept finds.
    #[derive(Default)]
    struct PickerHost {
        /// The picker, until an accept closes it.
        picker: Option<NodeId>,
        /// The selection each accept read from the list.
        accepted: Vec<String>,
        /// Whether an accept removes the picker.
        close_on_accept: bool,
    }

    #[canopy::derive_commands]
    impl PickerHost {
        /// Record the list's selection as it is now, and close the picker
        /// when asked.
        #[command]
        fn accepted(&mut self, ctx: &mut dyn Context) -> Result<()> {
            let picker = self
                .picker
                .ok_or_else(|| Error::NotFound("picker".into()))?;
            let name = ctx.with_widget_mut(picker, |picker: &mut Picker<String>, ctx| {
                let list = picker.list()?;
                ctx.update(list, |list: &mut PickerList<String>| list.selected_name())
            })?;
            self.accepted.push(name);
            if self.close_on_accept {
                self.picker = None;
                ctx.remove_subtree(picker)?;
            }
            Ok(())
        }

        /// Ignore a cancel.
        #[command]
        fn cancelled(&self) {}
    }

    impl Widget for PickerHost {
        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            let owner = CommandTarget::Exact(ctx.node_id());
            let mut picker = Picker::<String>::new();
            picker.set_on_accept(Self::call_accepted().with_target(owner));
            picker.set_on_cancel(Self::call_cancelled().with_target(owner));
            self.picker = Some(ctx.add_child(ctx.node_id(), picker)?.into());
            Ok(())
        }
    }

    /// Build a host whose picker shows `/a`, `/b`, and `/c`.
    fn hosting(close_on_accept: bool) -> Result<(Harness, NodeId)> {
        let host = PickerHost {
            close_on_accept,
            ..PickerHost::default()
        };
        let mut harness = Harness::builder(host)
            .configure(|setup| setup.add_commands::<PickerHost>())
            .size(40, 12)
            .build()?;
        harness.render()?;
        let picker = harness
            .with_root_widget(|host: &mut PickerHost| host.picker)
            .expect("the picker mounted");
        harness.canopy.with_context(picker, |ctx| {
            ctx.with_widget_mut(picker, |picker: &mut Picker<String>, ctx| {
                let items = ["/a", "/b", "/c"].map(str::to_owned).to_vec();
                picker.set_items(ctx, "Pick", "<none>", items)
            })
        })?;
        harness.render()?;
        Ok((harness, picker))
    }

    #[test]
    fn a_rolled_back_picker_reads_unmounted_and_mounts_again() -> Result<()> {
        let (mut harness, _) = hosting(false)?;
        harness.with_root_widget_context(|_: &mut PickerHost, ctx| {
            let picker =
                ctx.create_detached(Picker::<String>::new().with_truncate(Truncate::Start))?;
            attach_and_roll_back(ctx, picker.into());
            let unmounted = ctx.with_widget(picker, |picker: &Picker<String>| {
                Ok(picker.list().is_err() && picker.field().is_err())
            })?;
            assert!(unmounted, "a rolled-back picker has no list and no field");
            ctx.attach(ctx.node_id(), picker.into())?;
            ctx.with_widget_mut(picker, |picker: &mut Picker<String>, ctx| {
                let items = ["/x", "/y"].map(str::to_owned).to_vec();
                picker.set_items(ctx, "Again", "<none>", items)?;
                let list = picker.list()?;
                let (shown, truncate) = ctx.with_widget(list, |list: &PickerList<String>| {
                    Ok((list.shown_count(), list.truncate))
                })?;
                assert_eq!(shown, 2, "the second mount builds a list that takes items");
                assert_eq!(truncate, Truncate::Start, "the list keeps the picker's end");
                Ok(())
            })
        })?;
        assert_eq!(
            harness.find_nodes("**/picker/**/frame")?.len(),
            2,
            "each picker holds one frame"
        );
        harness.render()?;
        assert!(
            harness.tbuf().contains_text("Again"),
            "the list titles its frame"
        );
        Ok(())
    }

    #[test]
    fn an_accept_reads_the_selection_as_it_is_when_it_runs() -> Result<()> {
        let (mut harness, picker) = hosting(false)?;
        harness.canopy.with_context(picker, |ctx| {
            ctx.with_widget_mut(picker, |picker: &mut Picker<String>, ctx| {
                picker.accept(ctx)?;
                // A later change in the same dispatch lands before the accept
                // runs, because the accept carries no selection.
                let list = picker.list()?;
                ctx.with_widget_mut(list, |list: &mut PickerList<String>, ctx| {
                    list.select_by(ctx, 1)
                })
            })
        })?;
        let accepted = harness.with_root_widget(|host: &mut PickerHost| host.accepted.clone());
        assert_eq!(accepted, ["/b"]);
        Ok(())
    }

    #[test]
    fn a_host_can_remove_the_picker_from_its_accept() -> Result<()> {
        let (mut harness, picker) = hosting(true)?;
        harness.canopy.with_context(picker, |ctx| {
            ctx.with_widget_mut(picker, |picker: &mut Picker<String>, ctx| {
                picker.accept(ctx)
            })
        })?;
        let accepted = harness.with_root_widget(|host: &mut PickerHost| host.accepted.clone());
        assert_eq!(accepted, ["/a"]);
        let gone = harness
            .canopy
            .with_root_view(|ctx| ctx.type_id_of(picker).is_none());
        assert!(gone, "the host removed the picker that accepted");
        Ok(())
    }

    #[test]
    fn a_title_wider_than_the_rows_widens_the_frame() -> Result<()> {
        let mut harness = picker(&["a"], 80, 12)?;
        let title = "A title much wider than the only row of this picker";
        harness.with_root_widget_context(|picker: &mut Picker<String>, context| {
            picker.set_items(context, title, "<none>", vec!["a".to_owned()])
        })?;
        harness.render()?;
        let screen = harness.tbuf().lines().join("\n");
        assert!(
            screen.contains(&format!("{title} · 1 ─")),
            "the whole title shows, and the border goes on past it:\n{screen}"
        );
        Ok(())
    }

    #[test]
    fn the_modal_centres_a_frame_over_the_view() -> Result<()> {
        let harness = picker(&["/tmp/alpha", "/tmp/beta"], 40, 12)?;
        let lines = harness.tbuf().lines();
        // The margin leaves the first and last rows to whatever shows behind.
        assert!(
            lines[0].trim().is_empty(),
            "the modal leaves a margin, got {:?}",
            lines[0]
        );
        let screen = lines.join("\n");
        assert!(screen.contains("Bookmarks"), "the frame carries the title");
        assert!(screen.contains("/tmp/alpha"), "the items render");
        Ok(())
    }

    #[test]
    fn selection_moves_and_stops_at_both_ends() -> Result<()> {
        let mut harness = picker(&["/a", "/b", "/c"], 40, 12)?;
        assert_eq!(from_list(&mut harness, PickerList::selected_name), "/a");

        on_list(&mut harness, |list, context| list.select_by(context, 1))?;
        assert_eq!(from_list(&mut harness, PickerList::selected_name), "/b");
        on_list(&mut harness, |list, context| list.select_by(context, -5))?;
        assert_eq!(
            from_list(&mut harness, PickerList::selected_name),
            "/a",
            "moving up stops at the first row"
        );
        on_list(&mut harness, |list, context| {
            list.select_by(context, i32::MAX)
        })?;
        assert_eq!(from_list(&mut harness, PickerList::selected_name), "/c");
        on_list(&mut harness, |list, context| list.select_by(context, 9))?;
        assert_eq!(
            from_list(&mut harness, PickerList::selected_name),
            "/c",
            "moving down stops at the last row"
        );
        Ok(())
    }

    #[test]
    fn the_filter_narrows_the_list_and_escape_restores_it() -> Result<()> {
        let mut harness = picker(&["/tmp/alpha", "/tmp/beta", "/var/gamma"], 40, 12)?;
        on_list(&mut harness, |list, context| {
            list.set_filter(context, "TMP".into())
        })?;
        assert_eq!(
            from_list(&mut harness, PickerList::shown_count),
            2,
            "the filter ignores case"
        );
        assert!(!harness.tbuf().contains_text("/var/gamma"));

        on_list(&mut harness, |list, context| {
            list.set_filter(context, "zzz".into())
        })?;
        assert_eq!(from_list(&mut harness, PickerList::shown_count), 0);
        assert_eq!(
            from_list(&mut harness, PickerList::selected_name),
            "",
            "an empty list selects nothing"
        );
        assert!(harness.tbuf().contains_text("<no bookmarks>"));

        on_list(&mut harness, PickerList::clear_filter)?;
        assert_eq!(from_list(&mut harness, PickerList::shown_count), 3);
        Ok(())
    }

    #[test]
    fn the_clear_action_empties_the_filter_and_keeps_its_field() -> Result<()> {
        let mut harness = picker(&["alpha", "beta"], 40, 12)?;
        on_list(&mut harness, PickerList::start_filter)?;
        on_list(&mut harness, |list, context| {
            list.set_filter(context, "al".into())
        })?;
        assert_eq!(from_list(&mut harness, PickerList::shown_count), 1);

        harness.with_root_widget_context(|picker: &mut Picker<String>, context| {
            let list = picker.list()?;
            context.with_widget_mut(list, |list: &mut PickerList<String>, context| {
                assert!(
                    list.accepts_intent(crate::CLEAR_INTENT, context),
                    "the open filter consumes the clear action"
                );
                assert_eq!(
                    list.on_intent(crate::CLEAR_INTENT, context)?,
                    EventOutcome::Handle
                );
                Ok(())
            })
        })?;
        harness.render()?;
        assert_eq!(from_list(&mut harness, PickerList::filter), "");
        assert_eq!(from_list(&mut harness, PickerList::shown_count), 2);

        // The field stays open, so the next key filters again.
        harness.key('b')?;
        harness.render()?;
        assert_eq!(from_list(&mut harness, PickerList::filter), "b");
        assert_eq!(from_list(&mut harness, PickerList::shown_count), 1);
        Ok(())
    }

    #[test]
    fn an_open_filter_types_letters_and_moves_on_the_navigation_keys() -> Result<()> {
        let mut harness = picker(&["alpha", "jade", "kilo"], 40, 12)?;
        let down = NavIntent::Down.name();
        harness.with_root_widget_context(|picker: &mut Picker<String>, context| {
            let list = picker.list()?;
            context.with_widget(list, |list: &PickerList<String>| {
                assert!(list.accepts_intent(down, context), "a closed filter moves");
                Ok(())
            })
        })?;
        on_list(&mut harness, PickerList::start_filter)?;
        harness.with_root_widget_context(|picker: &mut Picker<String>, context| {
            let list = picker.list()?;
            context.with_widget_mut(list, |list: &mut PickerList<String>, context| {
                assert!(
                    !list.accepts_intent(down, context),
                    "an open filter leaves j and k to the text"
                );
                list.on_event(&Event::Key(key::Key::parse_spec("down")?), context)?;
                assert_eq!(list.selected_name(), "jade", "the arrow moves");
                for character in ['j', 'k'] {
                    list.on_event(&Event::Key(character.into()), context)?;
                }
                assert_eq!(list.filter(), "jk");
                Ok(())
            })
        })?;
        Ok(())
    }

    #[test]
    fn filter_keys_predict_their_handling() -> Result<()> {
        let keys = [
            "a",
            "j",
            "enter",
            "esc",
            "backspace",
            "up",
            "pagedown",
            "end",
            "f1",
            "ctrl-a",
            "ctrl-x",
            "alt-x",
        ];
        for filtering in [false, true] {
            for spec in keys {
                let mut harness = picker(&["alpha", "beta"], 40, 12)?;
                if filtering {
                    on_list(&mut harness, PickerList::start_filter)?;
                    on_list(&mut harness, |list, context| {
                        list.set_filter(context, "al".into())
                    })?;
                }
                harness.with_root_widget_context(|picker: &mut Picker<String>, context| {
                    let list = picker.list()?;
                    context.with_widget_mut(list, |list: &mut PickerList<String>, context| {
                        let key = key::Key::parse_spec(spec).expect("valid key spec");
                        let predicted = list.key_outcome(key, context);
                        let actual = list.on_event(&Event::Key(key), context)?;
                        assert_eq!(predicted, actual, "filtering {filtering}: {spec}");
                        Ok(())
                    })
                })?;
            }
        }
        Ok(())
    }

    #[test]
    fn the_filter_shows_in_the_field_rather_than_the_title() -> Result<()> {
        let mut harness = picker(&["/tmp/alpha", "/tmp/beta"], 40, 12)?;
        on_list(&mut harness, PickerList::start_filter)?;
        on_list(&mut harness, |list, context| {
            list.set_filter(context, "alp".into())
        })?;

        let geometry = parts(&mut harness)?;
        let row = harness
            .tbuf()
            .lines()
            .get(usize::try_from(geometry.field.0).unwrap_or(0))
            .cloned()
            .unwrap_or_default();
        assert!(
            row.contains("alp"),
            "the field carries the filter, got {row:?}"
        );
        assert!(row.contains('/'), "the field shows its prompt, got {row:?}");

        // The title keeps the label and the counts, and names no filter.
        let title = harness
            .tbuf()
            .lines()
            .get(
                usize::try_from(geometry.field.0)
                    .unwrap_or(0)
                    .saturating_sub(3),
            )
            .cloned()
            .unwrap_or_default();
        let screen = harness.tbuf().lines().join("\n");
        assert!(
            screen.contains("1 of 2"),
            "the title counts what the filter passes, got {title:?}"
        );
        assert!(
            !screen.contains("/alp ") && !screen.contains("Bookmarks /alp"),
            "the title does not repeat the filter"
        );
        Ok(())
    }

    /// Give the open filter, the way Enter does.
    ///
    /// The modal gives the list the keyboard, so the key reaches the filter
    /// here the way it does in an application.
    fn commit(harness: &mut Harness) -> Result<()> {
        let list =
            harness.with_root_widget_context(|picker: &mut Picker<String>, _| picker.list())?;
        harness.canopy.with_root_context(|context| {
            context.set_focus(list)?;
            Ok(())
        })?;
        harness.key(KeyCode::Enter)?;
        harness.render()
    }

    /// Return the rows the dialog's frame covers.
    fn framed(harness: &Harness) -> usize {
        harness
            .tbuf()
            .lines()
            .iter()
            .filter(|line| line.contains('│') || line.contains('╭') || line.contains('╰'))
            .count()
    }

    #[test]
    fn the_field_appears_only_while_there_is_a_search() -> Result<()> {
        let mut harness = picker(&["/tmp/alpha", "/tmp/beta"], 40, 12)?;
        let closed = framed(&harness);

        on_list(&mut harness, PickerList::start_filter)?;
        let open = framed(&harness);
        assert_eq!(open, closed + 1, "opening a search gives the field a row");

        // The filter passes both items, so any row the dialog gains or loses
        // from here is the field's rather than the list's.
        on_list(&mut harness, |list, context| {
            list.set_filter(context, "tmp".into())
        })?;
        commit(&mut harness)?;
        assert_eq!(
            framed(&harness),
            open,
            "a search that has been given keeps its row, so the list stays explained"
        );

        on_list(&mut harness, PickerList::clear_filter)?;
        assert_eq!(
            framed(&harness),
            closed,
            "dropping the search gives the row back to the list"
        );
        Ok(())
    }

    #[test]
    fn filter_transitions() {
        use super::{PickerFilter, PickerQuery};
        let query = |text: &str| PickerQuery::new(text.to_string());
        let editing = |text: &str| PickerFilter::Editing(query(text));
        let applied = |text: &str| PickerFilter::Applied(query(text));
        // Start the filter.
        for (filter, next) in [
            (PickerFilter::Off, editing("")),
            (editing("al"), editing("al")),
            (applied("al"), editing("al")),
        ] {
            assert_eq!(filter.clone().edit(), next, "start from {filter:?}");
        }
        // Set the filter's text.
        for (filter, text, next) in [
            (PickerFilter::Off, "al", applied("al")),
            (PickerFilter::Off, " ", PickerFilter::Off),
            (editing("a"), " ", editing(" ")),
            (editing("a"), "al", editing("al")),
            (applied("a"), "al", applied("al")),
            (applied("a"), "", PickerFilter::Off),
        ] {
            assert_eq!(
                filter.clone().with_text(text.into()),
                next,
                "{text:?} into {filter:?}"
            );
        }
        // Enter gives the filter; clear_filter and Esc drop it to Off.
        for (filter, next) in [
            (PickerFilter::Off, PickerFilter::Off),
            (editing(" "), PickerFilter::Off),
            (editing("al "), applied("al ")),
            (applied("al"), applied("al")),
        ] {
            assert_eq!(filter.clone().give(), next, "Enter in {filter:?}");
        }
        assert_eq!(applied("Al Be").words(), ["al", "be"]);
        assert_eq!(editing(" ").text(), " ");
        assert!(editing(" ").words().is_empty());
    }

    #[test]
    fn regression_a_blank_filter_given_with_enter_closes_the_field() -> Result<()> {
        let mut harness = picker(&["/tmp/alpha", "/tmp/beta"], 40, 12)?;
        let closed = framed(&harness);
        on_list(&mut harness, PickerList::start_filter)?;
        harness.key(' ')?;
        harness.render()?;
        assert_eq!(from_list(&mut harness, PickerList::filter), " ");
        commit(&mut harness)?;
        assert_eq!(
            framed(&harness),
            closed,
            "a blank search is no search, so the field leaves"
        );
        assert_eq!(from_list(&mut harness, PickerList::filter), "");
        assert_eq!(from_list(&mut harness, PickerList::shown_count), 2);
        Ok(())
    }

    /// An item that can show muted.
    struct Entry {
        /// Label.
        label: String,
        /// Whether the entry shows muted.
        muted: bool,
    }

    impl ItemLabel for Entry {
        fn label(&self) -> &str {
            &self.label
        }

        fn muted(&self) -> bool {
            self.muted
        }
    }

    #[test]
    fn an_update_keeps_the_filter_and_the_selected_item() -> Result<()> {
        let mut harness = picker(&["/tmp/alpha", "/tmp/beta", "/tmp/gamma"], 40, 12)?;
        on_list(&mut harness, |list, context| {
            list.set_filter(context, "a".into())?;
            list.select_by(context, 1)
        })?;
        let items = ["/tmp/zeta", "/tmp/alpha", "/tmp/beta", "/tmp/gamma"]
            .map(str::to_owned)
            .to_vec();
        harness.with_root_widget_context(|picker: &mut Picker<String>, context| {
            picker.update_items(context, "Bookmarks", "<none>", items, |old, new| old == new)
        })?;
        on_list(&mut harness, |list, _| {
            assert_eq!(list.filter(), "a", "the filter stays");
            assert_eq!(list.selected_name(), "/tmp/beta", "the selected item stays");
            Ok(())
        })
    }

    #[test]
    fn a_muted_item_takes_the_muted_foreground() -> Result<()> {
        let mut harness = Harness::builder(Picker::<Entry>::new())
            .size(40, 12)
            .build()?;
        harness.render()?;
        let entries = vec![
            Entry {
                label: "first".to_owned(),
                muted: false,
            },
            Entry {
                label: "xmuted".to_owned(),
                muted: true,
            },
            Entry {
                label: "zplain".to_owned(),
                muted: false,
            },
        ];
        harness.with_root_widget_context(|picker: &mut Picker<Entry>, context| {
            picker.set_items(context, "Entries", "<none>", entries)
        })?;
        harness.render()?;
        let foreground = |needle: char| {
            harness
                .canopy
                .snapshot()
                .expect("published picker")
                .buffer
                .cells()
                .iter()
                .find(|cell| cell.ch == needle)
                .map(|cell| cell.style.fg)
                .unwrap_or_else(|| panic!("{needle:?} renders"))
        };
        assert_ne!(
            foreground('x'),
            foreground('z'),
            "a muted row stands apart from a plain one"
        );
        Ok(())
    }

    /// An item in styled runs.
    struct Styled {
        /// Label.
        label: String,
        /// Role and text of each run.
        runs: Vec<(&'static str, String)>,
        /// Whether the item shows muted.
        muted: bool,
    }

    impl Styled {
        /// Builds an item of `runs`.
        fn new(runs: &[(&'static str, &str)], muted: bool) -> Self {
            Self {
                label: runs.iter().map(|(_, text)| *text).collect(),
                runs: runs
                    .iter()
                    .map(|(role, text)| (*role, (*text).to_owned()))
                    .collect(),
                muted,
            }
        }
    }

    impl ItemLabel for Styled {
        fn label(&self) -> &str {
            &self.label
        }

        fn muted(&self) -> bool {
            self.muted
        }

        fn runs(&self) -> Option<Vec<(&str, &str)>> {
            Some(
                self.runs
                    .iter()
                    .map(|(role, text)| (*role, text.as_str()))
                    .collect(),
            )
        }
    }

    #[test]
    fn a_cut_row_keeps_the_roles_of_its_runs_up_to_the_cut() -> Result<()> {
        use canopy::style::Color;

        for truncate in [Truncate::End, Truncate::Start] {
            let mut harness = Harness::builder(Picker::<Styled>::new().with_truncate(truncate))
                .configure(|setup| {
                    setup.widget_styles(|_, rules| {
                        rules
                            .fg("text/red", Color::Red)
                            .fg("text/green", Color::Green)
                            .apply();
                    });
                    Ok(())
                })
                .size(24, 8)
                .build()?;
            harness.render()?;
            let row = Styled::new(
                &[
                    ("red", "RRRR"),
                    ("", " "),
                    ("green", "GGGGGGGGGGGGGGGGGGGGGGGGGGGGGG"),
                    ("red", "ZZZZ"),
                ],
                false,
            );
            harness.with_root_widget_context(|picker: &mut Picker<Styled>, context| {
                // The first row takes the selection, so the cut row reads in
                // the text style.
                picker.set_items(
                    context,
                    "Entries",
                    "<none>",
                    vec![Styled::new(&[("", "x")], false), row],
                )
            })?;
            harness.render()?;
            let snapshot = harness.canopy.snapshot().expect("published picker");
            let colors = |needle: char| {
                snapshot
                    .buffer
                    .cells()
                    .iter()
                    .filter(|cell| cell.ch == needle)
                    .map(|cell| cell.style.fg)
                    .collect::<Vec<_>>()
            };
            assert!(
                snapshot.buffer.cells().iter().any(|cell| cell.ch == '…'),
                "{truncate:?}: the row is cut"
            );
            let green = colors('G');
            assert!(!green.is_empty(), "{truncate:?}");
            assert!(
                green.iter().all(|color| *color == Color::Green),
                "{truncate:?}: a cut run keeps its role"
            );
            let (kept, dropped) = match truncate {
                Truncate::End => ('R', 'Z'),
                Truncate::Start => ('Z', 'R'),
            };
            assert!(
                colors(kept).iter().all(|color| *color == Color::Red) && !colors(kept).is_empty(),
                "{truncate:?}: the kept end keeps its role"
            );
            assert!(
                colors(dropped).is_empty(),
                "{truncate:?}: the cut end drops"
            );
        }
        Ok(())
    }

    #[test]
    fn runs_take_their_role_beneath_the_style_of_the_row() -> Result<()> {
        use canopy::style::Color;

        let mut harness = Harness::builder(Picker::<Styled>::new())
            .configure(|setup| {
                setup.widget_styles(|_, rules| {
                    rules
                        .fg("text/tag", Color::Red)
                        .fg("muted/tag/kept", Color::Green)
                        .apply();
                });
                Ok(())
            })
            .size(40, 12)
            .build()?;
        harness.render()?;
        let items = vec![
            Styled::new(&[("", "aaa")], false),
            Styled::new(&[("", "bbb "), ("tag", "Q")], false),
            Styled::new(
                &[("", "ccc "), ("tag", "W"), ("", " "), ("tag/kept", "K")],
                true,
            ),
        ];
        harness.with_root_widget_context(|picker: &mut Picker<Styled>, context| {
            picker.set_items(context, "Entries", "<none>", items)
        })?;
        harness.render()?;
        let snapshot = harness.canopy.snapshot().expect("published picker");
        let cell = |needle: char| {
            snapshot
                .buffer
                .cells()
                .iter()
                .find(|cell| cell.ch == needle)
                .map(|cell| (cell.style.fg, cell.style.bg))
                .unwrap_or_else(|| panic!("{needle:?} renders"))
        };
        assert_eq!(cell('Q').0, Color::Red, "a run takes its role");
        assert_eq!(
            cell('Q').1,
            cell('b').1,
            "a run keeps the ground of its row"
        );
        assert_eq!(
            cell('W'),
            cell('c'),
            "a muted row mutes a run without a rule"
        );
        assert_eq!(
            cell('K').0,
            Color::Green,
            "a rule under `muted` keeps its colour"
        );
        Ok(())
    }

    #[test]
    fn the_search_and_the_list_trade_emphasis() -> Result<()> {
        let mut harness = picker(&["/tmp/alpha", "/tmp/beta"], 40, 12)?;
        on_list(&mut harness, PickerList::start_filter)?;
        // `h` belongs to "alpha" alone, which is the selected row, and `b` to
        // "beta" alone, which is not.
        let ground = |harness: &Harness, needle: char| {
            harness
                .canopy
                .snapshot()
                .expect("published picker")
                .buffer
                .cells()
                .iter()
                .find(|cell| cell.ch == needle)
                .map(|cell| cell.style.bg)
                .unwrap_or_else(|| panic!("{needle:?} renders"))
        };
        let caret = |harness: &Harness| {
            harness
                .canopy
                .snapshot()
                .expect("published picker")
                .cursors
                .iter()
                .find(|c| c.role == cursor::INACTIVE)
                .map(|c| c.location)
        };
        let field = caret(&harness).expect("the unfocused search shows where typing lands");
        let field_ground = harness
            .canopy
            .snapshot()
            .expect("published picker")
            .buffer
            .get(Point {
                x: field.x + 1,
                y: field.y,
            })
            .expect("the field continues past its caret")
            .style
            .bg;

        assert_ne!(
            field_ground,
            ground(&harness, 'b'),
            "the field does not share the ground the rows sit on"
        );
        let searching = ground(&harness, 'h');

        commit(&mut harness)?;
        assert!(
            caret(&harness).is_none(),
            "a search that has been given drops its caret"
        );
        assert_ne!(
            ground(&harness, 'h'),
            searching,
            "the selection takes the emphasis back when the keys return to it"
        );
        Ok(())
    }

    #[test]
    fn opening_the_filter_keeps_the_bottom_selection_visible() -> Result<()> {
        let mut harness = picker(&["one", "two", "three", "four", "five"], 40, 8)?;
        on_list(&mut harness, PickerList::select_last)?;
        assert!(harness.tbuf().contains_text("five"));

        on_list(&mut harness, PickerList::start_filter)?;
        assert_eq!(from_list(&mut harness, PickerList::selected_name), "five");
        assert!(harness.tbuf().contains_text("five"));
        Ok(())
    }

    #[test]
    fn the_filter_field_stays_on_screen_under_a_very_large_list() -> Result<()> {
        // Far more items than rows, so the list scrolls on every axis it can.
        let items: Vec<String> = (0..5000)
            .map(|row| format!("/tmp/entry-{row:04}"))
            .collect();
        let borrowed: Vec<&str> = items.iter().map(String::as_str).collect();

        for (width, height) in [(40, 12), (30, 6), (60, 24)] {
            let mut harness = picker(&borrowed, width, height)?;
            let screen_rows = i32::try_from(height).unwrap_or(i32::MAX);
            // The field joins the dialog only once a search is open, and this
            // is about where it sits when it does.
            on_list(&mut harness, PickerList::start_filter)?;

            for step in ["top", "bottom", "middle"] {
                match step {
                    "bottom" => on_list(&mut harness, |list, context| {
                        list.select_by(context, i32::MAX)
                    })?,
                    "middle" => on_list(&mut harness, |list, context| {
                        list.select_by(context, i32::MIN)?;
                        list.select_by(context, 2500)
                    })?,
                    _ => {}
                }

                let geometry = parts(&mut harness)?;
                let rows = |count: u32| i32::try_from(count).unwrap_or(i32::MAX);
                let (frame_top, frame_rows) = geometry.frame;
                let (list_top, list_rows) = geometry.list;
                let (field_top, field_rows) = geometry.field;
                let field_bottom = field_top.saturating_add(rows(field_rows));
                let frame_bottom = frame_top.saturating_add(rows(frame_rows));

                assert_eq!(
                    field_rows, FILTER_ROWS,
                    "the field keeps its single row at {width}x{height}, {step}"
                );
                assert_eq!(
                    field_bottom,
                    frame_bottom.saturating_sub(1),
                    "the field sits on the frame's bottom border at {width}x{height}, {step}"
                );
                assert_eq!(
                    list_top.saturating_add(rows(list_rows)),
                    field_top,
                    "the list ends where the field begins at {width}x{height}, {step}"
                );
                assert!(
                    field_top >= 0 && field_bottom <= screen_rows,
                    "the field is on screen at {width}x{height}, {step}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn removing_the_selected_row_keeps_the_selection_in_place() -> Result<()> {
        let mut harness = picker(&["/a", "/b", "/c"], 40, 12)?;
        on_list(&mut harness, |list, context| list.select_by(context, 1))?;
        on_list(&mut harness, PickerList::remove_selected)?;
        assert_eq!(from_list(&mut harness, PickerList::shown_count), 2);
        assert_eq!(
            from_list(&mut harness, PickerList::selected_name),
            "/c",
            "the row below moves up under the selection"
        );

        on_list(&mut harness, PickerList::remove_selected)?;
        on_list(&mut harness, PickerList::remove_selected)?;
        assert_eq!(from_list(&mut harness, PickerList::shown_count), 0);
        on_list(&mut harness, PickerList::remove_selected)?;
        assert_eq!(
            from_list(&mut harness, PickerList::shown_count),
            0,
            "removing from an empty list does nothing"
        );
        Ok(())
    }

    /// Return the node holding the keyboard.
    fn focused(harness: &Harness) -> Option<NodeId> {
        harness
            .canopy
            .with_root_view(|context| context.focused_node())
    }

    #[test]
    fn an_overlay_opens_over_the_list_and_gives_it_back_on_close() -> Result<()> {
        // Enough rows that the dialog stands taller than the overlay, so its
        // title shows above the question.
        let items: Vec<String> = (0..8).map(|row| format!("/tmp/entry-{row}")).collect();
        let borrowed: Vec<&str> = items.iter().map(String::as_str).collect();
        let mut harness = picker(&borrowed, 40, 12)?;
        let overlay = harness.with_root_widget_context(|_: &mut Picker<String>, context| {
            context.add_modal(Confirm::new())
        })?;
        harness.render()?;
        assert!(
            !harness.tbuf().contains_text("Delete"),
            "an overlay waits hidden"
        );

        on_list(&mut harness, |list, context| {
            list.set_filter(context, "entry".into())?;
            list.select_by(context, 1)
        })?;
        let list =
            harness.with_root_widget_context(|picker: &mut Picker<String>, _| picker.list())?;
        harness.canopy.with_root_context(|context| {
            context.set_focus(list)?;
            Ok(())
        })?;

        let token = harness.with_root_widget_context(|_: &mut Picker<String>, context| {
            let owner = context.node_id();
            Confirm::open(
                context,
                overlay,
                owner,
                ConfirmRequest::yes_no(
                    "Delete",
                    "/tmp/entry-1",
                    PickerList::<String>::call_clear_filter(),
                    PickerList::<String>::call_clear_filter(),
                ),
            )
        })?;
        harness.render()?;
        assert!(
            harness.tbuf().contains_text("Delete"),
            "the overlay shows over the list"
        );
        assert!(
            harness.tbuf().contains_text("Bookmarks"),
            "the dialog stays under the overlay"
        );
        assert!(
            harness
                .canopy
                .with_root_view(|context| context.focused_within(overlay.into()))
                .is_some(),
            "the overlay takes the keyboard"
        );

        harness
            .canopy
            .with_root_context(|context| context.close_modal(token))?;
        harness.render()?;
        assert!(
            !harness.tbuf().contains_text("Delete"),
            "closing hides the overlay"
        );
        assert_eq!(
            focused(&harness),
            Some(list),
            "the list takes the keyboard back"
        );
        assert_eq!(
            from_list(&mut harness, PickerList::filter),
            "entry",
            "the filter survives the overlay"
        );
        assert_eq!(
            from_list(&mut harness, PickerList::selected_name),
            "/tmp/entry-1",
            "the selection survives the overlay"
        );
        Ok(())
    }

    #[test]
    fn a_long_list_scrolls_and_each_end_trims_its_own_way() -> Result<()> {
        let items: Vec<String> = (0..40).map(|row| format!("/tmp/entry-{row:02}")).collect();
        let borrowed: Vec<&str> = items.iter().map(String::as_str).collect();
        let mut harness = picker(&borrowed, 40, 12)?;
        assert!(harness.tbuf().contains_text("/tmp/entry-00"));

        on_list(&mut harness, |list, context| {
            list.select_by(context, i32::MAX)
        })?;
        assert!(
            harness.tbuf().contains_text("/tmp/entry-39"),
            "the last row scrolls into view"
        );
        assert!(
            !harness.tbuf().contains_text("/tmp/entry-00"),
            "the first row scrolls away"
        );

        on_list(&mut harness, |list, context| {
            list.select_by(context, i32::MIN)
        })?;
        assert!(
            harness.tbuf().contains_text("/tmp/entry-00"),
            "the list scrolls back"
        );

        // Trimming the head keeps a path's last components, which is what a
        // path is read by.
        let deep = format!("/tmp/{}/notes.txt", "segment/".repeat(12));
        let head = build(&[&deep], 30, 8, Truncate::Start)?;
        assert!(
            head.tbuf().contains_text("notes.txt"),
            "a trimmed head keeps the tail"
        );
        assert!(head.tbuf().contains_text("…"), "a trimmed row is marked");

        // Trimming the tail is the default, which is how ordinary text reads.
        let tail = build(&[&deep], 30, 8, Truncate::End)?;
        assert!(
            !tail.tbuf().contains_text("notes.txt"),
            "a trimmed tail drops the end"
        );
        assert!(tail.tbuf().contains_text("…"), "a trimmed row is marked");
        Ok(())
    }

    #[test]
    fn a_short_list_makes_a_small_dialog_and_a_long_one_fills_the_view() -> Result<()> {
        let height = |harness: &Harness| {
            harness
                .tbuf()
                .lines()
                .iter()
                .filter(|line| line.contains('│') || line.contains('╭') || line.contains('╰'))
                .count()
        };
        let short = picker(&["/a", "/b"], 60, 20)?;
        let long: Vec<String> = (0..40).map(|row| format!("/entry-{row:02}")).collect();
        let borrowed: Vec<&str> = long.iter().map(String::as_str).collect();
        let tall = picker(&borrowed, 60, 20)?;
        assert!(
            height(&short) < height(&tall),
            "the frame fits its list, got {} and {}",
            height(&short),
            height(&tall)
        );
        assert!(
            height(&tall) >= 18,
            "a long list nearly fills the view, got {}",
            height(&tall)
        );
        Ok(())
    }

    #[test]
    fn the_picker_renders_in_a_tiny_view() -> Result<()> {
        for size in [Size::new(4, 3), Size::new(1, 1), Size::new(12, 4)] {
            let mut harness = Harness::builder(Picker::<String>::new())
                .size(size.w, size.h)
                .build()?;
            harness.render()?;
            harness.with_root_widget_context(|picker: &mut Picker<String>, context| {
                picker.set_items(
                    context,
                    "Bookmarks",
                    "<no bookmarks>",
                    vec!["/tmp/a-rather-long-path/notes.txt".to_string()],
                )
            })?;
            harness.render()?;
        }
        Ok(())
    }

    /// An item in a group.
    #[derive(Clone)]
    struct Grouped {
        /// Group heading.
        group: &'static str,
        /// Label.
        label: &'static str,
        /// Search text beyond the label, if any.
        search: Option<&'static str>,
        /// When the list shows the item.
        shows: ItemVisibility,
    }

    impl ItemLabel for Grouped {
        fn label(&self) -> &str {
            self.label
        }

        fn group(&self) -> Option<&str> {
            Some(self.group)
        }

        fn search_text(&self) -> &str {
            self.search.unwrap_or(self.label)
        }

        fn visibility(&self) -> ItemVisibility {
            self.shows
        }
    }

    /// Build a picker showing `items` as `(group, label)` pairs, rendered
    /// once.
    fn grouped(items: &[(&'static str, &'static str)], height: u32) -> Result<Harness> {
        let mut harness = Harness::builder(Picker::<Grouped>::new())
            .size(40, height)
            .build()?;
        harness.render()?;
        let items = items
            .iter()
            .map(|&(group, label)| Grouped {
                group,
                label,
                search: None,
                shows: ItemVisibility::Always,
            })
            .collect();
        harness.with_root_widget_context(|picker: &mut Picker<Grouped>, context| {
            picker.set_items(context, "Terminals", "<none>", items)
        })?;
        harness.render()?;
        Ok(harness)
    }

    /// Run `command` against the grouped list, and return what it returns.
    fn on_grouped<R>(
        harness: &mut Harness,
        command: impl FnOnce(&mut PickerList<Grouped>, &mut dyn Context) -> Result<R>,
    ) -> Result<R> {
        let result =
            harness.with_root_widget_context(|picker: &mut Picker<Grouped>, context| {
                let list = picker.list()?;
                context.with_widget_mut(list, command)
            })?;
        harness.render()?;
        Ok(result)
    }

    /// Return the selected item of the grouped list, as `group/label`.
    fn grouped_selection(harness: &mut Harness) -> Result<String> {
        on_grouped(harness, |list, _| {
            Ok(list
                .selected()
                .map(|item| format!("{}/{}", item.group, item.label))
                .unwrap_or_default())
        })
    }

    #[test]
    fn a_group_shows_its_heading_above_its_items_indented() -> Result<()> {
        let harness = grouped(
            &[
                ("~/fh", "terminal"),
                ("~/fh", "editor"),
                ("~/canopy", "terminal"),
            ],
            12,
        )?;
        let lines = harness.tbuf().lines();
        let row = |text: &str| {
            lines
                .iter()
                .position(|line| line.contains(text))
                .unwrap_or_else(|| panic!("{text:?} renders in {lines:#?}"))
        };
        let (fh, editor, canopy) = (row("~/fh"), row("editor"), row("~/canopy"));
        assert_eq!(editor, fh + 2, "the group's items follow its heading");
        assert_eq!(canopy, editor + 1, "the next group's heading follows");
        let column = |line: usize, text: &str| lines[line].find(text).expect("the text renders");
        assert_eq!(
            column(editor, "editor"),
            column(fh, "~/fh") + GROUP_INDENT.len(),
            "an item sits in from its heading"
        );
        let screen = lines.join("\n");
        assert!(
            screen.contains("Terminals · 3"),
            "the title counts items, not headings"
        );
        Ok(())
    }

    #[test]
    fn a_picker_told_not_to_count_shows_its_label_alone() -> Result<()> {
        let mut harness = grouped(&[("~/fh", "terminal"), ("~/fh", "editor")], 12)?;
        harness.with_root_widget_context(|picker: &mut Picker<Grouped>, context| {
            picker.set_counted(context, false)
        })?;
        harness.render()?;
        let title = |harness: &Harness| {
            harness
                .tbuf()
                .lines()
                .into_iter()
                .find(|line| line.contains("Terminals"))
                .expect("the frame carries the title")
        };
        assert!(!title(&harness).contains('·'), "got {:?}", title(&harness));
        on_grouped(&mut harness, |list, context| {
            list.set_filter(context, "edit".into())
        })?;
        assert!(
            !title(&harness).contains("of"),
            "a filter adds no count, got {:?}",
            title(&harness)
        );
        Ok(())
    }

    #[test]
    fn the_selection_passes_over_headings() -> Result<()> {
        let mut harness = grouped(
            &[
                ("~/fh", "terminal"),
                ("~/fh", "editor"),
                ("~/canopy", "terminal"),
            ],
            12,
        )?;
        assert_eq!(grouped_selection(&mut harness)?, "~/fh/terminal");
        on_grouped(&mut harness, |list, context| list.select_by(context, 2))?;
        assert_eq!(
            grouped_selection(&mut harness)?,
            "~/canopy/terminal",
            "two steps reach the next group's first item"
        );
        Ok(())
    }

    #[test]
    fn the_filter_matches_a_group_and_keeps_the_heading() -> Result<()> {
        let mut harness = grouped(
            &[
                ("~/fh", "terminal"),
                ("~/fh", "editor"),
                ("~/canopy", "terminal"),
            ],
            12,
        )?;
        let shown = on_grouped(&mut harness, |list, context| {
            list.set_filter(context, "CANOPY".into())?;
            Ok(list.shown_count())
        })?;
        assert_eq!(shown, 1, "a group's text passes its items");
        assert!(harness.tbuf().contains_text("~/canopy"));
        assert!(!harness.tbuf().contains_text("~/fh"));

        let shown = on_grouped(&mut harness, |list, context| {
            list.set_filter(context, "edit".into())?;
            Ok(list.shown_count())
        })?;
        assert_eq!(shown, 1);
        assert!(
            harness.tbuf().contains_text("~/fh"),
            "an item that passes keeps its heading"
        );
        Ok(())
    }

    #[test]
    fn a_page_of_a_grouped_list_passes_the_items_its_rows_show() -> Result<()> {
        let items = [
            ("~/one", "a"),
            ("~/one", "b"),
            ("~/two", "c"),
            ("~/two", "d"),
            ("~/three", "e"),
            ("~/three", "f"),
            ("~/four", "g"),
            ("~/four", "h"),
        ];
        // The view holds six of the twelve rows. Below `a`, they hold two
        // headings and four items.
        let mut harness = grouped(&items, 10)?;
        on_grouped(&mut harness, |list, context| list.page(context, 1))?;
        assert_eq!(grouped_selection(&mut harness)?, "~/three/e");
        on_grouped(&mut harness, |list, context| list.page(context, -1))?;
        assert_eq!(grouped_selection(&mut harness)?, "~/one/a");
        on_grouped(&mut harness, |list, context| list.page(context, 9))?;
        assert_eq!(grouped_selection(&mut harness)?, "~/four/h");
        Ok(())
    }

    #[test]
    fn a_single_row_shows_the_selected_item_before_its_heading() -> Result<()> {
        let mut harness = grouped(&[("First", "alpha"), ("Second", "beta")], 6)?;
        assert!(harness.tbuf().contains_text("First"));
        assert!(harness.tbuf().contains_text("alpha"));

        for key in [KeyCode::Esc, KeyCode::Enter] {
            on_grouped(&mut harness, PickerList::start_filter)?;
            assert!(harness.tbuf().contains_text("alpha"));
            harness.key(key)?;
            harness.render()?;
            assert!(harness.tbuf().contains_text("First"), "{key:?}");
        }
        on_grouped(&mut harness, PickerList::start_filter)?;
        on_grouped(&mut harness, PickerList::select_last)?;
        assert!(harness.tbuf().contains_text("beta"));
        Ok(())
    }

    #[test]
    fn selecting_the_first_item_of_a_group_reveals_its_heading() -> Result<()> {
        let items = [
            ("~/one", "a"),
            ("~/one", "b"),
            ("~/one", "c"),
            ("~/two", "d"),
            ("~/two", "e"),
            ("~/two", "f"),
        ];
        // The view holds four of the eight rows.
        let mut harness = grouped(&items, 8)?;
        on_grouped(&mut harness, PickerList::select_last)?;
        assert!(!harness.tbuf().contains_text("~/one"));
        on_grouped(&mut harness, PickerList::select_first)?;
        assert!(
            harness.tbuf().contains_text("~/one"),
            "the first item brings its heading into view"
        );
        on_grouped(&mut harness, |list, context| list.select_by(context, 3))?;
        assert_eq!(grouped_selection(&mut harness)?, "~/two/d");
        assert!(
            harness.tbuf().contains_text("~/two"),
            "a group's first item scrolls its heading into view"
        );
        Ok(())
    }

    #[test]
    fn each_filter_word_must_match_the_item_or_its_group() -> Result<()> {
        let mut harness = grouped(
            &[
                ("~/fh", "terminal"),
                ("~/fh", "editor"),
                ("~/canopy", "terminal"),
            ],
            12,
        )?;
        let shown = |harness: &mut Harness, text: &str| {
            let text = text.to_string();
            on_grouped(harness, |list, context| {
                list.set_filter(context, text)?;
                Ok(list.shown_count())
            })
        };
        assert_eq!(
            shown(&mut harness, "Canopy  TERM")?,
            1,
            "one word matches the group, the other the label"
        );
        assert_eq!(grouped_selection(&mut harness)?, "~/canopy/terminal");
        assert_eq!(shown(&mut harness, "term")?, 2);
        assert_eq!(
            shown(&mut harness, "term zzz")?,
            0,
            "a word that matches nothing hides every item"
        );
        assert_eq!(
            shown(&mut harness, "   ")?,
            3,
            "spaces alone show every item"
        );
        Ok(())
    }

    #[test]
    fn the_filter_searches_the_search_text_in_place_of_the_label() -> Result<()> {
        let mut harness = grouped(&[], 12)?;
        let items = vec![
            Grouped {
                group: "openrouter",
                label: "Claude Sonnet",
                search: Some("anthropic/claude-sonnet tools reasoning"),
                shows: ItemVisibility::Always,
            },
            Grouped {
                group: "openrouter",
                label: "Llama",
                search: Some("meta/llama free"),
                shows: ItemVisibility::Always,
            },
        ];
        harness.with_root_widget_context(|picker: &mut Picker<Grouped>, context| {
            picker.set_items(context, "Models", "<none>", items)
        })?;
        let shown = |harness: &mut Harness, text: &str| {
            let text = text.to_string();
            on_grouped(harness, |list, context| {
                list.set_filter(context, text)?;
                Ok(list.shown_count())
            })
        };
        assert_eq!(shown(&mut harness, "claude reasoning")?, 1);
        assert_eq!(grouped_selection(&mut harness)?, "openrouter/Claude Sonnet");
        assert_eq!(shown(&mut harness, "llama free")?, 1);
        assert_eq!(
            shown(&mut harness, "sonnet")?,
            1,
            "the search text replaces the label, so it holds the label's words"
        );
        assert_eq!(shown(&mut harness, "lla")?, 1);
        assert_eq!(shown(&mut harness, "openrouter")?, 2);
        Ok(())
    }

    #[test]
    fn an_item_can_show_only_with_a_filter_or_only_without_one() -> Result<()> {
        let mut harness = grouped(&[], 12)?;
        let item = |group, label, shows| Grouped {
            group,
            label,
            search: None,
            shows,
        };
        let items = vec![
            item("Recent", "sonnet high", ItemVisibility::WithoutFilter),
            item("Providers", "openrouter", ItemVisibility::Always),
            item("openrouter", "sonnet", ItemVisibility::WithFilter),
            item("openrouter", "llama", ItemVisibility::WithFilter),
        ];
        harness.with_root_widget_context(|picker: &mut Picker<Grouped>, context| {
            picker.set_items(context, "Providers", "<none>", items)
        })?;
        harness.render()?;
        assert_eq!(
            on_grouped(&mut harness, |list, _| Ok(list.shown_count()))?,
            2
        );
        assert!(harness.tbuf().contains_text("Providers · 2"));
        assert!(harness.tbuf().contains_text("sonnet high"));

        let shown = on_grouped(&mut harness, |list, context| {
            list.set_filter(context, "sonnet".into())?;
            Ok(list.shown_count())
        })?;
        assert_eq!(shown, 1, "the filter finds the item in its own place");
        assert_eq!(grouped_selection(&mut harness)?, "openrouter/sonnet");
        assert!(
            harness.tbuf().contains_text("Providers · 1 of 3"),
            "{}",
            harness.tbuf().lines().join("\n")
        );
        Ok(())
    }

    #[test]
    fn a_note_follows_the_count_in_the_title() -> Result<()> {
        let mut harness = grouped(&[("~/fh", "terminal"), ("~/fh", "editor")], 12)?;
        harness.with_root_widget_context(|picker: &mut Picker<Grouped>, context| {
            picker.set_note(context, "4 hidden".into())
        })?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("Terminals · 2 · 4 hidden"));
        on_grouped(&mut harness, |list, context| {
            list.set_filter(context, "edit".into())
        })?;
        assert!(
            harness
                .tbuf()
                .contains_text("Terminals · 1 of 2 · 4 hidden")
        );
        harness.with_root_widget_context(|picker: &mut Picker<Grouped>, context| {
            picker.set_note(context, String::new())
        })?;
        harness.render()?;
        assert!(!harness.tbuf().contains_text("hidden"));
        Ok(())
    }

    #[test]
    fn an_item_selects_by_its_place_among_the_items_under_a_filter() -> Result<()> {
        let mut harness = grouped(
            &[
                ("~/fh", "terminal"),
                ("~/fh", "editor"),
                ("~/canopy", "terminal"),
            ],
            12,
        )?;
        let selected = on_grouped(&mut harness, |list, context| {
            list.set_filter(context, "terminal".into())?;
            list.select_item(context, 2)
        })?;
        assert!(selected);
        assert_eq!(grouped_selection(&mut harness)?, "~/canopy/terminal");
        let selected = on_grouped(&mut harness, |list, context| list.select_item(context, 1))?;
        assert!(!selected, "the filter hides the editor");
        assert_eq!(grouped_selection(&mut harness)?, "~/canopy/terminal");
        Ok(())
    }
}
