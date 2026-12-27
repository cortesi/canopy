//! The listing view: metadata columns, sort order, dot entries, a filter for
//! changed entries, and the width policy the two listing columns follow.

use std::{
    collections::BTreeMap,
    mem,
    path::{Path, PathBuf},
    sync::Arc,
};

use canopy::{
    Context,
    commands::ScriptEnum,
    error::{Error, Result},
    layout::{Fraction, LayoutOverride, Sizing},
    runtime::NoticePost,
};
use canopy_options::OptionEnum;

use crate::{
    FileSelect,
    column_metadata::{ChangeLabel, Column, ColumnSet, MetadataHeadings},
    entry::{
        Detail, Listing, ListingOptions, Order, SortDirection, next_random_seed, read_listing,
    },
    find_worker::WalkFilter,
    listing::ListingColumn,
    trajectory::Keys,
    view_pane::ViewPane,
};

/// Largest share of the browser row one listing takes under automatic sizing.
const AUTO_LISTING_SHARE: Fraction = Fraction::new(1, 3);
/// Larger share the current listing takes while a metadata column is active.
const AUTO_LISTING_WITH_COLUMNS_SHARE: Fraction = Fraction::new(1, 2);

/// Width policy for the two listing columns. Scripts name it in `snake_case`,
/// such as `"auto"`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, OptionEnum)]
pub enum WidthPolicy {
    /// Three columns of equal width.
    Equal,
    /// Listing columns fitted to their widest entry.
    #[default]
    Auto,
}

/// Which listings share the browser row with the view. Scripts name it in
/// `snake_case`, such as `"three"`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, OptionEnum)]
pub enum PaneLayout {
    /// The view alone, which keeps the keys. The hidden listing keeps its
    /// place, so the view still moves between entries.
    #[option(key = '1', label = "one column")]
    One,
    /// The current listing and the view, or in flat style with a host side
    /// pane, the side pane and the view with the listing hidden.
    #[option(key = '2', label = "two columns")]
    Two,
    /// The parent listing, or in flat style the host's side pane, then the
    /// current listing and the view.
    #[default]
    #[option(key = '3', label = "three columns")]
    Three,
}

/// Parse a numeric pane count (`1`, `2`, or `3`) into a [`PaneLayout`].
fn pane_layout_for_count(count: u32) -> Result<PaneLayout> {
    match count {
        1 => Ok(PaneLayout::One),
        2 => Ok(PaneLayout::Two),
        3 => Ok(PaneLayout::Three),
        _ => Err(Error::Invalid(format!(
            "cannot show {count} panes: choose 1, 2, or 3"
        ))),
    }
}

/// Return the numeric pane count of `layout`.
const fn pane_count_of(layout: PaneLayout) -> u32 {
    match layout {
        PaneLayout::One => 1,
        PaneLayout::Two => 2,
        PaneLayout::Three => 3,
    }
}

/// The listing view: metadata columns, sort order, dot entries, and whether
/// only entries the host marks as changed show.
pub(crate) struct ListingView {
    /// Metadata columns the current listing shows.
    pub(crate) columns: ColumnSet,
    /// Order the current listing sorts in.
    pub(crate) order: Order,
    /// Direction the order sorts in.
    pub(crate) direction: SortDirection,
    /// Active shuffle seed for [`Order::Random`].
    pub(crate) random_seed: u64,
    /// Whether dot entries show in the listings.
    pub(crate) dotfiles: bool,
    /// Whether the entries that Git ignores stay out of the listings.
    pub(crate) gitignore: bool,
    /// Whether only changed entries show. The host sets it, so the
    /// baseline keeps it, with the git column it reads.
    pub(crate) changes_only: bool,
    /// The host's change marks by absolute path, which the git column shows
    /// and the filter reads.
    pub(crate) changes: Arc<BTreeMap<PathBuf, ChangeLabel>>,
    /// A leading text row in the flat changes-only listing.
    pub(crate) change_text: Option<(&'static str, Arc<str>)>,
    /// The directory just left, kept visible for parent/enter navigation.
    pub(crate) return_directory: Option<PathBuf>,
}

impl Default for ListingView {
    fn default() -> Self {
        Self {
            columns: ColumnSet::default(),
            order: Order::default(),
            direction: SortDirection::default(),
            random_seed: next_random_seed(),
            dotfiles: false,
            gitignore: false,
            changes_only: false,
            changes: Arc::default(),
            change_text: None,
            return_directory: None,
        }
    }
}

impl ListingView {
    /// Return the options one current-directory read needs.
    pub(crate) fn options(&self) -> ListingOptions<'_> {
        ListingOptions {
            metadata: if self.order.needs_metadata() {
                self.columns.detail().max(Detail::Stat)
            } else {
                self.columns.detail()
            },
            order: self.order,
            direction: self.direction,
            random_seed: self.random_seed,
            dotfiles: self.dotfiles,
            gitignore: self.gitignore,
            changes: self.changes_only.then_some(&*self.changes),
            return_directory: self.return_directory.as_deref(),
        }
    }

    /// Return the filter a recursive search walks with, which hides what
    /// the listings hide.
    pub(crate) fn walk_filter(&self) -> WalkFilter {
        WalkFilter {
            hidden: self.dotfiles,
            gitignore: self.gitignore,
        }
    }

    /// Return the natural, stat-free options of a parent listing, which
    /// hides what the current listing hides.
    pub(crate) fn plain(&self) -> ListingOptions<'static> {
        ListingOptions {
            gitignore: self.gitignore,
            ..ListingOptions::plain(self.dotfiles)
        }
    }
}

impl FileSelect {
    /// Adopt a column width policy, which the columns option keeps, and fit
    /// the columns again even when the policy stays.
    pub(crate) fn set_sizing(
        &mut self,
        context: &mut dyn Context,
        sizing: WidthPolicy,
    ) -> Result<()> {
        let unchanged = self.options.applied().columns.widths == sizing;
        self.write_options(context, move |options| options.columns.widths = sizing)?;
        // A changed policy applied with the option.
        if unchanged {
            self.apply_sizing(context)?;
        }
        Ok(())
    }

