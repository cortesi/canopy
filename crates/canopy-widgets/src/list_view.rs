//! Widget-based list container.
//!
//! A typed list container where items are actual widgets in the tree.
//! Items participate in focus management and can be composed from other
//! widgets.

use std::{collections::HashSet, hash::Hash};

use canopy::{
    Context, EventOutcome, NodeId, Register, Setup, TypedId, ViewContext, Widget,
    commands::{ArgValue, Callback, CommandStatus, ToArgValue},
    derive_commands,
    error::{Error, Result},
    geom::{Line, PointI32, Size},
    input::{Event, FrameworkBindingGroup, Intent, NavIntent, mouse},
    layout::{
        CanvasContext, Edges, Layout, MeasureConstraints, MeasureOverflow, Measurement, RevealAlign,
    },
    render::Render,
    runtime::WidgetSemantics,
    text,
};

use crate::{keyed::KeyedChildren, rows::is_vertical};

/// List selection indicator configuration.
struct SelectionIndicator {
    /// Style path for the indicator.
    style: String,
    /// Indicator text.
    text: String,
    /// Indicator width in cells.
    width: u32,
    /// Indicator repeat behavior.
    repeat: bool,
}

/// Default drag threshold in cells before cancelling activation.
const DEFAULT_ACTIVATE_DRAG_THRESHOLD: u32 = 4;

/// Pending activation state for list row clicks.
#[derive(Debug, Clone, Copy)]
struct PendingActivate<K> {
    /// Stable key of the pressed row.
    key: K,
    /// Pointer origin when the press began.
    origin: PointI32,
    /// Whether the drag threshold was exceeded.
    dragged: bool,
}

/// Monotonic key for list items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AutoKey(u64);

impl ToArgValue for AutoKey {
    fn to_arg_value(self) -> ArgValue {
        self.0.to_arg_value()
    }
}

/// Trait for widgets that can be selected in a list.
///
/// Items in a `List` must implement this trait so the list can manage
/// their selection state. Selection is independent of focus - an item
/// remains selected even when the list loses focus.
pub trait Selectable: Widget {
    /// Set the selection state of this item.
    fn set_selected(&mut self, selected: bool);

    /// Set the checked state of this item.
    ///
    /// Only a list with checks enabled calls this. A row that never shows a
    /// check keeps the default no-op.
    fn set_checked(&mut self, _checked: bool) {}
}

/// A typed list container for widget items.
///
/// List items are actual widgets in the tree, enabling composition and focus
/// management. The list arranges items vertically and supports scrolling.
///
/// Items must implement the [`Selectable`] trait so the list can manage their
/// selection state independently of focus.
///
/// While the list has the focus, its selected item holds it. A list without
/// items holds it itself, so the keys that are bound on its path still work,
/// and the first item that arrives takes it. A list that does not have the
/// focus takes none when its items change or when its selection moves, so a
/// host can move the selection from elsewhere, and also under a modal. When the
/// modal closes and gives the focus back to the list, the item that is selected
/// then gets it. A click on a row gives the list the focus.
///
/// This holds also for items that refuse the focus. The empty list takes it,
/// so a key on its path, such as one that adds an item, works. Once such an
/// item arrives, neither it nor the list keeps the focus, which moves on to
/// another node. A host whose items refuse the focus binds the keys of the list
/// on a node around it that takes the focus.
///
/// A host that acts on a row sets [`List::with_on_activate`]. A click on a row
/// activates it, and so does [`List::activate`], which Enter runs in a modal
/// that admits [`List::BINDINGS`].
pub struct List<W: Selectable, K: Eq + Hash + Clone + ToArgValue + 'static = AutoKey> {
    /// Keyed list items in order.
    items: KeyedChildren<K, W>,
    /// Next monotonic key to assign.
    next_key: u64,
    /// Stable key of the selected item.
    selected: Option<K>,
    /// Checked item keys, absent until checks are enabled.
    checks: Option<HashSet<K>>,
    /// Optional list-level selection indicator.
    selection_indicator: Option<SelectionIndicator>,
    /// Takes the key of an activated row.
    on_activate: Option<Callback<K>>,
    /// Pending activation state while handling clicks.
    pending_activate: Option<PendingActivate<K>>,
    /// Optional semantic label for the collection.
    label: Option<String>,
}

impl<W: Selectable, K: Eq + Hash + Clone + ToArgValue + 'static> Default for List<W, K> {
    fn default() -> Self {
        Self::new()
    }
}

