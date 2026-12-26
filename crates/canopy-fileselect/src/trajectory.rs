//! The trajectory and the jumplist: where the browser has been.
//!
//! The trajectory is the browser's history, which back and forward walk. It
//! records every move of the user's: each directory the listing goes to,
//! each file the view takes the keys for, and each jump inside a document.
//! A place keeps the selection, the view's position, and the side that had
//! the keys as the browser left it, so a move of the selection or the view
//! changes the place rather than adding one. Moves the browser makes for a
//! host, such as a mode that places the listing, are not recorded.
//!
//! The jumplist holds the places that jumps left and reached: a followed
//! link, a bookmark or recent pick, an accepted find result, a jump inside a
//! document. Each place shows once, at its newest, and back does not change
//! the list.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use canopy::{
    Context, ViewContext,
    error::{Error, Result},
    geom::Point,
    layout::ScrollOp,
    runtime::NoticePost,
};
use canopy_markdown::{Markdown, ReaderPosition, ViewType};
use canopy_widgets::{Editor, TableReader, editor::TextPosition};

use crate::{
    FileSelect, Position, ViewPane,
    trail::{self, Trail},
};

/// Locations the trajectory and the jumplist each hold before they drop
/// the oldest.
const LIMIT: usize = 500;

/// One place in the trajectory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Location {
    /// The directory and the selected entry.
    pub(crate) position: Position,
    /// The links crossed to reach `position.directory`, which a restore
    /// crosses again while they still lead there.
    pub(crate) trail: Trail,
    /// Which side has the keys.
    pub(crate) keys: Keys,
    /// Where the view shows a file, when it shows one.
    pub(crate) view: Option<ViewSpot>,
}

impl Location {
    /// Whether both name the same directory and entry.
    fn same_place(&self, other: &Self) -> bool {
        self.position == other.position
    }

    /// Whether both name the same directory and entry, reached the same
    /// way.
    fn same_route(&self, other: &Self) -> bool {
        self.same_place(other) && self.trail == other.trail
    }

    /// Whether both are one spot of the history, which a move of the
    /// selection or the view changes rather than leaves: the listing of one
    /// directory, or the view of one file, reached the same way.
    fn same_spot(&self, other: &Self) -> bool {
        self.keys == other.keys
            && self.position.directory == other.position.directory
            && self.trail == other.trail
            && (self.keys == Keys::Listing || self.position.selected == other.position.selected)
    }

    /// The location as the listing shows it, with the listing's keys.
    fn listing(&self) -> Self {
        Self {
            keys: Keys::Listing,
            view: None,
            ..self.clone()
        }
    }

    /// Return the place as a host lists it, at `index`, standing there when
    /// `current` is set.
    fn place(&self, index: usize, current: bool) -> HistoryPlace {
        let position = &self.position;
        let directory = trail::logical(self.trail.within(None), &position.directory);
        let view = self.keys == Keys::View;
        HistoryPlace {
            path: match &position.selected {
                Some(name) if view => directory.join(name),
                _ => directory,
            },
            view,
            current,
            index,
        }
    }
}

/// A place of the browser's history, as a host lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryPlace {
    /// The place, spelled as walked through the links the browser crossed:
    /// the file the view read, or the directory the listing showed.
    pub path: PathBuf,
    /// Whether the view had the keys there, reading the file at `path`.
    pub view: bool,
    /// Whether the browser stands there.
    pub current: bool,
    /// The place's index, which [`FileSelect::go_to_history`] takes.
    pub index: usize,
}

/// Which side of the browser has the keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Keys {
    /// The listing.
    Listing,
    /// The view.
    View,
}

/// Where a view shows its file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ViewSpot {
    /// The Markdown reader's position, without its epoch, which a reload
    /// replaces.
    Markdown {
        /// The view type.
        view: ViewType,
        /// The source byte at the reading position.
        source_byte: usize,
        /// The viewport row of that byte.
        viewport_row: u32,
        /// The horizontal offset.
        horizontal: u32,
    },
    /// The text view's first visible logical line, which survives a change
    /// of wrapping, and its horizontal offset.
    Text {
        /// The logical line.
        line: usize,
        /// The horizontal offset.
        horizontal: u32,
    },
    /// The table reader's scroll offset and first column shown.
    Table {
        /// The scroll offset in display lines, which a change of width
        /// rewraps.
        row: u32,
        /// The first column shown.
        first_column: usize,
    },
    /// The paged visual viewer's zero-based page index.
    Paged {
        /// Zero-based page index.
        page: usize,
    },
}

/// The places the browser went, oldest first, and the one it stands on.
#[derive(Clone, Debug, Default)]
pub(crate) struct Trajectory {
    /// The places, oldest first.
    entries: Vec<Location>,
    /// The place the browser stands on, or last stood on before a move the
    /// trajectory does not record.
    index: usize,
}

impl Trajectory {
    /// Return the index of the place the browser stands on at `live`.
    fn standing(&self, live: &Location) -> Option<usize> {
        self.entries
            .get(self.index)
            .filter(|entry| entry.same_spot(live))
            .map(|_| self.index)
    }

    /// Record `location` after the place the browser stands on, dropping
    /// the places ahead, and stand on it. Return whether the oldest place
    /// gave way.
    fn push(&mut self, location: Location) -> bool {
        self.entries.truncate(self.index + 1);
        self.entries.push(location);
        let dropped = self.entries.len() > LIMIT;
        if dropped {
            self.entries.remove(0);
        }
        self.index = self.entries.len() - 1;
        dropped
    }

    /// Keep `live` as the place the browser stands on: bring that place up
    /// to date, or, when the browser stands elsewhere, record it.
    fn hold(&mut self, live: Location) {
        match self.standing(&live) {
            Some(index) => self.entries[index] = live,
            None => {
                self.push(live);
            }
        }
    }

    /// Record a move from `departure` to `arrival`: the place left keeps
    /// how the browser left it, and the place reached follows it. A move
    /// within one spot changes that spot alone.
    pub(crate) fn advance(&mut self, departure: Option<Location>, arrival: Location) {
        if self.standing(&arrival).is_none()
            && let Some(departure) = departure
        {
            self.hold(departure);
        }
        self.hold(arrival);
    }