    /// Size the listing columns by the width policy.
    ///
    /// Equal sizing gives both listings and the view equal flex shares.
    /// Automatic sizing measures each listing, capped at a third of the row
    /// width the dividers leave, or a half for the current listing while a
    /// column shows or flat style is active, and refits a column holding a
    /// width that a wider listing left behind.
    pub(crate) fn apply_sizing(&self, context: &mut dyn Context) -> Result<()> {
        let nodes = self.nodes()?;
        // A pane fits its rows, up to `share` of the width.
        let sized = |share| match self.sizing {
            WidthPolicy::Equal => LayoutOverride::new(),
            WidthPolicy::Auto => LayoutOverride::new()
                .width(Sizing::Measure)
                .max_width_fraction(share),
        };
        for column in [nodes.parent, nodes.current] {
            let share = if column == nodes.current && (self.view.columns.any() || self.flat()) {
                AUTO_LISTING_WITH_COLUMNS_SHARE
            } else {
                AUTO_LISTING_SHARE
            };
            context.set_layout_override(column, sized(share))?;
            if self.sizing == WidthPolicy::Auto {
                let measured = if column == nodes.current && self.find.is_some() {
                    nodes.find_results
                } else {
                    column
                };
                context.update(measured, |column: &mut ListingColumn| column.reset_width())?;
            }
        }
        // The host's side pane fits its rows, up to the share a listing
        // takes.
        context.set_layout_override(nodes.side, sized(AUTO_LISTING_SHARE))?;
        // Find always keeps its cap, including under equal sizing.
        context.set_layout_override(
            nodes.find,
            LayoutOverride::new()
                .width(match self.sizing {
                    WidthPolicy::Auto => Sizing::Measure,
                    WidthPolicy::Equal => Sizing::Flex(1),
                })
                .max_width_fraction(AUTO_LISTING_SHARE),
        )?;
        Ok(())
    }

    /// Push the active columns and sort state into the current listing.
    pub(crate) fn apply_columns(&mut self, context: &mut dyn Context) -> Result<()> {
        let columns = self.view.columns;
        let sort = self.sort();
        let nodes = self.nodes()?;
        for node in [nodes.current, nodes.listing, nodes.find_results] {
            context.update(node, |column: &mut ListingColumn| {
                column.set_columns(columns);
                column.set_sort(sort);
            })?;
        }
        self.apply_sizing(context)
    }

    /// Return the sorted column and direction, when an order sorts one.
    fn sort(&self) -> Option<(Column, SortDirection)> {
        self.view
            .order
            .column()
            .map(|column| (column, self.view.direction))
    }

    /// Push the current listing's columns, widths, and sort into the find
    /// pane's heading bar, which repeats them below its field.
    pub(crate) fn sync_find_headings(&self, context: &mut dyn Context) -> Result<()> {
        let nodes = self.nodes()?;
        let widths = context
            .with_widget_mut(self.active_column()?, |column: &mut ListingColumn, _| {
                Ok(column.metadata_widths())
            })?;
        let columns = self.view.columns;
        let sort = self.sort();
        context.update(nodes.find_headings, |headings: &mut MetadataHeadings| {
            headings.set_state(columns, widths, sort);
        })
    }

    /// Replace the per-file marks the git column shows.
    ///
    /// A host owns the counts, so the browser reads no Git itself. The column
    /// formats each mark. Marks are keyed by the entry path the browser
    /// spells, and an entry without a mark renders an empty cell. While
    /// changes are filtered, an entry that gains or loses its mark appears
    /// or disappears. A surviving selection stays on its entry; otherwise
    /// the first remaining entry is selected.
    /// @param labels Per-file marks by absolute path.
    pub fn set_change_labels(
        &mut self,
        context: &mut dyn Context,
        labels: BTreeMap<PathBuf, ChangeLabel>,
    ) -> Result<()> {
        self.set_change_listing(context, labels, None)
    }