#[derive_commands]
impl<W: Selectable, K: Eq + Hash + Clone + ToArgValue + 'static> List<W, K> {
    /// The framework group a modal that holds a list admits for it.
    ///
    /// The arrows, `j` and `k`, the page keys and Space, Home and `g`, and End
    /// and `G` offer the navigation intents, which the list answers by moving
    /// its selection. Enter runs [`List::activate`], after the widget. A host
    /// with an Enter of its own admits its group before this one. The list's
    /// [`Register`] implementation installs it.
    pub const BINDINGS: FrameworkBindingGroup = FrameworkBindingGroup::new("list");

    /// Construct an empty list.
    pub fn new() -> Self {
        Self {
            items: KeyedChildren::new(),
            next_key: 0,
            selected: None,
            checks: None,
            selection_indicator: None,
            on_activate: None,
            pending_activate: None,
            label: None,
        }
    }

    /// Set the semantic label of the collection.
    #[must_use]
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Enable multi-select checks.
    ///
    /// Checked keys are independent of the selected row. The row widget
    /// learns its state through [`Selectable::set_checked`] when the list
    /// reconciles it or its check changes.
    #[must_use]
    pub fn with_checks(mut self) -> Self {
        self.checks = Some(HashSet::new());
        self
    }

    /// Return whether this list tracks checks.
    #[must_use]
    pub fn checks_enabled(&self) -> bool {
        self.checks.is_some()
    }

    /// Return whether `key` is checked.
    #[must_use]
    pub fn is_checked(&self, key: &K) -> bool {
        self.checks
            .as_ref()
            .is_some_and(|checks| checks.contains(key))
    }

    /// Return the checked keys in display order.
    #[must_use]
    pub fn checked_keys(&self) -> Vec<&K> {
        let Some(checks) = self.checks.as_ref() else {
            return Vec::new();
        };
        self.items
            .keys()
            .iter()
            .filter(|key| checks.contains(*key))
            .collect()
    }

    /// Return the number of checked keys.
    #[must_use]
    pub fn checked_len(&self) -> usize {
        self.checks.as_ref().map_or(0, HashSet::len)
    }

    /// Check or uncheck `key`, updating its row widget.
    ///
    /// Fails for a key that is not in the list. A list without checks ignores
    /// the call for any other key.
    pub fn set_checked(&mut self, ctx: &mut dyn Context, key: &K, checked: bool) -> Result<()> {
        let Some(id) = self.items.id_for(key) else {
            return Err(Error::Invalid("list check key is absent".into()));
        };
        let Some(checks) = self.checks.as_mut() else {
            return Ok(());
        };
        let changed = if checked {
            checks.insert(key.clone())
        } else {
            checks.remove(key)
        };
        if !changed {
            return Ok(());
        }
        ctx.update(id, |widget: &mut W| widget.set_checked(checked))?;
        debug_assert!(self.checks_invariant_holds());
        Ok(())
    }

    /// Build a list with a list-level selection indicator.
    /// Repeat controls whether the indicator renders on every visible line.
    #[must_use]
    pub fn with_selection_indicator(
        mut self,
        style: impl Into<String>,
        text: impl Into<String>,
        repeat: bool,
    ) -> Self {
        let text = text.into();
        let width = indicator_width(&text);
        self.selection_indicator = Some(SelectionIndicator {
            style: style.into(),
            text,
            width,
            repeat,
        });
        self
    }

    /// Post the key of a row to `callback` each time a press and a release on
    /// that row, or [`List::activate`], activates it.
    ///
    /// The key names the row that was activated, also when the rows change
    /// before the callback runs. The host does nothing for a key that is gone.
    #[must_use]
    pub fn with_on_activate(mut self, callback: Callback<K>) -> Self {
        self.set_on_activate(callback);
        self
    }

    /// Replace what [`List::with_on_activate`] sets.
    pub fn set_on_activate(&mut self, callback: Callback<K>) {
        self.on_activate = Some(callback);
    }

    /// Returns true if the list is empty.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Returns the number of items in the list.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Borrow the stable keys in display order.
    pub fn keys(&self) -> &[K] {
        self.items.keys()
    }

    /// Returns the typed ID of the item at the given index.
    pub fn item(&self, index: usize) -> Option<TypedId<W>> {
        self.items.id_at(index)
    }

    /// Returns the currently selected index.
    pub fn selected_index(&self) -> Option<usize> {
        self.selected
            .as_ref()
            .and_then(|key| self.items.keys().iter().position(|item| item == key))
    }

    /// Returns the typed ID of the currently selected item.
    pub fn selected_item(&self) -> Option<TypedId<W>> {
        self.selected
            .as_ref()
            .and_then(|key| self.items.id_for(key))
    }

    /// Return the stable key of the selected row.
    pub fn selected_key(&self) -> Option<&K> {
        self.selected.as_ref()
    }

    /// Return the widget for a domain key.
    #[cfg(test)]
    pub(crate) fn item_for_key(&self, key: &K) -> Option<TypedId<W>> {
        self.items.id_for(key)
    }

    /// Select a domain key, returning an error when it is absent. See
    /// [`List::select`].
    pub fn select_key(&mut self, ctx: &mut dyn Context, key: &K) -> Result<()> {
        let index = self
            .items
            .keys()
            .iter()
            .position(|item| item == key)
            .ok_or_else(|| Error::Invalid("list selection key is absent".into()))?;
        self.select(ctx, index)
    }

    /// Reconcile domain keys while retaining widgets and selection for
    /// surviving keys.
    ///
    /// Duplicate keys fail before callbacks run. Updates have the same
    /// structural rollback boundary as [`KeyedChildren::reconcile`]. If
    /// selection is removed, the next surviving old neighbor wins, then the
    /// previous neighbor, and then the first row. So a list with rows always
    /// has a selected row.
    pub fn reconcile<I, C, U>(
        &mut self,
        ctx: &mut dyn Context,
        desired: I,
        create: C,
        mut update: U,
    ) -> Result<Vec<TypedId<W>>>
    where
        I: IntoIterator<Item = K>,
        C: FnMut(&K) -> Result<W>,
        U: FnMut(&K, TypedId<W>, &mut dyn Context) -> Result<()>,
    {
        let desired: Vec<K> = desired.into_iter().collect();
        let keys: HashSet<&K> = desired.iter().collect();
        if keys.len() != desired.len() {
            return Err(Error::Invalid("duplicate list key".into()));
        }
        let selected = self.selection_after_reconcile(&desired, &keys);
        let selection_changed = selected != self.selected;
        let had_focus = ctx.is_on_focus_path(ctx.node_id());
        let previous_focus = ctx.focused_node();
        let checks = self.checks.as_ref();
        let desired_checks = checks.map(|_| desired.iter().cloned().collect::<HashSet<K>>());
        let ordered = self.items.reconcile(ctx, desired, create, |key, id, ctx| {
            update(key, id, ctx)?;
            ctx.update(id, |widget: &mut W| {
                widget.set_selected(selected.as_ref() == Some(key));
                if let Some(checks) = checks {
                    widget.set_checked(checks.contains(key));
                }
            })
        })?;
        self.selected = selected;
        if let Some(checks) = self.checks.as_mut()
            && let Some(desired) = &desired_checks
        {
            checks.retain(|key| desired.contains(key));
            debug_assert!(self.checks_invariant_holds());
        }
        if self
            .pending_activate
            .as_ref()
            .is_some_and(|pending| self.items.id_for(&pending.key).is_none())
        {
            self.pending_activate = None;
            ctx.release_mouse()?;
        }
        if had_focus && self.items.is_empty() {
            ctx.set_focus(ctx.node_id())?;
        } else if selection_changed && had_focus {
            self.focus_selected(ctx)?;
        } else if let Some(focus) = previous_focus
            && ctx.is_attached(focus)
        {
            ctx.set_focus(focus)?;
        }
        Ok(ordered)
    }

    /// Choose a surviving selection using the previous row order. `keys` holds
    /// the keys in `desired`.
    fn selection_after_reconcile(&self, desired: &[K], keys: &HashSet<&K>) -> Option<K> {
        let kept = self.selected_index().and_then(|selected| {
            let (above, below) = self.items.keys().split_at(selected);
            below
                .iter()
                .chain(above.iter().rev())
                .find(|key| keys.contains(key))
        });
        kept.or_else(|| desired.first()).cloned()
    }

    /// Remove the item at the specified index.
    pub(crate) fn remove(&mut self, ctx: &mut dyn Context, index: usize) -> Result<bool> {
        let mut desired = self.items.keys().to_vec();
        if index >= desired.len() {
            return Ok(false);
        }
        desired.remove(index);
        self.reconcile_order(ctx, desired)?;
        Ok(true)
    }

    /// Clear all items from the list.
    #[command(ignore_result)]
    pub fn clear(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.reconcile_order(ctx, Vec::new())?;
        Ok(())
    }

    /// Delete the currently selected item. The command is disabled while no row
    /// is selected.
    #[command(ignore_result, enabled = "selection_status")]
    pub fn delete_selected(&mut self, ctx: &mut dyn Context) -> Result<bool> {
        match self.selected_index() {
            Some(sel) => self.remove(ctx, sel),
            None => Ok(false),
        }
    }

    /// Toggle the checked state of the selected row.
    ///
    /// Returns the new state, or false when the list has no selection. The
    /// command is disabled then, and for a list without checks.
    #[command(ignore_result, enabled = "toggle_status")]
    pub fn toggle(&mut self, ctx: &mut dyn Context) -> Result<bool> {
        if self.checks.is_none() {
            return Ok(false);
        }
        let Some(key) = self.selected.clone() else {
            return Ok(false);
        };
        let checked = !self.is_checked(&key);
        self.set_checked(ctx, &key, checked)?;
        Ok(checked)
    }

    /// Report whether a row is selected.
    fn selection_status(&self, _ctx: &dyn ViewContext) -> Result<CommandStatus> {
        Ok(if self.selected.is_some() {
            CommandStatus::Enabled
        } else {
            CommandStatus::Disabled("no row is selected".into())
        })
    }

    /// Report whether the list has checks.
    fn checks_status(&self, _ctx: &dyn ViewContext) -> Result<CommandStatus> {
        Ok(if self.checks.is_some() {
            CommandStatus::Enabled
        } else {
            CommandStatus::Disabled("the list has no checks".into())
        })
    }

    /// Report whether the list has checks, and a selected row.
    fn toggle_status(&self, ctx: &dyn ViewContext) -> Result<CommandStatus> {
        match self.checks_status(ctx)? {
            CommandStatus::Enabled => self.selection_status(ctx),
            disabled => Ok(disabled),
        }
    }

    /// Check every row. The command is disabled for a list without checks.
    #[command(enabled = "checks_status")]
    pub fn check_all(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.set_all_checks(ctx, true)
    }

    /// Uncheck every row. The command is disabled for a list without checks.
    #[command(enabled = "checks_status")]
    pub fn clear_checks(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.set_all_checks(ctx, false)
    }

    /// Check or uncheck every row, when the list has checks.
    fn set_all_checks(&mut self, ctx: &mut dyn Context, checked: bool) -> Result<()> {
        if self.checks.is_none() {
            return Ok(());
        }
        self.checks = Some(if checked {
            self.items.keys().iter().cloned().collect()
        } else {
            HashSet::new()
        });
        for id in self.items.iter_ids() {
            ctx.update(id, |widget: &mut W| widget.set_checked(checked))?;
        }
        Ok(())
    }

    /// Select the item at `index`, clamped to the last item. While the list has
    /// the focus, the item takes it.
    ///
    /// The call does not scroll the item into view itself, but a focus that
    /// moves does. An empty list is a no-op.
    pub fn select(&mut self, ctx: &mut dyn Context, index: usize) -> Result<()> {
        if self.items.is_empty() {
            return Ok(());
        }
        self.update_selection(ctx, index.min(self.items.len() - 1))
    }

    /// Select the item at `index`, which is in bounds, managing item
    /// selection states.
    fn update_selection(&mut self, ctx: &mut dyn Context, index: usize) -> Result<()> {
        let old_id = self.selected_item();
        let new_id = self
            .item(index)
            .ok_or_else(|| Error::Internal("new list selection points at a missing item".into()))?;
        if old_id != Some(new_id) {
            if let Some(old_id) = old_id {
                ctx.update(old_id, |w: &mut W| w.set_selected(false))?;
            }
            ctx.update(new_id, |w: &mut W| w.set_selected(true))?;
        }

        self.selected = Some(self.items.keys()[index].clone());
        debug_assert!(self.selection_invariant_holds());
        if old_id != Some(new_id) {
            self.keep_focus_on_selected(ctx)?;
        }
        Ok(())
    }

    /// Return whether the stored selection points at a live list item.
    fn selection_invariant_holds(&self) -> bool {
        self.selected
            .as_ref()
            .is_none_or(|key| self.items.id_for(key).is_some())
    }

    /// Return whether every checked key points at a live list item.
    fn checks_invariant_holds(&self) -> bool {
        self.checks
            .as_ref()
            .is_none_or(|checks| checks.iter().all(|key| self.items.id_for(key).is_some()))
    }

    /// Select an item by index and scroll it into view. While the list has the
    /// focus, the item takes it.
    ///
    /// The index is clamped to the last item. An empty list is a no-op.
    fn select_and_reveal(&mut self, c: &mut dyn Context, index: usize) -> Result<()> {
        self.select(c, index)?;
        self.keep_focus_on_selected(c)?;
        if let Some(item) = self.selected_item() {
            c.reveal_node(item, RevealAlign::Nearest)?;
        }
        Ok(())
    }

    /// Move selection to the first item.
    #[command]
    pub fn select_first(&mut self, c: &mut dyn Context) -> Result<()> {
        self.select_and_reveal(c, 0)
    }

    /// Move selection to the last item.
    #[command]
    pub fn select_last(&mut self, c: &mut dyn Context) -> Result<()> {
        self.select_and_reveal(c, self.items.len().saturating_sub(1))
    }

    /// Move selection by a signed offset.
    #[command]
    pub fn select_by(&mut self, c: &mut dyn Context, delta: i32) -> Result<()> {
        let next = self
            .selected_index()
            .unwrap_or(0)
            .saturating_add_signed(delta as isize);
        self.select_and_reveal(c, next)
    }

    /// Activate the selected row: post its key to the host of the list.
    #[command(enabled = "activate_status")]
    pub fn activate(&mut self, c: &mut dyn Context) -> Result<()> {
        match self.selected.clone() {
            Some(key) => self.post_activate(c, key),
            None => Ok(()),
        }
    }

    /// Report the status of the host's command for the selected row as that of
    /// `activate`, or why the list cannot post it.
    fn activate_status(&self, ctx: &dyn ViewContext) -> Result<CommandStatus> {
        let disabled = |reason: &str| Ok(CommandStatus::Disabled(reason.into()));
        let Some(callback) = self.on_activate.as_ref() else {
            return disabled("the list has no activation");
        };
        if !ctx.is_attached(ctx.node_id()) {
            return disabled("the list is detached");
        }
        match self.selected.clone() {
            Some(key) => ctx.command_status(&callback.call(key)),
            None => disabled("no row is selected"),
        }
    }

    /// Handle a mouse click within the list.
    fn handle_click(&mut self, c: &mut dyn Context, event: mouse::MouseEvent) -> Result<bool> {
        // A press ends when the list loses the mouse, as to a modal that opens.
        if !c.has_mouse_capture() {
            self.pending_activate = None;
        }
        match event.action {
            mouse::Action::Down if event.button == mouse::Button::Left => {
                let Some(index) = self.index_at_location(c, event.location) else {
                    return Ok(false);
                };
                self.select_and_reveal(c, index)?;
                self.focus_selected(c)?;
                if self.on_activate.is_some() {
                    self.pending_activate = Some(PendingActivate {
                        key: self.items.keys()[index].clone(),
                        origin: event.location,
                        dragged: false,
                    });
                    c.capture_mouse()?;
                }
                Ok(true)
            }
            mouse::Action::Drag if event.button == mouse::Button::Left => {
                if let Some(pending) = self.pending_activate.as_mut()
                    && self.on_activate.is_some()
                {
                    if drag_exceeded(
                        pending.origin,
                        event.location,
                        DEFAULT_ACTIVATE_DRAG_THRESHOLD,
                    ) {
                        pending.dragged = true;
                    }
                    return Ok(true);
                }
                Ok(false)
            }
            mouse::Action::Up if event.button == mouse::Button::Left => {
                let pending = self.pending_activate.take();
                if let Some(pending) = pending {
                    c.release_mouse()?;
                    if !pending.dragged
                        && let Some(index) = self.index_at_location(c, event.location)
                        && self.items.keys().get(index) == Some(&pending.key)
                    {
                        self.post_activate(c, pending.key)?;
                    }
                    return Ok(true);
                }
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    /// Give the selected item the focus that the list has. Under a modal that
    /// gives the focus back to the list, the item gets it as the modal closes.
    fn keep_focus_on_selected(&self, c: &mut dyn Context) -> Result<()> {
        if let Some(item) = self.selected_item()
            && c.keeps_focus(c.node_id())
        {
            c.focus_when_admitted(item)?;
        }
        Ok(())
    }

    /// Set focus on the currently selected item.
    fn focus_selected(&self, c: &mut dyn Context) -> Result<()> {
        if let Some(id) = self.selected_item()
            && c.is_attached(id)
        {
            c.set_focus(id)?;
        }
        Ok(())
    }

    /// Post the key of an activated row, when the host takes it.
    fn post_activate(&self, c: &mut dyn Context, key: K) -> Result<()> {
        match self.on_activate.as_ref() {
            Some(callback) => c.post(&callback.call(key)),
            None => Ok(()),
        }
    }

    /// Move selection by pages, each the height of the view, and stop at both
    /// ends.
    ///
    /// A page down passes at least one row, also when the selected row is
    /// taller than the view. Zero is a no-op.
    /// @param delta Pages to move. Positive moves down and negative moves up.
    #[command]
    pub fn page(&mut self, c: &mut dyn Context, delta: i32) -> Result<()> {
        let height = c.view().view_rect().h;
        if delta == 0 || height == 0 || self.items.is_empty() {
            return Ok(());
        }
        let metrics = self.item_metrics(c);
        let last = self.items.len() - 1;
        let selected = self.selected_index().unwrap_or(0).min(last);
        let Some((start, _height)) = metrics.get(selected).copied() else {
            return Ok(());
        };

        let span = height.saturating_mul(delta.unsigned_abs());
        // Keyboard paging clamps at the last row; mouse hit testing does not.
        let row_at = |y| Self::index_at_y(&metrics, y).unwrap_or(last);
        let target = if delta > 0 {
            row_at(start.saturating_add(span)).max(selected + 1)
        } else {
            row_at(start.saturating_sub(span))
        };
        self.select_and_reveal(c, target)
    }

    /// Find the item index at a viewport-local location.
    fn index_at_location(&self, c: &dyn Context, location: PointI32) -> Option<usize> {
        let content = c.view().content_point(location)?;
        let metrics = self.item_metrics(c);
        Self::index_at_y(&metrics, content.y)
    }

    /// Build (start_y, height) tuples for each item, one per keyed child.
    ///
    /// An item that has not been laid out yet counts as one row high.
    fn item_metrics(&self, c: &dyn ViewContext) -> Vec<(u32, u32)> {
        let mut metrics = Vec::with_capacity(self.items.len());
        let mut y_offset = 0u32;

        for id in self.items.iter_ids() {
            let height = c.view_of(id).map(|v| v.outer.h).unwrap_or(1);
            metrics.push((y_offset, height));
            y_offset = y_offset.saturating_add(height);
        }

        metrics
    }

    /// Find the item index covering a y coordinate.
    fn index_at_y(metrics: &[(u32, u32)], y: u32) -> Option<usize> {
        metrics
            .iter()
            .position(|(start, height)| *start <= y && y < start.saturating_add(*height))
    }
    /// Reconcile the list order without creating new widgets.
    fn reconcile_order(
        &mut self,
        ctx: &mut dyn Context,
        desired: Vec<K>,
    ) -> Result<Vec<TypedId<W>>> {
        self.reconcile(
            ctx,
            desired,
            |_| {
                Err(Error::Internal(
                    "list reconcile requested a missing widget".into(),
                ))
            },
            |_, _, _| Ok(()),
        )
    }
}

impl<W: Selectable> List<W, AutoKey> {
    /// Append a widget with a fresh automatic key.
    ///
    /// Each call passes over every row of the list. A host that adds many rows
    /// at once gives them keys of its own and calls [`List::reconcile`].
    pub fn append(&mut self, ctx: &mut dyn Context, widget: W) -> Result<TypedId<W>> {
        self.insert(ctx, self.len(), widget)
    }

    /// Insert a widget with a fresh automatic key at the clamped index.
    pub fn insert(&mut self, ctx: &mut dyn Context, index: usize, widget: W) -> Result<TypedId<W>> {
        let index = index.min(self.len());
        let key = AutoKey(self.next_key);
        self.next_key = self
            .next_key
            .checked_add(1)
            .ok_or_else(|| Error::Internal("list automatic keys exhausted".into()))?;
        let mut desired = self.items.keys().to_vec();
        desired.insert(index, key);
        let mut widget = Some(widget);
        let ordered = self.reconcile(
            ctx,
            desired,
            |_| {
                widget
                    .take()
                    .ok_or_else(|| Error::Internal("list widget already consumed".into()))
            },
            |_, _, _| Ok(()),
        )?;
        Ok(ordered[index])
    }
}

impl<W: Selectable + 'static, K: Eq + Hash + Clone + ToArgValue + 'static> Register for List<W, K> {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        // Enter runs after the widgets, so a row that takes it keeps it.
        setup
            .keys(Self::BINDINGS, "**/list/**/")
            .nav("row")
            .key("Enter", "Activate the row", Self::call_activate())
            .bind()
    }
}

impl<W: Selectable + 'static, K: Eq + Hash + Clone + ToArgValue + 'static> Widget for List<W, K> {
    fn accepts_intent(&self, intent: Intent, _ctx: &dyn ViewContext) -> bool {
        !self.items.is_empty() && intent.nav().is_some_and(is_vertical)
    }

    fn on_intent(&mut self, intent: Intent, ctx: &mut dyn Context) -> Result<()> {
        match intent.nav() {
            Some(NavIntent::Up) => self.select_by(ctx, -1),
            Some(NavIntent::Down) => self.select_by(ctx, 1),
            Some(NavIntent::PageUp) => self.page(ctx, -1),
            Some(NavIntent::PageDown) => self.page(ctx, 1),
            Some(NavIntent::First) => self.select_first(ctx),
            Some(NavIntent::Last) => self.select_last(ctx),
            Some(NavIntent::Left | NavIntent::Right) | None => Ok(()),
        }
    }

    fn semantics(&self, ctx: &dyn ViewContext) -> Result<WidgetSemantics> {
        Ok(WidgetSemantics {
            role: Some("list".into()),
            label: self.label.clone(),
            selected_keys: self
                .selected
                .iter()
                .cloned()
                .map(ToArgValue::to_arg_value)
                .collect(),
            checked_keys: self
                .checked_keys()
                .into_iter()
                .cloned()
                .map(ToArgValue::to_arg_value)
                .collect(),
            activation_status: self
                .on_activate
                .as_ref()
                .map(|_| self.activate_status(ctx))
                .transpose()?,
            ..WidgetSemantics::default()
        })
    }

    fn layout(&self) -> Layout {
        let mut layout = Layout::fill().overflow_x(MeasureOverflow::Unbounded);
        if let Some(indicator) = &self.selection_indicator
            && indicator.width > 0
        {
            layout = layout.padding(Edges::new(0, 0, 0, indicator.width));
        }
        layout
    }

    fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        if let Event::Mouse(mouse_event) = event
            && self.handle_click(ctx, *mouse_event)?
        {
            return Ok(EventOutcome::Handle);
        }
        Ok(EventOutcome::Ignore)
    }

    fn render(&mut self, rndr: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let view = ctx.view();
        let area = view.outer_rect_local();

        // Fill background using list style.
        rndr.fill("list", area, ' ')?;

        if let Some(indicator) = &self.selection_indicator
            && let Some(selected_idx) = self.selected_index()
            && indicator.width > 0
        {
            let metrics = self.item_metrics(ctx);
            if let Some((start, height)) = metrics.get(selected_idx).copied() {
                let view_rect = view.view_rect();
                let visible_start = start.max(view_rect.tl.y);
                let visible_end = start.saturating_add(height).min(view_rect.bottom());

                if visible_start < visible_end {
                    let shown = visible_start - view_rect.tl.y;
                    let local_y = view.content_origin().translate(0, shown.into()).y;
                    let width = indicator.width.min(area.w);

                    if width > 0 {
                        if indicator.repeat {
                            for offset in 0..(visible_end - visible_start) {
                                let line = Line::new(0, local_y.saturating_add(offset), width);
                                rndr.text(&indicator.style, line, &indicator.text)?;
                            }
                        } else {
                            let line = Line::new(0, local_y, width);
                            rndr.text(&indicator.style, line, &indicator.text)?;
                        }
                    }
                }
            }
        }

        Ok(())
    }

    fn measure(&self, c: MeasureConstraints) -> Measurement {
        // For now, defer to intrinsic content sizing
        // The actual layout will be handled by the column layout
        let available_width = c.width.limit().map_or(100, |n| n.max(1));

        // Estimate based on item count (items will self-measure)
        let height = self.items.len() as u32;
        c.clamp(Size::new(available_width, height.max(1)))
    }

    fn canvas(&self, view: Size, ctx: &CanvasContext<'_>) -> Size {
        // Sum child canvas heights and find max canvas width for scrolling
        let mut total_height = 0u32;
        let mut max_width = view.w;

        for child in ctx.children() {
            // Use canvas dimensions for proper scroll support
            total_height = total_height.saturating_add(child.canvas.h);
            max_width = max_width.max(child.canvas.w);
        }

        Size::new(max_width, total_height.max(1))
    }

    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        // The items take the focus, and only a list without items keeps it.
        self.items.is_empty()
    }

    fn focus_target(&self, _ctx: &dyn ViewContext) -> Option<NodeId> {
        self.selected_item().map(Into::into)
    }
}

