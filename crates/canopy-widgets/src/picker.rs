//! A modal list of items, filtered with the keyboard, and chosen with the
//! keyboard or the mouse.
//!
//! [`Picker`] is the modal subtree: it centres a titled frame over whatever it
//! covers, and holds a [`PickerList`] of items above an [`Input`] filter field.
//! The host opens it with [`Picker::open`], which gives the list the keyboard.
//!
//! The widget owns the list and the filter, and nothing else. It never reads
//! or writes what it shows, so a host can back it with bookmarks, a history, or
//! anything else that renders as one line. A host that needs more than
//! choosing, such as a question before a row is removed, opens its own modal
//! in the overlay layer (`Context::add_modal`) with the picker as its
//! owner: the list keeps its filter and selection under it, and takes the
//! keyboard back when the overlay closes.

use std::{borrow::Cow, mem, time::Duration};

use canopy::{
    Context, EventOutcome, Mount, NodeId, Register, Setup, TypedId, ViewContext, Widget,
    commands::{Callback, CommandStatus, ToArgValue},
    derive_commands,
    error::{Error, Result},
    geom::{Point, Rect, Size},
    input::{
        Event, FrameworkBindingGroup, Intent, ModalOptions, ModalSession, ModalToken, NavIntent,
        key::{self, KeyCode},
    },
    layout::{
        CanvasContext, Direction, Edges, Layout, LayoutOverride, MeasureConstraints, Measurement,
        ScrollOp,
    },
    render::Render,
    runtime::WidgetSemantics,
    style::roles,
    text::{self, Truncate},
};