    /// Bring the place the browser stands on up to date with `live`, while
    /// it is still that spot, as the view gives up the keys.
    pub(crate) fn refresh(&mut self, live: Location) {
        if let Some(index) = self.standing(&live) {
            self.entries[index] = live;
        }
    }

    /// Replace the place the browser stands on with `live`, when a restore
    /// of that place fell back to another, or dropped links of its trail
    /// that changed.
    ///
    /// A later step back then goes past the place, rather than to it again,
    /// and does not check the dropped links again.
    pub(crate) fn settle(&mut self, live: Location) {
        if let Some(entry) = self.entries.get_mut(self.index)
            && !entry.same_route(&live)
        {
            *entry = live;
        }
    }

    /// The trajectory after a step of `delta` from `live`, the location the
    /// browser stands on, and the location the step restores. None when there
    /// is nowhere to go.
    ///
    /// A step back from a place the trajectory does not hold records it
    /// first. A step forward from there goes on from the place the browser
    /// last stood on, and keeps the places ahead. A step passes over places
    /// that are where the browser stands already, such as places that
    /// restores fell back to, so each step moves.
    ///
    /// The caller adopts the new trajectory only once it has restored the
    /// location, so a failed step changes nothing.
    pub(crate) fn step(&self, live: Location, delta: isize) -> Option<(Self, Location)> {
        let mut next = self.clone();
        let here = live.clone();
        match next.standing(&live) {
            // Standing on the place: it takes the live view position, so a
            // step back to it returns to where the reader left it.
            Some(index) => next.entries[index] = live,
            None if delta < 0 => {
                next.push(live);
            }
            None => {}
        }
        let mut target = next.index.checked_add_signed(delta)?;
        while *next.entries.get(target)? == here {
            target = target.checked_add_signed(delta.signum())?;
        }
        let location = next.entries.get(target)?.clone();
        next.index = target;
        Some((next, location))
    }

    /// The trajectory after a step from `live` to the place at `target`, an
    /// index into the places oldest first, and the location the step
    /// restores. None when there is no such place.
    ///
    /// A step to the place the browser last stood on, or to one before it,
    /// records `live` first, as a step back does, so a step forward returns
    /// there. The caller adopts the new trajectory as for [`Self::step`].
    fn step_to(&self, live: Location, mut target: usize) -> Option<(Self, Location)> {
        let mut next = self.clone();
        match next.standing(&live) {
            Some(index) => next.entries[index] = live,
            None if target <= next.index && next.push(live) => {
                target = target.checked_sub(1)?;
            }
            None => {}
        }
        let location = next.entries.get(target)?.clone();
        next.index = target;
        Some((next, location))
    }

    /// Return the places newest first, as a host lists them, with the one
    /// `live` stands on marked.
    fn places(&self, live: Option<&Location>) -> Vec<HistoryPlace> {
        let standing = live.and_then(|live| self.standing(live));
        self.entries
            .iter()
            .enumerate()
            .rev()
            .map(|(index, entry)| entry.place(index, standing == Some(index)))
            .collect()
    }
}

/// The places that jumps left and reached, oldest first. A place shows
/// once, at its newest.
#[derive(Clone, Debug, Default)]
pub(crate) struct Jumplist {
    /// The places, oldest first.
    entries: Vec<Location>,
}

impl Jumplist {
    /// Add `location` as the newest place, in place of the spot it was.
    fn add(&mut self, location: Location) {
        self.entries.retain(|entry| !entry.same_spot(&location));
        self.entries.push(location);
        if self.entries.len() > LIMIT {
            self.entries.remove(0);
        }
    }

    /// Return the places newest first, as a host lists them, with the one
    /// `live` stands on marked.
    fn places(&self, live: Option<&Location>) -> Vec<HistoryPlace> {
        self.entries
            .iter()
            .enumerate()
            .rev()
            .map(|(index, entry)| {
                let current = live.is_some_and(|live| entry.same_spot(live));
                entry.place(index, current)
            })
            .collect()
    }
}

impl FileSelect {
    /// Return where the browser stands, or none when no listing shows.
    ///
    /// While a flat listing seeks a file, the browser stands on that file, at
    /// the view position waiting for it.
    pub(crate) fn live_location(&self, context: &dyn ViewContext) -> Option<Location> {
        if self.fixed_file.is_some() {
            return None;
        }
        let nodes = self.nodes.as_ref()?;
        let keys = if self.view_keeps_keys(context) {
            Keys::View
        } else {
            Keys::Listing
        };
        if let Some(sought) = self.seeking() {
            let view = match &self.pending_view {
                Some(PendingView {
                    path,
                    target: PendingTarget::Spot(spot),
                }) if path == sought => Some(*spot),
                _ => None,
            };
            return Some(Location {
                position: self.position(),
                trail: self.trail.clone(),
                keys,
                view,
            });
        }
        let file = self
            .selected_entry()
            .is_some_and(|entry| !entry.leads_to_directory());
        let view = match self.view_pane {
            ViewPane::Markdown if file => context
                .with_widget(nodes.markdown, |reader: &Markdown| reader.position(context))
                .ok()
                .map(markdown_spot),
            ViewPane::Table if file => {
                let row = context.view_of(nodes.table).map(|view| view.scroll.y)?;
                context
                    .with_widget(
                        nodes.table,
                        |reader: &TableReader| Ok(reader.first_column()),
                    )
                    .ok()
                    .map(|first_column| ViewSpot::Table { row, first_column })
            }
            ViewPane::Text if file => {
                let scroll = context.view_of(nodes.view).map(|view| view.scroll)?;
                context
                    .with_widget(nodes.view, |editor: &Editor| {
                        Ok(editor.position_at(Point { x: 0, y: scroll.y }).line)
                    })
                    .ok()
                    .map(|line| ViewSpot::Text {
                        line,
                        horizontal: scroll.x,
                    })
            }
            ViewPane::Paged if file => context
                .with_widget(nodes.paged, |pane: &crate::paged_pane::PagedImagePane| {
                    Ok(pane.page())
                })
                .ok()
                .map(|page| ViewSpot::Paged { page }),
            _ => None,
        };
        Some(Location {
            position: self.position(),
            trail: self.trail.clone(),
            keys,
            view,
        })
    }