/// Compute the indicator width in cells from a multi-line string.
fn indicator_width(text: &str) -> u32 {
    text.lines().map(text::width).max().unwrap_or(0)
}

/// Return true when drag distance exceeds the configured threshold.
fn drag_exceeded(origin: PointI32, current: PointI32, threshold: u32) -> bool {
    let dx = origin.x.abs_diff(current.x);
    let dy = origin.y.abs_diff(current.y);
    dx.max(dy) > threshold
}

#[cfg(test)]
mod tests {
    use canopy::{
        Register, Setup, ViewContext,
        commands::{CommandNode, CommandSpec},
        derive_commands,
        input::{ModalOptions, key},
        layout::{Edges, LayoutOverride},
        testing::harness::Harness,
    };

    use super::*;
    use crate::{Container, Text};

    struct ActivationRoot {
        fail: bool,
        activations: usize,
    }

    #[derive_commands]
    impl ActivationRoot {
        #[command]
        fn activate(&mut self) -> Result<()> {
            self.activations += 1;
            if self.fail {
                Err(Error::Invalid("activation failed".into()))
            } else {
                Ok(())
            }
        }
    }

    impl Widget for ActivationRoot {
        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            let list = ctx.add_child(
                ctx.node_id(),
                List::<Text>::new().with_on_activate(Self::callback_activate(ctx).without_value()),
            )?;
            ctx.with_widget_mut::<List<Text>, _>(list, |list, ctx| {
                list.append(ctx, Text::new("First row"))?;
                Ok(())
            })
        }
    }

    impl Register for ActivationRoot {
        fn register(setup: &mut Setup) -> Result<()> {
            setup.add_commands::<Self>()
        }
    }

    #[test]
    fn list_activation_reports_errors_as_notices_after_releasing_capture() -> Result<()> {
        // A press can move four cells before it stops being a click.
        for (fail, drag, activations) in [(false, 0, 1), (true, 0, 1), (true, 4, 1), (true, 5, 0)] {
            let mut harness = Harness::builder(ActivationRoot {
                fail,
                activations: 0,
            })
            .register::<ActivationRoot>()
            .size(20, 4)
            .build()?;
            harness.render()?;
            let mut event = mouse::MouseEvent {
                offset: None,
                action: mouse::Action::Down,
                button: mouse::Button::Left,
                modifiers: key::Empty,
                location: PointI32 { x: 0, y: 0 },
            };
            harness.mouse(event)?;
            if drag > 0 {
                event.action = mouse::Action::Drag;
                event.location.x = drag;
                harness.mouse(event)?;
            }
            event.action = mouse::Action::Up;
            event.location.x = 0;
            harness.mouse(event)?;
            assert_eq!(
                harness.canopy.notices().len(),
                if fail { activations } else { 0 },
                "a failed activation is a notice"
            );
            harness.with_root_widget_context(|root: &mut ActivationRoot, ctx| {
                assert_eq!(root.activations, activations, "a drag of {drag} cells");
                assert!(!ctx.with_unique_descendant::<List<Text>, _>(|_, ctx| {
                    Ok(ctx.has_mouse_capture())
                })?);
                Ok(())
            })?;
        }
        Ok(())
    }

    struct Row {
        selected: bool,
        checked: bool,
    }

    #[derive_commands]
    impl Row {
        fn new() -> Self {
            Self {
                selected: false,
                checked: false,
            }
        }
    }

    impl Selectable for Row {
        fn set_selected(&mut self, selected: bool) {
            self.selected = selected;
        }

        fn set_checked(&mut self, checked: bool) {
            self.checked = checked;
        }
    }

    impl Widget for Row {
        fn measure(&self, c: MeasureConstraints) -> Measurement {
            // A row without cells could not keep the focus.
            c.clamp(Size::new(1, 1))
        }

        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            true
        }
    }

    /// Reconcile a domain-keyed fixture with selectable rows.
    fn reconcile_rows(
        list: &mut List<Row, i64>,
        ctx: &mut dyn Context,
        keys: &[i64],
    ) -> Result<()> {
        list.reconcile(
            ctx,
            keys.iter().copied(),
            |_| Ok(Row::new()),
            |_, _, _| Ok(()),
        )?;
        Ok(())
    }

    #[test]
    fn keyed_reorder_preserves_selection_widget_and_focus() -> Result<()> {
        let mut harness = Harness::builder(List::<Row, i64>::new())
            .register::<List<Row, i64>>()
            .size(20, 10)
            .build()?;
        let selected = harness.with_root_widget_context(|list: &mut List<Row, i64>, ctx| {
            reconcile_rows(list, ctx, &[10, 20, 30])?;
            list.select_by(ctx, 1)?;
            let selected = list.item_for_key(&20).expect("selected row");
            reconcile_rows(list, ctx, &[30, 10, 20])?;
            assert_eq!(list.selected_key(), Some(&20));
            assert_eq!(list.selected_index(), Some(2));
            assert_eq!(list.item_for_key(&20), Some(selected));
            let semantics = list.semantics(ctx)?;
            assert_eq!(semantics.role.as_deref(), Some("list"));
            assert_eq!(semantics.selected_keys, vec![20_i64.to_arg_value()]);
            assert_eq!(semantics.selected, None);
            Ok(selected)
        })?;
        assert_eq!(focused_row(&harness), Some(selected.into()));
        assert!(harness.with_widget(selected, |row: &mut Row| row.selected));
        Ok(())
    }

    #[test]
    fn navigation_intents_move_the_selection() -> Result<()> {
        let mut harness = Harness::builder(List::<Row, i64>::new())
            .register::<List<Row, i64>>()
            .script("nav", "nav.default_bindings()")
            .size(20, 10)
            .build()?;
        harness.with_root_widget_context(|list: &mut List<Row, i64>, ctx| {
            reconcile_rows(list, ctx, &[10, 20, 30])
        })?;
        harness.render()?;
        let selected = |harness: &mut Harness| {
            harness.with_root_widget(|list: &mut List<Row, i64>| list.selected_index())
        };
        harness.key('j')?;
        assert_eq!(selected(&mut harness), Some(1));
        harness.key('G')?;
        assert_eq!(selected(&mut harness), Some(2));
        harness.key('g')?;
        assert_eq!(selected(&mut harness), Some(0));
        Ok(())
    }

    /// A root that shows a list in a modal of its own.
    struct ModalRoot;

    impl CommandNode for ModalRoot {
        fn commands() -> &'static [&'static CommandSpec] {
            &[]
        }
    }

    impl Widget for ModalRoot {
        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            ctx.add_modal(List::<Row, i64>::new()).map(|_| ())
        }
    }

    #[test]
    fn a_registered_list_moves_in_a_modal_that_admits_its_group() -> Result<()> {
        // Two list types share one table of keys.
        let mut harness = Harness::builder(ModalRoot)
            .register::<List<Row, i64>>()
            .register::<List<Row>>()
            .size(20, 4)
            .build()?;
        harness.render()?;
        let list = harness.find_nodes("**/list")?[0];
        let root = harness.root;
        let first = harness.canopy.with_context(list, |ctx| {
            ctx.with_widget_mut(list, |list: &mut List<Row, i64>, ctx| {
                reconcile_rows(list, ctx, &[10, 20, 30, 40, 50, 60])?;
                Ok(list.item_for_key(&10).expect("the first row"))
            })
        })?;
        harness.canopy.with_root_context(|ctx| {
            ctx.open_modal(
                ModalOptions::new(root, list, first).with_groups([List::<Row, i64>::BINDINGS]),
            )
            .map(|_| ())
        })?;
        harness.render()?;
        for (key, index) in [("j", 1), ("G", 5), ("k", 4), ("g", 0), ("End", 5)] {
            harness.key(key::Key::parse_spec(key)?)?;
            harness.render()?;
            let selected =
                harness.with_widget(list, |list: &mut List<Row, i64>| list.selected_index());
            assert_eq!(selected, Some(index), "after {key}");
        }
        harness.key(key::KeyCode::Home)?;
        harness.key(' ')?;
        let paged = harness.with_widget(list, |list: &mut List<Row, i64>| list.selected_index());
        assert!(paged > Some(0), "Space moves a page down");
        Ok(())
    }

    #[test]
    fn checks_toggle_the_selected_row_and_update_widgets() -> Result<()> {
        let mut harness = Harness::builder(List::<Row, i64>::new().with_checks())
            .register::<List<Row, i64>>()
            .size(20, 10)
            .build()?;
        let (toggled, other) =
            harness.with_root_widget_context(|list: &mut List<Row, i64>, ctx| {
                reconcile_rows(list, ctx, &[10, 20, 30])?;
                let toggled = list.item_for_key(&20).expect("toggled row");
                let other = list.item_for_key(&10).expect("other row");
                list.select_key(ctx, &20)?;
                assert!(list.checks_enabled());
                assert!(list.checked_keys().is_empty());
                assert!(list.toggle(ctx)?, "toggle returns the new state");
                assert!(list.is_checked(&20));
                assert_eq!(list.checked_len(), 1);
                assert_eq!(list.checked_keys(), vec![&20]);
                list.select_key(ctx, &10)?;
                let semantics = list.semantics(ctx)?;
                assert_eq!(
                    semantics.checked_keys,
                    vec![20_i64.to_arg_value()],
                    "semantics report the checks"
                );
                assert_eq!(
                    semantics.selected_keys,
                    vec![10_i64.to_arg_value()],
                    "semantics report the cursor apart from the checks"
                );
                list.select_key(ctx, &20)?;
                assert!(!list.toggle(ctx)?, "a second toggle clears it");
                assert!(!list.is_checked(&20));
                assert!(list.toggle(ctx)?);
                Ok((toggled, other))
            })?;
        assert!(
            harness.with_widget(toggled, |row: &mut Row| row.checked),
            "the checked row learns its state"
        );
        assert!(
            !harness.with_widget(other, |row: &mut Row| row.checked),
            "other rows stay unchecked"
        );
        Ok(())
    }

    #[test]
    fn check_all_and_clear_update_every_row() -> Result<()> {
        let mut harness = Harness::builder(List::<Row, i64>::new().with_checks())
            .register::<List<Row, i64>>()
            .size(20, 10)
            .build()?;
        let ids = harness.with_root_widget_context(|list: &mut List<Row, i64>, ctx| {
            reconcile_rows(list, ctx, &[10, 20])?;
            list.check_all(ctx)?;
            assert_eq!(list.checked_keys(), vec![&10, &20]);
            Ok((0..list.len())
                .map(|index| list.item(index).expect("row"))
                .collect::<Vec<_>>())
        })?;
        for id in &ids {
            assert!(harness.with_widget(*id, |row: &mut Row| row.checked));
        }
        harness
            .with_root_widget_context(|list: &mut List<Row, i64>, ctx| list.clear_checks(ctx))?;
        for id in &ids {
            assert!(!harness.with_widget(*id, |row: &mut Row| row.checked));
        }
        assert!(harness.with_root_widget(|list: &mut List<Row, i64>| list.checked_len()) == 0);
        Ok(())
    }

    #[test]
    fn checks_follow_reconcile_and_validate_keys() -> Result<()> {
        let mut harness = Harness::builder(List::<Row, i64>::new().with_checks())
            .register::<List<Row, i64>>()
            .size(20, 10)
            .build()?;
        harness.with_root_widget_context(|list: &mut List<Row, i64>, ctx| {
            reconcile_rows(list, ctx, &[10, 20, 30])?;
            assert!(list.set_checked(ctx, &99, true).is_err());
            list.set_checked(ctx, &20, true)?;
            list.set_checked(ctx, &20, true)?;
            assert_eq!(list.checked_len(), 1, "setting twice is idempotent");
            reconcile_rows(list, ctx, &[30, 10])?;
            assert!(
                list.checked_keys().is_empty(),
                "a removed row drops its check"
            );
            list.select_key(ctx, &30)?;
            list.toggle(ctx)?;
            reconcile_rows(list, ctx, &[10, 30])?;
            assert_eq!(
                list.checked_keys(),
                vec![&30],
                "a surviving row keeps its check"
            );
            assert!(list.checks_invariant_holds());
            Ok(())
        })
    }

    #[test]
    fn a_plain_list_has_no_checks() -> Result<()> {
        let mut harness = Harness::builder(List::<Row, i64>::new())
            .register::<List<Row, i64>>()
            .size(20, 10)
            .build()?;
        harness.with_root_widget_context(|list: &mut List<Row, i64>, ctx| {
            reconcile_rows(list, ctx, &[10])?;
            assert!(!list.checks_enabled());
            assert!(!list.toggle(ctx)?, "toggle is inert without checks");
            assert!(list.checked_keys().is_empty());
            list.set_checked(ctx, &10, true)?;
            assert!(!list.is_checked(&10));
            Ok(())
        })
    }

    #[test]
    fn keyed_selection_removal_prefers_old_neighbors() -> Result<()> {
        let mut harness = Harness::builder(List::<Row, i64>::new())
            .register::<List<Row, i64>>()
            .size(20, 10)
            .build()?;
        harness.with_root_widget_context(|list: &mut List<Row, i64>, ctx| {
            reconcile_rows(list, ctx, &[10, 20, 30, 40])?;
            list.select_key(ctx, &20)?;
            reconcile_rows(list, ctx, &[40, 10, 30])?;
            assert_eq!(list.selected_key(), Some(&30));
            reconcile_rows(list, ctx, &[40, 10])?;
            assert_eq!(list.selected_key(), Some(&10));
            assert!(list.select_key(ctx, &100).is_err());
            Ok(())
        })
    }

    #[test]
    fn a_list_whose_rows_all_go_selects_the_first_new_row() -> Result<()> {
        let mut harness = Harness::builder(List::<Row, i64>::new())
            .register::<List<Row, i64>>()
            .size(20, 10)
            .build()?;
        let first = harness.with_root_widget_context(|list: &mut List<Row, i64>, ctx| {
            reconcile_rows(list, ctx, &[10, 20, 30])?;
            list.select_key(ctx, &20)?;
            reconcile_rows(list, ctx, &[98, 99])?;
            assert_eq!(list.selected_key(), Some(&98));
            Ok(list.item_for_key(&98).expect("the first row"))
        })?;
        assert_eq!(focused_row(&harness), Some(first.into()));
        assert!(harness.with_widget(first, |row: &mut Row| row.selected));
        Ok(())
    }

    #[test]
    fn keyed_duplicate_and_failed_updates_preserve_mapping() -> Result<()> {
        let mut harness = Harness::builder(List::<Row, i64>::new())
            .register::<List<Row, i64>>()
            .size(20, 10)
            .build()?;
        harness.with_root_widget_context(|list: &mut List<Row, i64>, ctx| {
            reconcile_rows(list, ctx, &[10, 20])?;
            let first = list.item_for_key(&10);
            let mut creates = 0;
            let mut updates = 0;
            assert!(
                list.reconcile(
                    ctx,
                    [30, 30],
                    |_| {
                        creates += 1;
                        Ok(Row::new())
                    },
                    |_, _, _| {
                        updates += 1;
                        Ok(())
                    }
                )
                .is_err()
            );
            assert_eq!((creates, updates), (0, 0));
            assert!(
                list.reconcile(
                    ctx,
                    [20, 30],
                    |_| Ok(Row::new()),
                    |_, _, _| { Err(Error::Invalid("update failed".into())) }
                )
                .is_err()
            );
            assert_eq!(list.item(0), first);
            assert_eq!(list.selected_key(), Some(&10));
            assert_eq!(list.item_for_key(&30), None);
            Ok(())
        })
    }

    #[test]
    fn keyed_list_rejects_unmanaged_children_before_callbacks() -> Result<()> {
        let mut harness = Harness::builder(List::<Row, i64>::new())
            .register::<List<Row, i64>>()
            .size(20, 10)
            .build()?;
        harness.with_root_widget_context(|list: &mut List<Row, i64>, ctx| {
            let header = ctx.add_child(ctx.node_id(), Text::new("unmanaged header"))?;
            let result = list.reconcile(
                ctx,
                [1],
                |_| panic!("create must not run with unmanaged children"),
                |_, _, _| panic!("update must not run with unmanaged children"),
            );
            assert!(result.is_err());
            assert_eq!(ctx.children_of(ctx.node_id()), vec![header.into()]);
            assert!(list.is_empty());
            Ok(())
        })
    }

    /// Holds a keyed list, and records the key of each activation.
    #[derive(Default)]
    struct KeyedHost {
        /// Key of each activated row.
        activated: Vec<i64>,
        /// Keys that the second command took.
        replaced: Vec<i64>,
        /// How often the host's own Enter ran.
        entered: usize,
        /// Whether an activation removes the list.
        remove_on_activate: bool,
        /// Whether the host refuses activations.
        refuse: bool,
    }

    #[derive_commands]
    impl KeyedHost {
        /// Keys of the host, which bind Enter as the list does.
        const KEYS: FrameworkBindingGroup = FrameworkBindingGroup::new("test.keyed_host");

        #[command(enabled = "admits")]
        fn activate(&mut self, ctx: &mut dyn Context, key: i64) -> Result<()> {
            self.activated.push(key);
            if self.remove_on_activate {
                let list =
                    ctx.with_unique_descendant::<List<Row, i64>, _>(|_, ctx| Ok(ctx.node_id()))?;
                ctx.remove_subtree(list)?;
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

        #[command]
        fn replaced(&mut self, key: i64) {
            self.replaced.push(key);
        }

        #[command]
        fn enter(&mut self) {
            self.entered += 1;
        }
    }

    impl Widget for KeyedHost {
        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            let list = ctx.add_child(
                ctx.node_id(),
                List::<Row, i64>::new().with_on_activate(Self::callback_activate(ctx)),
            )?;
            ctx.with_widget_mut(list, |list: &mut List<Row, i64>, ctx| {
                reconcile_rows(list, ctx, &[10, 20])
            })
        }
    }

    impl Register for KeyedHost {
        fn register(setup: &mut Setup) -> Result<()> {
            setup.add_commands::<Self>()?;
            setup
                .keys(Self::KEYS, "**/keyed_host/**/")
                .key("Enter", "Enter the host", Self::call_enter())
                .bind()
        }
    }

    /// Return a keyed host, rendered once.
    fn keyed_harness(host: KeyedHost) -> Result<Harness> {
        let mut harness = Harness::builder(host)
            .register::<KeyedHost>()
            .register::<List<Row, i64>>()
            .size(20, 5)
            .build()?;
        harness.render()?;
        Ok(harness)
    }

    /// Return the keyed list of a host.
    fn keyed_list(harness: &Harness) -> TypedId<List<Row, i64>> {
        harness
            .canopy
            .with_root_view(|ctx| ctx.unique_descendant::<List<Row, i64>>(ctx.root_id()))
            .expect("one list")
            .expect("a list")
    }

    /// Run `edit` on a list, outside the callbacks of its host.
    fn edit_list<R>(
        harness: &mut Harness,
        list: TypedId<List<Row, i64>>,
        edit: impl FnOnce(&mut List<Row, i64>, &mut dyn Context) -> Result<R>,
    ) -> Result<R> {
        harness
            .canopy
            .with_context(list, |ctx| ctx.with_widget_mut(list, edit))
    }

    /// Return the keys that a host's activation took.
    fn activated(harness: &mut Harness) -> Vec<i64> {
        harness.with_root_widget(|host: &mut KeyedHost| host.activated.clone())
    }

    #[test]
    fn an_activation_names_the_pressed_row_after_the_rows_move() -> Result<()> {
        let mut harness = keyed_harness(KeyedHost::default())?;
        let list = keyed_list(&harness);
        let press = |action| {
            Event::Mouse(mouse::MouseEvent {
                offset: None,
                action,
                button: mouse::Button::Left,
                modifiers: key::Empty,
                location: PointI32 { x: 0, y: 0 },
            })
        };
        edit_list(&mut harness, list, |list, ctx| {
            list.on_event(&press(mouse::Action::Down), ctx)?;
            list.on_event(&press(mouse::Action::Up), ctx)?;
            // The rows change before the posted activation runs.
            reconcile_rows(list, ctx, &[20, 10])
        })?;
        assert_eq!(activated(&mut harness), [10]);
        Ok(())
    }

    #[test]
    fn a_host_can_remove_the_list_from_its_activation() -> Result<()> {
        let mut harness = keyed_harness(KeyedHost {
            remove_on_activate: true,
            ..KeyedHost::default()
        })?;
        let list = keyed_list(&harness);
        let mut event = mouse::MouseEvent {
            offset: None,
            action: mouse::Action::Down,
            button: mouse::Button::Left,
            modifiers: key::Empty,
            location: PointI32 { x: 0, y: 0 },
        };
        harness.mouse(event)?;
        event.action = mouse::Action::Up;
        harness.mouse(event)?;
        assert_eq!(activated(&mut harness), [10]);
        let gone = harness
            .canopy
            .with_root_view(|ctx| ctx.type_id_of(list).is_none());
        assert!(gone, "the host removed the list that activated");
        assert!(harness.canopy.notices().is_empty());
        Ok(())
    }

    #[test]
    fn a_list_posts_for_its_command_and_not_for_its_host() -> Result<()> {
        let mut harness = keyed_harness(KeyedHost::default())?;
        let list = keyed_list(&harness);
        edit_list(&mut harness, list, |list, ctx| {
            list.select_key(ctx, &20)?;
            list.select(ctx, 0)?;
            reconcile_rows(list, ctx, &[20, 10])
        })?;
        assert!(
            activated(&mut harness).is_empty(),
            "the host changed the list"
        );
        edit_list(&mut harness, list, List::activate)?;
        assert_eq!(activated(&mut harness), [10]);

        harness.with_root_widget_context(|_: &mut KeyedHost, ctx| {
            let replaced = KeyedHost::callback_replaced(ctx);
            ctx.update(list, |list: &mut List<Row, i64>| {
                list.set_on_activate(replaced);
            })
        })?;
        edit_list(&mut harness, list, List::activate)?;
        harness.with_root_widget(|host: &mut KeyedHost| {
            assert_eq!(host.activated, [10], "a new callback replaces the old one");
            assert_eq!(host.replaced, [10]);
        });

        edit_list(&mut harness, list, |list, ctx| {
            list.clear(ctx)?;
            list.activate(ctx)
        })?;
        harness.with_root_widget(|host: &mut KeyedHost| {
            assert_eq!(host.replaced, [10], "a list without rows posts nothing");
        });
        Ok(())
    }

    #[test]
    fn the_status_of_an_activation_is_that_of_the_host() -> Result<()> {
        let mut harness = keyed_harness(KeyedHost::default())?;
        let list = keyed_list(&harness);
        let status = |harness: &mut Harness| {
            edit_list(harness, list, |list, ctx| {
                let status = list.activate_status(ctx)?;
                assert_eq!(list.semantics(ctx)?.activation_status, Some(status.clone()));
                Ok(status)
            })
        };
        let disabled = |reason: &str| CommandStatus::Disabled(reason.into());
        assert_eq!(status(&mut harness)?, CommandStatus::Enabled);
        harness.with_root_widget(|host: &mut KeyedHost| host.refuse = true);
        assert_eq!(status(&mut harness)?, disabled("the host refuses"));
        edit_list(&mut harness, list, List::clear)?;
        assert_eq!(status(&mut harness)?, disabled("no row is selected"));

        let plain = List::<Row, i64>::new();
        harness.canopy.with_root_view(|ctx| {
            let status = plain.activate_status(ctx)?;
            assert_eq!(status, disabled("the list has no activation"));
            assert_eq!(plain.semantics(ctx)?.activation_status, None);
            Ok(())
        })
    }

    #[test]
    fn enter_activates_the_selected_row_unless_an_earlier_group_binds_it() -> Result<()> {
        let list_keys = List::<Row, i64>::BINDINGS;
        for host_registers_first in [false, true] {
            // The order of the groups decides, also for a list without an
            // activation.
            for (groups, activates, keys, entered) in [
                ([list_keys, KeyedHost::KEYS], true, &[20][..], 0),
                ([KeyedHost::KEYS, list_keys], true, &[], 1),
                ([list_keys, KeyedHost::KEYS], false, &[], 0),
                ([KeyedHost::KEYS, list_keys], false, &[], 1),
            ] {
                let mut harness = Harness::builder(KeyedHost::default())
                    .configure(move |setup| {
                        if host_registers_first {
                            KeyedHost::register(setup)?;
                            List::<Row, i64>::register(setup)
                        } else {
                            List::<Row, i64>::register(setup)?;
                            KeyedHost::register(setup)
                        }
                    })
                    .size(20, 5)
                    .build()?;
                harness.render()?;
                let (list, root) = (keyed_list(&harness), harness.root);
                let row = edit_list(&mut harness, list, |list, ctx| {
                    if !activates {
                        list.on_activate = None;
                    }
                    list.select_key(ctx, &20)?;
                    Ok(list.selected_item().expect("a selected row"))
                })?;
                harness.canopy.with_root_context(|ctx| {
                    ctx.open_modal(ModalOptions::new(root, list, row).with_groups(groups))
                        .map(drop)
                })?;
                edit_list(&mut harness, list, |list, ctx| {
                    reconcile_rows(list, ctx, &[20, 10])
                })?;
                harness.render()?;
                harness.key(key::KeyCode::Enter)?;
                harness.with_root_widget(|host: &mut KeyedHost| {
                    assert_eq!(host.activated, keys, "{groups:?}");
                    assert_eq!(host.entered, entered, "{groups:?}");
                });
                assert!(harness.canopy.notices().is_empty());
            }
        }
        Ok(())
    }

    #[test]
    fn blank_space_below_rows_neither_selects_nor_activates() -> Result<()> {
        for press_y in [1, 2, 4] {
            let mut harness = keyed_harness(KeyedHost::default())?;
            let mut event = mouse::MouseEvent {
                offset: None,
                action: mouse::Action::Down,
                button: mouse::Button::Left,
                modifiers: key::Empty,
                location: PointI32 { x: 0, y: press_y },
            };
            harness.mouse(event)?;
            if press_y >= 2 {
                harness.with_root_widget_context(|_: &mut KeyedHost, ctx| {
                    ctx.with_unique_descendant::<List<Row, i64>, _>(|_, ctx| {
                        assert!(!ctx.has_mouse_capture(), "blank space cannot capture");
                        Ok(())
                    })
                })?;
            }
            event.action = mouse::Action::Up;
            event.location.y = 4;
            harness.mouse(event)?;
            harness.with_root_widget_context(|host: &mut KeyedHost, ctx| {
                assert!(
                    host.activated.is_empty(),
                    "release outside a row cannot activate"
                );
                ctx.with_unique_descendant::<List<Row, i64>, _>(|list, ctx| {
                    assert!(!ctx.has_mouse_capture());
                    let expected = if press_y == 1 { 20 } else { 10 };
                    assert_eq!(list.selected_key(), Some(&expected));
                    Ok(())
                })
            })?;
        }
        Ok(())
    }

    #[test]
    fn release_in_padding_above_rows_does_not_activate() -> Result<()> {
        let mut harness = keyed_harness(KeyedHost::default())?;
        harness.with_root_widget_context(|_: &mut KeyedHost, ctx| {
            ctx.with_unique_descendant::<List<Row, i64>, _>(|_, ctx| {
                ctx.set_layout_override(
                    ctx.node_id(),
                    LayoutOverride::fill().padding(Edges::new(1, 0, 0, 0)),
                )
            })
        })?;
        harness.render()?;
        let mut event = mouse::MouseEvent {
            offset: None,
            action: mouse::Action::Down,
            button: mouse::Button::Left,
            modifiers: key::Empty,
            location: PointI32 { x: 0, y: 1 },
        };
        harness.mouse(event)?;
        event.action = mouse::Action::Up;
        event.location.y = 0;
        harness.mouse(event)?;
        assert!(
            activated(&mut harness).is_empty(),
            "a release in the padding above the rows is outside every row"
        );
        Ok(())
    }

    #[test]
    fn paging_beyond_short_list_clamps_to_first_and_last_rows() -> Result<()> {
        let mut harness = keyed_harness(KeyedHost::default())?;
        harness.with_root_widget_context(|_: &mut KeyedHost, ctx| {
            ctx.with_unique_descendant::<List<Row, i64>, _>(|list, ctx| {
                list.page(ctx, 0)?;
                assert_eq!(list.selected_key(), Some(&10));
                list.page(ctx, 1)?;
                assert_eq!(list.selected_key(), Some(&20));
                list.page(ctx, 1)?;
                assert_eq!(list.selected_key(), Some(&20));
                list.page(ctx, -1)?;
                assert_eq!(list.selected_key(), Some(&10));
                list.page(ctx, -1)?;
                assert_eq!(list.selected_key(), Some(&10));
                Ok(())
            })
        })
    }

    #[test]
    fn pending_activation_follows_key_through_reorder() -> Result<()> {
        let mut harness = keyed_harness(KeyedHost::default())?;
        let mut event = mouse::MouseEvent {
            offset: None,
            action: mouse::Action::Down,
            button: mouse::Button::Left,
            modifiers: key::Empty,
            location: PointI32 { x: 0, y: 0 },
        };
        harness.mouse(event)?;
        harness.with_root_widget_context(|_: &mut KeyedHost, ctx| {
            ctx.with_unique_descendant::<List<Row, i64>, _>(|list, ctx| {
                list.reconcile(
                    ctx,
                    [20, 10],
                    |_| unreachable!("rows retained"),
                    |_, _, _| Ok(()),
                )?;
                Ok(())
            })
        })?;
        harness.render()?;
        event.action = mouse::Action::Up;
        event.location.y = 1;
        harness.mouse(event)?;
        assert_eq!(
            activated(&mut harness),
            [10],
            "the row keyed 10 moved to index 1 while pressed"
        );
        Ok(())
    }

    #[test]
    fn removing_pressed_key_cancels_activation_and_capture() -> Result<()> {
        let mut harness = keyed_harness(KeyedHost::default())?;
        harness.mouse(mouse::MouseEvent {
            offset: None,
            action: mouse::Action::Down,
            button: mouse::Button::Left,
            modifiers: key::Empty,
            location: PointI32 { x: 0, y: 0 },
        })?;
        harness.with_root_widget_context(|host: &mut KeyedHost, ctx| {
            ctx.with_unique_descendant::<List<Row, i64>, _>(|list, ctx| {
                list.reconcile(
                    ctx,
                    [20],
                    |_| unreachable!("row retained"),
                    |_, _, _| Ok(()),
                )?;
                assert!(list.pending_activate.is_none());
                assert!(!ctx.has_mouse_capture());
                Ok(())
            })?;
            assert!(host.activated.is_empty());
            Ok(())
        })
    }

    #[test]
    fn a_press_that_lost_the_mouse_activates_nothing() -> Result<()> {
        let mut harness = keyed_harness(KeyedHost::default())?;
        let modal = harness.canopy.with_root_context(|ctx| {
            let modal: NodeId = ctx.add_child(ctx.node_id(), Row::new())?.into();
            ctx.set_hidden(modal, true)?;
            Ok(modal)
        })?;
        let mut event = mouse::MouseEvent {
            offset: None,
            action: mouse::Action::Down,
            button: mouse::Button::Left,
            modifiers: key::Empty,
            location: PointI32 { x: 0, y: 0 },
        };
        harness.mouse(event)?;
        // A modal takes the mouse while the button is down, and closes again.
        let token = harness.canopy.with_root_context(|ctx| {
            ctx.open_modal(ModalOptions::new(ctx.node_id(), modal, modal))
        })?;
        harness.render()?;
        harness
            .canopy
            .with_root_context(|ctx| ctx.close_modal(token))?;
        harness.render()?;
        event.action = mouse::Action::Up;
        harness.mouse(event)?;
        assert_eq!(activated(&mut harness), [] as [i64; 0]);
        Ok(())
    }

    fn row_selection(harness: &mut Harness) -> Vec<bool> {
        let ids = harness.with_root_widget::<List<Row>, _>(|list| {
            (0..list.len())
                .map(|index| list.item(index).expect("row id"))
                .collect::<Vec<_>>()
        });
        ids.into_iter()
            .map(|id| harness.with_widget::<Row, _>(id, |row| row.selected))
            .collect()
    }

    fn focused_row(harness: &Harness) -> Option<NodeId> {
        harness
            .canopy
            .with_root_view(|context| context.focused_node())
    }

    #[test]
    fn test_list_append_and_select() -> Result<()> {
        let root = List::<Text>::new();
        let mut harness = Harness::builder(root)
            .register::<List<Text>>()
            .size(20, 10)
            .build()?;

        // Add items
        harness.with_root_widget::<List<Text>, _>(|list| {
            assert!(list.is_empty());
            assert_eq!(list.len(), 0);
        });

        harness.with_root_widget_context(|list: &mut List<Text>, ctx| {
            list.append(ctx, Text::new("Item 1"))?;
            list.append(ctx, Text::new("Item 2"))?;
            list.append(ctx, Text::new("Item 3"))?;
            Ok(())
        })?;

        harness.with_root_widget::<List<Text>, _>(|list| {
            assert_eq!(list.len(), 3);
            assert_eq!(list.selected_index(), Some(0)); // First item auto-selected
        });

        Ok(())
    }

    #[test]
    fn test_list_navigation() -> Result<()> {
        let root = List::<Text>::new();
        let mut harness = Harness::builder(root)
            .register::<List<Text>>()
            .size(20, 10)
            .build()?;

        harness.with_root_widget_context(|list: &mut List<Text>, ctx| {
            list.append(ctx, Text::new("Item 1"))?;
            list.append(ctx, Text::new("Item 2"))?;
            list.append(ctx, Text::new("Item 3"))?;
            Ok(())
        })?;

        harness.render()?;

        harness.script(include_str!("../tests/luau/list_navigation.luau"))?;
        harness.with_root_widget::<List<Text>, _>(|list| {
            assert_eq!(list.selected_index(), Some(0));
        });

        Ok(())
    }

    #[test]
    fn test_list_remove() -> Result<()> {
        let root = List::<Text>::new();
        let mut harness = Harness::builder(root)
            .register::<List<Text>>()
            .size(20, 10)
            .build()?;

        harness.with_root_widget_context(|list: &mut List<Text>, ctx| {
            list.append(ctx, Text::new("Item 1"))?;
            list.append(ctx, Text::new("Item 2"))?;
            list.append(ctx, Text::new("Item 3"))?;
            Ok(())
        })?;

        harness.render()?;
        harness.script(include_str!("../tests/luau/list_remove.luau"))?;

        harness.with_root_widget::<List<Text>, _>(|list| {
            assert_eq!(list.len(), 2);
            assert_eq!(list.selected_index(), Some(1)); // Selection stays at index 1 (now last item)
        });

        Ok(())
    }

    #[test]
    fn test_list_clear() -> Result<()> {
        let root = List::<Text>::new();
        let mut harness = Harness::builder(root)
            .register::<List<Text>>()
            .size(20, 10)
            .build()?;

        harness.with_root_widget_context(|list: &mut List<Text>, ctx| {
            list.append(ctx, Text::new("Item 1"))?;
            list.append(ctx, Text::new("Item 2"))?;
            Ok(())
        })?;

        harness.render()?;
        harness.script(include_str!("../tests/luau/list_clear.luau"))?;

        harness.with_root_widget::<List<Text>, _>(|list| {
            assert!(list.is_empty());
            assert_eq!(list.selected_index(), None);
        });

        Ok(())
    }

    #[test]
    fn selection_and_focus_follow_selected_row() -> Result<()> {
        let root = List::<Row>::new();
        let mut harness = Harness::builder(root)
            .register::<List<Row>>()
            .size(20, 10)
            .build()?;

        let first = harness.with_root_widget_context(|list: &mut List<Row>, ctx| {
            let first = list.append(ctx, Row::new())?;
            list.append(ctx, Row::new())?;
            list.append(ctx, Row::new())?;
            Ok(first)
        })?;

        harness.with_root_widget::<List<Row>, _>(|list| {
            assert!(list.selection_invariant_holds());
            assert_eq!(list.selected_index(), Some(0));
        });
        assert_eq!(row_selection(&mut harness), [true, false, false]);
        assert_eq!(focused_row(&harness), Some(first.into()));

        let third = harness.with_root_widget_context(|list: &mut List<Row>, ctx| {
            list.select_by(ctx, 2)?;
            Ok(list.selected_item().expect("selected row"))
        })?;

        harness.with_root_widget::<List<Row>, _>(|list| {
            assert!(list.selection_invariant_holds());
            assert_eq!(list.selected_index(), Some(2));
        });
        assert_eq!(row_selection(&mut harness), [false, false, true]);
        assert_eq!(focused_row(&harness), Some(third.into()));

        let second = harness.with_root_widget_context(|list: &mut List<Row>, ctx| {
            assert!(list.remove(ctx, 2)?);
            Ok(list.selected_item().expect("selected row"))
        })?;

        harness.with_root_widget::<List<Row>, _>(|list| {
            assert!(list.selection_invariant_holds());
            assert_eq!(list.selected_index(), Some(1));
        });
        assert_eq!(row_selection(&mut harness), [false, true]);
        assert_eq!(focused_row(&harness), Some(second.into()));

        Ok(())
    }

    /// Mount a row that is not in a list, with the focus, beside an empty list.
    /// Return the harness, that row, and the list.
    fn beside_a_list() -> Result<(Harness, NodeId, TypedId<List<Row>>)> {
        let mut harness = Harness::builder(Container::column())
            .register::<List<Row>>()
            .size(20, 10)
            .build()?;
        let (beside, list) = harness.canopy.with_root_context(|ctx| {
            let beside = ctx.add_child(ctx.node_id(), Row::new())?.into();
            let list = ctx.add_child(ctx.node_id(), List::<Row>::new())?;
            ctx.set_focus(beside)?;
            Ok((beside, list))
        })?;
        harness.render()?;
        Ok((harness, beside, list))
    }

    /// Run `edit` on `list`, render, and return the node that has the focus.
    fn focus_after<R>(
        harness: &mut Harness,
        list: TypedId<List<Row>>,
        edit: impl FnOnce(&mut List<Row>, &mut dyn Context) -> Result<R>,
    ) -> Result<Option<NodeId>> {
        harness
            .canopy
            .with_context(list, |ctx| ctx.with_widget_mut(list, edit))?;
        harness.render()?;
        Ok(focused_row(harness))
    }

    #[test]
    fn an_emptied_list_holds_the_focus_for_its_next_row() -> Result<()> {
        type Emptying = fn(&mut List<Row>, &mut dyn Context) -> Result<()>;
        let emptyings: [(&str, Emptying); 3] = [
            ("clear", |list, ctx| list.clear(ctx)),
            ("delete", |list, ctx| list.delete_selected(ctx).map(drop)),
            ("reconcile", |list, ctx| {
                list.reconcile(ctx, [], |_| Ok(Row::new()), |_, _, _| Ok(()))
                    .map(drop)
            }),
        ];
        let (mut harness, _, list) = beside_a_list()?;
        focus_after(&mut harness, list, |list, ctx| {
            let row = list.append(ctx, Row::new())?;
            ctx.set_focus(row)
        })?;
        for (name, empty) in emptyings {
            assert_eq!(
                focus_after(&mut harness, list, empty)?,
                Some(list.into()),
                "{name}"
            );
            let mut row = None;
            let focus = focus_after(&mut harness, list, |list, ctx| {
                row = Some(list.append(ctx, Row::new())?.into());
                Ok(())
            })?;
            assert_eq!(focus, row, "the first new row takes the focus");
        }
        Ok(())
    }

    #[test]
    fn an_empty_list_takes_the_focus_that_its_rows_refuse() -> Result<()> {
        let mut harness = Harness::builder(Container::column())
            .register::<List<Text>>()
            .size(20, 10)
            .build()?;
        let (beside, list) = harness.canopy.with_root_context(|ctx| {
            let beside: NodeId = ctx.add_child(ctx.node_id(), Row::new())?.into();
            let list = ctx.add_child(ctx.node_id(), List::<Text>::new())?;
            ctx.set_focus(list)?;
            Ok((beside, list))
        })?;
        let edit = |harness: &mut Harness,
                    edit: fn(&mut List<Text>, &mut dyn Context) -> Result<()>| {
            harness.canopy.with_context(list, |ctx| {
                ctx.with_widget_mut(list, |list, ctx| edit(list, ctx))
            })?;
            harness.render()?;
            Ok::<_, Error>(focused_row(harness))
        };
        assert_eq!(edit(&mut harness, |_, _| Ok(()))?, Some(list.into()));
        let focus = edit(&mut harness, |list, ctx| {
            list.append(ctx, Text::new("row")).map(drop)
        })?;
        assert_eq!(focus, Some(beside), "neither the list nor its row takes it");
        Ok(())
    }

    #[test]
    fn a_row_command_says_that_no_row_is_selected() -> Result<()> {
        let mut harness = Harness::builder(List::<Row>::new().with_checks())
            .register::<List<Row>>()
            .size(20, 10)
            .build()?;
        let statuses = |harness: &Harness| {
            [
                List::<Row>::call_delete_selected(),
                List::<Row>::call_toggle(),
            ]
            .map(|call| {
                harness
                    .canopy
                    .with_root_view(|ctx| ctx.command_status(&call))
                    .expect("a status")
            })
        };
        let disabled = |reason: &str| CommandStatus::Disabled(reason.into());
        assert_eq!(
            statuses(&harness),
            [
                disabled("no row is selected"),
                disabled("no row is selected")
            ]
        );
        harness.with_root_widget_context(|list: &mut List<Row>, ctx| {
            list.append(ctx, Row::new()).map(drop)
        })?;
        assert_eq!(
            statuses(&harness),
            [CommandStatus::Enabled, CommandStatus::Enabled]
        );
        harness.with_root_widget(|list: &mut List<Row>| list.checks = None);
        assert_eq!(statuses(&harness)[1], disabled("the list has no checks"));
        Ok(())
    }

    #[test]
    fn a_list_without_checks_says_so_to_the_check_commands() -> Result<()> {
        for (list, expected) in [
            (
                List::<Row>::new(),
                CommandStatus::Disabled("the list has no checks".into()),
            ),
            (List::<Row>::new().with_checks(), CommandStatus::Enabled),
        ] {
            let harness = Harness::builder(list)
                .register::<List<Row>>()
                .size(20, 10)
                .build()?;
            for call in [
                List::<Row>::call_check_all(),
                List::<Row>::call_clear_checks(),
            ] {
                assert_eq!(
                    harness
                        .canopy
                        .with_root_view(|ctx| ctx.command_status(&call))?,
                    expected
                );
            }
        }
        Ok(())
    }

    #[test]
    fn a_selection_takes_the_focus_that_its_list_has() -> Result<()> {
        let (mut harness, beside, list) = beside_a_list()?;
        let mut rows = Vec::new();
        focus_after(&mut harness, list, |list, ctx| {
            for _ in 0..3 {
                rows.push(NodeId::from(list.append(ctx, Row::new())?));
            }
            Ok(())
        })?;
        let focus = focus_after(&mut harness, list, |list, ctx| list.select(ctx, 1))?;
        assert_eq!(focus, Some(beside), "a list without the focus takes none");
        focus_after(&mut harness, list, |_, ctx| ctx.set_focus(rows[0]))?;
        let focus = focus_after(&mut harness, list, |list, ctx| list.select(ctx, 2))?;
        assert_eq!(focus, Some(rows[2]));
        let focus = focus_after(&mut harness, list, |list, ctx| {
            let key = list.keys()[1];
            list.select_key(ctx, &key)
        })?;
        assert_eq!(focus, Some(rows[1]));
        Ok(())
    }

    #[test]
    fn a_list_without_the_focus_takes_none() -> Result<()> {
        let (mut harness, beside, list) = beside_a_list()?;
        let focus = focus_after(&mut harness, list, |list, ctx| list.append(ctx, Row::new()))?;
        assert_eq!(focus, Some(beside), "as the first row arrives");
        let focus = focus_after(&mut harness, list, |list, ctx| list.clear(ctx))?;
        assert_eq!(focus, Some(beside), "as the last row goes");
        let focus = focus_after(&mut harness, list, |list, ctx| list.select_first(ctx))?;
        assert_eq!(focus, Some(beside), "as the cursor of no rows moves");
        Ok(())
    }

    /// Append `count` rows to `list`, and return their nodes.
    fn append_rows(
        harness: &mut Harness,
        list: TypedId<List<Row>>,
        count: usize,
    ) -> Result<Vec<NodeId>> {
        let mut rows = Vec::new();
        focus_after(harness, list, |list, ctx| {
            for _ in 0..count {
                rows.push(list.append(ctx, Row::new())?.into());
            }
            Ok(())
        })?;
        Ok(rows)
    }

    /// Return the index of the selected row.
    fn selected(harness: &mut Harness, list: TypedId<List<Row>>) -> Option<usize> {
        harness.with_widget(list, |list: &mut List<Row>| list.selected_index())
    }

    /// A move of the selection of a list.
    type Move = fn(&mut List<Row>, &mut dyn Context) -> Result<()>;

    /// Moves in three rows, each with its name and the index of the row that it
    /// reaches after the move before it.
    const MOVES: [(&str, Move, usize); 4] = [
        ("select_last", |list, ctx| list.select_last(ctx), 2),
        ("select_by", |list, ctx| list.select_by(ctx, -1), 1),
        ("select_first", |list, ctx| list.select_first(ctx), 0),
        ("page", |list, ctx| list.page(ctx, 1), 2),
    ];

    #[test]
    fn a_movement_moves_the_focus_only_in_a_list_that_has_it() -> Result<()> {
        let (mut harness, beside, list) = beside_a_list()?;
        let rows = append_rows(&mut harness, list, 3)?;
        for (name, step, index) in MOVES {
            let focus = focus_after(&mut harness, list, step)?;
            assert_eq!(focus, Some(beside), "{name} in a list without the focus");
            assert_eq!(selected(&mut harness, list), Some(index), "{name}");
        }
        // A click on a row gives the focus to its list.
        harness.mouse(mouse::MouseEvent {
            offset: None,
            action: mouse::Action::Down,
            button: mouse::Button::Left,
            modifiers: key::Empty,
            location: PointI32 { x: 0, y: 2 },
        })?;
        assert_eq!(focused_row(&harness), Some(rows[1]));
        for (name, step, index) in MOVES {
            let focus = focus_after(&mut harness, list, step)?;
            assert_eq!(focus, Some(rows[index]), "{name} in a list with the focus");
        }
        Ok(())
    }

    #[test]
    fn a_movement_under_a_modal_moves_the_focus_as_the_modal_closes() -> Result<()> {
        let (mut harness, beside, list) = beside_a_list()?;
        let rows = append_rows(&mut harness, list, 3)?;
        let modal = harness.canopy.with_root_context(|ctx| {
            let modal: NodeId = ctx.add_child(ctx.node_id(), Row::new())?.into();
            ctx.set_hidden(modal, true)?;
            Ok(modal)
        })?;
        for (holder, in_list) in [(beside, false), (rows[2], true)] {
            harness
                .canopy
                .with_root_context(|ctx| ctx.set_focus(holder).map(drop))?;
            for (name, step, index) in MOVES {
                let token = harness.canopy.with_root_context(|ctx| {
                    ctx.open_modal(ModalOptions::new(ctx.node_id(), modal, modal))
                })?;
                let focus = focus_after(&mut harness, list, step)?;
                assert_eq!(focus, Some(modal), "{name}");
                assert_eq!(selected(&mut harness, list), Some(index), "{name}");
                harness
                    .canopy
                    .with_root_context(|ctx| ctx.close_modal(token))?;
                harness.render()?;
                // Regression: the row that was selected before got it back.
                let expected = if in_list { rows[index] } else { beside };
                assert_eq!(focused_row(&harness), Some(expected), "{name}");
            }
        }
        Ok(())
    }

    #[test]
    fn rows_that_change_under_a_modal_leave_the_focus_to_their_list() -> Result<()> {
        let (mut harness, _, list) = beside_a_list()?;
        focus_after(&mut harness, list, |list, ctx| {
            let row = list.append(ctx, Row::new())?;
            ctx.set_focus(row)
        })?;
        let modal = harness.canopy.with_root_context(|ctx| {
            let modal: NodeId = ctx.add_child(ctx.node_id(), Row::new())?.into();
            ctx.set_hidden(modal, true)?;
            Ok(modal)
        })?;
        // Open the modal, change the rows under it, and close it.
        let mut covered = |edit: fn(&mut List<Row>, &mut dyn Context) -> Result<()>| {
            let token = harness.canopy.with_root_context(|ctx| {
                ctx.open_modal(ModalOptions::new(ctx.node_id(), modal, modal))
            })?;
            assert_eq!(focus_after(&mut harness, list, edit)?, Some(modal));
            harness
                .canopy
                .with_root_context(|ctx| ctx.close_modal(token))?;
            harness.render()?;
            Ok::<_, Error>(focused_row(&harness))
        };
        assert_eq!(covered(|list, ctx| list.clear(ctx))?, Some(list.into()));
        let focus = covered(|list, ctx| {
            list.append(ctx, Row::new())?;
            list.append(ctx, Row::new())?;
            list.select(ctx, 1)
        })?;
        let selected = harness.with_widget(list, |list: &mut List<Row>| list.selected_item());
        assert_eq!(focus, selected.map(NodeId::from), "the selected row");
        Ok(())
    }
}