    /// Replace the change marks and optionally put a text row before the
    /// files in the flat changes-only listing. The row has no filesystem
    /// path and selecting it shows the supplied text. A new listing with a
    /// text row initially selects that row, as any listing selects its first.
    pub fn set_change_listing(
        &mut self,
        context: &mut dyn Context,
        labels: BTreeMap<PathBuf, ChangeLabel>,
        leading_text: Option<(&'static str, Arc<str>)>,
    ) -> Result<()> {
        let has_text_row = self.view.change_text.is_some() || leading_text.is_some();
        self.view.change_text = leading_text;
        let labels = Arc::new(labels);
        let previous = mem::replace(&mut self.view.changes, Arc::clone(&labels));
        let nodes = self.nodes()?;
        for node in [nodes.current, nodes.listing, nodes.find_results] {
            context.update(node, |column: &mut ListingColumn| {
                column.set_change_labels(Arc::clone(&labels));
            })?;
        }
        if self.view.changes_only && has_text_row && self.flat() {
            self.restart_changed_listing();
            self.sync_panes(context)?;
            context.request_poll()?;
        } else if self.view.changes_only {
            self.refilter(context, &previous)?;
        }
        self.sync_find_headings(context)
    }

    /// Show only entries the host marks as changed in the current listing
    /// and directory view, or restore the full listings.
    ///
    /// The filter shows the git column, as an overlay on the metadata
    /// option. The clear action keeps the host's filter and its column. A
    /// surviving selection stays on its entry; otherwise the
    /// first remaining entry is selected. Parent navigation keeps the directory
    /// just left visible and selected, even without a change mark.
    pub fn set_changes_only(&mut self, context: &mut dyn Context, active: bool) -> Result<()> {
        self.require_browser()?;
        if self.view.changes_only == active {
            return Ok(());
        }
        self.view.changes_only = active;
        self.view.columns = self.shown_columns(&self.options.applied().files);
        if !active && self.view.change_text.take().is_some() && self.flat() {
            self.restart_changed_listing();
            self.apply_columns(context)?;
            self.sync_panes(context)?;
            return context.request_poll();
        }
        self.reload_active(context)
    }

    /// Drop the old page. A listing with a text row starts at that row, its
    /// first; when the listing column is hidden, keep a seeded entry in place
    /// while the flat worker loads so the unified view never drops to the empty
    /// listing placeholder (with its `git` column header). When returning to
    /// the worktree, keep a surviving file selected.
    fn restart_changed_listing(&mut self) {
        let selected = if self.view.change_text.is_some() {
            None
        } else {
            self.selected_path()
        };
        self.restart_flat(selected);
        let seeded = if self.listing_shown() {
            None
        } else if let Some((title, _)) = self.view.change_text {
            Some(crate::entry::Entry::leading_text(title))
        } else {
            self.view
                .changes
                .keys()
                .next()
                .cloned()
                .map(crate::entry::Entry::placeholder_file)
        };
        if let Some(entry) = seeded {
            self.directory.replace(Listing {
                entries: vec![entry],
                truncated: false,
            });
            self.selected = Some(0);
        } else {
            self.directory.replace(Listing::default());
            self.selected = None;
        }
    }

    /// Reload the active directory or flat corpus, keeping the selection, and
    /// push the columns and panes.
    pub(crate) fn reload_active(&mut self, context: &mut dyn Context) -> Result<()> {
        if self.flat() {
            self.restart_flat(self.selected_path());
            self.publish_flat(context)?;
        } else {
            let selected = self.selected_entry().map(|entry| entry.name.clone());
            self.reload(selected.as_deref())?;
        }
        self.apply_columns(context)?;
        self.sync_panes(context)
    }

    /// Return whether only entries the host marks as changed show.
    #[must_use]
    pub fn changes_only(&self) -> bool {
        self.view.changes_only
    }

    /// Read again the listings where an entry gained or lost its mark since
    /// `previous`.
    ///
    /// Count-only changes leave the panes alone. When a surviving selection
    /// stays selected, a text view keeps its scroll. Reads retain the
    /// ordinary directory entry limit, including entries the filter skips.
    fn refilter(
        &mut self,
        context: &mut dyn Context,
        previous: &BTreeMap<PathBuf, ChangeLabel>,
    ) -> Result<()> {
        if self.flat() {
            if previous.keys().ne(self.view.changes.keys()) {
                self.restart_flat(self.selected_path());
                self.publish_flat(context)?;
            }
            return Ok(());
        }
        let changes = Arc::clone(&self.view.changes);
        let moved_in = |directory: &Path| {
            let flipped = |path: &PathBuf, other: &BTreeMap<PathBuf, ChangeLabel>| {
                path.parent() == Some(directory) && !other.contains_key(path)
            };
            changes.keys().any(|path| flipped(path, previous))
                || previous.keys().any(|path| flipped(path, &changes))
        };
        if moved_in(&self.current_dir) {
            let selected = self
                .selected
                .and_then(|index| self.directory.entries.get(index))
                .map(|entry| entry.path.clone());
            let listing = read_listing(&self.current_dir, self.view.options())
                .map_err(|error| crate::path::io_error(&self.current_dir, &error))?;
            self.directory.replace(listing);
            self.selected = selected
                .as_ref()
                .and_then(|path| {
                    self.directory
                        .entries
                        .iter()
                        .position(|entry| &entry.path == path)
                })
                .or((!self.directory.entries.is_empty()).then_some(0));
            if self.find.is_none() {
                if self.selected_entry().map(|entry| &entry.path) != selected.as_ref() {
                    return self.sync_panes(context);
                }
                self.show_current(context)?;
            }
        }
        // An attached pane hides the view, and shows it again with a fresh
        // read when it goes.
        if self.view_pane == ViewPane::Listing
            && self.current_pane().is_none()
            && let Some(entry) = self.selected_entry().cloned()
            && moved_in(&entry.path)
        {
            self.show_view(context, Some(&entry))?;
        }
        Ok(())
    }

    /// Show `count` panes: the view alone, the current listing and the
    /// view, or the parent listing or the host's side pane as well.
    ///
    /// The layout option keeps the choice. One pane takes the keys for the
    /// view, and two or three give them back to the listing after it.
    pub(crate) fn apply_pane_count(&mut self, context: &mut dyn Context, count: u32) -> Result<()> {
        let layout = pane_layout_for_count(count)?;
        // A side pane keeps flat style, where the third pane is its own, and
        // so does the view alone.
        if self.side_pane.is_none() && layout != PaneLayout::One {
            self.set_flat(context, false)?;
        }
        self.write_options(context, move |options| options.columns.layout = layout)?;
        // The option may already hold the layout that flat style replaced,
        // so the write may change nothing.
        self.show_layout(context, self.effective_layout())
    }

    /// Switch to `count` panes (`1`, `2`, or `3`), or restore the previous
    /// layout when already showing `count` panes.
    pub(crate) fn toggle_pane_count(
        &mut self,
        context: &mut dyn Context,
        count: u32,
    ) -> Result<()> {
        let target = pane_layout_for_count(count)?;
        let next = if self.pane_layout == target {
            let Some(prev) = self.previous_pane_layout.filter(|&prev| prev != target) else {
                return Ok(());
            };
            prev
        } else {
            target
        };
        if self.flat.is_some()
            && self.side_pane.is_none()
            && self.pane_layout == PaneLayout::One
            && next != PaneLayout::One
        {
            self.write_options(context, move |options| options.columns.layout = next)?;
            return self.show_layout(context, self.effective_layout());
        }
        self.apply_pane_count(context, pane_count_of(next))
    }

    /// Show `layout`, as a pane count or the layout option chooses it. One
    /// pane is the view alone, which takes the keys, and the listing (or the
    /// side pane when two panes hide the listing) takes them back after it.
    pub(crate) fn show_layout(
        &mut self,
        context: &mut dyn Context,
        layout: PaneLayout,
    ) -> Result<()> {
        self.require_browser()?;
        let left_view_only = self.view_only() && layout != PaneLayout::One;
        let entered_side_and_view = !self.side_and_view()
            && layout == PaneLayout::Two
            && self.flat.is_some()
            && self.side_pane.is_some()
            && self.presentation.columns.two_column == crate::TwoColumn::SideAndView;
        if self.pane_layout != layout {
            self.previous_pane_layout = Some(self.pane_layout);
            self.pane_layout = layout;
            self.sync_layout(context)?;
        }
        // The view alone takes the keys, as the pane that shows, and the
        // listings take them back when they show again.
        let keys = if layout == PaneLayout::One {
            Keys::View
        } else if left_view_only {
            Keys::Listing
        } else {
            // A newer layout moves no keys, so none wait from an older one.
            self.pending_keys = None;
            // If an options modal holds focus while the listing hides, a poll
            // moves focus off the hidden listing once the modal closes.
            if entered_side_and_view && !context.is_on_focus_path(self.nodes()?.root) {
                context.request_poll()?;
            }
            return Ok(());
        };
        // The options panel holds the focus while it chooses a layout, and
        // gives it back as it closes, so the keys move once it has.
        if context.is_on_focus_path(self.nodes()?.root) {
            self.give_keys(context, keys)
        } else {
            self.pending_keys = Some(keys);
            context.request_poll()
        }
    }

    /// Give the keys that a layout change left waiting, once the focus is
    /// back in the browser.
    ///
    /// | Waiting | Event | Next |
    /// | --- | --- | --- |
    /// | none | a layout moves the keys while focus is outside | the keys wait |
    /// | keys | the focus is back, at a poll | given, none |
    /// | keys | any move of the keys | none |
    /// | keys | a newer layout | replaced, or none |
    pub(crate) fn poll_keys(&mut self, context: &mut dyn Context) -> Result<()> {
        let root = self.nodes()?.root;
        if let Some(keys) = self.pending_keys
            && context.is_on_focus_path(root)
        {
            self.pending_keys = None;
            self.give_keys(context, keys)?;
        } else if self.listing_hidden()
            && self.find.is_none()
            && context.focused_node() == Some(root)
        {
            self.focus_listing(context)?;
        }
        Ok(())
    }

    /// Give `keys` the navigation keys.
    fn give_keys(&mut self, context: &mut dyn Context, keys: Keys) -> Result<()> {
        match keys {
            Keys::View => self.give_view_keys(context),
            Keys::Listing => self.give_listing_keys(context),
        }
    }

    /// Sort the current listing, showing the column the order reads.
    ///
    /// A new order sorts low to high. `natural` ranks directories first and
    /// then names, and `alphabetic` mixes directories into one name order.
    /// `size`, `modified`, and `created` show the matching metadata column
    /// while they sort, and naming the active one again flips the direction.
    pub(crate) fn apply_order(&mut self, context: &mut dyn Context, order: Order) -> Result<()> {
        let direction = self.direction_of(order);
        let reshuffle = order == Order::Random;
        if reshuffle {
            self.view.random_seed = next_random_seed();
        }
        let option_changed = self.options.applied().files.order != order
            || self.options.applied().files.direction != direction;
        self.write_options(context, move |options| {
            options.files.order = order;
            options.files.direction = direction;
        })?;
        // An overlay, such as the order of flat style, or re-selecting Random
        // to reshuffle can leave the option as it was, so reload regardless.
        if self.view.order != order
            || self.view.direction != direction
            || (reshuffle && !option_changed)
        {
            self.view.order = order;
            self.view.direction = direction;
            let files = self.options.applied().files.clone();
            self.view.columns = self.shown_columns(&files);
            self.reload_active(context)?;
        }
        // A metadata order names its direction, which naming it again flips.
        let message = match order.column() {
            Some(_) => format!("{} order {}", order.name(), self.view.direction.name()),
            None => format!("{} order", order.name()),
        };
        context.notify(NoticePost::info(message))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use canopy::{
        geom::Point,
        runtime::NoticeLevel,
        style::{Attr, Color, PartialStyle, themes},
        testing::harness::Harness,
    };
    use tempfile::tempdir;

    use super::*;
    use crate::test_support::{browser, column_widths, listing_offset, mouse_at, numbered_browser};

    #[test]
    fn a_move_or_a_newer_layout_drops_the_keys_a_layout_left_waiting() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("notes.txt"), "text\n")?;
        let mut harness = browser(root.path(), 60, 10)?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            // A layout change left the view's keys waiting, then the user
            // moved the keys to the listing before the poll.
            browser.pending_keys = Some(Keys::View);
            browser.give_listing_keys(context)?;
            browser.poll_keys(context)?;
            assert!(
                !browser.view_has_keys(context),
                "the listing keeps the keys"
            );

            // A newer layout that moves no keys drops the waiting ones.
            browser.pending_keys = Some(Keys::View);
            browser.show_layout(context, PaneLayout::Three)?;
            assert_eq!(browser.pending_keys, None);
            Ok(())
        })?;
        Ok(())
    }

    /// Return the current listing's names, in order.
    fn listed(harness: &mut Harness) -> Vec<String> {
        harness.with_root_widget(|selector: &mut FileSelect| {
            selector
                .directory
                .entries
                .iter()
                .map(|entry| entry.name.clone())
                .collect()
        })
    }

    /// Return the screen row that first shows `text`.
    fn row_of(harness: &Harness, text: &str) -> usize {
        let lines = harness.tbuf().lines();
        lines
            .iter()
            .position(|line| line.contains(text))
            .unwrap_or_else(|| panic!("{text} shows:\n{}", lines.join("\n")))
    }

    /// Mark `names` in `directory` as changed.
    fn marks(directory: &Path, names: &[&str]) -> BTreeMap<PathBuf, ChangeLabel> {
        names
            .iter()
            .map(|name| (directory.join(name), ChangeLabel::default()))
            .collect()
    }

    /// Build a browser over three files and a directory that holds two,
    /// and return it with the directory it lists.
    fn changes_site() -> anyhow::Result<(tempfile::TempDir, Harness, PathBuf)> {
        let root = tempdir()?;
        fs::create_dir(root.path().join("alpha"))?;
        fs::write(root.path().join("alpha").join("inner_a.txt"), "")?;
        fs::write(root.path().join("alpha").join("inner_b.txt"), "")?;
        for name in ["a.txt", "b.txt", "c.txt"] {
            fs::write(root.path().join(name), "")?;
        }
        let mut harness = browser(root.path(), 90, 12)?;
        harness.render()?;
        let directory =
            harness.with_root_widget(|selector: &mut FileSelect| selector.current_dir.clone());
        Ok((root, harness, directory))
    }

    /// Return the selected entry's name.
    fn selected(harness: &mut Harness) -> String {
        harness.with_root_widget(|selector: &mut FileSelect| selector.selected_name())
    }

    /// Return the active metadata columns.
    fn shown_columns(harness: &mut Harness) -> String {
        harness.with_root_widget(|selector: &mut FileSelect| selector.columns())
    }

    /// Run `command` on the browser.
    fn on_browser(
        harness: &mut Harness,
        command: impl FnOnce(&mut FileSelect, &mut dyn Context) -> Result<()>,
    ) -> anyhow::Result<()> {
        Ok(harness.with_root_widget_context(command)?)
    }

    #[test]
    fn only_changed_entries_show_while_the_host_asks() -> anyhow::Result<()> {
        let (_root, mut harness, directory) = changes_site()?;
        on_browser(&mut harness, |selector, context| {
            selector.select_named(context, "b.txt".into())?;
            selector.set_change_labels(context, marks(&directory, &["c.txt"]))
        })?;
        assert_eq!(listed(&mut harness), ["alpha", "a.txt", "b.txt", "c.txt"]);
        on_browser(&mut harness, |selector, context| {
            selector.set_changes_only(context, true)
        })?;
        harness.render()?;
        assert_eq!(listed(&mut harness), ["c.txt"]);
        assert_eq!(
            selected(&mut harness),
            "c.txt",
            "a hidden selection moves to the first change"
        );
        assert_eq!(shown_columns(&mut harness), "git");
        // The frame's rules hold the only lines: no separator follows the
        // changes.
        let lines = harness.tbuf().lines();
        assert!(!lines[2..lines.len() - 2].join("\n").contains("───"));

        on_browser(&mut harness, |selector, context| {
            selector.set_change_labels(context, marks(&directory, &["a.txt", "c.txt"]))
        })?;
        assert_eq!(
            listed(&mut harness),
            ["a.txt", "c.txt"],
            "a newly changed entry appears"
        );
        assert_eq!(
            selected(&mut harness),
            "c.txt",
            "a surviving selection stays"
        );
        on_browser(&mut harness, |selector, context| {
            selector.set_change_labels(context, marks(&directory, &["a.txt"]))
        })?;
        assert_eq!(listed(&mut harness), ["a.txt"]);
        assert_eq!(
            selected(&mut harness),
            "a.txt",
            "a resolved selection moves to the first change"
        );
        on_browser(&mut harness, |selector, context| {
            selector.set_change_labels(context, BTreeMap::new())
        })?;
        assert_eq!(listed(&mut harness), [] as [String; 0]);
        assert_eq!(selected(&mut harness), "");
        harness.render()?;
        assert_eq!(
            harness
                .tbuf()
                .lines()
                .join("\n")
                .matches("<no changes>")
                .count(),
            2,
            "the view repeats the listing's placeholder"
        );
        on_browser(&mut harness, |selector, context| {
            selector.set_change_labels(context, marks(&directory, &["b.txt"]))?;
            selector.set_order(context, Order::Alphabetic)?;
            selector.reset_baseline(context)
        })?;
        assert!(harness.with_root_widget(|selector: &mut FileSelect| selector.changes_only()));
        assert_eq!(shown_columns(&mut harness), "git");
        assert_eq!(listed(&mut harness), ["b.txt"]);
        assert_eq!(
            selected(&mut harness),
            "b.txt",
            "an empty listing can gain a selection"
        );
        on_browser(&mut harness, |selector, context| {
            selector.set_changes_only(context, false)
        })?;
        assert_eq!(listed(&mut harness), ["alpha", "a.txt", "b.txt", "c.txt"]);
        assert_eq!(selected(&mut harness), "b.txt");
        assert_eq!(shown_columns(&mut harness), "");
        Ok(())
    }

    #[test]
    fn changed_directories_show_only_changed_children() -> anyhow::Result<()> {
        let (_root, mut harness, directory) = changes_site()?;
        let mut labels = marks(&directory, &["a.txt", "alpha", "c.txt"]);
        labels.extend(marks(&directory.join("alpha"), &["inner_b.txt"]));
        on_browser(&mut harness, |selector, context| {
            selector.select_named(context, "alpha".into())?;
            selector.set_change_labels(context, labels)?;
            selector.set_changes_only(context, true)
        })?;
        harness.render()?;
        assert_eq!(listed(&mut harness), ["alpha", "a.txt", "c.txt"]);
        assert_eq!(selected(&mut harness), "alpha");
        row_of(&harness, "inner_b.txt");
        assert!(!harness.tbuf().lines().join("\n").contains("inner_a.txt"));
        on_browser(&mut harness, |selector, context| {
            selector.open_selected(context)
        })?;
        assert_eq!(listed(&mut harness), ["inner_b.txt"]);
        on_browser(&mut harness, |selector, context| {
            selector.open_parent(context)
        })?;
        assert_eq!(listed(&mut harness), ["alpha", "a.txt", "c.txt"]);
        assert_eq!(selected(&mut harness), "alpha");
        on_browser(&mut harness, |selector, context| {
            selector.set_changes_only(context, false)
        })?;
        harness.render()?;
        assert_eq!(listed(&mut harness), ["alpha", "a.txt", "b.txt", "c.txt"]);
        assert!(row_of(&harness, "inner_a.txt") < row_of(&harness, "inner_b.txt"));
        Ok(())
    }

    #[test]
    fn leaving_the_filter_keeps_a_git_column_that_showed_before() -> anyhow::Result<()> {
        let (_root, mut harness, _directory) = changes_site()?;
        on_browser(&mut harness, |selector, context| {
            selector.set_column(context, Column::Git, true)?;
            selector.set_changes_only(context, true)?;
            selector.set_changes_only(context, false)
        })?;
        assert_eq!(shown_columns(&mut harness), "git");
        Ok(())
    }

    #[test]
    fn the_git_column_reads_no_metadata() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("a.txt"), "")?;
        let mut harness = browser(root.path(), 60, 8)?;
        harness.render()?;
        let stated = |harness: &mut Harness| {
            harness.with_root_widget(|selector: &mut FileSelect| {
                selector
                    .directory
                    .entries
                    .iter()
                    .any(|entry| entry.metadata.is_some())
            })
        };
        on_browser(&mut harness, |selector, context| {
            selector.set_column(context, Column::Git, true)
        })?;
        assert!(!stated(&mut harness), "the host's marks need no stat");
        on_browser(&mut harness, |selector, context| {
            selector.set_column(context, Column::Size, true)
        })?;
        assert!(stated(&mut harness), "a size column reads the stat");
        Ok(())
    }

    #[test]
    fn a_column_holds_its_width_until_autosize_refits_it() -> anyhow::Result<()> {
        let root = tempdir()?;
        let browsed = root.path().join("browse");
        fs::create_dir(&browsed)?;
        fs::create_dir(browsed.join("child"))?;
        // Twenty columns of name, and fourteen in the directory below it.
        fs::write(browsed.join("a".repeat(20)), "")?;
        fs::write(browsed.join("child").join("b".repeat(14)), "")?;
        fs::create_dir(browsed.join("child").join("empty"))?;
        let mut harness = crate::test_support::glyph_browser(&browsed, 90, 10)?;
        harness.render()?;
        assert_eq!(column_widths(&harness)[1], 22, "the listing sets the width");

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "child".into())?;
            selector.open_selected(context)
        })?;
        harness.render()?;
        assert_eq!(
            column_widths(&harness)[1],
            22,
            "a listing that fits leaves the width alone"
        );

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "empty".into())?;
            selector.open_selected(context)
        })?;
        harness.render()?;
        assert_eq!(
            column_widths(&harness)[1],
            22,
            "an empty directory holds the width too"
        );

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.autosize(context)
        })?;
        harness.render()?;
        assert_eq!(
            column_widths(&harness)[1],
            9,
            "autosize refits the column to its placeholder"
        );
        Ok(())
    }

    #[test]
    fn columns_start_fitted_and_equalsize_evens_them() -> anyhow::Result<()> {
        let root = tempdir()?;
        let browsed = root.path().join("browse");
        fs::create_dir(&browsed)?;
        fs::create_dir(root.path().join("sibling-with-a-very-long-name"))?;
        fs::create_dir(browsed.join("short"))?;
        fs::write(browsed.join("a.txt"), "")?;

        let mut harness = crate::test_support::glyph_browser(&browsed, 60, 10)?;
        harness.render()?;

        let auto = column_widths(&harness);
        assert_eq!(
            auto[1], 8,
            "the current column fits \"short/\" and its lead column, got {auto:?}"
        );
        assert!(
            auto[0] <= 60 / 3,
            "a column stops at a third of the browser, got {auto:?}"
        );

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.equalsize(context)
        })?;
        harness.render()?;
        let equal = column_widths(&harness);
        assert!(
            equal.iter().max().unwrap() - equal.iter().min().unwrap() <= 1,
            "equal sizing gives three columns of one width, got {equal:?}"
        );
        assert!(
            auto[2] > equal[2],
            "the view gains what fitted columns give up"
        );

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.autosize(context)
        })?;
        harness.render()?;
        assert_eq!(
            column_widths(&harness),
            auto,
            "autosize fits the columns again"
        );
        Ok(())
    }

    #[test]
    fn set_panes_switches_between_one_two_and_three_panes() -> anyhow::Result<()> {
        let root = tempdir()?;
        let browsed = root.path().join("browse");
        fs::create_dir(&browsed)?;
        fs::write(browsed.join("a.txt"), "")?;
        let mut harness = crate::test_support::glyph_browser(&browsed, 60, 10)?;
        harness.render()?;
        // The dividers are the box sides between panes, so the frame's two
        // outer sides do not count.
        let dividers = |harness: &Harness| {
            harness.tbuf().lines()[2]
                .chars()
                .filter(|character| *character == '\u{2502}')
                .count()
                - 2
        };
        let set_panes = |harness: &mut Harness, count: u32| {
            harness.with_root_widget_context(|selector: &mut FileSelect, context| {
                selector.set_panes(context, count)
            })?;
            harness.render()
        };
        let panes = |harness: &mut Harness| {
            harness.with_root_widget(|selector: &mut FileSelect| selector.panes())
        };
        assert_eq!(dividers(&harness), 2, "three panes show at first");
        assert_eq!(panes(&mut harness), 3);

        set_panes(&mut harness, 2)?;
        assert_eq!(dividers(&harness), 1, "two panes hide the parent");
        assert_eq!(panes(&mut harness), 2);

        set_panes(&mut harness, 1)?;
        assert_eq!(dividers(&harness), 0, "one pane is the view alone");
        assert_eq!(panes(&mut harness), 1);
        assert!(
            harness.with_root_widget_context(|selector: &mut FileSelect, context| {
                Ok(selector.view_focused(context))
            })?,
            "one pane gives the view the keys"
        );

        // The hidden listing does not take the keys from the view.
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.exit_view(context)?;
            selector.back_from_view(context)
        })?;
        harness.render()?;
        assert_eq!(
            dividers(&harness),
            0,
            "the listing stays hidden in one pane"
        );
        assert_eq!(panes(&mut harness), 1);
        assert!(
            harness.with_root_widget_context(|selector: &mut FileSelect, context| {
                Ok(selector.view_focused(context))
            })?,
            "the view keeps the keys"
        );

        set_panes(&mut harness, 1)?;
        set_panes(&mut harness, 3)?;
        assert_eq!(dividers(&harness), 2, "three panes show the parent again");
        assert_eq!(panes(&mut harness), 3);
        assert!(
            !harness.with_root_widget_context(|selector: &mut FileSelect, context| {
                Ok(selector.view_focused(context))
            })?,
            "leaving one pane gives the listing the keys"
        );

        assert!(
            set_panes(&mut harness, 4).is_err(),
            "only 1, 2, or 3 panes show"
        );
        assert_eq!(panes(&mut harness), 3);
        Ok(())
    }

    #[test]
    fn the_wheel_scrolls_a_listing_without_moving_its_selection() -> anyhow::Result<()> {
        use canopy::input::mouse::Action;
        // At 60 columns the current listing spans columns 20 through 38.
        let (_root, mut harness) = numbered_browser(100, 60, 12)?;
        mouse_at(&mut harness, Action::ScrollDown, 25, 5)?;
        assert_eq!(listing_offset(&harness), 3);
        let selected =
            harness.with_root_widget(|selector: &mut FileSelect| selector.selected_name());
        assert_eq!(selected, "file-001.txt");

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "file-001.txt".into())
        })?;
        harness.render()?;
        assert_eq!(
            listing_offset(&harness),
            3,
            "an unchanged selection stays put"
        );
        Ok(())
    }

    #[test]
    fn a_directory_view_shows_the_metadata_and_order_the_listing_would() -> anyhow::Result<()> {
        let root = tempdir()?;
        let child = root.path().join("child");
        fs::create_dir(&child)?;
        fs::write(child.join("small.txt"), "x")?;
        fs::write(child.join("large.txt"), "x".repeat(4096))?;
        let mut harness = browser(root.path(), 100, 10)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_order(context, Order::Size)?;
            browser.set_order(context, Order::Size)?;
            browser.select_named(context, "child".into())
        })?;
        harness.render()?;
        let lines = harness.tbuf().lines();
        let row = |name: &str| {
            lines
                .iter()
                .position(|line| line.contains(name))
                .unwrap_or_else(|| panic!("no {name} row in {lines:#?}"))
        };
        // Largest first, as the listing sorts once the directory opens, and
        // each size read rather than left as a dash.
        assert!(row("large.txt") < row("small.txt"), "{lines:#?}");
        for (name, size) in [
            ("large.txt", canopy_widgets::format::bytes(4096)),
            ("small.txt", canopy_widgets::format::bytes(1)),
        ] {
            let line = &lines[row(name)];
            let view = &line[line.find(name).unwrap()..];
            assert!(view.contains(&size), "{name} shows {size}: {line:?}");
        }
        Ok(())
    }

    #[test]
    fn the_metadata_headings_read_as_labels() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("alpha.txt"), "x")?;
        let mut harness = browser(root.path(), 60, 10)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_column(context, Column::Size, true)
        })?;
        harness.render()?;
        let label = PartialStyle::new()
            .fg(themes::default_dark().orange)
            .attr(Attr::Bold);
        assert!(
            harness.tbuf().contains_text_style("sz", &label),
            "the heading reads as a bold label in the heading colour: {:?}",
            harness.tbuf().lines()[0]
        );
        Ok(())
    }
    #[test]
    fn automatic_sizing_follows_new_listings_within_its_cap() -> anyhow::Result<()> {
        let root = tempdir()?;
        let browsed = root.path().join("browse");
        fs::create_dir_all(browsed.join("short"))?;
        fs::write(browsed.join("a.txt"), "")?;
        fs::write(
            browsed
                .join("short")
                .join("an-entry-name-far-wider-than-a-third.txt"),
            "",
        )?;
        let mut harness = crate::test_support::glyph_browser(&browsed, 60, 10)?;
        harness.render()?;
        assert_eq!(column_widths(&harness)[1], 8, "the listing fits short/");

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.open_selected(context)
        })?;
        harness.render()?;
        let widths = column_widths(&harness);
        // Sixty columns less the frame's four sides leave a budget of 56. The
        // parent column holds the width it took from the directory above,
        // which is one column wider than the listing it now shows.
        assert_eq!(
            widths[..2],
            [9, 18],
            "the new listings resize, got {widths:?}"
        );

        let mut tiny = crate::test_support::glyph_browser(&browsed, 6, 3)?;
        tiny.render()?;
        Ok(())
    }
    #[test]
    fn orders_name_their_new_state_and_refusals_say_why() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::create_dir(root.path().join("folder"))?;
        fs::write(root.path().join("notes.txt"), "text\n")?;
        let mut harness = browser(root.path(), 60, 10)?;
        harness.render()?;
        let mut newest = |command: fn(&mut FileSelect, &mut dyn Context) -> Result<()>| {
            harness.with_root_widget_context(command)?;
            let notice = harness
                .canopy
                .notices()
                .last()
                .map(|notice| (notice.level, notice.message.clone()))
                .expect("the command posts a notice");
            anyhow::Ok(notice)
        };
        let info = |message: &str| (NoticeLevel::Info, message.to_string());
        let warning = |message: &str| (NoticeLevel::Warning, message.to_string());

        // Option toggles leave their notices to the options commands, which
        // name the option and its value.
        assert_eq!(
            newest(|browser, context| browser.set_order(context, Order::Size))?,
            info("size order ascending")
        );
        assert_eq!(
            newest(|browser, context| browser.set_order(context, Order::Size))?,
            info("size order descending"),
            "naming the order again flips it, so the notice names the direction"
        );
        assert_eq!(
            newest(|browser, context| browser.set_order(context, Order::Natural))?,
            info("natural order")
        );

        assert_eq!(
            newest(|browser, context| browser.cycle_tab(context, 1))?,
            warning("no tabs")
        );
        assert_eq!(
            newest(|browser, context| {
                browser.select_named(context, "folder".into())?;
                browser.start_search(context)
            })?,
            warning("nothing to search"),
            "a directory view has nothing to search"
        );
        Ok(())
    }

    #[test]
    fn the_hidden_toggle_filters_the_listing() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join(".secret"), "x")?;
        fs::write(root.path().join("shown.txt"), "x")?;
        let mut harness = browser(root.path(), 60, 10)?;
        harness.render()?;
        let names = |harness: &mut Harness| {
            harness.with_root_widget(|browser: &mut FileSelect| {
                browser
                    .directory
                    .entries
                    .iter()
                    .map(|entry| entry.name.clone())
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(names(&mut harness), ["shown.txt"]);
        assert!(!harness.with_root_widget(|browser: &mut FileSelect| browser.dotfiles_shown()));
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.toggle_dotfiles(context)
        })?;
        harness.render()?;
        assert!(harness.with_root_widget(|browser: &mut FileSelect| browser.dotfiles_shown()));
        assert_eq!(names(&mut harness), [".secret", "shown.txt"]);
        Ok(())
    }
    #[test]
    fn an_order_sorts_the_listing_and_shows_its_column() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::create_dir(root.path().join("folder"))?;
        fs::write(root.path().join("aaa.txt"), "x")?;
        fs::write(root.path().join("zzz.txt"), "x".repeat(64))?;
        let mut harness = browser(root.path(), 60, 10)?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_order(context, Order::Size)
        })?;
        harness.render()?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.order()),
            Order::Size
        );
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.columns()),
            "size",
            "the order shows its column"
        );

        // A new order sorts low to high: directories first, smallest file.
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.direction()),
            SortDirection::Ascending
        );
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "folder".into())?;
            browser.select_by(context, 1)
        })?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
            "aaa.txt"
        );
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_by(context, 1)
        })?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
            "zzz.txt"
        );

        // Naming the same order again flips the direction.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_order(context, Order::Size)
        })?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.direction()),
            SortDirection::Descending
        );
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "folder".into())?;
            browser.select_by(context, 1)
        })?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
            "zzz.txt",
            "descending size ranks the largest first"
        );

        // A different order resets the direction, and the size column goes
        // with the order that read it.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_order(context, Order::Natural)
        })?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.order()),
            Order::Natural
        );
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.direction()),
            SortDirection::Ascending
        );
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.columns()),
            ""
        );
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "folder".into())?;
            browser.select_by(context, 1)
        })?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
            "aaa.txt"
        );
        Ok(())
    }
    #[test]
    fn filtered_metadata_fills_the_pane_and_keeps_the_count_at_the_bottom() -> anyhow::Result<()> {
        let root = tempdir()?;
        for index in 0..60 {
            fs::write(
                root.path().join(format!("file-{index:03}.luau")),
                [b'x'; 42],
            )?;
        }
        for flat in [false, true] {
            let mut harness = browser(root.path(), 90, 24)?;
            if flat {
                harness.script(
                    r#"
                    file_select.set_flat(true)
                    canopy.wait_for(function() return file_select.flat_state() == "complete" end, 2000)
                "#,
                )?;
            }
            harness.script(
                r#"
                file_select.start_fuzzy()
                file_select.set_find_fuzzy(".luau")
                canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
                file_select.find_results()
            "#,
            )?;
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.set_column(context, Column::Size, true)
            })?;
            harness.script(
                r#"canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)"#,
            )?;
            harness.render()?;
            let nodes = harness.with_root_widget(|browser: &mut FileSelect| {
                assert!(browser.active_listing().entries.iter().all(|entry| {
                    entry
                        .metadata
                        .as_ref()
                        .is_some_and(|metadata| metadata.len == 42)
                }));
                browser.nodes.unwrap()
            });
            let (pane, results, status) = harness.canopy.with_root_view(|context| {
                (
                    context.view_of(nodes.find).unwrap().outer,
                    context.view_of(nodes.find_results).unwrap().outer,
                    context.view_of(nodes.find_status).unwrap().outer,
                )
            });
            assert_eq!(
                status.tl.y,
                pane.tl.y + i32::try_from(pane.h)? - 1,
                "count stays at the pane bottom"
            );
            assert_eq!(
                results.h,
                pane.h - 3,
                "only field, heading, and count reserve rows"
            );
            let shows_size = |harness: &Harness| {
                harness
                    .tbuf()
                    .lines()
                    .iter()
                    .any(|line| line.contains(".luau") && line.contains(" 42"))
            };
            assert!(
                shows_size(&harness),
                "filtered rows show sizes: {:?}",
                harness.tbuf().lines()
            );
            harness.script("file_select.select_last()")?;
            harness.render()?;
            assert!(shows_size(&harness), "scrolled rows keep their sizes");
            assert_eq!(
                harness
                    .canopy
                    .with_root_view(|context| context.view_of(nodes.find_status).unwrap().outer),
                status,
                "scrolling cannot move the count row"
            );
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.set_column(context, Column::Size, false)
            })?;
            harness.render()?;
            assert_eq!(
                harness.canopy.with_root_view(|context| context
                    .view_of(nodes.find_results)
                    .unwrap()
                    .outer
                    .h),
                pane.h - 2,
                "hiding metadata returns its heading row to results"
            );
        }
        Ok(())
    }

    #[test]
    fn find_repeats_the_metadata_headings_below_its_field() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("alpha.txt"), "hello")?;
        let mut harness = browser(root.path(), 60, 12)?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_column(context, Column::Size, true)?;
            browser.start_find(context)
        })?;
        harness.render()?;
        let lines = harness.tbuf().lines();
        let field = lines
            .iter()
            .position(|line| line.contains("glob:"))
            .expect("the find field renders");
        assert!(
            lines[field + 1].contains("sz"),
            "the heading follows the field: {:?}",
            lines[field + 1]
        );
        assert!(
            lines[field + 2].contains("<no results>"),
            "the results follow the heading: {:?}",
            lines[field + 2]
        );
        Ok(())
    }
    #[test]
    fn a_column_reads_metadata_and_draws_to_the_right() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("alpha.txt"), "hello")?;
        fs::write(root.path().join("beta.txt"), "hi")?;
        let mut harness = crate::test_support::glyph_browser(root.path(), 60, 8)?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_column(context, Column::Size, true)
        })?;
        harness.render()?;

        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.columns()),
            "size"
        );
        assert!(
            harness.with_root_widget(|browser: &mut FileSelect| {
                browser
                    .directory
                    .entries
                    .iter()
                    .all(|entry| entry.metadata.is_some())
            }),
            "the first column reads the metadata the listing skipped"
        );
        let segment = |harness: &Harness| {
            harness
                .tbuf()
                .lines()
                .iter()
                .find_map(|line| {
                    line.split('│')
                        .find(|part| part.contains("alpha.txt"))
                        .map(str::to_owned)
                })
                .expect("the listing segment renders the entry")
        };
        assert!(
            segment(&harness).contains("alpha.txt") && segment(&harness).trim_end().ends_with('5'),
            "the size sits right of the name: {:?}",
            segment(&harness)
        );
        // The cells take their metadata colours through the app's layer stack,
        // not just in a listing-only harness: one row unselected, one selected.
        let size_cell = |harness: &Harness| -> Option<(Color, Color)> {
            let lines = harness.tbuf().lines();
            let (row, line) = lines
                .iter()
                .enumerate()
                .find(|(_, line)| line.contains("alpha.txt"))?;
            let name = line.find("alpha.txt")?;
            let digit = name + line[name..].find('5')?;
            let cell = harness.buf().get(Point {
                x: u32::try_from(line[..digit].chars().count()).ok()?,
                y: u32::try_from(row).ok()?,
            })?;
            Some((cell.style.fg, cell.style.bg))
        };
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "beta.txt".into())
        })?;
        harness.render()?;
        assert_eq!(
            size_cell(&harness),
            Some((
                themes::default_dark().green,
                themes::default_dark().focus_bg()
            )),
            "an unselected row shows its size in the size colour"
        );
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "alpha.txt".into())
        })?;
        harness.render()?;
        let selected = harness
            .canopy
            .style()
            .resolve("file_select/metadata/selected")
            .fg
            .solid_color();
        assert_eq!(
            size_cell(&harness),
            selected.map(|fg| (fg, themes::default_dark().accent)),
            "a selected row takes the one selection metadata colour"
        );

        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_column(context, Column::Size, false)
        })?;
        harness.render()?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.columns()),
            ""
        );
        assert!(
            segment(&harness).trim_end().ends_with("alpha.txt"),
            "hiding the column drops its cell: {:?}",
            segment(&harness)
        );
        Ok(())
    }
}