    /// Keep the position of the file the view reads, as the view gives up
    /// the keys. Peeking at a find result does not alter history.
    pub(crate) fn refresh_view_location(&mut self, context: &dyn Context) {
        if self.find.is_none()
            && self.view_keeps_keys(context)
            && let Some(live) = self.live_location(context)
        {
            self.trajectory.refresh(live);
        }
    }

    /// Record the move to the file the view now takes the keys for, from
    /// the listing that selects it. Peeking at a find result leaves history
    /// untouched until a result is accepted.
    pub(crate) fn record_view_focus(&mut self, context: &dyn Context) {
        if self.find.is_some() {
            return;
        }
        let shows_file = matches!(
            self.view_pane,
            ViewPane::Text
                | ViewPane::Markdown
                | ViewPane::Table
                | ViewPane::Image
                | ViewPane::Animated
                | ViewPane::Paged
                | ViewPane::Strip
        ) && self
            .selected_entry()
            .is_some_and(|entry| !entry.leads_to_directory());
        if shows_file && let Some(arrival) = self.live_location(context) {
            self.trajectory.advance(Some(arrival.listing()), arrival);
        }
    }

    /// Record a move of the user's from `departure`, where the browser
    /// stood before it, to where it stands now.
    pub(crate) fn record_move(&mut self, context: &dyn Context, departure: Option<Location>) {
        if let Some(arrival) = self.live_location(context) {
            self.trajectory.advance(departure, arrival);
        }
    }

    /// Remember where the browser stands before a find moves the selection,
    /// for the jump that may follow.
    ///
    /// | Mark | Event | Next |
    /// | --- | --- | --- |
    /// | any | the outer find opens | marked here |
    /// | marked | a nested jump opens or closes | marked |
    /// | marked | a jump succeeds, which closes the find | recorded, cleared |
    /// | marked | the outer find closes in any other way | cleared |
    pub(crate) fn mark_jump_origin(&mut self, context: &dyn Context) {
        self.jump_origin = self.live_location(context);
    }

    /// The origin of a jump about to happen: the one that the open find
    /// marked, or where the browser stands. The jump closes the find, so it
    /// asks before it moves.
    pub(crate) fn jump_origin(&self, context: &dyn Context) -> Option<Location> {
        self.jump_origin
            .clone()
            .or_else(|| self.live_location(context))
    }

    /// Record a jump from `origin` once the jump succeeds, in the
    /// trajectory and the jumplist.
    pub(crate) fn record_jump(&mut self, context: &dyn Context, origin: Option<Location>) {
        let Some(arrival) = self.live_location(context) else {
            return;
        };
        if let Some(origin) = &origin {
            self.jumplist.add(origin.clone());
        }
        self.jumplist.add(arrival.clone());
        self.trajectory.advance(origin, arrival);
    }

    /// Record `jumps`, the positions that the reader left as it jumped inside
    /// its document: the place it left keeps its position, and each jump adds
    /// the place it reached.
    pub(crate) fn record_reader_jumps(
        &mut self,
        context: &dyn Context,
        jumps: Vec<ReaderPosition>,
    ) {
        if jumps.is_empty() {
            return;
        }
        let Some(live) = self.live_location(context) else {
            return;
        };
        // Each jump left where the one before it arrived, and the last
        // arrived where the reader stands.
        let mut departures = jumps.into_iter().map(|jump| Location {
            view: Some(markdown_spot(jump)),
            ..live.clone()
        });
        if let Some(first) = departures.next() {
            self.jumplist.add(first.clone());
            self.trajectory.hold(first);
        }
        for departure in departures {
            self.trajectory.push(departure);
        }
        self.jumplist.add(live.clone());
        self.trajectory.push(live);
    }

    /// Step `delta` along the trajectory: -1 for back, 1 for forward.
    pub(crate) fn step_trajectory(
        &mut self,
        context: &mut dyn Context,
        delta: isize,
    ) -> Result<()> {
        self.restore_step(context, |trajectory, live| trajectory.step(live, delta))
    }

    /// Return the places of the history, newest first, for a host that
    /// lists them.
    #[must_use]
    pub fn history(&self, context: &dyn ViewContext) -> Vec<HistoryPlace> {
        self.trajectory.places(self.live_location(context).as_ref())
    }

    /// Return the places of the jumplist, newest first, for a host that
    /// lists them.
    #[must_use]
    pub fn jumps(&self, context: &dyn ViewContext) -> Vec<HistoryPlace> {
        self.jumplist.places(self.live_location(context).as_ref())
    }

    /// Jump to the place of the jumplist at `index`, as
    /// [`Self::go_to_jump`] does.
    pub(crate) fn jump_to_place(&mut self, context: &mut dyn Context, index: usize) -> Result<()> {
        let Some(target) = self.jumplist.entries.get(index).cloned() else {
            return Ok(());
        };
        let origin = self.jump_origin(context);
        self.restore_location(context, &target)?;
        self.record_jump(context, origin);
        Ok(())
    }

    /// Step to the place of the trajectory at `index`, as
    /// [`Self::go_to_history`] does.
    pub(crate) fn step_to_history(
        &mut self,
        context: &mut dyn Context,
        index: usize,
    ) -> Result<()> {
        self.restore_step(context, |trajectory, live| trajectory.step_to(live, index))
    }

    /// Restore the location `step` finds from the live location, and adopt
    /// the trajectory it returns once the restore succeeds.
    fn restore_step(
        &mut self,
        context: &mut dyn Context,
        step: impl FnOnce(&Trajectory, Location) -> Option<(Trajectory, Location)>,
    ) -> Result<()> {
        let Some(live) = self.live_location(context) else {
            return Ok(());
        };
        let Some((next, target)) = step(&self.trajectory, live) else {
            return Ok(());
        };
        self.restore_location(context, &target)?;
        self.trajectory = next;
        // A restore that fell back stands elsewhere, and its entry follows.
        if let Some(live) = self.live_location(context) {
            self.trajectory.settle(live);
        }
        Ok(())
    }