use crate::{
    CLEAR_INTENT, Container, Dialog, ItemLabel, ItemVisibility,
    frame::Frame,
    input::{Input, register_clear_intent},
    label,
    rows::{Press, Row, Rows},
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

/// What a picker opens with. See [`Picker::open`].
#[derive(Clone, Debug)]
pub struct PickerRequest<T>
where
    T: ItemLabel,
{
    /// What the title calls the list.
    title: String,
    /// The items, from the top.
    items: Vec<T>,
    /// Takes the key of an activated item.
    on_activate: Callback<String>,
    /// Takes a cancel, in place of the close.
    on_cancel: Option<Callback<()>>,
    /// Text in place of an empty list.
    placeholder: Cow<'static, str>,
    /// Whether the title counts the items.
    counted: bool,
    /// The host's framework groups, which the modal admits before the group of
    /// the picker.
    groups: Vec<FrameworkBindingGroup>,
    /// Node dimmed while the picker is open.
    dim_target: Option<NodeId>,
}

impl<T> PickerRequest<T>
where
    T: ItemLabel,
{
    /// List `items` under `title`, with no filter and the first item selected.
    ///
    /// Activating an item posts its key to `on_activate`, as
    /// [`Picker::with_on_activate`] describes, and leaves the picker open. The
    /// host closes it, so a pick that fails keeps the list.
    pub fn new(title: impl Into<String>, items: Vec<T>, on_activate: Callback<String>) -> Self {
        Self {
            title: title.into(),
            items,
            on_activate,
            on_cancel: None,
            placeholder: Cow::Borrowed(""),
            counted: true,
            groups: Vec::new(),
            dim_target: None,
        }
    }

    /// Show `text` in place of an empty list.
    #[must_use]
    pub fn with_placeholder(mut self, text: impl Into<Cow<'static, str>>) -> Self {
        self.placeholder = text.into();
        self
    }

    /// Count the items in the title, or show the title alone. A picker counts
    /// them by default. A filter that matches nothing shows its count in both
    /// cases.
    #[must_use]
    pub fn with_counted(mut self, counted: bool) -> Self {
        self.counted = counted;
        self
    }

    /// Admit the host's own framework groups, in place of an earlier list.
    ///
    /// They come before the group of the picker, so a key that both bind does
    /// what the host says. A command without a target resolves up the tree
    /// from the picker. A picker with host groups therefore sits under its
    /// host, and not in the overlay layer of `Context::add_modal`. That host
    /// adds it with `Context::add_child`, which shows it, and hides it with
    /// `Context::set_hidden`. The open shows it, and the close hides it again.
    #[must_use]
    pub fn with_groups(mut self, groups: impl IntoIterator<Item = FrameworkBindingGroup>) -> Self {
        self.groups = groups.into_iter().collect();
        self
    }

    /// Post to `callback` for Esc and [`Picker::cancel`], in place of the
    /// close. The host then closes the picker.
    #[must_use]
    pub fn with_on_cancel(mut self, callback: Callback<()>) -> Self {
        self.on_cancel = Some(callback);
        self
    }

    /// Dim `node` while the picker is open.
    #[must_use]
    pub fn with_dim_target(mut self, node: impl Into<NodeId>) -> Self {
        self.dim_target = Some(node.into());
        self
    }
}

/// A centred modal holding a filtered list of items.
///
/// A host opens it with [`Picker::open`]. A host whose modal is larger than the
/// picker, such as one that holds two of them, fills the picker with
/// [`Picker::set_items`], opens the modal itself with [`Picker::list`] as the
/// focus, and admits [`Picker::BINDINGS`] and [`CLEAR_INTENT`].
///
/// The widget draws nothing of its own. It centres its dialog and swallows
/// mouse input that lands on the margin around it. The root is a stack, so an
/// overlay a host opens with `Context::add_modal`, with the picker as its
/// owner, draws over the dialog within the same margin.
pub struct Picker<T>
where
    T: ItemLabel,
{
    /// Which end a row drops when it does not fit, and the list and the
    /// filter field once mounted.
    parts: Mount<Truncate, Parts<T>>,
    /// Takes the key of an activated item.
    on_activate: Option<Callback<String>>,
    /// Takes a cancel, in place of the close.
    on_cancel: Option<Callback<()>>,
    /// The modal of the latest [`Picker::open`].
    modal: ModalSession,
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
            on_activate: None,
            on_cancel: None,
            modal: ModalSession::new(),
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

    /// Open `picker` on `request`, as a modal of `owner`, and return its token.
    ///
    /// The modal admits the groups of the request, then [`Picker::BINDINGS`],
    /// and [`CLEAR_INTENT`], which empties an open filter. The request replaces
    /// what the picker showed before, its note, and its callbacks.
    ///
    /// The open fails while the picker is open or not mounted, and with
    /// [`Error::ModalClosing`] while its close waits for the dispatch to end.
    /// An open that fails leaves the picker as it was.
    pub fn open(
        ctx: &mut dyn Context,
        picker: TypedId<Self>,
        owner: impl Into<NodeId>,
        request: PickerRequest<T>,
    ) -> Result<ModalToken> {
        let PickerRequest {
            title,
            items,
            on_activate,
            on_cancel,
            placeholder,
            counted,
            groups,
            dim_target,
        } = request;
        let list = ctx.with_widget(picker, |picker: &Self| picker.closed_list(ctx))?;
        let mut options = ModalOptions::new(owner, picker, list)
            .with_groups(groups.into_iter().chain([Self::BINDINGS]))
            .with_intents([CLEAR_INTENT]);
        if let Some(target) = dim_target {
            options = options.with_dim_target(target);
        }
        // The modal opens first, so an open that is refused changes no item.
        ctx.edit_structure(|ctx| {
            let token = ctx.open_modal(options)?;
            ctx.with_widget_mut(list, |list: &mut PickerList<T>, ctx| {
                list.counted = counted;
                list.note.clear();
                list.set_items(ctx, title, placeholder, items)
            })?;
            ctx.update(picker, |picker: &mut Self| {
                picker.on_activate = Some(on_activate);
                picker.on_cancel = on_cancel;
                picker.modal = ModalSession::opened(token, ());
            })?;
            Ok(token)
        })
    }

    /// Show `items` under `title`, with `placeholder` in place of an empty
    /// list.
    ///
    /// The filter is dropped, so a picker always opens on the whole list.
    pub fn set_items(
        &mut self,
        context: &mut dyn Context,
        title: impl Into<String>,
        placeholder: impl Into<Cow<'static, str>>,
        items: Vec<T>,
    ) -> Result<()> {
        let list = self.list()?;
        let (title, placeholder) = (title.into(), placeholder.into());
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
        placeholder: impl Into<Cow<'static, str>>,
        items: Vec<T>,
    ) -> Result<()> {
        let list = self.list()?;
        let (title, placeholder) = (title.into(), placeholder.into());
        context.with_widget_mut(list, |list: &mut PickerList<T>, context| {
            list.update_items(context, title, placeholder, items)
        })
    }

    /// Show the item count in the title, or the label alone. A picker counts
    /// its items until it is told otherwise. A filter that matches nothing
    /// shows its count in both cases.
    pub fn set_counted(&mut self, context: &mut dyn Context, counted: bool) -> Result<()> {
        let list = self.list()?;
        context.with_widget_mut(list, |list: &mut PickerList<T>, context| {
            list.set_counted(context, counted)
        })
    }

    /// Show `note` in the title after the count. See
    /// [`PickerList::set_note`].
    pub fn set_note(&mut self, context: &mut dyn Context, note: String) -> Result<()> {
        let list = self.list()?;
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
        let list = self.list()?;
        context.with_widget(list, |list: &PickerList<T>| Ok(list.selected().cloned()))
    }

    /// The framework group a picker's modal admits.
    ///
    /// The arrows, `j` and `k`, the page keys and Space, Home and `g`, and End
    /// and `G` offer the navigation intents, `/` opens the filter, Enter
    /// activates, and Esc cancels. While the filter is open, the letters and
    /// Space are its text. [`Picker::open`] admits the group. A host that opens
    /// a modal around the picker admits it beside its own groups.
    pub const BINDINGS: FrameworkBindingGroup = FrameworkBindingGroup::new("picker");

    /// Post the key of an item to `callback` each time Enter, a click on the
    /// selected item, or [`Picker::activate`] activates it.
    ///
    /// The key is that of [`ItemLabel::key`]. A host that needs the whole item
    /// drops the key with [`Callback::without_value`], and reads
    /// [`Picker::selected`]. The callback runs once the picker's command has
    /// returned, so the host may read, change, or close the picker. The picker
    /// stays open until the host closes it.
    #[must_use]
    pub fn with_on_activate(mut self, callback: Callback<String>) -> Self {
        self.set_on_activate(callback);
        self
    }

    /// Replace what [`Picker::with_on_activate`] sets.
    pub fn set_on_activate(&mut self, callback: Callback<String>) {
        self.on_activate = Some(callback);
    }

    /// Post to `callback` each time Esc or [`Picker::cancel`] cancels the
    /// picker. The picker stays open until the host closes it. Without a
    /// callback, a picker that [`Picker::open`] opened closes itself.
    #[must_use]
    pub fn with_on_cancel(mut self, callback: Callback<()>) -> Self {
        self.set_on_cancel(callback);
        self
    }

    /// Replace what [`Picker::with_on_cancel`] sets.
    pub fn set_on_cancel(&mut self, callback: Callback<()>) {
        self.on_cancel = Some(callback);
    }

    /// Activate the selected entry: post its key to the host of the picker.
    #[command(enabled = "activate_status")]
    pub fn activate(&mut self, context: &mut dyn Context) -> Result<()> {
        if let Some(callback) = &self.on_activate
            && let Some(key) = self.selected_key(context)?
        {
            context.post(&callback.call(key))?;
        }
        Ok(())
    }

    /// Report the status of the host's command for the selected item as that of
    /// `activate`, or why the picker cannot post it.
    fn activate_status(&self, context: &dyn ViewContext) -> Result<CommandStatus> {
        let disabled = |reason: &str| Ok(CommandStatus::Disabled(reason.into()));
        let Some(callback) = &self.on_activate else {
            return disabled("the picker has no activation");
        };
        if !context.is_attached(context.node_id()) {
            return disabled("the picker is detached");
        }
        match self.selected_key(context)? {
            Some(key) => context.command_status(&callback.call(key)),
            None => disabled("no row is selected"),
        }
    }

    /// Return the key of the selected item of the list.
    fn selected_key(&self, context: &dyn ViewContext) -> Result<Option<String>> {
        context.with_widget(self.list()?, |list: &PickerList<T>| {
            Ok(list.selected_key().map(str::to_owned))
        })
    }

    /// Cancel the picker: close it, or tell its host when the host takes the
    /// cancel.
    #[command]
    pub fn cancel(&mut self, context: &mut dyn Context) -> Result<()> {
        match &self.on_cancel {
            Some(callback) => context.post(&callback.call(())),
            None => self.modal.close(context).map(drop),
        }
    }

    /// Return the list, which takes the keyboard while the modal is open, or
    /// an error before the picker mounts.
    pub fn list(&self) -> Result<TypedId<PickerList<T>>> {
        Ok(self.parts.mounted()?.list)
    }

    /// Return the filter field, or an error before the picker mounts.
    pub fn field(&self) -> Result<TypedId<Input>> {
        Ok(self.parts.mounted()?.field)
    }

    /// Return the list, or an error while the picker is open or not mounted.
    fn closed_list(&self, context: &dyn ViewContext) -> Result<TypedId<PickerList<T>>> {
        if self.modal.is_open(context) {
            return Err(Error::Invalid("the picker is already open".into()));
        }
        self.list()
    }
}

impl<T> Register for Picker<T>
where
    T: ItemLabel + 'static,
{
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        setup.add_commands::<PickerList<T>>()?;
        register_clear_intent(setup)?;
        // The commands run after the list, so its open filter takes `/` as
        // text, and Enter and Esc as its own.
        setup
            .keys(Self::BINDINGS, "**/picker/**/")
            .nav("entry")
            .key("/", "Filter the list", PickerList::<T>::call_start_filter())
            .key(
                "Enter",
                "Activate the selected entry",
                Self::call_activate(),
            )
            .key("Esc", "Close the picker", Self::call_cancel())
            .bind()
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
            //
            // The column carries the picker's style layer. The layer starts
            // there rather than at the picker's root, so an overlay a host adds
            // beside the dialog is styled as its own widget rather than as a
            // part of the picker, and the dialog's frame takes the shared
            // dialog rules.
            let (dialog, body) = Dialog::new().with_margin(Edges::all(0)).add(
                context,
                root,
                Container::column()
                    .named("picker_body")
                    .with_layer("picker"),
            )?;
            let frame: NodeId = Dialog::frame(context, dialog)?.into();
            let list = context.add_child(body, PickerList::<T>::new())?;
            // The field takes no focus and no keys of its own: the list owns
            // the keyboard while the modal is open, writes what it holds
            // there, and lights it up while it takes filter text.
            let filter = context.add_child(body, Input::new("").with_prompt(FILTER_PROMPT))?;
            // The list takes whatever height is left, and the field keeps its
            // one measured row, so a list too tall to fit scrolls instead of
            // pushing the field off the bottom.
            context.set_layout_override(list, LayoutOverride::fill())?;
            context.set_layout_override(
                filter,
                LayoutOverride::new()
                    .flex_horizontal(1)
                    .fixed_height(FILTER_ROWS),
            )?;
            context.update(list, |list: &mut PickerList<T>| {
                list.truncate = truncate;
                list.chrome = Some(Chrome {
                    picker: root,
                    frame,
                    field: filter.into(),
                });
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
}

/// What one row of a picker's list shows, as a position in `items`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    /// The heading of the group that opens with this item.
    Heading(usize),
    /// This item.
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

/// A list of items, scrolled by its own view. The selected item stays in view
/// when the view gets shorter.
///
/// The list shows the items its filter passes, one per row, trimmed to the
/// width it is given. An item in a group shows indented under its group's
/// heading, which takes no selection. It titles the frame around it with its
/// label and the item count, and writes the filter into the field below it.
///
/// A click on an item selects it, and a click on the selected item activates
/// it, as Enter does. Both work while the filter field is open, and leave it
/// open.
pub struct PickerList<T>
where
    T: ItemLabel,
{
    /// Every item the host supplied.
    items: Vec<T>,
    /// What each row shows: each item that the filter passes, in order, after
    /// its group's heading where a group starts.
    shown: Vec<Shown>,
    /// The rows, one for each of `shown`, with the keys of the items.
    rows: Rows<String>,
    /// The filter, and whether the field takes its text.
    filter: PickerFilter,
    /// What the frame's title calls this list.
    label: String,
    /// Text shown in place of an empty list.
    placeholder: Cow<'static, str>,
    /// The picker that holds the list, and the parts of it that the list
    /// writes, once the picker gives them.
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

/// The picker of a list, and the parts of it that the list writes: the frame it
/// titles and the field that shows its filter.
#[derive(Clone, Copy)]
struct Chrome {
    /// The picker, which activates the items.
    picker: NodeId,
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
            rows: Rows::new(),
            filter: PickerFilter::Off,
            label: String::new(),
            placeholder: Cow::Borrowed(""),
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
        self.rows.select_first(context);
        Ok(())
    }

    /// Select the last item.
    #[command]
    pub fn select_last(&mut self, context: &mut dyn Context) -> Result<()> {
        self.rows.select_last(context);
        Ok(())
    }

    /// Select the item with `key`, and return whether the list shows it. An
    /// item that the filter hides leaves the selection alone. See
    /// [`ItemLabel::key`].
    pub fn select_key(&mut self, context: &mut dyn Context, key: &str) -> Result<bool> {
        let shown = self.rows.select(key);
        if shown {
            self.rows.reveal(context);
        }
        Ok(shown)
    }

    /// Return the key of the selected item.
    #[must_use]
    pub fn selected_key(&self) -> Option<&str> {
        self.rows.selected().map(String::as_str)
    }

    /// Move the selection by a signed row count, saturating at both ends.
    /// @param delta Negative values move up; positive values move down.
    #[command]
    pub fn select_by(&mut self, context: &mut dyn Context, delta: i32) -> Result<()> {
        self.rows.select_by(context, delta);
        Ok(())
    }

    /// Move the selection by whole pages.
    /// @param delta Negative values move up; positive values move down.
    #[command]
    pub fn page(&mut self, context: &mut dyn Context, delta: i32) -> Result<()> {
        self.rows.page(context, delta);
        Ok(())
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
    /// its group, ignoring case. The selection stays on its item, or moves to
    /// a neighbor of one that the filter hides.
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
        self.shown
            .iter()
            .filter(|shown| matches!(shown, Shown::Item(_)))
            .count()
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
        placeholder: impl Into<Cow<'static, str>>,
        items: Vec<T>,
    ) -> Result<()> {
        self.items = items;
        self.label = title.into();
        self.placeholder = placeholder.into();
        self.filter = PickerFilter::Off;
        // The list is new, so it opens at its first row rather than wherever
        // the last one was left.
        self.rows = Rows::new();
        self.apply_filter();
        context.scroll(ScrollOp::To(Point { x: 0, y: 0 }));
        self.refresh(context)
    }

    /// Show `items` under `title` in place of the current items, and keep
    /// the filter and the selected item, which its [`ItemLabel::key`] finds
    /// among the new items. If the selected item left the list, the selection
    /// moves to the nearest item below it that is still here, or else above
    /// it.
    pub fn update_items(
        &mut self,
        context: &mut dyn Context,
        title: impl Into<String>,
        placeholder: impl Into<Cow<'static, str>>,
        items: Vec<T>,
    ) -> Result<()> {
        self.items = items;
        self.label = title.into();
        self.placeholder = placeholder.into();
        self.apply_filter();
        self.refresh(context)
    }

    /// Show the item count in the title, or the label alone. A filter that
    /// matches nothing shows its count in both cases.
    pub fn set_counted(&mut self, context: &mut dyn Context, counted: bool) -> Result<()> {
        self.counted = counted;
        self.fit_width();
        self.republish(context)
    }

    /// Show `note` in the title after the count, such as the number of
    /// items that the host leaves out. An empty note shows nothing. New
    /// items keep the note.
    pub fn set_note(&mut self, context: &mut dyn Context, note: String) -> Result<()> {
        self.note = note;
        self.fit_width();
        self.republish(context)
    }

    /// Return the selected item.
    #[must_use]
    pub fn selected(&self) -> Option<&T> {
        self.items.get(self.selected_item()?)
    }

    /// Return the position of the selected item in `items`.
    fn selected_item(&self) -> Option<usize> {
        match self.shown[self.rows.selected_row()?] {
            Shown::Item(item) => Some(item),
            Shown::Heading(_) => None,
        }
    }

    /// Drop the selected item from the list.
    ///
    /// The host removes it from its own storage, and asks first if it wants
    /// to. The selection moves to the item below, so repeated removals work
    /// without moving the hand, or to the item above at the end of the list.
    pub fn remove_selected(&mut self, context: &mut dyn Context) -> Result<()> {
        let Some(item) = self.selected_item() else {
            return self.republish(context);
        };
        self.items.remove(item);
        self.apply_filter();
        // The key cannot find the item below, as an item with an equal key can
        // stand anywhere in the list.
        let shows = |row: &Shown, from| matches!(row, Shown::Item(item) if *item >= from);
        let row = (self.shown.iter().position(|row| shows(row, item)))
            .or_else(|| self.shown.iter().rposition(|row| shows(row, 0)));
        if let Some(row) = row {
            self.rows.select_row(row);
        }
        self.refresh(context)
    }

    /// Rebuild the shown rows from the filter, and keep the selection by its
    /// key.
    ///
    /// A group's text passes all its items, so a filter can name a group.
    fn apply_filter(&mut self) {
        let words = self.filter.words();
        self.shown.clear();
        let mut group = None;
        for (index, item) in self.items.iter().enumerate() {
            if !matches_words(words, item) {
                continue;
            }
            if item.group().is_some() && item.group() != group {
                self.shown.push(Shown::Heading(index));
            }
            group = item.group();
            self.shown.push(Shown::Item(index));
        }
        self.rows.set(self.shown.iter().map(|shown| match *shown {
            Shown::Heading(_) => Row::heading(),
            Shown::Item(item) => Row::new(self.items[item].key()),
        }));
        self.fit_width();
    }

    /// Measure the width that shows every row and the title unclipped.
    fn fit_width(&mut self) {
        let widest = self
            .shown
            .iter()
            .map(|shown| match *shown {
                Shown::Heading(item) => text::width(self.items[item].group().unwrap_or_default()),
                Shown::Item(item) => {
                    let item = &self.items[item];
                    text::width(indent(item)).saturating_add(text::width(item.label()))
                }
            })
            .max()
            .unwrap_or(0)
            .max(text::width(&self.placeholder));
        // The frame draws the title with a space on each side, and one
        // border cell beyond it shows that the title ends.
        let title = text::width(&self.title()).saturating_add(3);
        self.fitted_width = widest.saturating_add(ROW_PADDING).max(title);
    }

    /// Redraw the title and the field, re-measure, and reveal the selection.
    fn refresh(&self, context: &mut dyn Context) -> Result<()> {
        self.rows.reveal(context);
        self.republish(context)
    }

    /// Write the current state into the frame's title and the filter field.
    fn republish(&self, context: &mut dyn Context) -> Result<()> {
        // A list outside a picker has nothing to write.
        let Some(Chrome { frame, field, .. }) = self.chrome else {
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
    /// A filter that matches nothing shows its count in any list, because Enter
    /// then does nothing and the title says why. The filter is not named here,
    /// because the field below the list shows it.
    fn title(&self) -> String {
        let mut title = self.label.clone();
        let filtered = !self.filter.words().is_empty();
        if self.counted || (filtered && self.shown.is_empty()) {
            // The count leaves out the items that show only with a filter, or
            // only without one, whichever does not apply now.
            let total = self
                .items
                .iter()
                .filter(|item| visible(item.visibility(), filtered))
                .count();
            if filtered {
                title.push_str(&format!(" · {} of {total}", self.shown_count()));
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

    /// Classify one key for the open filter. A closed filter takes none.
    ///
    /// Enter keeps the filter and closes the field, and escape drops it.
    /// Every character is filter text, `j` and `k` too, and the arrows, the
    /// page keys, Home, and End move the selection. Other keys pass on.
    fn filter_command(&self, key: key::Key) -> Option<FilterCommand> {
        if !self.filter.editing() {
            return None;
        }
        match key.key {
            KeyCode::Enter => Some(FilterCommand::Accept),
            KeyCode::Esc => Some(FilterCommand::Clear),
            KeyCode::Backspace if self.filter.text().is_empty() => Some(FilterCommand::Clear),
            KeyCode::Backspace => Some(FilterCommand::Backspace),
            KeyCode::Char(_) => key.text_char().map(FilterCommand::Push),
            KeyCode::Up => Some(FilterCommand::Move(NavIntent::Up)),
            KeyCode::Down => Some(FilterCommand::Move(NavIntent::Down)),
            KeyCode::PageUp => Some(FilterCommand::Move(NavIntent::PageUp)),
            KeyCode::PageDown => Some(FilterCommand::Move(NavIntent::PageDown)),
            KeyCode::Home => Some(FilterCommand::Move(NavIntent::First)),
            KeyCode::End => Some(FilterCommand::Move(NavIntent::Last)),
            _ => None,
        }
    }
}

/// Return what sets `item` in from the edge of its list, under the heading of
/// its group.
fn indent(item: &impl ItemLabel) -> &'static str {
    if item.group().is_some() {
        GROUP_INDENT
    } else {
        ""
    }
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
    Move(NavIntent),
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
            // The placeholder of an empty list takes a row.
            self.rows.height().max(1),
        ))
    }

    fn canvas(&self, view: Size, _context: &CanvasContext) -> Size {
        // Rows are trimmed to the view rather than scrolled sideways, so only
        // the row count can exceed it.
        Size::new(view.w, self.rows.height())
    }

    fn reveal_anchor(&self, content: Size) -> Option<Rect> {
        self.rows.anchor(content)
    }

    fn on_mount(&mut self, context: &mut dyn Context) -> Result<()> {
        context.observe_layout(context.node_id())
    }

    fn poll(&mut self, context: &mut dyn Context) -> Result<Option<Duration>> {
        self.rows.keep_in_view(context);
        Ok(None)
    }

    fn semantics(&self, _context: &dyn ViewContext) -> Result<WidgetSemantics> {
        Ok(WidgetSemantics {
            role: Some("picker".into()),
            // The title of the frame also counts the items. This is the name
            // alone, which stays the same while the user types a filter.
            label: Some(self.label.clone()).filter(|label| !label.is_empty()),
            value: self.selected().map(|item| item.label().to_owned()),
            selected_keys: Vec::from_iter(self.selected_key().map(ToArgValue::to_arg_value)),
            ..WidgetSemantics::default()
        })
    }

    fn render(&mut self, render: &mut Render, context: &dyn ViewContext) -> Result<()> {
        let view = context.view();
        let area = view.view_rect_local();
        render.fill("background", area, ' ')?;
        if area.w == 0 || area.h == 0 {
            return Ok(());
        }
        if self.rows.is_empty() {
            return render.text(
                "placeholder",
                area.line(0),
                &format!(" {}", self.placeholder),
            );
        }

        // A filter taking keys leaves the list holding its place rather than
        // driving it, so the selection dims until the keys come back.
        let selection = roles::selection(context.is_focused() && !self.filter.editing());
        for visible in self.rows.visible(&view) {
            let line = visible.area.line(0);
            match self.shown[visible.row] {
                Shown::Heading(item) => {
                    let heading = self.items[item].group().unwrap_or_default();
                    let room = line.w.saturating_sub(ROW_PADDING);
                    let shown = self.truncate.apply(heading, room as usize);
                    render.text("group", line, &format!(" {shown}"))?;
                }
                Shown::Item(item) => {
                    let item = &self.items[item];
                    label::paint(
                        render,
                        line,
                        visible.selected.then_some(selection),
                        &format!(" {}", indent(item)),
                        item,
                        1,
                        self.truncate,
                    )?;
                }
            }
        }
        Ok(())
    }

    fn accept_focus(&self, _context: &dyn ViewContext) -> bool {
        true
    }

    fn on_event(&mut self, event: &Event, context: &mut dyn Context) -> Result<EventOutcome> {
        match event {
            Event::Mouse(mouse) => {
                let Some(press) = self.rows.press(context, mouse) else {
                    return Ok(EventOutcome::Ignore);
                };
                // A second press activates as Enter does. A list outside a
                // picker, or in one without an activation, has nobody to take
                // its items.
                if press == Press::Again
                    && let Some(chrome) = self.chrome
                    && context.with_widget(chrome.picker, |picker: &Picker<T>| {
                        Ok(picker.on_activate.is_some())
                    })?
                {
                    context.post(&Picker::<T>::call_activate())?;
                }
                Ok(EventOutcome::Handle)
            }
            Event::Paste(pasted) if self.filter.editing() => {
                let mut text = self.filter.text().to_string();
                // Line breaks and tabs stay between the words, as spaces.
                text.extend(pasted.chars().filter_map(|character| match character {
                    '\n' | '\r' | '\t' => Some(' '),
                    character => (!character.is_control()).then_some(character),
                }));
                self.set_filter(context, text)?;
                Ok(EventOutcome::Handle)
            }
            _ => Ok(EventOutcome::Ignore),
        }
    }

    fn accepts_key(&self, key: key::Key, _context: &dyn ViewContext) -> bool {
        self.filter_command(key).is_some()
    }

    fn on_key(&mut self, key: key::Key, context: &mut dyn Context) -> Result<()> {
        let Some(command) = self.filter_command(key) else {
            return Ok(());
        };
        let mut text = self.filter.text().to_string();
        match command {
            FilterCommand::Accept => {
                // A blank query matches as no filter does, so the shown items
                // stay as they are.
                self.filter = mem::replace(&mut self.filter, PickerFilter::Off).give();
                return self.refresh(context);
            }
            FilterCommand::Clear => return self.clear_filter(context),
            FilterCommand::Move(nav) => {
                self.rows.navigate(context, nav);
                return Ok(());
            }
            FilterCommand::Backspace => {
                let last = text::grapheme_indices(&text).last();
                let start = last.map_or(0, |(start, _)| start);
                text.truncate(start);
            }
            FilterCommand::Push(character) => text.push(character),
        }
        self.set_filter(context, text)
    }

    fn accepts_intent(&self, intent: Intent, _context: &dyn ViewContext) -> bool {
        // While the filter is open, a navigation intent could come from a
        // letter such as `j`, which is filter text. The filter moves the
        // selection for the navigation keys itself.
        if self.filter.editing() {
            intent == CLEAR_INTENT
        } else {
            intent.nav().is_some_and(|nav| self.rows.accepts(nav))
        }
    }

    fn on_intent(&mut self, intent: Intent, context: &mut dyn Context) -> Result<()> {
        if let Some(nav) = intent.nav() {
            self.rows.navigate(context, nav);
        } else if intent == CLEAR_INTENT && self.filter.editing() {
            // The filter stays open, so the next key narrows the list again.
            self.set_filter(context, String::new())?;
        }
        Ok(())
    }

    fn on_unmount(&mut self, _context: &mut dyn Context) {
        self.chrome = None;
    }
}

#[cfg(test)]
mod tests {
    use canopy::{
        geom::Size, input::Opened, render::cursor, runtime::TurnInput, testing::harness::Harness,
        text::Span,
    };

    use super::*;
    use crate::{
        Confirm, ConfirmRequest, Text,
        remount_test_support::attach_and_roll_back,
        semantics_test_support::{Place, places, published},
    };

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
    type Extent = (i32, u32);

    /// Where the picker's frame, list, and filter field sit on screen.
    struct Geometry {
        /// The frame around the whole dialog.
        frame: Extent,
        /// The scrolling list of items.
        list: Extent,
        /// The filter field under the list.
        field: Extent,
    }

    /// Return where the picker's frame, list, and filter field sit.
    fn parts(harness: &mut Harness) -> Result<Geometry> {
        let (list, filter) =
            harness.with_root_widget_context(|picker: &mut Picker<String>, _| {
                Ok((NodeId::from(picker.list()?), NodeId::from(picker.field()?)))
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

    /// Holds a picker, and records what each activation gives and finds.
    #[derive(Default)]
    struct PickerHost {
        /// The picker, until an activation removes it.
        picker: Option<TypedId<Picker<String>>>,
        /// The modal of the picker.
        session: ModalSession,
        /// The key of each activation, and the item then selected in the list.
        activated: Vec<(String, String)>,
        /// Keys that the second command took.
        replaced: Vec<String>,
        /// Whether an activation removes the picker.
        remove_on_activate: bool,
        /// Whether the host refuses activations.
        refuse: bool,
        /// How often the user cancelled.
        cancels: usize,
    }

    #[canopy::derive_commands]
    impl PickerHost {
        /// Record the key and the list's selection as it is now, and remove
        /// the picker when asked.
        #[command(enabled = "admits")]
        fn activated(&mut self, ctx: &mut dyn Context, key: String) -> Result<()> {
            let picker = self.picker()?;
            let selected =
                ctx.with_widget(picker, |picker: &Picker<String>| picker.selected(ctx))?;
            self.activated.push((key, selected.unwrap_or_default()));
            if self.remove_on_activate {
                self.picker = None;
                ctx.remove_subtree(picker)?;
            }
            Ok(())
        }

        /// Refuse activations when the host is told to.
        fn admits(&self, _ctx: &dyn ViewContext) -> Result<CommandStatus> {
            Ok(if self.refuse {
                CommandStatus::Disabled("the host refuses".into())
            } else {
                CommandStatus::Enabled
            })
        }

        /// Take the key of an activation in place of the first command.
        #[command]
        fn replaced(&mut self, key: String) {
            self.replaced.push(key);
        }

        /// Count a cancel, and keep the picker.
        #[command]
        fn cancelled(&mut self) {
            self.cancels += 1;
        }

        /// Return the picker, or an error when there is none.
        fn picker(&self) -> Result<TypedId<Picker<String>>> {
            self.picker.ok_or_else(|| Error::NotFound("picker".into()))
        }

        /// Open the picker on `request`, and record its modal.
        fn open(
            &mut self,
            ctx: &mut dyn Context,
            request: PickerRequest<String>,
        ) -> Result<Opened> {
            let (picker, owner) = (self.picker()?, ctx.node_id());
            self.session
                .open_with(ctx, (), |ctx| Picker::open(ctx, picker, owner, request))
        }
    }

    impl Widget for PickerHost {
        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            true
        }

        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            let picker = Picker::<String>::new()
                .with_on_activate(Self::callback_activated(ctx))
                .with_on_cancel(Self::callback_cancelled(ctx));
            self.picker = Some(ctx.add_child(ctx.node_id(), picker)?);
            Ok(())
        }
    }

    /// Build a host whose picker shows `/a`, `/b`, and `/c`.
    fn hosting(remove_on_activate: bool) -> Result<(Harness, TypedId<Picker<String>>)> {
        let host = PickerHost {
            remove_on_activate,
            ..PickerHost::default()
        };
        let mut harness = Harness::builder(host)
            .configure(|setup| setup.add_commands::<PickerHost>())
            .register::<Picker<String>>()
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

    /// Run `edit` on the hosted `picker`, outside the callbacks of its host.
    fn on_picker<R>(
        harness: &mut Harness,
        picker: TypedId<Picker<String>>,
        edit: impl FnOnce(&mut Picker<String>, &mut dyn Context) -> Result<R>,
    ) -> Result<R> {
        harness
            .canopy
            .with_context(picker, |ctx| ctx.with_widget_mut(picker, edit))
    }

    /// Return the key and the selection of each activation.
    fn activated(harness: &mut Harness) -> Vec<(String, String)> {
        harness.with_root_widget(|host: &mut PickerHost| host.activated.clone())
    }

    /// Return the record of an activation of `key` while `selected` was
    /// selected.
    fn activation(key: &str, selected: &str) -> (String, String) {
        (key.to_owned(), selected.to_owned())
    }

    /// Open the hosted picker on `items`, as `build` completes the request, and
    /// return its list. An activation goes to the host.
    fn open_with(
        harness: &mut Harness,
        items: &[&str],
        build: impl FnOnce(PickerRequest<String>, &dyn ViewContext) -> PickerRequest<String>,
    ) -> Result<NodeId> {
        let items = items.iter().map(|item| (*item).to_string()).collect();
        let list = harness.with_root_widget_context(|host: &mut PickerHost, ctx| {
            let on_activate = PickerHost::callback_activated(ctx);
            let request = PickerRequest::new("Pick", items, on_activate);
            let request = build(request, ctx);
            assert_eq!(host.open(ctx, request)?, Opened::Now);
            ctx.with_widget(host.picker()?, Picker::<String>::list)
        })?;
        harness.render()?;
        Ok(list.into())
    }

    /// Open the hosted picker on `/a`, `/b`, and `/c`, with both callbacks of
    /// its host, and return its list.
    fn open_as_modal(harness: &mut Harness) -> Result<NodeId> {
        open_with(harness, &["/a", "/b", "/c"], |request, ctx| {
            request.with_on_cancel(PickerHost::callback_cancelled(ctx))
        })
    }

    /// Press each of `specs`, and render.
    fn press(harness: &mut Harness, specs: &[&str]) -> Result<()> {
        for spec in specs {
            harness.key(key::Key::parse_spec(spec)?)?;
        }
        harness.render()
    }

    /// Return whether the hosted picker is open.
    fn is_open(harness: &mut Harness) -> Result<bool> {
        harness.with_root_widget_context(|host: &mut PickerHost, ctx| Ok(host.session.is_open(ctx)))
    }

    /// Return the filter of `list`, how many items it shows, and the label of
    /// the selected one.
    fn state(harness: &mut Harness, list: NodeId) -> (String, usize, String) {
        harness.with_widget(list, |list: &mut PickerList<String>| {
            (list.filter(), list.shown_count(), list.selected_name())
        })
    }

    #[test]
    fn an_open_shows_the_whole_list_and_escape_closes_it() -> Result<()> {
        let (mut harness, picker) = hosting(false)?;
        let list = open_with(&mut harness, &["/a", "/b"], |request, _| request)?;
        assert_eq!(focused(&harness), Some(list), "the list has the keyboard");
        assert!(harness.tbuf().contains_text("Pick · 2"));
        on_picker(&mut harness, picker, |picker, ctx| {
            picker.set_note(ctx, "4 hidden".into())
        })?;

        press(&mut harness, &["/", "b", "Enter", "Enter"])?;
        assert_eq!(activated(&mut harness), [activation("/b", "/b")]);
        assert!(is_open(&mut harness)?, "an activation keeps the picker");
        press(&mut harness, &["Escape"])?;
        assert!(!is_open(&mut harness)?);
        assert_eq!(focused(&harness), Some(harness.root));
        assert!(
            !harness.tbuf().contains_text("Pick"),
            "the picker is hidden"
        );

        open_with(&mut harness, &["/x", "/y", "/z"], |request, _| {
            request.with_counted(false)
        })?;
        assert_eq!(state(&mut harness, list), (String::new(), 3, "/x".into()));
        assert!(
            harness.tbuf().contains_text(" Pick ─"),
            "the title has no count and no note of the last open"
        );
        Ok(())
    }

    #[test]
    fn an_open_picker_dims_the_node_that_its_request_names() -> Result<()> {
        let (mut harness, _) = hosting(false)?;
        let ground = harness.with_root_widget_context(|_: &mut PickerHost, ctx| {
            ctx.add_child(ctx.node_id(), Text::new("ground"))
        })?;
        harness.render()?;
        let plain = harness.tbuf().style_of("ground");
        open_with(&mut harness, &["/a"], |request, _| {
            request.with_dim_target(ground)
        })?;
        assert_ne!(harness.tbuf().style_of("ground"), plain);
        press(&mut harness, &["Escape"])?;
        assert_eq!(harness.tbuf().style_of("ground"), plain);
        Ok(())
    }

    #[test]
    fn a_host_takes_the_cancel_until_the_next_open() -> Result<()> {
        let (mut harness, _) = hosting(false)?;
        open_as_modal(&mut harness)?;
        press(&mut harness, &["Escape"])?;
        assert!(is_open(&mut harness)?, "the host closes the picker");
        harness.with_root_widget_context(|host: &mut PickerHost, ctx| {
            assert_eq!(host.cancels, 1);
            host.session.close(ctx).map(drop)
        })?;

        open_with(&mut harness, &["/a"], |request, _| request)?;
        press(&mut harness, &["Escape"])?;
        assert!(!is_open(&mut harness)?, "the picker closes itself");
        let cancels = harness.with_root_widget(|host: &mut PickerHost| host.cancels);
        assert_eq!(cancels, 1, "the callback of the last open is gone");
        Ok(())
    }

    #[test]
    fn the_groups_of_the_host_win_and_the_clear_intent_empties_the_filter() -> Result<()> {
        const HOST: FrameworkBindingGroup = FrameworkBindingGroup::new("test.host");
        let mut harness = Harness::builder(PickerHost::default())
            .configure(|setup| {
                setup.add_commands::<PickerHost>()?;
                setup
                    .keys(HOST, "**/picker/**/")
                    .key("Enter", "Replace", PickerHost::call_replaced("host".into()))
                    .bind()
            })
            .register::<Picker<String>>()
            .size(40, 12)
            .build()?;
        harness.render()?;
        harness.script(
            r#"canopy.bind({ key = "ctrl-x", description = "Clear", action = "canopy.clear" })"#,
        )?;
        let list = open_with(&mut harness, &["/a", "/b"], |request, _| {
            request.with_groups([HOST])
        })?;
        press(&mut harness, &["/", "b"])?;
        assert_eq!(state(&mut harness, list), ("b".into(), 1, "/b".into()));
        press(&mut harness, &["ctrl-x"])?;
        assert_eq!(state(&mut harness, list), (String::new(), 2, "/b".into()));

        press(&mut harness, &["Escape", "Enter"])?;
        harness.with_root_widget(|host: &mut PickerHost| {
            assert_eq!(host.replaced, ["host"], "the host's Enter ran");
            assert_eq!(host.activated, []);
        });
        press(&mut harness, &["Escape"])?;
        assert!(!is_open(&mut harness)?, "the picker's own Escape remains");
        Ok(())
    }

    #[test]
    fn an_open_that_fails_leaves_the_picker_as_it_was() -> Result<()> {
        let (mut harness, _) = hosting(false)?;
        let list = open_as_modal(&mut harness)?;
        press(&mut harness, &["/", "b"])?;
        let other = |ctx: &mut dyn Context, picker, owner| {
            let on_activate = PickerHost::callback_replaced(ctx);
            let request = PickerRequest::new("Other", vec!["/x".to_owned()], on_activate);
            Picker::open(ctx, picker, owner, request)
        };
        harness.with_root_widget_context(|host: &mut PickerHost, ctx| {
            let (picker, owner) = (host.picker()?, ctx.node_id());
            let refused = other(ctx, picker, owner).expect_err("the picker is open");
            assert_eq!(refused.to_string(), "invalid: the picker is already open");
            Ok(())
        })?;
        assert_eq!(state(&mut harness, list), ("b".into(), 1, "/b".into()));
        press(&mut harness, &["Enter", "Enter"])?;
        assert_eq!(activated(&mut harness), [activation("/b", "/b")]);

        harness.with_root_widget_context(|host: &mut PickerHost, ctx| {
            host.session.close(ctx)?;
            let owner = ctx.node_id();
            let refused = other(ctx, host.picker()?, owner);
            assert!(matches!(refused, Err(Error::ModalClosing)));
            Ok(())
        })?;
        harness.with_root_widget_context(|host: &mut PickerHost, ctx| {
            let detached = ctx.create_detached(Input::new(""))?;
            assert!(other(ctx, host.picker()?, detached.into()).is_err());
            assert!(host.session.can_open(ctx));
            Ok(())
        })?;
        assert_eq!(focused(&harness), Some(harness.root));
        assert_eq!(state(&mut harness, list), ("b".into(), 1, "/b".into()));
        Ok(())
    }

    #[test]
    fn an_empty_picker_opens_with_its_placeholder_and_posts_nothing() -> Result<()> {
        let (mut harness, _) = hosting(false)?;
        open_with(&mut harness, &[], |request, _| {
            request.with_placeholder("<none here>")
        })?;
        assert!(harness.tbuf().contains_text("Pick · 0"));
        assert!(harness.tbuf().contains_text("<none here>"));
        press(&mut harness, &["Enter"])?;
        assert_eq!(activated(&mut harness), []);
        assert!(harness.canopy.notices().is_empty());
        assert!(is_open(&mut harness)?);
        Ok(())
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
            ctx.attach(ctx.node_id(), picker)?;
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
    fn an_activation_names_the_item_that_was_selected() -> Result<()> {
        let (mut harness, picker) = hosting(false)?;
        on_picker(&mut harness, picker, |picker, ctx| {
            picker.activate(ctx)?;
            // A later change in the same dispatch lands before the host's
            // command runs, and the key still names the activated item.
            let list = picker.list()?;
            ctx.with_widget_mut(list, |list: &mut PickerList<String>, ctx| {
                list.select_by(ctx, 1)
            })
        })?;
        assert_eq!(activated(&mut harness), [activation("/a", "/b")]);
        Ok(())
    }

    #[test]
    fn enter_activates_the_selected_item_of_a_filtered_list() -> Result<()> {
        let (mut harness, _) = hosting(false)?;
        let list = open_as_modal(&mut harness)?;
        press(&mut harness, &["/", "b", "Enter"])?;
        assert_eq!(activated(&mut harness), [], "Enter gives the open filter");
        press(&mut harness, &["Enter"])?;
        assert_eq!(activated(&mut harness), [activation("/b", "/b")]);

        press(&mut harness, &["/", "z", "Enter", "Enter"])?;
        let shown = harness.with_widget(list, |list: &mut PickerList<String>| list.shown_count());
        assert_eq!(shown, 0);
        assert_eq!(activated(&mut harness).len(), 1, "no item, no activation");
        assert!(harness.canopy.notices().is_empty());
        Ok(())
    }

    #[test]
    fn a_picker_posts_for_its_commands_and_not_for_its_host() -> Result<()> {
        let (mut harness, picker) = hosting(false)?;
        on_picker(&mut harness, picker, |picker, ctx| {
            let items = ["/x", "/y"].map(str::to_owned).to_vec();
            picker.update_items(ctx, "Pick", "<none>", items.clone())?;
            picker.set_items(ctx, "Pick", "<none>", items)?;
            let list = picker.list()?;
            ctx.with_widget_mut(list, |list: &mut PickerList<String>, ctx| {
                list.select_key(ctx, "/y").map(drop)
            })
        })?;
        assert_eq!(activated(&mut harness), []);
        harness.with_root_widget_context(|_: &mut PickerHost, ctx| {
            let replaced = PickerHost::callback_replaced(ctx);
            ctx.update(picker, |picker: &mut Picker<String>| {
                picker.set_on_activate(replaced);
            })
        })?;
        on_picker(&mut harness, picker, Picker::activate)?;
        on_picker(&mut harness, picker, Picker::cancel)?;
        harness.with_root_widget(|host: &mut PickerHost| {
            assert_eq!(host.activated, [], "a new callback replaces the old one");
            assert_eq!(host.replaced, ["/y"]);
            assert_eq!(host.cancels, 1);
        });
        Ok(())
    }

    #[test]
    fn the_status_of_an_activation_is_that_of_the_host() -> Result<()> {
        let (mut harness, picker) = hosting(false)?;
        let disabled = |reason: &str| CommandStatus::Disabled(reason.into());
        let status = |harness: &mut Harness| {
            on_picker(harness, picker, |picker, ctx| picker.activate_status(ctx))
        };
        assert_eq!(status(&mut harness)?, CommandStatus::Enabled);
        harness.with_root_widget(|host: &mut PickerHost| host.refuse = true);
        assert_eq!(status(&mut harness)?, disabled("the host refuses"));
        on_picker(&mut harness, picker, |picker, ctx| {
            picker.set_items(ctx, "Pick", "<none>", Vec::new())
        })?;
        assert_eq!(status(&mut harness)?, disabled("no row is selected"));
        let plain = Picker::<String>::new();
        let status = harness
            .canopy
            .with_root_view(|ctx| plain.activate_status(ctx))?;
        assert_eq!(status, disabled("the picker has no activation"));
        Ok(())
    }

    #[test]
    fn a_host_can_remove_the_picker_from_its_activation() -> Result<()> {
        let (mut harness, picker) = hosting(true)?;
        on_picker(&mut harness, picker, Picker::activate)?;
        assert_eq!(activated(&mut harness), [activation("/a", "/a")]);
        let gone = harness
            .canopy
            .with_root_view(|ctx| ctx.type_id_of(picker).is_none());
        assert!(gone, "the host removed the picker that activated");
        Ok(())
    }

    #[test]
    fn a_click_selects_an_item_and_a_second_activates_it() -> Result<()> {
        for filtering in [false, true] {
            let (mut harness, picker) = hosting(false)?;
            let list = harness.with_widget(picker, |picker: &mut Picker<String>| picker.list())?;
            if filtering {
                harness.canopy.with_context(list, |ctx| {
                    ctx.with_widget_mut(list, |list: &mut PickerList<String>, ctx| {
                        list.start_filter(ctx)?;
                        list.set_filter(ctx, "/".into())
                    })
                })?;
                harness.render()?;
            }
            let state = |harness: &mut Harness| {
                let activated = activated(harness);
                harness.with_widget(list, |list: &mut PickerList<String>| {
                    (list.selected_name(), list.filter.editing(), activated)
                })
            };
            harness.click_text("/b")?;
            assert_eq!(
                state(&mut harness),
                ("/b".to_owned(), filtering, vec![]),
                "the first click only selects"
            );
            harness.click_text("/b")?;
            assert_eq!(
                state(&mut harness),
                ("/b".to_owned(), filtering, vec![activation("/b", "/b")]),
                "the second click activates, and leaves the filter as it is"
            );
        }
        Ok(())
    }

    #[test]
    fn a_second_click_without_an_activation_posts_nothing() -> Result<()> {
        let mut harness = Harness::builder(Picker::<String>::new())
            .register::<Picker<String>>()
            .size(40, 12)
            .build()?;
        harness.with_root_widget_context(|picker: &mut Picker<String>, ctx| {
            let items = ["/a", "/b"].map(str::to_owned).to_vec();
            picker.set_items(ctx, "Pick", "<none>", items)
        })?;
        harness.render()?;
        for _ in 0..2 {
            harness.click_text("/b")?;
        }
        assert_eq!(harness.canopy.notices(), []);
        on_list(&mut harness, |list, _| {
            assert_eq!(list.selected_key(), Some("/b"));
            Ok(())
        })
    }

    #[test]
    fn a_click_in_a_list_outside_a_picker_only_selects() -> Result<()> {
        let mut harness = Harness::builder(PickerList::<String>::new())
            .register::<Picker<String>>()
            .size(20, 4)
            .build()?;
        harness.with_root_widget_context(|list: &mut PickerList<String>, context| {
            let items = ["one", "two"].map(str::to_owned).to_vec();
            list.set_items(context, "", "", items)
        })?;
        harness.render()?;
        harness.click_text("two")?;
        harness.click_text("two")?;
        let selected = harness.with_root_widget(|list: &mut PickerList<String>| {
            list.selected_key().map(str::to_owned)
        });
        assert_eq!(selected.as_deref(), Some("two"));
        assert!(harness.canopy.notices().is_empty(), "no click failed");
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
        let screen = harness.screen();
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
        let screen = harness.screen();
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
                list.on_intent(crate::CLEAR_INTENT, context)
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
        let down = Intent::Nav(NavIntent::Down);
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
                list.on_key(key::Key::parse_spec("down")?, context)?;
                assert_eq!(list.selected_name(), "jade", "the arrow moves");
                for character in ['j', 'k'] {
                    list.on_key(character.into(), context)?;
                }
                assert_eq!(list.filter(), "jk");
                Ok(())
            })
        })?;
        Ok(())
    }

    #[test]
    fn the_modal_keys_move_a_long_list_and_type_in_its_open_filter() -> Result<()> {
        let (mut harness, _) = hosting(false)?;
        let items: Vec<String> = (0..30).map(|row| format!("Gig j{row}")).collect();
        let items: Vec<&str> = items.iter().map(String::as_str).collect();
        let list = open_with(&mut harness, &items, |request, _| request)?;
        let selected = |harness: &mut Harness| {
            harness.with_widget(list, |list: &mut PickerList<String>| list.selected_name())
        };
        for (key, name) in [('G', "Gig j29"), ('g', "Gig j0"), ('j', "Gig j1")] {
            harness.key(key)?;
            harness.render()?;
            assert_eq!(selected(&mut harness), name, "after {key}");
        }
        harness.key(' ')?;
        harness.render()?;
        assert_ne!(selected(&mut harness), "Gig j1", "Space moves a page down");

        // The rows overflow the view, which `g` could scroll.
        harness.key('/')?;
        for letter in ['G', 'i', 'g', ' ', 'j'] {
            harness.key(letter)?;
            harness.render()?;
        }
        let (filter, shown) = harness.with_widget(list, |list: &mut PickerList<String>| {
            (list.filter(), list.shown_count())
        });
        assert_eq!(filter, "Gig j");
        assert_eq!(shown, 30);
        Ok(())
    }

    #[test]
    fn a_script_moves_the_keys_of_an_open_picker_but_not_its_way_out() -> Result<()> {
        let (mut harness, _) = hosting(false)?;
        let list = open_as_modal(&mut harness)?;
        let press = |harness: &mut Harness, specs: &[&str]| -> Result<usize> {
            press(harness, specs)?;
            Ok(harness.with_root_widget(|host: &mut PickerHost| host.cancels))
        };
        let selected = |harness: &mut Harness| {
            harness.with_widget(list, |list: &mut PickerList<String>| list.selected_name())
        };

        assert_eq!(press(&mut harness, &["q"])?, 0);
        harness.script(r#"canopy.rebind("Escape", { "Escape", "q" }, { group = "picker" })"#)?;
        assert_eq!(press(&mut harness, &["Escape", "q"])?, 2, "both close it");
        harness.script(r#"canopy.rebind("q", "x", { group = "picker" })"#)?;
        assert_eq!(press(&mut harness, &["q"])?, 2);
        assert_eq!(press(&mut harness, &["Escape", "x"])?, 4);

        for (call, expected) in [
            (r#""Escape", "F10""#, "the way out of group picker"),
            (r#""/", "Escape""#, "the way out of a modal"),
        ] {
            let error = harness
                .script(&format!(r#"canopy.rebind({call}, {{ group = "picker" }})"#))
                .expect_err("Escape stays where it is");
            assert!(error.to_string().contains(expected), "{call}: {error}");
        }
        assert_eq!(press(&mut harness, &["Escape"])?, 5);

        harness.script(r#"canopy.rebind("j", "n", { group = "picker" })"#)?;
        press(&mut harness, &["j"])?;
        assert_eq!(selected(&mut harness), "/a");
        press(&mut harness, &["n"])?;
        assert_eq!(selected(&mut harness), "/b");

        // An open filter still takes the moved keys as text.
        assert_eq!(press(&mut harness, &["/", "n", "x"])?, 5);
        let filter = harness.with_widget(list, |list: &mut PickerList<String>| list.filter());
        assert_eq!(filter, "nx");
        Ok(())
    }

    #[test]
    fn only_an_open_filter_accepts_keys() -> Result<()> {
        for (spec, accepts) in [
            ("a", true),
            ("j", true),
            ("enter", true),
            ("esc", true),
            ("backspace", true),
            ("up", true),
            ("pagedown", true),
            ("end", true),
            ("f1", false),
            ("ctrl-a", false),
            ("ctrl-x", false),
            ("alt-x", false),
        ] {
            let key = key::Key::parse_spec(spec).expect("valid key spec");
            let mut harness = picker(&["alpha", "beta"], 40, 12)?;
            for (filtering, expected) in [(false, false), (true, accepts)] {
                if filtering {
                    on_list(&mut harness, PickerList::start_filter)?;
                }
                on_list(&mut harness, |list, context| {
                    assert_eq!(
                        list.accepts_key(key, context),
                        expected,
                        "filtering {filtering}: {spec}"
                    );
                    Ok(())
                })?;
            }
        }
        Ok(())
    }

    #[test]
    fn a_title_without_a_count_shows_that_no_item_matches() -> Result<()> {
        let mut harness = picker(&["alpha", "beta"], 40, 12)?;
        harness.with_root_widget_context(|picker: &mut Picker<String>, context| {
            picker.set_counted(context, false)
        })?;
        for (filter, count) in [
            ("alp", None),
            ("zzz", Some("Bookmarks · 0 of 2")),
            ("", None),
        ] {
            on_list(&mut harness, |list, context| {
                list.set_filter(context, filter.into())
            })?;
            let screen = harness.screen();
            match count {
                Some(count) => assert!(screen.contains(count), "{filter:?}:\n{screen}"),
                None => assert!(!screen.contains('·'), "{filter:?}:\n{screen}"),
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
        let screen = harness.screen();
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

    #[test]
    fn a_pasted_filter_keeps_its_words_apart() -> Result<()> {
        let mut harness = picker(&["/tmp/alpha", "/tmp/beta"], 40, 12)?;
        on_list(&mut harness, PickerList::start_filter)?;
        let paste = Event::Paste("tmp\nbe\tta\u{7}".into());
        harness.canopy.turn(TurnInput::Events(vec![paste]))?;
        harness.render()?;
        assert_eq!(from_list(&mut harness, PickerList::filter), "tmp be ta");
        assert_eq!(from_list(&mut harness, PickerList::shown_count), 1);
        Ok(())
    }

    #[test]
    fn backspace_in_the_filter_takes_a_whole_character() -> Result<()> {
        let mut harness = picker(&["/tmp/alpha", "/tmp/beta"], 40, 12)?;
        on_list(&mut harness, PickerList::start_filter)?;
        let paste = Event::Paste("cafe\u{301}\u{1f469}\u{200d}\u{1f33e}".into());
        harness.canopy.turn(TurnInput::Events(vec![paste]))?;
        for left in ["cafe\u{301}", "caf", "ca"] {
            harness.key(KeyCode::Backspace)?;
            assert_eq!(from_list(&mut harness, PickerList::filter), left);
        }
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
            picker.update_items(context, "Bookmarks", "<none>", items)
        })?;
        on_list(&mut harness, |list, _| {
            assert_eq!(list.filter(), "a", "the filter stays");
            assert_eq!(list.selected_name(), "/tmp/beta", "the selected item stays");
            Ok(())
        })
    }

    #[test]
    fn a_filter_change_follows_the_selected_item() -> Result<()> {
        let mut harness = picker(&["/tmp/a1", "/var/x", "/tmp/a2", "/tmp/b"], 40, 12)?;
        // Move the selection by `step`, then filter by `text`.
        let mut filter = |step: i32, text: &str| -> Result<String> {
            on_list(&mut harness, |list, context| {
                list.select_by(context, step)?;
                list.set_filter(context, text.to_owned())
            })?;
            Ok(from_list(&mut harness, PickerList::selected_name))
        };
        assert_eq!(filter(2, "tmp")?, "/tmp/a2", "the item still shows");
        assert_eq!(filter(0, "")?, "/tmp/a2", "the filter goes");
        assert_eq!(filter(-1, "a")?, "/var/x", "the item still shows");
        assert_eq!(filter(0, "tmp")?, "/tmp/a2", "the next item below");
        assert_eq!(filter(0, "")?, "/tmp/a2");
        assert_eq!(filter(1, "a2")?, "/tmp/a2", "the nearest item above");
        assert_eq!(filter(0, "")?, "/tmp/a2");
        assert_eq!(
            filter(-2, "/x")?,
            "/var/x",
            "from the first, the first match"
        );
        Ok(())
    }

    #[test]
    fn an_update_finds_the_selected_item_by_its_key() -> Result<()> {
        let mut harness = Harness::builder(Picker::<Place>::new())
            .size(40, 12)
            .build()?;
        harness.render()?;
        let first = places(&[(1, "one"), (2, "same"), (3, "same"), (4, "four")]);
        harness.with_root_widget_context(|picker: &mut Picker<Place>, context| {
            picker.set_items(context, "Places", "<none>", first)?;
            let list = picker.list()?;
            context.with_widget_mut(list, |list: &mut PickerList<Place>, context| {
                assert_eq!(list.selected_key(), Some("1"));
                assert!(list.select_key(context, "3")?, "labels can repeat");
                assert!(!list.select_key(context, "same")?, "a label is no key");
                Ok(())
            })
        })?;
        for (items, expected, why) in [
            (
                &[
                    (5, "new"),
                    (1, "one"),
                    (2, "same"),
                    (3, "same"),
                    (4, "four"),
                ][..],
                Some("3"),
                "a row came in above",
            ),
            (
                &[(1, "one"), (3, "renamed"), (2, "same"), (4, "four")],
                Some("3"),
                "the item has another label and another place",
            ),
            (
                &[(1, "one"), (4, "four"), (2, "same")],
                Some("2"),
                "the next row below",
            ),
            (
                &[(1, "one"), (4, "four")],
                Some("4"),
                "the nearest row above",
            ),
            (&[], None, "no items"),
            (&[(7, "seven"), (8, "eight")], Some("7"), "the first item"),
        ] {
            let items = places(items);
            let key = harness.with_root_widget_context(|picker: &mut Picker<Place>, context| {
                picker.update_items(context, "Places", "<none>", items)?;
                picker.selected_key(context)
            })?;
            assert_eq!(key.as_deref(), expected, "{why}");
        }
        Ok(())
    }

    #[test]
    fn a_frame_names_the_list_by_its_title_and_the_selection_by_its_key() -> Result<()> {
        let mut harness = Harness::builder(Picker::<Place>::new())
            .size(40, 12)
            .build()?;
        let role = WidgetSemantics {
            role: Some("picker".into()),
            ..WidgetSemantics::default()
        };
        assert_eq!(published(&mut harness, "picker")?, role, "no items yet");

        let list = harness.with_root_widget_context(|picker: &mut Picker<Place>, context| {
            let items = places(&[(1, "same"), (2, "same")]);
            picker.set_items(context, "Places", "<none>", items)?;
            picker.list()
        })?;
        let titled = WidgetSemantics {
            label: Some("Places".into()),
            ..role
        };
        assert_eq!(
            published(&mut harness, "picker")?,
            WidgetSemantics {
                value: Some("same".into()),
                selected_keys: vec!["1".to_arg_value()],
                ..titled.clone()
            },
            "the title leaves out the count"
        );
        assert!(harness.tbuf().contains_text("Places · 2"));

        // Filter the items by `text`, and move the selection down.
        let filter = |harness: &mut Harness, text: &str| {
            harness.canopy.with_context(list, |context| {
                context.with_widget_mut(list, |list: &mut PickerList<Place>, context| {
                    list.set_filter(context, text.to_owned())?;
                    list.select_by(context, 1)
                })
            })
        };
        filter(&mut harness, "same")?;
        assert_eq!(
            published(&mut harness, "picker")?.selected_keys,
            ["2".to_arg_value()],
            "a key names one of two equal labels"
        );
        filter(&mut harness, "other")?;
        assert_eq!(published(&mut harness, "picker")?, titled, "no match");
        Ok(())
    }

    #[test]
    fn a_host_can_compute_the_placeholder() -> Result<()> {
        let mut harness = picker(&[], 40, 12)?;
        assert!(harness.tbuf().contains_text("<no bookmarks>"));
        for (update, text) in [(false, "<none in /tmp>"), (true, "<none in /var>")] {
            let placeholder = text.to_owned();
            harness.with_root_widget_context(|picker: &mut Picker<String>, context| {
                if update {
                    picker.update_items(context, "Bookmarks", placeholder, Vec::new())
                } else {
                    picker.set_items(context, "Bookmarks", placeholder, Vec::new())
                }
            })?;
            harness.render()?;
            assert!(harness.tbuf().contains_text(text), "{}", harness.screen());
        }
        Ok(())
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
        let foreground = |text| harness.tbuf().style_of(text).expect("the row renders").fg;
        assert_ne!(
            foreground("xmuted"),
            foreground("zplain"),
            "a muted row stands apart from a plain one"
        );
        Ok(())
    }

    /// An item in styled spans.
    struct Styled {
        /// Label.
        label: String,
        /// The spans, each styled by its role.
        spans: Vec<Span<'static>>,
        /// Whether the item shows muted.
        muted: bool,
    }

    impl Styled {
        /// Builds an item of spans, each a role and its text.
        fn new(spans: &[(&'static str, &'static str)], muted: bool) -> Self {
            Self {
                label: spans.iter().map(|(_, text)| *text).collect(),
                spans: spans
                    .iter()
                    .map(|(role, text)| Span::new(*role, *text))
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

        fn spans(&self) -> &[Span<'_>] {
            &self.spans
        }
    }

    #[test]
    fn a_cut_row_keeps_the_roles_of_its_spans_up_to_the_cut() -> Result<()> {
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
            assert_eq!(
                colors('…'),
                [Color::Green],
                "{truncate:?}: the marker takes the style of the span beside it"
            );
            let green = colors('G');
            assert!(!green.is_empty(), "{truncate:?}");
            assert!(
                green.iter().all(|color| *color == Color::Green),
                "{truncate:?}: a cut span keeps its role"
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
    fn spans_take_their_role_beneath_the_style_of_the_row() -> Result<()> {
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
        let colors = |text: &str| {
            let style = harness.tbuf().style_of(text).expect("the row renders");
            (style.fg, style.bg)
        };
        assert_eq!(colors("Q").0, Color::Red, "a span takes its role");
        assert_eq!(
            colors("Q").1,
            colors("b").1,
            "a span keeps the ground of its row"
        );
        assert_eq!(
            colors("W"),
            colors("c"),
            "a muted row mutes a span without a rule"
        );
        assert_eq!(
            colors("K").0,
            Color::Green,
            "a rule under `muted` keeps its colour"
        );
        Ok(())
    }

    #[test]
    fn spans_that_do_not_join_to_the_label_do_not_show() -> Result<()> {
        use canopy::style::Color;

        let mut harness = Harness::builder(Picker::<Styled>::new())
            .configure(|setup| {
                setup.widget_styles(|_, rules| {
                    rules.fg("text/tag", Color::Red).apply();
                });
                Ok(())
            })
            .size(40, 12)
            .build()?;
        harness.render()?;
        let mut stale = Styled::new(&[("tag", "stale")], false);
        stale.label = "fresh".to_owned();
        // The first row takes the selection.
        let items = ["one", "two"].map(|text| Styled::new(&[("", text)], false));
        let items = items.into_iter().chain([stale]).collect();
        harness.with_root_widget_context(|picker: &mut Picker<Styled>, context| {
            picker.set_items(context, "Entries", "<none>", items)
        })?;
        harness.render()?;
        assert!(!harness.tbuf().contains_text("stale"));
        assert_eq!(
            harness.tbuf().style_of("fresh"),
            harness.tbuf().style_of("two"),
            "the label shows as one span in the style of the row"
        );
        assert!(harness.tbuf().contains_text("fresh"));
        Ok(())
    }

    #[test]
    fn the_search_and_the_list_trade_emphasis() -> Result<()> {
        let mut harness = picker(&["/tmp/alpha", "/tmp/beta"], 40, 12)?;
        on_list(&mut harness, PickerList::start_filter)?;
        // "alpha" is the selected row, and "beta" is not.
        let ground = |harness: &Harness, text: &str| {
            let style = harness.tbuf().style_of(text).expect("the row renders");
            style.bg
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
            ground(&harness, "beta"),
            "the field does not share the ground the rows sit on"
        );
        let searching = ground(&harness, "alpha");

        commit(&mut harness)?;
        assert!(
            caret(&harness).is_none(),
            "a search that has been given drops its caret"
        );
        assert_ne!(
            ground(&harness, "alpha"),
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

    #[test]
    fn removing_an_item_moves_to_the_one_below_past_an_equal_key() -> Result<()> {
        let mut harness = picker(&["/a", "/b", "/a", "/c", "/a"], 40, 12)?;
        on_list(&mut harness, |list, context| list.select_by(context, 2))?;
        for (left, selected) in [
            (&["/a", "/b", "/c", "/a"][..], 2),
            (&["/a", "/b", "/a"], 2),
            // No item is below the last one.
            (&["/a", "/b"], 1),
            (&["/a"], 0),
        ] {
            on_list(&mut harness, PickerList::remove_selected)?;
            let state = from_list(&mut harness, |list| {
                (list.items.clone(), list.selected_item())
            });
            assert_eq!(
                state,
                (
                    left.iter().map(ToString::to_string).collect(),
                    Some(selected)
                )
            );
        }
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
                .with_root_view(|context| context.focused_within(overlay))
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
            Some(list.into()),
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
    fn a_list_that_gets_shorter_shows_its_selection() -> Result<()> {
        let items: Vec<String> = (0..40).map(|row| format!("entry-{row:02}")).collect();
        let borrowed: Vec<&str> = items.iter().map(String::as_str).collect();
        let mut harness = picker(&borrowed, 40, 20)?;
        on_list(&mut harness, |list, context| list.select_by(context, 12))?;
        assert!(harness.tbuf().contains_text("entry-12"));
        harness.canopy.set_screen_size(Size::new(40, 10))?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("entry-12"));
        Ok(())
    }

    #[test]
    fn new_items_stay_where_the_user_scrolled() -> Result<()> {
        let items: Vec<String> = (0..40).map(|row| format!("entry-{row:02}")).collect();
        let borrowed: Vec<&str> = items.iter().map(String::as_str).collect();
        let mut harness = picker(&borrowed, 40, 20)?;
        harness.with_root_widget_context(|picker: &mut Picker<String>, context| {
            picker.set_items(context, "Bookmarks", "<no bookmarks>", items.clone())
        })?;
        harness.render()?;
        on_list(&mut harness, |_, context| {
            context.scroll(ScrollOp::Bottom);
            Ok(())
        })?;
        assert!(harness.tbuf().contains_text("entry-39"));
        harness.canopy.set_screen_size(Size::new(40, 10))?;
        harness.render()?;
        assert!(!harness.tbuf().contains_text("entry-00"));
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

        fn key(&self) -> String {
            format!("{}/{}", self.group, self.label)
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
        let at = |text: &str| harness.locate(text).expect("the text renders").tl;
        let (fh, editor, canopy) = (at("~/fh"), at("editor"), at("~/canopy"));
        assert_eq!(editor.y, fh.y + 2, "the group's items follow its heading");
        assert_eq!(canopy.y, editor.y + 1, "the next group's heading follows");
        assert_eq!(
            editor.x as usize,
            fh.x as usize + GROUP_INDENT.len(),
            "an item sits in from its heading"
        );
        assert!(
            harness.tbuf().contains_text("Terminals · 3"),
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
    fn a_click_on_a_heading_does_nothing() -> Result<()> {
        let mut harness = grouped(&[("~/fh", "terminal"), ("~/canopy", "editor")], 12)?;
        for heading in ["~/canopy", "~/fh"] {
            harness.click_text(heading)?;
            assert_eq!(grouped_selection(&mut harness)?, "~/fh/terminal");
        }
        harness.click_text("editor")?;
        assert_eq!(grouped_selection(&mut harness)?, "~/canopy/editor");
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
            harness.screen()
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
    fn an_item_selects_by_its_key_under_a_filter() -> Result<()> {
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
            list.select_key(context, "~/canopy/terminal")
        })?;
        assert!(selected);
        assert_eq!(grouped_selection(&mut harness)?, "~/canopy/terminal");
        let selected = on_grouped(&mut harness, |list, context| {
            list.select_key(context, "~/fh/editor")
        })?;
        assert!(!selected, "the filter hides the editor");
        assert_eq!(grouped_selection(&mut harness)?, "~/canopy/terminal");
        Ok(())
    }
}