    /// Show `location` again: its directory and entry, the side that had the
    /// keys, and the view position.
    ///
    /// A gone entry leaves its directory listed with the listing keyed. A gone
    /// directory, or one that cannot be read, falls back to its nearest
    /// ancestor that can be read, so the rest of the trajectory stays
    /// reachable. A notice says so. A later failure, such as one to show the
    /// panes, is an error.
    fn restore_location(&mut self, context: &mut dyn Context, location: &Location) -> Result<()> {
        let mut directory = location.position.directory.clone();
        let mut selected = location.position.selected.clone();
        let mut notice = None;
        loop {
            // Entering changes nothing when it fails, so a directory that is
            // gone or cannot be read gives way to its parent.
            if matches!(exists(&directory), Ok(true))
                && let Ok(entry) =
                    self.enter_recorded(&directory, selected.as_deref(), &location.trail)
            {
                if let Some(gone) = entry {
                    notice = Some(format!("{gone} is gone"));
                    selected = None;
                }
                break;
            }
            let problem = if matches!(exists(&directory), Ok(false)) {
                "is gone"
            } else {
                "cannot be read"
            };
            notice.get_or_insert_with(|| format!("{} {problem}", directory.display()));
            selected = None;
            directory = fallback(&directory)?;
        }
        self.sync_panes(context)?;
        // An entry the listing filters out, such as a hidden file, is as
        // good as gone; the listing selects another. A flat listing says so
        // once the page that holds the entry arrives.
        if let Some(name) = &selected {
            if let Some(flat) = &mut self.flat {
                flat.seek_notice = Some(name.clone());
            } else if self
                .selected_entry()
                .is_none_or(|entry| entry.name != *name)
            {
                notice = Some(format!("{name} is gone"));
                selected = None;
            }
        }
        self.pending_view = None;
        match location.keys {
            Keys::View if selected.is_some() => {
                self.give_view_keys(context)?;
                if let (Some(spot), Some(path)) = (location.view, self.selected_path()) {
                    self.pending_view = Some(PendingView {
                        path,
                        target: PendingTarget::Spot(spot),
                    });
                    context.request_poll()?;
                }
            }
            _ => self.give_listing_keys(context)?,
        }
        match notice {
            Some(notice) => context.notify(NoticePost::warning(notice)),
            None => Ok(()),
        }
    }

    /// List the recorded `directory` with `selected` selected, through the
    /// recorded `trail`, and return the selected name when that entry is
    /// gone.
    ///
    /// The trail keeps the links that still lead where they led, and to the
    /// directory the restore enters, which can be an ancestor of the
    /// recorded one. A failure to read the directory or its entry changes
    /// nothing.
    fn enter_recorded(
        &mut self,
        directory: &Path,
        selected: Option<&str>,
        trail: &Trail,
    ) -> Result<Option<String>> {
        let gone = match selected {
            Some(name) if !exists(&directory.join(name))? => Some(name.to_owned()),
            _ => None,
        };
        #[cfg(test)]
        tests::before_entry(directory);
        let canonical = fs::canonicalize(directory)
            .map_err(|error| crate::path::io_error(directory, &error))?;
        let trail = trail.validated(&canonical);
        self.navigate_to(canonical, selected.filter(|_| gone.is_none()), trail)?;
        Ok(gone)
    }

    /// Restore a position saved with [`FileSelect::view_position`] for the
    /// same Markdown file. A host can call this immediately after mounting
    /// the viewer. The reader waits for the text and its layout.
    pub fn restore_view_position(
        &mut self,
        context: &mut dyn Context,
        position: ReaderPosition,
    ) -> Result<()> {
        if self.view_pane == ViewPane::Markdown
            && let Some(path) = self.selected_path()
        {
            self.pending_view = Some(PendingView {
                path,
                target: PendingTarget::Spot(markdown_spot(position)),
            });
            self.apply_pending_view(context)?;
        }
        Ok(())
    }

    /// Drop the pending view position if it cannot apply to what the view
    /// shows: it belongs to another file, or its target needs another pane.
    pub(crate) fn drop_unmatched_pending_view(&mut self) {
        let Some(pending) = &self.pending_view else {
            return;
        };
        let pane = match pending.target {
            PendingTarget::Anchor(_) | PendingTarget::Spot(ViewSpot::Markdown { .. }) => {
                ViewPane::Markdown
            }
            PendingTarget::Spot(ViewSpot::Text { .. }) => ViewPane::Text,
            PendingTarget::Spot(ViewSpot::Table { .. }) => ViewPane::Table,
            PendingTarget::Spot(ViewSpot::Paged { .. }) => ViewPane::Paged,
        };
        let selected = self
            .selected_entry()
            .is_some_and(|entry| entry.path == pending.path);
        if !selected || pane != self.view_pane {
            self.pending_view = None;
        }
    }

    /// Apply a pending view position once the file it names shows and its
    /// view is ready: a followed link's anchor, or a restored position.
    pub(crate) fn apply_pending_view(&mut self, context: &mut dyn Context) -> Result<()> {
        let Some(pending) = &self.pending_view else {
            return Ok(());
        };
        // A flat listing selects its file once the page that holds it
        // arrives.
        if self.flat_seeking().is_some() {
            return Ok(());
        }
        if self
            .selected_entry()
            .is_none_or(|entry| entry.path != pending.path)
        {
            self.pending_view = None;
            return Ok(());
        }
        let nodes = self.nodes()?;
        match pending.target.clone() {
            PendingTarget::Spot(ViewSpot::Text { line, horizontal }) => {
                if self.view_pane != ViewPane::Text {
                    return Ok(());
                }
                let y = context.with_widget(nodes.view, |editor: &Editor| {
                    Ok(editor.point_at(TextPosition { line, column: 0 }).y)
                })?;
                self.pending_view = None;
                context.scroll_node(nodes.view, ScrollOp::To(Point { x: horizontal, y }))?;
            }
            PendingTarget::Spot(ViewSpot::Paged { page }) => {
                if self.view_pane != ViewPane::Paged {
                    return Ok(());
                }
                self.pending_view = None;
                self.request_paged_page(context, page)?;
            }
            PendingTarget::Spot(ViewSpot::Table { row, first_column }) => {
                if self.view_pane != ViewPane::Table {
                    return Ok(());
                }
                self.pending_view = None;
                context.with_widget_mut(nodes.table, |reader: &mut TableReader, context| {
                    reader.set_first_column(first_column);
                    context.scroll(ScrollOp::To(Point { x: 0, y: row }));
                    Ok(())
                })?;
            }
            PendingTarget::Anchor(anchor) => {
                // Only the shown document knows its anchors.
                if self.view_pane != ViewPane::Markdown
                    || !context
                        .with_widget(nodes.markdown, |reader: &Markdown| Ok(reader.ready()))?
                {
                    return Ok(());
                }
                self.pending_view = None;
                context.with_widget_mut(nodes.markdown, |reader: &mut Markdown, context| {
                    reader.reveal_anchor(context, &anchor).map(|_| ())
                })?;
            }
            PendingTarget::Spot(ViewSpot::Markdown {
                view,
                source_byte,
                viewport_row,
                horizontal,
            }) => {
                // History restores the place's position. The view order and
                // the pick choose the view, so a place shown raw now restores
                // nothing in the reader.
                if self.view_pane != ViewPane::Markdown
                    || self.images.loading()
                    || context.with_widget(nodes.markdown, |reader: &Markdown| {
                        Ok(reader.requested_view_type() != view)
                    })?
                {
                    return Ok(());
                }
                self.pending_view = None;
                context.with_widget_mut(nodes.markdown, |reader: &mut Markdown, context| {
                    let position = ReaderPosition {
                        epoch: reader.epoch(),
                        view,
                        source_byte,
                        reading: None,
                        viewport_row,
                        horizontal,
                    };
                    reader.restore_position(context, position)
                })?;
            }
        }
        Ok(())
    }
}

/// A view position waiting for its file to show.
///
/// | State | Event | Next |
/// | --- | --- | --- |
/// | `None` | a jump or a followed link | `Some` |
/// | `Some` | its pane shows its file, ready | applied, `None` |
/// | `Some` | the selection leaves its file | `None` |
/// | `Some` | a reload, while its target needs another pane | `None` |
#[derive(Clone, Debug)]
pub(crate) struct PendingView {
    /// The file the position belongs to.
    pub(crate) path: PathBuf,
    /// What to show in it.
    pub(crate) target: PendingTarget,
}

/// What a pending view position shows.
#[derive(Clone, Debug)]
pub(crate) enum PendingTarget {
    /// A followed link's heading or block anchor.
    Anchor(String),
    /// A recorded view position.
    Spot(ViewSpot),
}

/// The epoch-free spot of a reader position.
fn markdown_spot(position: ReaderPosition) -> ViewSpot {
    ViewSpot::Markdown {
        view: position.view,
        source_byte: position.source_byte,
        viewport_row: position.viewport_row,
        horizontal: position.horizontal,
    }
}

/// Return the directory a restore falls back to from `directory`: its parent.
/// The filesystem root has none, which ends the restore.
fn fallback(directory: &Path) -> Result<PathBuf> {
    directory
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| Error::Invalid("no recorded directory remains".into()))
}

/// Whether `path` exists. A path that cannot be read for another reason is
/// an error, not absence.
fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(Error::Invalid(format!("{}: {error}", path.display()))),
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, path::PathBuf};

    use super::*;

    /// A test's action just before a restore enters a directory.
    type Hook = Box<dyn FnOnce(&Path)>;

    thread_local! {
        static BEFORE_ENTRY: RefCell<Option<Hook>> = RefCell::new(None);
    }

    /// Run the hook a test set, once, before a restore enters `directory`.
    pub(super) fn before_entry(directory: &Path) {
        if let Some(hook) = BEFORE_ENTRY.with(|hook| hook.borrow_mut().take()) {
            hook(directory);
        }
    }

    fn at(file: &str, line: usize) -> Location {
        Location {
            position: Position {
                directory: PathBuf::from("/d"),
                selected: Some(file.into()),
            },
            trail: Trail::default(),
            keys: Keys::View,
            view: Some(ViewSpot::Text {
                line,
                horizontal: 0,
            }),
        }
    }

    /// The listing of `directory`, with `selected` selected.
    fn listing(directory: &str, selected: Option<&str>) -> Location {
        Location {
            position: Position {
                directory: PathBuf::from(directory),
                selected: selected.map(Into::into),
            },
            trail: Trail::default(),
            keys: Keys::Listing,
            view: None,
        }
    }

    /// A trajectory of the moves through `places`, each from the one
    /// before it.
    fn walked(places: &[Location]) -> Trajectory {
        let mut t = Trajectory::default();
        let mut departure = None;
        for place in places {
            t.advance(departure, place.clone());
            departure = Some(place.clone());
        }
        t
    }

    #[test]
    fn settling_keeps_a_trail_that_a_restore_dropped() {
        use crate::trail::Crossing;

        let mut linked = at("a.md", 1);
        linked.trail = Trail::default().then(Crossing {
            origin: PathBuf::from("/repo"),
            name: "plans".into(),
            target: PathBuf::from("/d"),
        });
        let trajectory = walked(&[linked.clone()]);
        let (mut next, restored) = trajectory.step(at("b.md", 1), -1).expect("a step back");
        assert_eq!(restored, linked);
        // The restore found the link changed, and stands at the same place
        // without it.
        let dropped = at("a.md", 1);
        next.settle(dropped.clone());
        assert_eq!(next.entries[next.index], dropped);
    }

    fn back(trajectory: &mut Trajectory, live: Location) -> Option<Location> {
        let (next, target) = trajectory.step(live, -1)?;
        *trajectory = next;
        Some(target)
    }

    fn forward(trajectory: &mut Trajectory, live: Location) -> Option<Location> {
        let (next, target) = trajectory.step(live, 1)?;
        *trajectory = next;
        Some(target)
    }

    #[test]
    fn back_and_forward_walk_every_move() {
        let (a, b) = (listing("/a", None), listing("/a/b", None));
        let mut t = walked(&[a.clone(), b.clone(), at("x", 0)]);
        assert_eq!(back(&mut t, at("x", 4)), Some(b.clone()));
        assert_eq!(back(&mut t, b.clone()), Some(a.clone()));
        assert!(
            back(&mut t, a.clone()).is_none(),
            "nowhere to go at the start"
        );
        assert_eq!(forward(&mut t, a), Some(b.clone()));
        // Forward returns to where the view was left.
        assert_eq!(forward(&mut t, b), Some(at("x", 4)));
    }

    #[test]
    fn a_place_keeps_the_selection_it_was_left_with() {
        let mut t = walked(&[listing("/a", Some("one"))]);
        // The selection moved to two before the move to b.
        t.advance(Some(listing("/a", Some("two"))), listing("/b", None));
        assert_eq!(t.entries.len(), 2, "a selection move is no place");
        assert_eq!(
            back(&mut t, listing("/b", None)),
            Some(listing("/a", Some("two")))
        );
    }

    #[test]
    fn a_file_the_view_reads_follows_its_listing() {
        let mut t = walked(&[listing("/d", Some("a"))]);
        // The view takes the keys for b from the listing that selects it.
        t.advance(Some(listing("/d", Some("b"))), at("b", 0));
        assert_eq!(back(&mut t, at("b", 7)), Some(listing("/d", Some("b"))));
        // The view taking the keys for the file it reads again adds nothing.
        let mut t = walked(&[listing("/d", Some("b")), at("b", 3)]);
        t.advance(Some(listing("/d", Some("b"))), at("b", 5));
        assert_eq!(t.entries.len(), 2);
        assert_eq!(t.entries[1], at("b", 5));
    }

    #[test]
    fn a_new_move_drops_the_places_ahead() {
        let (a, b, c, d) = (
            listing("/a", None),
            listing("/b", None),
            listing("/c", None),
            listing("/d", None),
        );
        let mut history = walked(&[a, b.clone(), c.clone()]);
        assert_eq!(back(&mut history, c), Some(b.clone()));
        history.advance(Some(b.clone()), d.clone());
        assert!(forward(&mut history, d.clone()).is_none());
        assert_eq!(back(&mut history, d), Some(b));
    }

    #[test]
    fn jumps_inside_a_file_each_add_a_place() {
        let mut t = walked(&[at("a", 0)]);
        t.hold(at("a", 10));
        t.push(at("a", 40));
        t.push(at("a", 80));
        assert_eq!(back(&mut t, at("a", 85)), Some(at("a", 40)));
        assert_eq!(back(&mut t, at("a", 40)), Some(at("a", 10)));
        assert!(back(&mut t, at("a", 10)).is_none());
    }

    #[test]
    fn a_step_back_from_an_unrecorded_move_records_the_new_place() {
        let (a, b, d) = (
            listing("/a", None),
            listing("/b", None),
            listing("/d", None),
        );
        let mut t = walked(&[a.clone(), b.clone()]);
        assert_eq!(back(&mut t, b), Some(a.clone()));
        // A host's move reaches d without a record; back from there returns
        // to a, and d replaces what lay ahead.
        assert_eq!(back(&mut t, d.clone()), Some(a.clone()));
        assert_eq!(forward(&mut t, a), Some(d));
    }

    #[test]
    fn a_step_forward_from_an_unrecorded_move_keeps_the_way_ahead() {
        let (a, b, c) = (
            listing("/a", None),
            listing("/b", None),
            listing("/c", None),
        );
        let mut t = walked(&[a.clone(), b.clone(), c.clone()]);
        assert_eq!(back(&mut t, c.clone()), Some(b.clone()));
        assert_eq!(back(&mut t, b.clone()), Some(a));
        assert_eq!(forward(&mut t, listing("/d", None)), Some(b.clone()));
        assert_eq!(forward(&mut t, b), Some(c.clone()));
        assert!(forward(&mut t, c).is_none());
    }

    #[test]
    fn a_settled_place_takes_the_place_a_restore_reached() {
        let (a, gone, b, other) = (
            listing("/a", None),
            listing("/gone", None),
            listing("/b", None),
            listing("/other", None),
        );
        let mut history = walked(&[a.clone(), gone.clone(), b.clone()]);
        assert_eq!(back(&mut history, b.clone()), Some(gone));
        history.settle(other.clone());
        assert_eq!(back(&mut history, other.clone()), Some(a.clone()));
        assert_eq!(forward(&mut history, a), Some(other.clone()));
        assert_eq!(forward(&mut history, other), Some(b));
    }

    #[test]
    fn a_step_passes_over_places_where_the_browser_stands() {
        let (a, b) = (listing("/a", None), listing("/b", None));
        let mut t = walked(&[a.clone(), b.clone()]);
        // Two restores fell back to b, which their places now name.
        t.push(b.clone());
        t.push(b.clone());
        assert_eq!(back(&mut t, b.clone()), Some(a.clone()));
        assert_eq!(forward(&mut t, a), Some(b.clone()));
        assert!(forward(&mut t, b).is_none(), "nothing ahead but here");
    }

    fn step_to(trajectory: &mut Trajectory, live: Location, target: usize) -> Option<Location> {
        let (next, location) = trajectory.step_to(live, target)?;
        *trajectory = next;
        Some(location)
    }

    #[test]
    fn a_step_to_a_place_keeps_the_way_back_and_ahead() {
        let (a, b, c, d) = (
            listing("/a", None),
            listing("/b", None),
            listing("/c", None),
            listing("/d", None),
        );
        let mut history = walked(&[a.clone(), b.clone(), c.clone()]);
        // Off the places after a host's move, a step to the first records
        // the live place, so forward reaches it again.
        assert_eq!(step_to(&mut history, d.clone(), 0), Some(a.clone()));
        assert!(back(&mut history, a.clone()).is_none());
        assert_eq!(forward(&mut history, a), Some(b.clone()));
        // Standing on a place, a step ahead keeps what lies between.
        assert_eq!(step_to(&mut history, b, 3), Some(d.clone()));
        assert_eq!(back(&mut history, d), Some(c.clone()));
        assert!(step_to(&mut history, c, 9).is_none(), "no such place");
    }

    #[test]
    fn a_step_to_a_place_finds_it_past_a_dropped_oldest() {
        let full = || {
            let mut t = Trajectory::default();
            for line in 0..LIMIT {
                t.push(at(&format!("f{line}"), 0));
            }
            t
        };
        let mut t = full();
        // The live place takes the last slot, and the oldest goes.
        assert_eq!(step_to(&mut t, at("b", 0), 5), Some(at("f5", 0)));
        assert!(step_to(&mut t, at("f5", 0), LIMIT).is_none());
        assert!(
            step_to(&mut full(), at("b", 0), 0).is_none(),
            "the oldest place is gone"
        );
    }

    #[test]
    fn the_filesystem_root_has_no_fallback() {
        assert!(fallback(Path::new("/")).is_err());
        assert_eq!(fallback(Path::new("/a/b")).ok(), Some(PathBuf::from("/a")));
    }

    #[test]
    fn leaving_the_view_keeps_where_it_read() {
        let mut t = walked(&[at("a", 0)]);
        t.refresh(at("a", 12));
        t.advance(Some(at("a", 12)), at("b", 0));
        assert_eq!(back(&mut t, at("b", 0)), Some(at("a", 12)));
        // Refreshing never moves a place to another spot.
        t.refresh(at("c", 3));
        assert_eq!(forward(&mut t, at("a", 12)), Some(at("b", 0)));
    }

    #[test]
    fn the_trajectory_is_bounded() {
        let mut t = Trajectory::default();
        for line in 0..LIMIT + 20 {
            t.push(at(&format!("f{line}"), 0));
        }
        assert_eq!(t.entries.len(), LIMIT);
        assert_eq!(t.entries[0], at("f20", 0));
    }

    #[test]
    fn the_jumplist_keeps_each_spot_once_at_its_newest() {
        let mut jumps = Jumplist::default();
        jumps.add(listing("/a", Some("one")));
        jumps.add(at("x", 0));
        jumps.add(listing("/a", Some("two")));
        let places = jumps.places(Some(&listing("/a", Some("three"))));
        let shown: Vec<_> = places
            .iter()
            .map(|place| (place.path.clone(), place.view, place.current))
            .collect();
        assert_eq!(
            shown,
            [
                (PathBuf::from("/a"), false, true),
                (PathBuf::from("/d/x"), true, false),
            ]
        );
        assert_eq!(jumps.entries[1], listing("/a", Some("two")));
    }

    mod restore {
        use std::{fs, path::Path, time::Duration};

        use canopy::{runtime::NoticeLevel, testing::harness::Harness};
        use tempfile::tempdir;

        use super::BEFORE_ENTRY;
        use crate::FileSelect;

        /// A browser over `root`.
        fn browser(root: &Path) -> anyhow::Result<Harness> {
            let mut harness = crate::test_support::browser(root, 100, 20)?;
            harness.render()?;
            Ok(harness)
        }

        /// List `directory`, select `name`, and give the view the keys.
        fn read(harness: &mut Harness, directory: &Path, name: &str) -> anyhow::Result<()> {
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.go_to(context, directory, Some(name))?;
                browser.focus_view(context)
            })?;
            Ok(())
        }

        /// Select the flat file `name` once its page arrives, and give the
        /// view the keys.
        fn read_flat(harness: &mut Harness, name: &str) -> anyhow::Result<()> {
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.select_named(context, name.into())
            })?;
            complete(harness)?;
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.focus_view(context)
            })?;
            Ok(())
        }

        /// Wait for the flat listing to finish its pages.
        fn complete(harness: &mut Harness) -> anyhow::Result<()> {
            harness.wait_until(Duration::from_secs(4), |harness| {
                Ok(harness.with_root_widget(|browser: &mut FileSelect| {
                    browser.flat_seeking().is_none() && browser.flat_state() == "complete"
                }))
            })?;
            Ok(())
        }

        /// Return the warnings posted so far.
        fn warnings(harness: &Harness) -> Vec<String> {
            harness
                .canopy
                .notices()
                .iter()
                .filter(|notice| notice.level == NoticeLevel::Warning)
                .map(|notice| notice.message.clone())
                .collect()
        }

        /// Step back from the view of a file that `read` showed to the
        /// listing that selected it, and from there to the place before.
        fn back_past_listing(harness: &mut Harness) -> anyhow::Result<()> {
            back(harness)?;
            back(harness)
        }

        /// Step back.
        fn back(harness: &mut Harness) -> anyhow::Result<()> {
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.back(context)
            })?;
            Ok(())
        }

        /// Return the selected entry's name.
        fn selected(harness: &mut Harness) -> String {
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name())
        }

        #[cfg(unix)]
        #[test]
        fn back_falls_back_from_an_unreadable_directory() -> anyhow::Result<()> {
            use std::os::unix::fs::PermissionsExt;

            let root = tempdir()?;
            let base = fs::canonicalize(root.path())?;
            let locked = base.join("locked");
            fs::create_dir(&locked)?;
            for file in ["a.txt", "b.txt", "locked/c.txt"] {
                fs::write(base.join(file), "text\n")?;
            }
            let mut harness = browser(&base)?;
            read(&mut harness, &base, "a.txt")?;
            read(&mut harness, &locked, "c.txt")?;
            read(&mut harness, &base, "b.txt")?;
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o000))?;
            // A superuser reads it anyway, so the case cannot be staged.
            let readable = fs::read_dir(&locked).is_ok();
            let outcome = (|| {
                if readable {
                    return Ok(());
                }
                // Each read is the listing that selects the file, then its
                // view.
                back_past_listing(&mut harness)?;
                harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                    assert_eq!(browser.current_dir(), base);
                    assert!(!browser.view_focused(context));
                    Ok(())
                })?;
                assert_eq!(
                    warnings(&harness),
                    [format!("{} cannot be read", locked.display())]
                );
                // The history behind the unreadable directory stays reachable.
                back_past_listing(&mut harness)?;
                assert_eq!(selected(&mut harness), "a.txt");
                anyhow::Ok(())
            })();
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o755))?;
            outcome
        }

        #[test]
        fn back_falls_back_from_a_directory_that_goes_before_entry() -> anyhow::Result<()> {
            let root = tempdir()?;
            let base = fs::canonicalize(root.path())?;
            let sub = base.join("sub");
            fs::create_dir(&sub)?;
            for file in ["a.txt", "b.txt", "sub/c.txt"] {
                fs::write(base.join(file), "text\n")?;
            }
            let mut harness = browser(&base)?;
            read(&mut harness, &base, "a.txt")?;
            read(&mut harness, &sub, "c.txt")?;
            read(&mut harness, &base, "b.txt")?;
            back(&mut harness)?;
            // The directory passes the check, and goes before the restore
            // enters it.
            BEFORE_ENTRY.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(|directory: &Path| {
                    fs::remove_dir_all(directory).expect("the directory goes");
                }));
            });
            back(&mut harness)?;
            assert_eq!(
                harness.with_root_widget(|browser: &mut FileSelect| browser
                    .current_dir()
                    .to_path_buf()),
                base
            );
            assert_eq!(warnings(&harness), [format!("{} is gone", sub.display())]);
            back_past_listing(&mut harness)?;
            assert_eq!(selected(&mut harness), "a.txt");
            Ok(())
        }

        /// Return whether the browser's newest place is one of the view.
        fn newest_is_of_the_view(harness: &mut Harness) -> anyhow::Result<bool> {
            Ok(
                harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                    Ok(browser.history(context)[0].view)
                })?,
            )
        }

        #[test]
        fn a_jump_from_the_view_to_the_listing_is_one_place() -> anyhow::Result<()> {
            let root = tempdir()?;
            let base = fs::canonicalize(root.path())?;
            let sub = base.join("sub");
            fs::create_dir(&sub)?;
            fs::write(sub.join("c.txt"), "text\n")?;
            let mut harness = browser(&base)?;
            read(&mut harness, &sub, "c.txt")?;
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.jump_to(context, &base, Some("sub"))?;
                assert!(!browser.view_focused(context), "the listing has the keys");
                Ok(())
            })?;
            assert!(!newest_is_of_the_view(&mut harness)?);
            back(&mut harness)?;
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                assert_eq!(browser.current_dir(), sub, "one step returns");
                assert!(browser.view_focused(context));
                Ok(())
            })?;
            Ok(())
        }

        #[test]
        fn a_flat_file_revealed_from_the_view_is_a_place_of_the_listing() -> anyhow::Result<()> {
            let root = tempdir()?;
            let base = fs::canonicalize(root.path())?;
            fs::create_dir(base.join("sub"))?;
            fs::write(base.join("sub/c.txt"), "text\n")?;
            let mut harness = browser(&base)?;
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.set_flat(context, true)
            })?;
            complete(&mut harness)?;
            read_flat(&mut harness, "sub/c.txt")?;
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.go_here(context)?;
                assert_eq!(browser.current_dir(), base.join("sub"));
                assert!(!browser.view_focused(context), "the listing has the keys");
                Ok(())
            })?;
            assert!(!newest_is_of_the_view(&mut harness)?);
            Ok(())
        }

        #[test]
        fn steps_during_a_flat_seek_stand_on_the_sought_file() -> anyhow::Result<()> {
            let root = tempdir()?;
            let base = fs::canonicalize(root.path())?;
            for file in ["a.txt", "b.txt", "c.txt"] {
                fs::write(base.join(file), "text\n")?;
            }
            let mut harness = browser(&base)?;
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.set_flat(context, true)
            })?;
            complete(&mut harness)?;
            for name in ["a.txt", "b.txt", "c.txt"] {
                read_flat(&mut harness, name)?;
            }
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                // Each read is the listing that selects the file, then its
                // view.
                browser.back(context)?;
                browser.back(context)?;
                // No page arrives inside this closure, so the seek stands.
                assert_eq!(browser.flat_seeking(), Some(base.join("b.txt").as_path()));
                assert_eq!(browser.selected_path(), Some(base.join("b.txt")));
                let position = browser.position();
                assert_eq!(position.directory, base);
                assert_eq!(position.selected.as_deref(), Some("b.txt"));
                // The next steps stand on b, so they neither record the file
                // shown before nor drop the way forward. Each seek replaces
                // the one before.
                browser.back(context)?;
                browser.back(context)?;
                assert_eq!(browser.selected_path(), Some(base.join("a.txt")));
                Ok(())
            })?;
            complete(&mut harness)?;
            assert_eq!(selected(&mut harness), "a.txt");
            assert!(warnings(&harness).is_empty(), "{:?}", warnings(&harness));
            for name in ["b.txt", "b.txt", "c.txt", "c.txt"] {
                harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                    browser.forward(context)
                })?;
                complete(&mut harness)?;
                assert_eq!(selected(&mut harness), name);
            }
            Ok(())
        }

        #[test]
        fn a_flat_seek_for_a_filtered_file_says_it_is_gone() -> anyhow::Result<()> {
            let root = tempdir()?;
            let base = fs::canonicalize(root.path())?;
            for file in ["a.txt", ".hidden.txt", "b.txt"] {
                fs::write(base.join(file), "text\n")?;
            }
            let mut harness = browser(&base)?;
            let toggle = |harness: &mut Harness| -> anyhow::Result<()> {
                harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                    browser.toggle_dotfiles(context)
                })?;
                complete(harness)
            };
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.set_flat(context, true)
            })?;
            complete(&mut harness)?;
            toggle(&mut harness)?;
            for name in ["a.txt", ".hidden.txt", "b.txt"] {
                read_flat(&mut harness, name)?;
            }
            toggle(&mut harness)?;
            back(&mut harness)?;
            complete(&mut harness)?;
            let before = warnings(&harness).len();
            back(&mut harness)?;
            complete(&mut harness)?;
            assert_ne!(selected(&mut harness), ".hidden.txt");
            assert_eq!(
                warnings(&harness)[before..],
                [".hidden.txt is gone".to_owned()]
            );
            // The steps after it go past the filtered file.
            back_past_listing(&mut harness)?;
            complete(&mut harness)?;
            assert_eq!(selected(&mut harness), "a.txt");

            // A file that went says so before the listing seeks. The place
            // the filtered file fell back to is a.txt, so stepping forward
            // past the filtered listing reaches it.
            fs::remove_file(base.join("a.txt"))?;
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.forward(context)?;
                browser.forward(context)?;
                Ok(())
            })?;
            complete(&mut harness)?;
            assert_eq!(
                warnings(&harness).last().map(String::as_str),
                Some("a.txt is gone")
            );
            Ok(())
        }
    }
}
