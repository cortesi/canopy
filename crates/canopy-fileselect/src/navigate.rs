//! Moving the selection and the listing around: the browser's position, the
//! commands that change directory or selection, and reloading a listing.

use std::{
    ffi::OsString,
    fs, io, mem,
    path::{Path, PathBuf},
};

use canopy::{
    Context, ViewContext,
    error::{Error, Result},
    input::{Intent, NavIntent, mouse},
    runtime::NoticePost,
};

use crate::{
    FileSelect,
    entry::{Entry, Listing, read_listing},
    listing::ListingColumn,
    path::{display_path, file_name, io_error},
    trail::{self, Crossing, Trail},
    view_pane::ViewPane,
    view_watch::Stamp,
};

/// What asked for a listing to be read again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RefreshCause {
    /// A watch or a check saw the directory change.
    Watch,
    /// A refresh command, which a host or the user gives.
    Command,
}

/// Where the parent key goes: a directory, and the entry in it that leads
/// back to the current directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParentPlace {
    /// The directory the parent key lists.
    pub(crate) directory: PathBuf,
    /// The entry it selects, which none names at the filesystem root.
    pub(crate) name: Option<OsString>,
}

impl ParentPlace {
    /// The entry's path, which the parent listing keeps past its filters.
    pub(crate) fn entry(&self) -> Option<PathBuf> {
        self.name.as_ref().map(|name| self.directory.join(name))
    }
}

/// Where the browser is: the directory the current listing shows, and the entry
/// selected in it.
///
/// A position names a place on screen rather than a path. A selected directory
/// is part of its parent's listing, so restoring the position selects it there
/// rather than listing it, and a selected entry that is gone leaves the
/// directory listed from its top.
/// During find, a selected result records its containing directory and
/// basename.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Position {
    /// The directory the current listing shows.
    pub directory: PathBuf,
    /// The selected entry's name, or its relative path in flat style.
    pub selected: Option<String>,
}

impl FileSelect {
    /// Select or navigate to the clicked listing entry and give it the
    /// keyboard.
    pub(super) fn click_selection(
        &mut self,
        context: &mut dyn Context,
        event: mouse::MouseEvent,
    ) -> Result<bool> {
        if (self.listing_hidden() && self.find.is_none())
            || event.action != mouse::Action::Down
            || event.button != mouse::Button::Left
        {
            return Ok(false);
        }
        let nodes = self.nodes()?;
        let listing = self.active_column()?;
        let screen = context.view().viewport_to_screen(event.location);
        for column in [listing, nodes.parent] {
            if column == nodes.parent && !self.parent_placed() {
                continue;
            }
            let Some(view) = context.view_of(column) else {
                continue;
            };
            let index = context.with_widget(column, |column: &ListingColumn| {
                Ok(column.entry_at(&view, screen))
            })?;
            let Some(index) = index else {
                continue;
            };
            if column == nodes.parent {
                let path = self.parent.entries[index].path.clone();
                // The parent selection follows the current directory. Clicking
                // another directory replaces the current listing with its rows,
                // and crosses a link to one; a file is selected in the
                // directory that holds it.
                if Some(index) != self.parent_selected || self.find.is_some() {
                    match self.crossing_trail(&path) {
                        Some(trail) => self.go_to_with(context, &path, None, Some(trail))?,
                        None => self.warp_to_path(context, path)?,
                    }
                }
            } else {
                context.set_focus(nodes.root)?;
                if self.flat() && self.find.is_none() {
                    self.select_flat_index(context, index)?;
                } else {
                    self.select_active(Some(index));
                    self.sync_panes(context)?;
                }
            }
            context.set_focus(nodes.root)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Give the view the keys when the pointer presses its text, which takes no
    /// focus itself.
    pub(super) fn click_view(
        &mut self,
        context: &mut dyn Context,
        event: mouse::MouseEvent,
    ) -> Result<bool> {
        if event.action != mouse::Action::Down || event.button != mouse::Button::Left {
            return Ok(false);
        }
        let screen = context.view().viewport_to_screen(event.location);
        let nodes = self.nodes()?;
        let view = if self.fixed_file.is_some() {
            nodes.region
        } else {
            nodes.view
        };
        let pressed = context
            .view_of(view)
            .is_some_and(|view| view.outer_point(view.screen_to_viewport(screen)).is_some());
        if pressed {
            self.give_view_keys(context)?;
        }
        Ok(pressed)
    }

    /// Return the selection step for a navigation intent held by the listing.
    /// The find field declines Up and Down so they can move through results.
    /// The view and other focused widgets keep their own navigation.
    pub(super) fn selection_step(&self, intent: Intent, context: &dyn ViewContext) -> Option<i32> {
        let nodes = self.nodes.as_ref()?;
        let listing_focused = context.focused_node() == Some(nodes.root)
            || (self.find.is_some() && context.is_on_focus_path(nodes.find));
        if !listing_focused {
            return None;
        }
        Some(match intent.nav()? {
            NavIntent::Up => -1,
            NavIntent::Down => 1,
            NavIntent::First if self.find.is_some() => i32::MIN,
            NavIntent::Last if self.find.is_some() => i32::MAX,
            _ => return None,
        })
    }

    /// Return the directory being browsed, or the root of an active find.
    #[must_use]
    pub fn current_dir(&self) -> &Path {
        &self.current_dir
    }

    /// Return the path of the selected entry, if the listing has one.
    ///
    /// While a flat listing seeks a path, until the page that holds it
    /// arrives, this is the path it seeks.
    #[must_use]
    pub fn selected_path(&self) -> Option<PathBuf> {
        if let Some(sought) = self.seeking() {
            return Some(sought.to_path_buf());
        }
        self.selected_entry().map(|entry| entry.path.clone())
    }

    /// Return the path a flat listing seeks, while no find shows its own
    /// results.
    pub(crate) fn seeking(&self) -> Option<&Path> {
        self.flat_seeking().filter(|_| self.find.is_none())
    }

    /// Return where the browser is, for [`Self::open_directory`] to restore.
    ///
    /// While a flat listing seeks a path, the position names the path it
    /// seeks.
    #[must_use]
    pub fn position(&self) -> Position {
        if let Some(sought) = self.seeking() {
            return Position {
                directory: self.current_dir.clone(),
                selected: Some(
                    sought
                        .strip_prefix(&self.current_dir)
                        .unwrap_or(sought)
                        .to_string_lossy()
                        .into_owned(),
                ),
            };
        }
        if self.find.is_some()
            && let Some(entry) = self.selected_entry()
        {
            return Position {
                directory: entry
                    .path
                    .parent()
                    .unwrap_or(&self.current_dir)
                    .to_path_buf(),
                selected: Some(file_name(&entry.path)),
            };
        }
        Position {
            directory: self.current_dir.clone(),
            selected: self.selected_entry().map(|entry| entry.name.clone()),
        }
    }

    /// Return the selected current-directory entry.
    pub(crate) fn selected_entry(&self) -> Option<&Entry> {
        self.selected_row().filter(|entry| !entry.is_virtual())
    }

    pub(crate) fn selected_row(&self) -> Option<&Entry> {
        if let Some(file) = &self.fixed_file {
            return Some(file);
        }
        if let Some(find) = &self.find {
            return find
                .selected
                .and_then(|index| find.listing.entries.get(index));
        }
        self.listing_row()
    }

    /// Return the row the current listing selects, which an open find leaves
    /// alone.
    pub(crate) fn listing_row(&self) -> Option<&Entry> {
        self.selected
            .and_then(|index| self.directory.entries.get(index))
            .or_else(|| self.flat.as_ref().and_then(|flat| flat.pager.selected()))
    }

    /// Return the path a restart of the flat listing seeks: the one it
    /// seeks already, or the one it selects. An open find leaves both alone.
    pub(crate) fn flat_selection(&self) -> Option<PathBuf> {
        self.flat_seeking()
            .or_else(|| self.listing_row().map(|entry| entry.path.as_path()))
            .map(Path::to_path_buf)
    }

    /// List native `directory` with `selected` selected, or its first entry.
    ///
    /// The selection is best effort. A missing selected entry falls back to
    /// the first entry. A directory that cannot be listed leaves the browser
    /// at its current location.
    pub fn go_to(
        &mut self,
        context: &mut dyn Context,
        directory: &Path,
        selected: Option<&str>,
    ) -> Result<()> {
        self.go_to_with(context, directory, selected, None)
    }

    /// Go to `path` as walked: list its physical directory, and cross each
    /// symlink on the way, as `l` would. `.` and `..` resolve by text, as
    /// `cd` does. The selection is best effort, as for [`Self::go_to`].
    pub fn go_to_walked(
        &mut self,
        context: &mut dyn Context,
        path: &Path,
        selected: Option<&str>,
    ) -> Result<()> {
        self.require_browser()?;
        let (directory, trail) = Trail::walk(path).map_err(|error| io_error(path, &error))?;
        self.go_to_with(context, &directory, selected, Some(trail))
    }

    /// Go to native `directory` as [`Self::go_to`] does, through the links
    /// of `trail`, a trail [`Self::trail`] returned, as far as they still
    /// hold and lead there. A trail that no longer leads there gives the
    /// physical path.
    pub fn go_to_through(
        &mut self,
        context: &mut dyn Context,
        directory: &Path,
        selected: Option<&str>,
        trail: &Trail,
    ) -> Result<()> {
        self.require_browser()?;
        let directory = fs::canonicalize(directory).map_err(|error| io_error(directory, &error))?;
        let trail = trail.validated(&directory);
        self.go_to_with(context, &directory, selected, Some(trail))
    }

    /// Go to `directory` as [`Self::go_to`] does, with `trail`, or with the
    /// part of the current trail that still leads there.
    fn go_to_with(
        &mut self,
        context: &mut dyn Context,
        directory: &Path,
        selected: Option<&str>,
        trail: Option<Trail>,
    ) -> Result<()> {
        self.require_browser()?;
        let directory = fs::canonicalize(directory).map_err(|error| io_error(directory, &error))?;
        let trail = trail.unwrap_or_else(|| self.trail.toward(&directory));
        self.navigate_to(directory, selected, trail)?;
        self.sync_panes(context)
    }

    /// Go to `directory` as [`Self::go_to`] does, as a jump that back
    /// returns from: back returns to where an open find started, or else to
    /// where the browser stood.
    ///
    /// The listing takes the keys, as [`Self::exit_view`] gives them. A caller
    /// that reads the selected entry calls [`Self::focus_view`] next.
    pub fn jump_to(
        &mut self,
        context: &mut dyn Context,
        directory: &Path,
        selected: Option<&str>,
    ) -> Result<()> {
        self.jump_with(context, directory, selected, None)
    }

    /// Jump to `directory` as [`Self::jump_to`] does, with `trail`, or with
    /// the part of the current trail that still leads there.
    fn jump_with(
        &mut self,
        context: &mut dyn Context,
        directory: &Path,
        selected: Option<&str>,
        trail: Option<Trail>,
    ) -> Result<()> {
        let origin = self.jump_origin(context);
        self.go_to_with(context, directory, selected, trail)?;
        // The history records the side that has the keys, so they move first.
        self.focus_listing(context)?;
        self.record_jump(context, origin);
        Ok(())
    }

    /// List the canonical `directory`, reached through `trail`, without
    /// exposing a partially loaded state on error.
    ///
    /// The directory, the trail, and the return entry change together,
    /// before the listings load and the watches follow, so all of them see
    /// the new parent place. The return entry is the entry that leads back
    /// to where the browser stood, which the listing keeps past its filters.
    pub(crate) fn navigate_to(
        &mut self,
        directory: PathBuf,
        selected_name: Option<&str>,
        trail: Trail,
    ) -> Result<()> {
        self.require_browser()?;
        let current_stamp = Stamp::read(&directory);
        let left = self.parent_place().and_then(|place| place.entry());
        let return_directory = selected_name
            .map(|name| directory.join(name))
            .filter(|path| left.as_ref() == Some(path));
        let previous_return = mem::replace(&mut self.view.return_directory, return_directory);
        let previous = mem::replace(&mut self.current_dir, directory);
        let previous_trail = mem::replace(&mut self.trail, trail);
        let parent = self.parent_place().map(|place| place.directory);
        let parent_stamp = parent.as_deref().and_then(Stamp::read);
        if let Err(error) = self.reload(selected_name) {
            self.current_dir = previous;
            self.trail = previous_trail;
            self.view.return_directory = previous_return;
            return Err(error);
        }
        self.directory_watch.follow_location(
            &self.current_dir,
            parent.as_deref(),
            current_stamp,
            parent_stamp,
        );
        self.location_generation = self.location_generation.wrapping_add(1);
        self.cancel_find();
        Ok(())
    }

    /// Reload all pane data, optionally preserving a selected name.
    pub(crate) fn reload(&mut self, selected_name: Option<&str>) -> Result<()> {
        self.require_browser()?;
        if let Some(flat) = &self.flat {
            // Validate the root without enumerating it on the UI thread.
            fs::read_dir(&self.current_dir).map_err(|error| io_error(&self.current_dir, &error))?;
            let changed_root = flat.root != self.current_dir;
            let selected = selected_name.map(|name| self.current_dir.join(name));
            if changed_root {
                self.directory.replace(Listing::default());
                self.selected = None;
            }
            self.restart_flat(selected);
            return Ok(());
        }
        let listing = read_listing(&self.current_dir, self.view.options())
            .map_err(|error| io_error(&self.current_dir, &error))?;
        self.directory.replace(listing);
        self.selected = selected_name
            .and_then(|name| {
                self.directory
                    .entries
                    .iter()
                    .position(|entry| entry.name == name)
            })
            .or((!self.directory.entries.is_empty()).then_some(0));

        self.reload_parent();
        Ok(())
    }

    /// Return the part of the trail that applies: its leading part whose
    /// origins are all within the floor.
    pub(crate) fn effective_trail(&self) -> &[Crossing] {
        self.trail.within(self.floor.as_deref())
    }

    /// Return the crossing the parent key returns through: the last one
    /// that applies, while the browser stands at its target.
    fn returning_crossing(&self) -> Option<&Crossing> {
        self.effective_trail()
            .last()
            .filter(|crossing| crossing.target == self.current_dir)
    }

    /// Return where the parent key goes, which the parent column shows: the
    /// link the browser crossed to get here, the physical parent, or `None` at
    /// the filesystem root.
    pub(crate) fn parent_place(&self) -> Option<ParentPlace> {
        if let Some(crossing) = self.returning_crossing() {
            return Some(ParentPlace {
                directory: crossing.origin.clone(),
                name: Some(crossing.name.clone()),
            });
        }
        let parent = self.current_dir.parent()?;
        Some(ParentPlace {
            directory: parent.to_path_buf(),
            name: self.current_dir.file_name().map(ToOwned::to_owned),
        })
    }

    /// Return the current directory as the user walked it: through each
    /// link the browser crossed, rather than to where the links lead.
    #[must_use]
    pub fn logical_dir(&self) -> PathBuf {
        trail::logical(self.effective_trail(), &self.current_dir)
    }

    /// Return the links the browser crossed to reach the current directory,
    /// for a later [`Self::go_to_through`].
    #[must_use]
    pub fn trail(&self) -> Trail {
        Trail::from(self.effective_trail())
    }

    /// Read the listing of `place`, which keeps its entry past the filters
    /// that hide what the current listing hides.
    pub(crate) fn read_parent(&self, place: &ParentPlace) -> io::Result<Listing> {
        let entry = place.entry();
        let options = crate::entry::ListingOptions {
            return_directory: entry.as_deref(),
            ..self.view.plain()
        };
        read_listing(&place.directory, options)
    }

    /// Read the parent listing again and find the current directory in it.
    pub(crate) fn reload_parent(&mut self) {
        let parent = self
            .parent_place()
            .and_then(|place| self.read_parent(&place).ok())
            .unwrap_or_default();
        self.parent.replace(parent);
        self.parent_selected = self.locate_in_parent();
    }

    /// Return the parent entry that leads to the current directory.
    ///
    /// The parent listing is read from the parent place, so its entry
    /// compares equal outright. Canonicalizing is the fallback for a path
    /// the filesystem spells another way, such as through a link to a
    /// parent. That entry has the directory's name as the path spells it, or
    /// as the filesystem does, so only entries of those names pay for it: a
    /// parent can hold many entries, and a hidden directory has none.
    pub(crate) fn locate_in_parent(&self) -> Option<usize> {
        let entries = &self.parent.entries;
        let wanted = self.parent_place()?.entry()?;
        if let Some(index) = entries.iter().position(|entry| entry.path == wanted) {
            return Some(index);
        }
        let current = fs::canonicalize(&self.current_dir).ok()?;
        let names = [wanted.file_name(), current.file_name()];
        entries.iter().position(|entry| {
            names.contains(&entry.path.file_name())
                && fs::canonicalize(&entry.path).is_ok_and(|path| path == current)
        })
    }

    /// Drop the crossings whose links no longer lead where they led, or
    /// that no longer lead to the current directory. Return whether the
    /// trail changed, which moves the parent place.
    pub(crate) fn check_trail(&mut self) -> bool {
        if self.trail.is_empty() {
            return false;
        }
        let holding = self.trail.validated(&self.current_dir);
        if holding == self.trail {
            return false;
        }
        self.trail = holding;
        true
    }

    /// Return the trail for crossing `link`, a link to a directory, or none
    /// when `link` is no such link.
    ///
    /// The crossing builds on the part of the trail that applies, as far as
    /// it leads to the link's directory.
    fn crossing_trail(&self, link: &Path) -> Option<Trail> {
        let target = fs::canonicalize(link)
            .ok()
            .filter(|target| target != link && target.is_dir())?;
        let origin = fs::canonicalize(link.parent()?).ok()?;
        let name = link.file_name()?.to_os_string();
        let base = Trail::from(self.effective_trail()).toward(&origin);
        Some(base.then(Crossing {
            origin,
            name,
            target,
        }))
    }
    /// Select an entry by its exact display name.
    pub(crate) fn select_entry_named(
        &mut self,
        context: &mut dyn Context,
        name: &str,
    ) -> Result<()> {
        if self.select_flat_named(context, name)? {
            return Ok(());
        }
        let index = self
            .active_listing()
            .entries
            .iter()
            .position(|entry| entry.name == name)
            .ok_or_else(|| Error::NotFound(format!("entry {name:?}")))?;
        self.select_active(Some(index));
        self.sync_panes(context)
    }

    /// Select `index` in the active listing, as a move of the user's own. A
    /// move sets the direction of travel that an image prefetch follows.
    pub(crate) fn select_active(&mut self, index: Option<usize>) {
        self.selection_moves = self.selection_moves.wrapping_add(1);
        let selection = self.active_selection_mut();
        if let (Some(from), Some(to)) = (*selection, index)
            && from != to
        {
            let direction = if to > from { 1 } else { -1 };
            *selection = index;
            self.images.direction = direction;
        } else {
            *selection = index;
        }
    }

    /// Move the active listing's selection by a signed entry count.
    pub(crate) fn move_selection(&mut self, context: &mut dyn Context, delta: i32) -> Result<()> {
        if delta != 0 {
            self.images.direction = delta.signum();
        }
        if self.select_flat_by(context, delta)? {
            return Ok(());
        }
        if self.active_listing().entries.is_empty() {
            *self.active_selection_mut() = None;
            return self.sync_panes(context);
        }
        let last = self.active_listing().entries.len() - 1;
        let selected = self.active_selection_mut().unwrap_or(0);
        self.select_active(Some(
            selected.saturating_add_signed(delta as isize).min(last),
        ));
        self.sync_panes(context)
    }

    /// Move the active listing's selection by whole pages.
    pub(crate) fn move_selection_pages(
        &mut self,
        context: &mut dyn Context,
        delta: i32,
    ) -> Result<()> {
        let rows = context
            .view_of(self.active_column()?)
            .map_or(0, |view| view.content.h);
        let page = i32::try_from(rows.max(1)).unwrap_or(i32::MAX);
        self.move_selection(context, delta.saturating_mul(page))
    }

    /// Enter the selected directory, or focus an ordinary file's view.
    /// A find result does the same from the directory that holds it: a
    /// directory opens, and a file is selected in its directory with its
    /// view focused.
    pub(crate) fn activate_selected(&mut self, context: &mut dyn Context) -> Result<()> {
        let Some(entry) = self.selected_row().cloned() else {
            return Ok(());
        };
        if self.find.is_some() {
            // Finding a file opens its containing directory and selects it.
            if let Err(error) = fs::symlink_metadata(&entry.path) {
                return Err(io_error(&entry.path, &error));
            }
            let (directory, selected, trail) = if entry.leads_to_directory() {
                // A result that is a link crosses it from the directory
                // that holds it, so the parent key returns there.
                let trail = self.crossing_trail(&entry.path);
                (entry.path, None, trail)
            } else {
                let parent = entry
                    .path
                    .parent()
                    .unwrap_or(&self.current_dir)
                    .to_path_buf();
                (parent, Some(file_name(&entry.path)), None)
            };
            self.jump_with(context, &directory, selected.as_deref(), trail)?;
            if selected.is_some() {
                return self.focus_view(context);
            }
            return Ok(());
        }
        // The listing's kind answers for a directory that is gone, which
        // the filesystem no longer calls one.
        if !entry.leads_to_directory() {
            return self.focus_view(context);
        }
        let trail = self.crossing_trail(&entry.path);
        self.navigate_nearest(context, &entry.path, None, trail)
    }

    /// Reveal the selected search result or flat file: list the directory that
    /// holds it, with the entry selected there. Any search closes.
    pub(crate) fn reveal_selected(&mut self, context: &mut dyn Context) -> Result<()> {
        if self.find.is_none() && !self.flat() {
            return Ok(());
        }
        let Some(entry) = self.selected_entry().cloned() else {
            return Ok(());
        };
        let directory = entry
            .path
            .parent()
            .unwrap_or(&self.current_dir)
            .to_path_buf();
        let selected = file_name(&entry.path);
        let origin = self.jump_origin(context);
        self.go_to(context, &directory, Some(&selected))?;
        self.focus_listing(context)?;
        self.record_jump(context, origin);
        Ok(())
    }

    /// List the directory `delta` directories from the current one in the
    /// parent column, as [`Self::select_parent_by`] does.
    pub(crate) fn step_sibling(&mut self, context: &mut dyn Context, delta: i32) -> Result<()> {
        if self.flat() || self.find.is_some() || self.floor.as_ref() == Some(&self.current_dir) {
            return Ok(());
        }
        let Some(current) = self.parent_selected else {
            return Ok(());
        };
        let entries = &self.parent.entries;
        let step = if delta < 0 { -1 } else { 1 };
        let mut index = current;
        let mut target = None;
        let mut remaining = delta.unsigned_abs();
        while remaining > 0
            && let Some(next) = index.checked_add_signed(step)
            && next < entries.len()
        {
            index = next;
            if entries[index].leads_to_directory() {
                target = Some(index);
                remaining -= 1;
            }
        }
        let Some(target) = target else {
            return Ok(());
        };
        // A sibling is entered as the parent column would enter it, so a
        // link to a directory is crossed from the directory that holds it.
        let path = entries[target].path.clone();
        let trail = self.crossing_trail(&path);
        self.navigate_nearest(context, &path, None, trail)
    }

    /// Return to the parent directory and select the directory just left.
    ///
    /// At the target of a link the browser crossed, the parent key returns
    /// through the link, even at the floor: the link's directory selects
    /// the link. Flat style has no row for a link to a directory, so it
    /// lists that directory from its first row.
    pub(crate) fn navigate_parent(&mut self, context: &mut dyn Context) -> Result<()> {
        if let Some(crossing) = self.returning_crossing().cloned() {
            let applying = self.effective_trail();
            let trail = Trail::from(&applying[..applying.len() - 1]);
            let name = crossing.display_name();
            let selected = (!self.flat()).then_some(name.as_str());
            return self.navigate_nearest(context, &crossing.origin, selected, Some(trail));
        }
        if self.floor.as_ref() == Some(&self.current_dir) {
            return context.notify(NoticePost::warning("top of listing"));
        }
        let Some(parent) = self.current_dir.parent().map(Path::to_path_buf) else {
            return Ok(());
        };
        let previous = if self.flat() {
            self.selected_path().and_then(|path| {
                path.strip_prefix(&parent)
                    .ok()
                    .map(|path| path.to_string_lossy().into_owned())
            })
        } else {
            Some(file_name(&self.current_dir))
        };
        self.navigate_nearest(context, &parent, previous.as_deref(), None)
    }

    /// List `directory` with `selected` selected, as a move up or down the
    /// tree does, through `trail`, or the part of the current trail that
    /// still leads there.
    ///
    /// A directory that is gone, such as one below a removed ancestor of the
    /// current directory, gives way to its nearest ancestor that exists, at
    /// or below the floor, and a warning names the directory that is gone.
    /// The browser then stands somewhere that exists, so the next move
    /// works. A directory that exists but cannot be listed is an error that
    /// leaves the browser where it is. A fallback takes the part of the
    /// current trail that leads to the ancestor, not `trail`.
    ///
    /// The walk is a move of the user's, which the history records.
    fn navigate_nearest(
        &mut self,
        context: &mut dyn Context,
        directory: &Path,
        selected: Option<&str>,
        trail: Option<Trail>,
    ) -> Result<()> {
        let departure = self.live_location(context);
        self.walk_nearest(context, directory, selected, trail)?;
        self.record_move(context, departure);
        Ok(())
    }

    /// List `directory` as [`Self::navigate_nearest`] does, without a
    /// record of the move.
    fn walk_nearest(
        &mut self,
        context: &mut dyn Context,
        directory: &Path,
        selected: Option<&str>,
        trail: Option<Trail>,
    ) -> Result<()> {
        // Only a path that names no directory is gone. One the filesystem
        // refuses to reach fails below, as one it refuses to list does.
        let gone = match fs::metadata(directory) {
            Ok(metadata) => !metadata.is_dir(),
            Err(error) => matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ),
        };
        if !gone {
            return self.go_to_with(context, directory, selected, trail);
        }
        let floor = self.floor.clone();
        let nearest = directory
            .ancestors()
            .skip(1)
            .take_while(|ancestor| {
                floor
                    .as_ref()
                    .is_none_or(|floor| ancestor.starts_with(floor))
            })
            .find(|ancestor| ancestor.is_dir());
        let Some(nearest) = nearest else {
            let error = io::Error::from(io::ErrorKind::NotFound);
            return Err(io_error(directory, &error));
        };
        self.go_to_with(context, nearest, None, None)?;
        context.notify(NoticePost::warning(format!(
            "{} is gone",
            display_path(directory)
        )))
    }

    /// Open `path`, selecting it when it is not a directory.
    ///
    /// A directory becomes the current listing. Anything else opens the
    /// directory that holds it and selects that entry, so the view shows
    /// it. A path the filesystem cannot reach leaves the browser where it is.
    pub(crate) fn warp_to_path(&mut self, context: &mut dyn Context, path: PathBuf) -> Result<()> {
        self.require_browser()?;
        // A stored path outlives what it names. Opening the parent of a path
        // that no longer exists would land the browser somewhere the user did
        // not ask for, so a stale one is an error the host can report. The
        // metadata is not followed, so a broken symlink still warps to itself.
        if let Err(error) = fs::symlink_metadata(&path) {
            return Err(io_error(&path, &error));
        }
        // A symlink to a directory opens as one, which is what `is_dir` asks.
        let (directory, selected) = if path.is_dir() {
            (path, None)
        } else {
            let parent = path
                .parent()
                .ok_or_else(|| Error::Invalid(format!("no directory holds {}", path.display())))?;
            (parent.to_path_buf(), Some(file_name(&path)))
        };
        self.go_to(context, &directory, selected.as_deref())
    }

    /// Show the physical location of the place that shows, as a jump that
    /// back returns from.
    pub(crate) fn go_to_physical(&mut self, context: &mut dyn Context) -> Result<()> {
        if self.effective_trail().is_empty() {
            return context.notify(NoticePost::warning("not within a link"));
        }
        // A find result names its own directory, so a find keeps no entry.
        let selected = self
            .find
            .is_none()
            .then(|| self.position().selected)
            .flatten();
        let origin = self.jump_origin(context);
        self.navigate_to(
            self.current_dir.clone(),
            selected.as_deref(),
            Trail::default(),
        )?;
        self.sync_panes(context)?;
        self.record_jump(context, origin);
        Ok(())
    }

    /// Read the current directory again, keeping the selection.
    pub(crate) fn refresh_current(&mut self, context: &mut dyn Context) -> Result<()> {
        self.require_browser()?;
        if self.flat() {
            if self.check_trail() {
                self.reload_parent();
            }
            self.refresh_flat(context)?;
            self.rerun_find(context)?;
            return context.request_poll();
        }
        let listing = read_listing(&self.current_dir, self.view.options())
            .map_err(|error| io_error(&self.current_dir, &error))?;
        self.refresh_listing(context, listing, RefreshCause::Command)
    }

    /// Apply an already read listing, preserving refresh's selection and find
    /// rules. A watch's refresh keeps an unchanged view, and runs an open
    /// find again only when what it matches changed. A refresh command
    /// rebuilds the view, and always runs the find again, since a recursive
    /// search reaches below the listing.
    pub(crate) fn refresh_listing(
        &mut self,
        context: &mut dyn Context,
        listing: Listing,
        cause: RefreshCause,
    ) -> Result<()> {
        let retain_unchanged_view = cause == RefreshCause::Watch;
        // A link that changed under the browser leaves the trail here; the
        // parent listing below reads the parent place that follows.
        self.check_trail();
        let previous = self.selected_entry().map(|entry| entry.path.clone());
        let row = self.selected;
        // The directory's own selection, which a find leaves alone.
        let name = row
            .and_then(|index| self.directory.entries.get(index))
            .map(|entry| entry.name.clone());
        let rerun = self
            .find
            .as_ref()
            .map(|find| !retain_unchanged_view || find.reruns_after(&self.directory, &listing));
        self.directory.replace(listing);
        self.selected = name.and_then(|name| {
            self.directory
                .entries
                .iter()
                .position(|entry| entry.name == name)
        });
        if self.selected.is_none()
            && let Some(last) = self.directory.entries.len().checked_sub(1)
        {
            self.selected = Some(row.unwrap_or(0).min(last));
        }
        self.reload_parent();
        // An open find runs again only when what it matches changed.
        match rerun {
            Some(true) => return self.rerun_find(context),
            Some(false) => return self.show_listings(context),
            None => {}
        }
        let kept = retain_unchanged_view
            && previous.as_deref() == self.selected_entry().map(|entry| entry.path.as_path())
            && !self.tab_shows();
        // The reader and a table hold more than a scroll offset, such as a
        // reading position or a column page, so an unchanged file keeps them,
        // and a changed one reloads in place, as the file watch reloads it.
        if kept {
            let pane = self.view_pane;
            if matches!(pane, ViewPane::Markdown | ViewPane::Table) && self.view_file_unchanged() {
                self.wake_host();
                return self.show_listings(context);
            }
            if matches!(pane, ViewPane::Markdown | ViewPane::Table | ViewPane::Text) {
                self.wake_host();
                self.show_listings(context)?;
                return self.reload_view(context);
            }
        }
        self.sync_panes(context)
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, fs, path::Path};

    use canopy::{geom::PointI32, testing::harness::Harness};
    use tempfile::tempdir;

    use super::*;
    use crate::{
        column_metadata::Column,
        path::display_path,
        test_support::{browser, listing_offset, mouse_at, numbered_browser},
    };

    #[test]
    fn the_parent_column_steps_between_sibling_directories() -> anyhow::Result<()> {
        let root = tempdir()?;
        let base = fs::canonicalize(root.path())?;
        for directory in ["a", "c"] {
            fs::create_dir(base.join(directory))?;
        }
        fs::write(base.join("b.txt"), "text\n")?;
        let mut harness = browser(base.join("a"), 60, 10)?;
        harness.render()?;
        let step = |harness: &mut Harness, delta: i32| -> anyhow::Result<PathBuf> {
            Ok(
                harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                    browser.select_parent_by(context, delta)?;
                    Ok(browser.current_dir().to_path_buf())
                })?,
            )
        };
        assert_eq!(
            step(&mut harness, 1)?,
            base.join("c"),
            "the file is passed over"
        );
        assert_eq!(step(&mut harness, 1)?, base.join("c"), "the end stays");
        assert_eq!(step(&mut harness, -1)?, base.join("a"));
        assert_eq!(step(&mut harness, -5)?, base.join("a"), "the start stays");
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser
                .parent_selected
                .and_then(|index| browser.parent.entries.get(index))
                .map(|entry| entry.name.clone())),
            Some("a".to_owned()),
            "the parent column selects the directory listed"
        );
        // Each step is a move of the history.
        harness
            .with_root_widget_context(|browser: &mut FileSelect, context| browser.back(context))?;
        assert_eq!(
            harness
                .with_root_widget(|browser: &mut FileSelect| browser.current_dir().to_path_buf()),
            base.join("c")
        );
        Ok(())
    }

    #[test]
    fn moves_from_a_removed_tree_land_on_the_nearest_directory_left() -> anyhow::Result<()> {
        let root = tempdir()?;
        let deep = root.path().join("a").join("b").join("c");
        fs::create_dir_all(deep.join("d"))?;
        let mut harness = browser(deep.clone(), 60, 10)?;
        harness.render()?;
        let current = |harness: &mut Harness| {
            harness.with_root_widget(|browser: &mut FileSelect| browser.current_dir().to_path_buf())
        };
        let warnings = |harness: &Harness| -> Vec<String> {
            harness
                .canopy
                .notices()
                .iter()
                .filter(|notice| notice.level == canopy::runtime::NoticeLevel::Warning)
                .map(|notice| notice.message.clone())
                .collect()
        };
        let a = fs::canonicalize(root.path().join("a"))?;

        // Down into a directory the stale listing still shows.
        fs::remove_dir_all(a.join("b"))?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
            "d"
        );
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.open_selected(context)
        })?;
        assert_eq!(current(&mut harness), a, "the nearest directory left lists");
        assert_eq!(
            warnings(&harness),
            [format!("{} is gone", display_path(&a.join("b/c/d")))]
        );

        // Up from a directory whose parent is gone.
        fs::create_dir_all(deep.join("d"))?;
        let mut harness = browser(deep.clone(), 60, 10)?;
        harness.render()?;
        fs::remove_dir_all(a.join("b"))?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.open_parent(context)
        })?;
        assert_eq!(current(&mut harness), a);
        assert_eq!(
            warnings(&harness),
            [format!("{} is gone", display_path(&a.join("b")))]
        );
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.open_parent(context)
        })?;
        assert_eq!(
            current(&mut harness),
            fs::canonicalize(root.path())?,
            "moves work again"
        );

        // The climb stops at the floor: a gone floor is an error that leaves
        // the browser where it is.
        fs::create_dir_all(deep.join("d"))?;
        let mut harness = browser(deep.clone(), 60, 10)?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_floor(context, Some(a.join("b")))
        })?;
        fs::remove_dir_all(a.join("b"))?;
        let result = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.open_parent(context)
        });
        assert!(result.is_err(), "nothing below the floor remains");
        assert_eq!(current(&mut harness), a.join("b/c"), "the browser stays");
        Ok(())
    }

    #[test]
    fn the_parent_key_stops_at_the_floor() -> anyhow::Result<()> {
        let root = tempdir()?;
        let floor = root.path().join("vault");
        fs::create_dir_all(floor.join("daily"))?;
        let mut harness = browser(floor.join("daily"), 60, 10)?;
        harness.render()?;
        let current = |harness: &mut Harness| {
            harness.with_root_widget(|browser: &mut FileSelect| browser.current_name())
        };
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_floor(context, Some(floor.clone()))
        })?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.open_parent(context)
        })?;
        assert_eq!(current(&mut harness), "vault");
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.open_parent(context)
        })?;
        assert_eq!(current(&mut harness), "vault", "the floor holds");
        let notice = harness
            .canopy
            .notices()
            .last()
            .map(|notice| notice.message.clone());
        assert_eq!(notice.as_deref(), Some("top of listing"));

        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_floor(context, None)
        })?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.open_parent(context)
        })?;
        assert_ne!(current(&mut harness), "vault", "without a floor, h goes on");
        Ok(())
    }

    #[test]
    fn clicking_the_text_of_the_view_gives_it_the_keyboard() -> anyhow::Result<()> {
        let (_directory, mut harness) = numbered_browser(20, 90, 12)?;
        let nodes = harness
            .with_root_widget_context(|browser: &mut FileSelect, _context| browser.nodes())?;
        let (focused, view) = harness
            .canopy
            .with_root_view(|context| (context.focused_node(), context.view_of(nodes.view)));
        assert_ne!(focused, Some(nodes.region), "the listing has the keyboard");
        let view = view.expect("the view shows");
        mouse_at(
            &mut harness,
            mouse::Action::Down,
            view.content.tl.x + 2,
            view.content.tl.y,
        )?;
        assert!(
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                Ok(browser.view_has_keys(context))
            })?
        );
        Ok(())
    }

    #[test]
    fn clicking_a_listing_entry_selects_it_and_returns_the_keyboard() -> anyhow::Result<()> {
        use canopy::layout::{Edges, LayoutOverride, ScrollOp};

        for metadata in [false, true] {
            let (_directory, mut harness) = numbered_browser(20, 90, 12)?;
            harness.script(
                r#"canopy.keymap({
                    {key="down", description="Down", action="canopy.nav.down"},
                })"#,
            )?;
            let nodes = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                context.set_layout_override(
                    context.node_id(),
                    LayoutOverride::new().padding(Edges::new(2, 1, 1, 1)),
                )?;
                browser.set_column(context, Column::Size, metadata)?;
                browser.focus_view(context)?;
                context.scroll_node(browser.nodes()?.current, ScrollOp::By(0, 5))?;
                browser.nodes()
            })?;
            harness.render()?;
            let view = harness
                .canopy
                .with_root_view(|context| context.view_of(nodes.current).expect("listing view"));
            assert!(view.scroll.y > 0, "the listing is scrolled");
            let x = view.content.tl.x + 1;
            if metadata {
                mouse_at(&mut harness, mouse::Action::Down, x, view.content.tl.y)?;
                assert_eq!(
                    harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
                    "file-001.txt",
                    "the pinned heading is not an entry"
                );
                assert!(
                    harness
                        .canopy
                        .with_root_view(|context| { context.focused_node() == Some(nodes.region) })
                );
            }
            let row = 2;
            let selected = format!("file-{:03}.txt", view.scroll.y + row + 1);
            mouse_at(
                &mut harness,
                mouse::Action::Down,
                x,
                view.content.tl.y + i32::from(metadata) + i32::try_from(row)?,
            )?;
            assert_eq!(
                harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
                selected,
                "the click follows scroll and the pinned heading"
            );
            assert!(
                harness
                    .canopy
                    .with_root_view(|context| { context.focused_node() == Some(nodes.root) })
            );
            harness.key(canopy::input::key::KeyCode::Down)?;
            assert_eq!(
                harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
                format!("file-{:03}.txt", view.scroll.y + row + 2),
                "the next key moves from the clicked entry"
            );
        }
        Ok(())
    }

    #[test]
    fn clicking_a_scrolled_parent_directory_replaces_the_current_listing() -> anyhow::Result<()> {
        use canopy::layout::ScrollOp;

        let root = tempdir()?;
        for index in 0..20 {
            let folder = root.path().join(format!("folder-{index:02}"));
            fs::create_dir(&folder)?;
            fs::write(folder.join("a.txt"), format!("folder {index}"))?;
            fs::write(folder.join("b.txt"), "")?;
        }
        let initial = root.path().join("folder-00");
        let mut harness = Harness::builder(FileSelect::new(&initial)?)
            .register::<FileSelect>()
            .script(
                "keys",
                r#"canopy.keymap({
                    {key="down", description="Down", action="canopy.nav.down"},
                })"#,
            )
            .size(90, 12)
            .build()?;
        let nodes = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.focus_view(context)?;
            context.scroll_node(browser.nodes()?.parent, ScrollOp::By(0, 5))?;
            browser.nodes()
        })?;
        harness.render()?;
        let view = harness
            .canopy
            .with_root_view(|context| context.view_of(nodes.parent).expect("parent view"));
        assert!(view.scroll.y > 0, "the parent listing is scrolled");
        let index = view.scroll.y + 2;
        let expected = fs::canonicalize(root.path().join(format!("folder-{index:02}")))?;
        mouse_at(
            &mut harness,
            mouse::Action::Down,
            view.content.tl.x + 1,
            view.content.tl.y + 2,
        )?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            assert_eq!(browser.current_dir(), expected);
            assert_eq!(browser.selected_name(), "a.txt");
            assert_eq!(browser.parent_selected, Some(index as usize));
            assert_eq!(context.focused_node(), Some(nodes.root));
            assert_eq!(
                context.with_widget(nodes.view, |editor: &canopy_widgets::Editor| {
                    Ok(editor.text())
                })?,
                format!("folder {index}")
            );
            Ok(())
        })?;
        harness.key(canopy::input::key::KeyCode::Down)?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
            "b.txt",
            "keyboard navigation continues in the clicked directory"
        );
        Ok(())
    }

    #[test]
    fn clicking_a_parent_file_selects_it_and_closes_find() -> anyhow::Result<()> {
        // The project's scratch directory is under HOME in the development
        // checkout, exercising paths whose display spelling starts with ~.
        let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
        fs::create_dir_all(&scratch)?;
        let root = tempfile::tempdir_in(scratch)?;
        let expected = fs::canonicalize(root.path())?;
        let folder = root.path().join("folder");
        fs::create_dir(&folder)?;
        fs::write(folder.join("child.txt"), "child")?;
        fs::write(root.path().join("target.txt"), "parent file")?;
        let mut harness = browser(&folder, 90, 12)?;
        harness.script(
            r#"file_select.set_find_glob("*.txt")
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)"#,
        )?;
        let nodes = harness.with_root_widget(|browser: &mut FileSelect| browser.nodes.unwrap());
        let view = harness
            .canopy
            .with_root_view(|context| context.view_of(nodes.parent).expect("parent view"));
        mouse_at(
            &mut harness,
            mouse::Action::Down,
            view.content.tl.x + 1,
            view.content.tl.y + 1,
        )?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            assert_eq!(browser.current_dir(), expected);
            assert_eq!(browser.selected_name(), "target.txt");
            assert!(
                browser.find.is_none(),
                "parent navigation closes the search"
            );
            assert_eq!(context.focused_node(), Some(nodes.root));
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn blank_rows_and_other_mouse_actions_keep_selection_and_focus() -> anyhow::Result<()> {
        use canopy::input::key;

        let (_directory, mut harness) = numbered_browser(2, 90, 12)?;
        let nodes = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.focus_view(context)?;
            browser.nodes()
        })?;
        harness.render()?;
        let view = harness
            .canopy
            .with_root_view(|context| context.view_of(nodes.current).expect("listing view"));
        for (action, button, row) in [
            (mouse::Action::Down, mouse::Button::Left, 5),
            (mouse::Action::Down, mouse::Button::Right, 1),
            (mouse::Action::Moved, mouse::Button::None, 1),
            (mouse::Action::Up, mouse::Button::Left, 1),
            (mouse::Action::ScrollDown, mouse::Button::None, 1),
        ] {
            harness.mouse(mouse::MouseEvent {
                offset: None,
                action,
                button,
                modifiers: key::Empty,
                location: PointI32 {
                    x: view.content.tl.x + 1,
                    y: view.content.tl.y + row,
                },
            })?;
            assert_eq!(
                harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
                "file-001.txt"
            );
            assert!(
                harness
                    .canopy
                    .with_root_view(|context| { context.focused_node() == Some(nodes.region) })
            );
        }
        Ok(())
    }

    /// Open the parent of a directory named `name`, with the change filter
    /// on or off, and check that the directory stays selected until an
    /// explicit navigation.
    fn check_return_directory(filtered: bool, name: &str) -> anyhow::Result<()> {
        let root = tempdir()?;
        let directory = root.path().join(name);
        fs::create_dir(&directory)?;
        fs::create_dir(root.path().join("a_changed"))?;
        let changed = fs::canonicalize(root.path())?.join("a_changed");
        let mut harness = browser(&directory, 60, 10)?;
        harness.render()?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.set_change_labels(
                context,
                BTreeMap::from([(changed, crate::ChangeLabel::files(1))]),
            )?;
            selector.set_changes_only(context, filtered)?;
            selector.open_parent(context)
        })?;
        assert_eq!(
            harness.with_root_widget(|selector: &mut FileSelect| selector.selected_name()),
            name
        );
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.refresh(context)?;
            selector.set_change_labels(context, BTreeMap::new())?;
            selector.reset_baseline(context)
        })?;
        assert_eq!(
            harness.with_root_widget(|selector: &mut FileSelect| selector.selected_name()),
            name
        );
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.open_selected(context)
        })?;
        assert_eq!(
            harness
                .with_root_widget(|selector: &mut FileSelect| selector.current_dir().to_path_buf()),
            fs::canonicalize(&directory)?
        );
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.warp_to(context, root.path().display().to_string())
        })?;
        assert_eq!(
            harness.with_root_widget(|selector: &mut FileSelect| selector.selected_name()),
            if filtered { "" } else { "a_changed" },
            "explicit navigation clears the return-directory exception"
        );
        Ok(())
    }

    #[test]
    fn parent_navigation_keeps_the_return_directory_visible() -> anyhow::Result<()> {
        check_return_directory(false, "b_return")
    }

    #[test]
    fn parent_navigation_keeps_a_filtered_return_directory_visible() -> anyhow::Result<()> {
        check_return_directory(true, "b_return")
    }

    #[test]
    fn parent_navigation_keeps_a_hidden_return_directory_visible() -> anyhow::Result<()> {
        check_return_directory(false, ".return")
    }

    #[test]
    fn parent_navigation_keeps_a_filtered_hidden_return_directory_visible() -> anyhow::Result<()> {
        check_return_directory(true, ".return")
    }

    #[test]
    fn the_location_generation_follows_navigation() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::create_dir(root.path().join("child"))?;
        let mut harness = browser(root.path(), 60, 10)?;
        harness.render()?;
        let generation = |harness: &mut Harness| {
            harness.with_root_widget(|selector: &mut FileSelect| selector.location_generation())
        };
        let start = generation(&mut harness);
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "child".into())?;
            selector.open_selected(context)
        })?;
        harness.render()?;
        assert!(
            generation(&mut harness) > start,
            "listing another directory advances the generation"
        );
        Ok(())
    }

    #[test]
    fn page_select_moves_the_selection_by_the_listing_height() -> anyhow::Result<()> {
        // The header, footer and two frame rules leave ten listing rows.
        let (_root, mut harness) = numbered_browser(100, 60, 14)?;
        let node = harness.find_nodes("**/current_listing")?[0];
        harness.canopy.with_root_view(|ctx| {
            assert_eq!(ctx.view_of(node).expect("listing").content.h, 10);
        });

        let page = |harness: &mut Harness, delta| -> anyhow::Result<String> {
            harness.with_root_widget_context(|selector: &mut FileSelect, context| {
                selector.page_select(context, delta)
            })?;
            Ok(harness.with_root_widget(|selector: &mut FileSelect| selector.selected_name()))
        };

        assert_eq!(page(&mut harness, 1)?, "file-011.txt");
        assert_eq!(page(&mut harness, 1)?, "file-021.txt");
        assert_eq!(page(&mut harness, -1)?, "file-011.txt");
        assert_eq!(
            page(&mut harness, -5)?,
            "file-001.txt",
            "paging up stops at the first entry"
        );
        assert_eq!(
            page(&mut harness, 50)?,
            "file-100.txt",
            "paging down stops at the last entry"
        );
        Ok(())
    }

    #[test]
    fn a_new_selection_is_centered_again_after_the_view_alone() -> anyhow::Result<()> {
        let (_root, mut harness) = numbered_browser(100, 60, 14)?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "file-050.txt".into())
        })?;
        harness.render()?;
        // Row 49 sits in the middle of a ten-row view at offset 44.
        assert_eq!(listing_offset(&harness), 44);

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.enter_view(context)
        })?;
        harness.render()?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.set_panes(context, 3)
        })?;
        harness.render()?;
        assert_eq!(listing_offset(&harness), 44);
        Ok(())
    }

    #[test]
    fn an_empty_directory_shows_placeholders_in_its_listing_and_view() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::create_dir(root.path().join("vacant"))?;
        let mut harness = browser(root.path(), 60, 10)?;
        harness.render()?;
        // The header and top rule occupy the first two rows.
        assert_eq!(
            harness.tbuf().lines()[2].matches("<empty>").count(),
            1,
            "a selected empty directory views as empty"
        );

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.open_selected(context)
        })?;
        harness.render()?;
        let row = &harness.tbuf().lines()[2];
        assert_eq!(
            row.matches("<empty>").count(),
            2,
            "the listing and the view both show it, got {row:?}"
        );
        Ok(())
    }

    #[test]
    fn a_refresh_follows_the_directory_and_keeps_the_row() -> anyhow::Result<()> {
        // The browsed directory sits inside the temporary one, so the test
        // owns the parent listing too.
        let root = tempdir()?;
        let work = root.path().join("work");
        fs::create_dir(&work)?;
        for name in ["a.txt", "b.txt", "c.txt", "notes.md"] {
            fs::write(work.join(name), "text\n")?;
        }
        let mut harness = browser(&work, 60, 10)?;
        harness.render()?;
        let selected = |harness: &mut Harness| {
            harness.with_root_widget(|selector: &mut FileSelect| selector.selected_name())
        };
        let refresh = |harness: &mut Harness| {
            harness.with_root_widget_context(|selector: &mut FileSelect, context| {
                selector.refresh(context)
            })
        };
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "b.txt".into())
        })?;

        // An entry that arrives shows, and the selection stays on its entry
        // although its row moved.
        fs::write(work.join("a0.txt"), "text\n")?;
        refresh(&mut harness)?;
        harness.render()?;
        assert!(
            harness.tbuf().contains_text("a0.txt"),
            "the new entry shows"
        );
        assert_eq!(
            selected(&mut harness),
            "b.txt",
            "the selection follows its entry"
        );
        assert!(
            harness.tbuf().contains_text("notes.md"),
            "the whole directory shows"
        );

        // A selected entry that goes leaves its row to the entry after it.
        fs::remove_file(work.join("b.txt"))?;
        refresh(&mut harness)?;
        assert_eq!(
            selected(&mut harness),
            "c.txt",
            "the next entry takes the row"
        );
        fs::remove_file(work.join("c.txt"))?;
        refresh(&mut harness)?;
        assert_eq!(
            selected(&mut harness),
            "notes.md",
            "the following entry takes the row"
        );

        // The parent listing is read again too.
        assert!(!harness.tbuf().contains_text("sibling"));
        fs::create_dir(root.path().join("sibling"))?;
        refresh(&mut harness)?;
        harness.render()?;
        assert!(
            harness.tbuf().contains_text("sibling"),
            "the parent pane shows the new sibling"
        );

        // A directory that is gone is an error, and leaves the browser as it
        // was rather than empty.
        fs::remove_dir_all(&work)?;
        assert!(
            refresh(&mut harness).is_err(),
            "a missing directory is reported"
        );
        assert_eq!(selected(&mut harness), "notes.md", "the old listing stands");
        Ok(())
    }

    #[test]
    fn warping_opens_a_directory_and_selects_anything_else() -> anyhow::Result<()> {
        let root = tempdir()?;
        let nested = root.path().join("alpha").join("beta");
        fs::create_dir_all(&nested)?;
        fs::write(nested.join("notes.txt"), "hello\n")?;
        let mut harness = browser(root.path(), 60, 10)?;
        harness.render()?;

        let warp = |harness: &mut Harness, path: &Path| -> Result<()> {
            let path = path.display().to_string();
            harness.with_root_widget_context(|selector: &mut FileSelect, context| {
                selector.warp_to(context, path)
            })
        };
        let state = |harness: &mut Harness| {
            harness.with_root_widget(|selector: &mut FileSelect| {
                (selector.current_name(), selector.selected_name())
            })
        };

        warp(&mut harness, &nested)?;
        assert_eq!(
            state(&mut harness),
            ("beta".into(), "notes.txt".into()),
            "a directory becomes the listing"
        );

        // A file opens the directory holding it, with the file selected, so
        // the view shows it.
        warp(&mut harness, root.path())?;
        warp(&mut harness, &nested.join("notes.txt"))?;
        assert_eq!(
            state(&mut harness),
            ("beta".into(), "notes.txt".into()),
            "a file selects itself in its parent"
        );
        harness.render()?;
        assert!(
            harness.tbuf().contains_text("hello"),
            "the view shows the warped file"
        );

        // A path the filesystem cannot reach leaves the browser alone.
        let before = state(&mut harness);
        assert!(warp(&mut harness, &root.path().join("absent")).is_err());
        assert_eq!(state(&mut harness), before, "a failed warp changes nothing");
        Ok(())
    }

    #[test]
    fn opening_a_directory_restores_a_position_as_far_as_it_still_exists() -> anyhow::Result<()> {
        let root = tempdir()?;
        let nested = root.path().join("nested");
        fs::create_dir_all(nested.join("child"))?;
        fs::write(nested.join("notes.txt"), "hello\n")?;
        fs::create_dir(root.path().join("empty"))?;
        let mut harness = browser(root.path(), 60, 10)?;
        harness.render()?;

        let open = |harness: &mut Harness, directory: &Path, selected: &str| -> Result<()> {
            let directory = directory.display().to_string();
            harness.with_root_widget_context(|selector: &mut FileSelect, context| {
                selector.open_directory(context, directory, selected.into())
            })
        };
        let position = |harness: &mut Harness| {
            harness.with_root_widget(|selector: &mut FileSelect| selector.position())
        };
        let canonical = fs::canonicalize(&nested)?;

        // A selected directory stays selected in its parent rather than
        // becoming the listing.
        open(&mut harness, &nested, "child")?;
        assert_eq!(
            position(&mut harness),
            Position {
                directory: canonical.clone(),
                selected: Some("child".into()),
            },
            "the directory lists with the named entry selected"
        );

        open(&mut harness, &nested, "notes.txt")?;
        harness.render()?;
        assert!(
            harness.tbuf().contains_text("hello"),
            "the view shows the selected file"
        );

        // An entry that is gone leaves the directory listed from its top.
        open(&mut harness, &nested, "gone.txt")?;
        assert_eq!(
            position(&mut harness),
            Position {
                directory: canonical.clone(),
                selected: Some("child".into()),
            },
            "a missing entry falls back to the first"
        );
        open(&mut harness, root.path(), "")?;
        assert_eq!(
            position(&mut harness).selected.as_deref(),
            Some("empty"),
            "no name selects the first entry"
        );

        // An empty directory has nothing to select.
        open(&mut harness, &root.path().join("empty"), "")?;
        assert_eq!(position(&mut harness).selected, None);

        // A directory the filesystem cannot list leaves the browser alone.
        let before = position(&mut harness);
        assert!(open(&mut harness, &root.path().join("absent"), "").is_err());
        assert!(
            open(&mut harness, &nested.join("notes.txt"), "").is_err(),
            "a file is not a directory to list"
        );
        assert_eq!(
            position(&mut harness),
            before,
            "a failed open changes nothing"
        );
        Ok(())
    }
}

#[cfg(test)]
mod link_tests {
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
        path::{Path, PathBuf},
    };

    use canopy::testing::harness::Harness;
    use tempfile::{TempDir, tempdir};

    use super::*;
    use crate::test_support::{browser, mouse_at};

    /// A repository whose `plans` links to a central store.
    struct Linked {
        _dir: TempDir,
        root: PathBuf,
        repo: PathBuf,
        store: PathBuf,
    }

    /// Build `repo/` with `plans@ -> central/proj/plans/`, and a store that
    /// holds `sub/deep/` and `a.md`.
    fn linked() -> anyhow::Result<Linked> {
        let dir = tempdir()?;
        let root = fs::canonicalize(dir.path())?;
        let repo = root.join("repo");
        let store = root.join("central/proj/plans");
        fs::create_dir_all(store.join("sub/deep"))?;
        fs::create_dir_all(repo.join("src"))?;
        fs::write(repo.join("README.md"), "")?;
        fs::write(store.join("a.md"), "")?;
        symlink(&store, repo.join("plans"))?;
        Ok(Linked {
            _dir: dir,
            root,
            repo,
            store,
        })
    }

    /// Where the browser stands, and what its parent column shows.
    #[derive(Debug, PartialEq, Eq)]
    struct Spot {
        current: PathBuf,
        logical: PathBuf,
        selected: String,
        parent: PathBuf,
        parent_selected: Option<String>,
    }

    fn spot(harness: &mut Harness) -> Spot {
        harness.with_root_widget(|browser: &mut FileSelect| Spot {
            current: browser.current_dir.clone(),
            logical: browser.logical_dir(),
            selected: browser.selected_name(),
            parent: browser
                .parent_place()
                .map_or_else(|| browser.current_dir.clone(), |place| place.directory),
            parent_selected: browser
                .parent_selected
                .and_then(|index| browser.parent.entries.get(index))
                .map(|entry| entry.name.clone()),
        })
    }

    /// Select `name` and press `l` on it.
    fn enter(harness: &mut Harness, name: &str) -> canopy::error::Result<()> {
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, name.into())?;
            browser.open_selected(context)
        })
    }

    /// Press `h`.
    fn up(harness: &mut Harness) -> canopy::error::Result<()> {
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.open_parent(context)
        })
    }

    /// Go to `directory`, as a jump does.
    fn go(harness: &mut Harness, directory: &Path) -> canopy::error::Result<()> {
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.go_to(context, directory, None)
        })
    }

    fn set_floor(harness: &mut Harness, floor: Option<&Path>) -> canopy::error::Result<()> {
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_floor(context, floor.map(Path::to_path_buf))
        })
    }

    #[test]
    fn the_parent_key_returns_through_the_link_it_entered() -> anyhow::Result<()> {
        let tree = linked()?;
        let mut harness = browser(&tree.repo, 80, 12)?;
        harness.render()?;
        enter(&mut harness, "plans")?;
        let inside = spot(&mut harness);
        assert_eq!(inside.current, tree.store, "the listing is the target");
        assert_eq!(
            inside.logical,
            tree.repo.join("plans"),
            "the path as walked"
        );
        assert_eq!(
            inside.parent, tree.repo,
            "the parent column shows the way back"
        );
        assert_eq!(inside.parent_selected.as_deref(), Some("plans"));

        up(&mut harness)?;
        let back = spot(&mut harness);
        assert_eq!(back.current, tree.repo);
        assert_eq!(back.selected, "plans");
        assert_eq!(back.logical, tree.repo);
        assert_eq!(back.parent, tree.root);
        Ok(())
    }

    /// Click `name` in the parent column.
    fn click_parent(harness: &mut Harness, name: &str) -> anyhow::Result<()> {
        harness.render()?;
        let (column, row) = harness.with_root_widget(|browser: &mut FileSelect| {
            let entries = &browser.parent.entries;
            let row = entries.iter().position(|entry| entry.name == name);
            (browser.nodes.unwrap().parent, row.unwrap())
        });
        let origin = harness
            .canopy
            .with_root_view(|view| view.view_of(column).unwrap().content.tl);
        mouse_at(
            harness,
            mouse::Action::Down,
            origin.x + 1,
            origin.y + i32::try_from(row)?,
        )?;
        Ok(())
    }

    #[test]
    fn a_click_in_the_parent_column_crosses_links() -> anyhow::Result<()> {
        let tree = linked()?;
        let mut harness = browser(&tree.repo, 90, 12)?;
        harness.render()?;
        enter(&mut harness, "plans")?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "a.md".into())
        })?;
        let inside = spot(&mut harness);
        click_parent(&mut harness, "plans")?;
        assert_eq!(
            spot(&mut harness),
            inside,
            "the row of the current directory changes nothing"
        );
        click_parent(&mut harness, "src")?;
        assert_eq!(spot(&mut harness).current, tree.repo.join("src"));
        click_parent(&mut harness, "plans")?;
        let back = spot(&mut harness);
        assert_eq!(back.logical, inside.logical, "the path as walked");
        assert_eq!(back.parent, tree.repo, "the parent column stays");
        Ok(())
    }

    #[test]
    fn a_browser_opened_through_a_link_lists_the_way_back() -> anyhow::Result<()> {
        let tree = linked()?;
        let browser = FileSelect::new_walked(tree.repo.join("plans"))?;
        assert_eq!(browser.current_dir, tree.store);
        let parent = &browser.parent.entries;
        assert!(
            parent.iter().any(|entry| entry.name == "README.md"),
            "the parent column lists the directory of the link"
        );
        let selected = browser.parent_selected.map(|index| &parent[index].path);
        assert_eq!(selected, Some(&tree.repo.join("plans")));
        Ok(())
    }

    #[test]
    fn the_way_back_shows_past_the_filters() -> anyhow::Result<()> {
        for name in [".plans", "plans"] {
            let tree = linked()?;
            fs::remove_file(tree.repo.join("plans"))?;
            symlink(&tree.store, tree.repo.join(name))?;
            fs::create_dir(tree.repo.join(".git"))?;
            fs::write(tree.repo.join(".gitignore"), "/plans\n")?;
            let mut harness = browser(&tree.repo, 80, 12)?;
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.view.dotfiles = true;
                browser.refresh(context)
            })?;
            enter(&mut harness, name)?;
            // The filter that hides the link turns on inside its target.
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.view.dotfiles = false;
                browser.view.gitignore = true;
                browser.refresh(context)
            })?;
            assert_eq!(
                spot(&mut harness).parent_selected.as_deref(),
                Some(name),
                "the parent column keeps {name}"
            );
            up(&mut harness)?;
            assert_eq!(
                spot(&mut harness).selected,
                name,
                "the listing keeps {name}"
            );
        }
        Ok(())
    }

    #[test]
    fn an_unreadable_target_changes_nothing() -> anyhow::Result<()> {
        let tree = linked()?;
        let mut harness = browser(&tree.repo, 80, 12)?;
        harness.render()?;
        let before = spot(&mut harness);
        fs::set_permissions(&tree.store, fs::Permissions::from_mode(0o000))?;
        let result = enter(&mut harness, "plans");
        fs::set_permissions(&tree.store, fs::Permissions::from_mode(0o755))?;
        assert!(result.is_err(), "the target cannot be listed");
        let after = spot(&mut harness);
        assert_eq!(after.current, before.current);
        assert_eq!(after.logical, before.logical);
        assert_eq!(after.parent, before.parent);
        harness.with_root_widget(|browser: &mut FileSelect| {
            assert!(browser.trail.is_empty(), "no crossing remains");
        });
        Ok(())
    }

    #[test]
    fn a_directory_out_of_reach_is_not_gone() -> anyhow::Result<()> {
        let tree = linked()?;
        let mut harness = browser(&tree.store, 80, 12)?;
        harness.render()?;
        let before = spot(&mut harness);
        // The names still list, but nothing below them can be reached.
        fs::set_permissions(&tree.store, fs::Permissions::from_mode(0o444))?;
        let result = enter(&mut harness, "sub");
        fs::set_permissions(&tree.store, fs::Permissions::from_mode(0o755))?;
        assert!(result.is_err(), "the directory cannot be reached");
        assert!(harness.canopy.notices().is_empty(), "nothing is gone");
        assert_eq!(spot(&mut harness), before, "the browser stays");
        Ok(())
    }

    #[test]
    fn each_parent_step_retraces_a_descent() -> anyhow::Result<()> {
        let tree = linked()?;
        let mut harness = browser(&tree.repo, 80, 12)?;
        for name in ["plans", "sub", "deep"] {
            enter(&mut harness, name)?;
        }
        assert_eq!(spot(&mut harness).logical, tree.repo.join("plans/sub/deep"));
        for (current, selected) in [
            (tree.store.join("sub"), "deep"),
            (tree.store.clone(), "sub"),
            (tree.repo.clone(), "plans"),
        ] {
            up(&mut harness)?;
            let spot = spot(&mut harness);
            assert_eq!((spot.current, spot.selected.as_str()), (current, selected));
        }
        Ok(())
    }

    #[test]
    fn a_link_to_an_ancestor_turns_as_cd_does() -> anyhow::Result<()> {
        let dir = tempdir()?;
        let root = fs::canonicalize(dir.path())?;
        let (a, b) = (root.join("a"), root.join("a/b"));
        fs::create_dir_all(&b)?;
        symlink("..", b.join("up"))?;
        let mut harness = browser(&b, 80, 12)?;
        for name in ["up", "b", "up"] {
            enter(&mut harness, name)?;
        }
        let spot_now = spot(&mut harness);
        assert_eq!(spot_now.current, a);
        assert_eq!(spot_now.logical, b.join("up/b/up"));
        // `cd -L ..` four times from `/a/b/up/b/up`.
        for (current, selected) in [(&b, "up"), (&a, "b"), (&b, "up"), (&a, "b")] {
            up(&mut harness)?;
            let spot = spot(&mut harness);
            assert_eq!((&spot.current, spot.selected.as_str()), (current, selected));
        }
        up(&mut harness)?;
        assert_eq!(
            spot(&mut harness).current,
            root,
            "past the trail, the physical parent"
        );
        Ok(())
    }

    #[test]
    fn nested_links_and_links_to_links_return_in_order() -> anyhow::Result<()> {
        let tree = linked()?;
        let elsewhere = tree.root.join("elsewhere");
        fs::create_dir(&elsewhere)?;
        symlink(&elsewhere, tree.store.join("x"))?;
        symlink(tree.repo.join("plans"), tree.repo.join("again"))?;
        let mut harness = browser(&tree.repo, 80, 12)?;
        enter(&mut harness, "plans")?;
        enter(&mut harness, "x")?;
        let inside = spot(&mut harness);
        assert_eq!(inside.current, elsewhere);
        assert_eq!(inside.logical, tree.repo.join("plans/x"));
        up(&mut harness)?;
        assert_eq!(spot(&mut harness).selected, "x");
        up(&mut harness)?;
        assert_eq!(spot(&mut harness).selected, "plans");

        enter(&mut harness, "again")?;
        assert_eq!(spot(&mut harness).current, tree.store, "a link to a link");
        up(&mut harness)?;
        assert_eq!(spot(&mut harness).selected, "again");
        Ok(())
    }

    #[test]
    fn a_jump_below_the_target_keeps_the_link() -> anyhow::Result<()> {
        let tree = linked()?;
        let mut harness = browser(&tree.repo, 80, 12)?;
        enter(&mut harness, "plans")?;
        go(&mut harness, &tree.store.join("sub/deep"))?;
        assert_eq!(spot(&mut harness).logical, tree.repo.join("plans/sub/deep"));
        go(&mut harness, &tree.store)?;
        up(&mut harness)?;
        assert_eq!(spot(&mut harness).selected, "plans", "the way back holds");

        enter(&mut harness, "plans")?;
        go(&mut harness, &tree.root)?;
        let outside = spot(&mut harness);
        assert_eq!(
            outside.logical, tree.root,
            "a jump elsewhere drops the link"
        );
        harness.with_root_widget(|browser: &mut FileSelect| assert!(browser.trail.is_empty()));
        Ok(())
    }

    #[test]
    fn a_find_result_that_is_a_link_returns_to_its_directory() -> anyhow::Result<()> {
        let tree = linked()?;
        symlink(&tree.store, tree.repo.join("src/notes"))?;
        let mut harness = browser(&tree.repo, 90, 12)?;
        harness.script(
            r#"
            file_select.set_find_glob("**/notes")
            canopy.wait_for(function() return file_select.find_state() == "complete" end, 2000)
            file_select.select_named("src/notes")
            file_select.open_selected()
            "#,
        )?;
        let inside = spot(&mut harness);
        assert_eq!(inside.current, tree.store);
        assert_eq!(inside.logical, tree.repo.join("src/notes"));
        assert_eq!(inside.parent, tree.repo.join("src"));
        up(&mut harness)?;
        let back = spot(&mut harness);
        assert_eq!(
            (back.current, back.selected.as_str()),
            (tree.repo.join("src"), "notes")
        );
        Ok(())
    }

    #[test]
    fn a_retargeted_link_leaves_the_trail_on_refresh() -> anyhow::Result<()> {
        let tree = linked()?;
        let elsewhere = tree.root.join("elsewhere");
        fs::create_dir(&elsewhere)?;
        let mut harness = browser(&tree.repo, 80, 12)?;
        enter(&mut harness, "plans")?;
        fs::remove_file(tree.repo.join("plans"))?;
        symlink(&elsewhere, tree.repo.join("plans"))?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.refresh(context)
        })?;
        let spot = spot(&mut harness);
        assert_eq!(
            spot.logical, tree.store,
            "the header shows the physical path"
        );
        assert_eq!(spot.parent, tree.root.join("central/proj"));
        Ok(())
    }

    #[test]
    fn a_removed_origin_gives_way_to_its_nearest_ancestor() -> anyhow::Result<()> {
        let tree = linked()?;
        let mut harness = browser(&tree.repo, 80, 12)?;
        enter(&mut harness, "plans")?;
        fs::remove_dir_all(&tree.repo)?;
        up(&mut harness)?;
        assert_eq!(spot(&mut harness).current, tree.root);
        let notice = harness.canopy.notices().last().map(|n| n.message.clone());
        assert!(notice.is_some_and(|notice| notice.ends_with("is gone")));
        Ok(())
    }

    #[test]
    fn flat_style_returns_to_the_origin() -> anyhow::Result<()> {
        let tree = linked()?;
        let mut harness = browser(&tree.repo, 80, 12)?;
        enter(&mut harness, "plans")?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_flat(context, true)
        })?;
        up(&mut harness)?;
        let back = spot(&mut harness);
        assert_eq!(back.current, tree.repo);
        assert_eq!(back.logical, tree.repo);
        assert!(harness.with_root_widget(|browser: &mut FileSelect| browser.flat()));
        Ok(())
    }

    #[test]
    fn a_link_to_the_floor_still_returns() -> anyhow::Result<()> {
        let dir = tempdir()?;
        let vault = fs::canonicalize(dir.path())?.join("vault");
        fs::create_dir_all(vault.join("sub"))?;
        symlink("..", vault.join("sub/up"))?;
        let mut harness = browser(vault.join("sub"), 80, 12)?;
        set_floor(&mut harness, Some(&vault))?;
        enter(&mut harness, "up")?;
        assert_eq!(spot(&mut harness).current, vault);
        up(&mut harness)?;
        let back = spot(&mut harness);
        assert_eq!(
            (back.current, back.selected.as_str()),
            (vault.join("sub"), "up")
        );
        up(&mut harness)?;
        up(&mut harness)?;
        assert_eq!(spot(&mut harness).current, vault, "the floor holds");
        Ok(())
    }

    #[test]
    fn a_floor_hides_a_link_crossed_from_outside_it() -> anyhow::Result<()> {
        let tree = linked()?;
        let central = tree.root.join("central");
        let mut harness = browser(&tree.repo, 80, 12)?;
        enter(&mut harness, "plans")?;
        set_floor(&mut harness, Some(&central))?;
        let held = spot(&mut harness);
        assert_eq!(
            held.logical, tree.store,
            "inside the vault, the physical path"
        );
        assert_eq!(held.parent, central.join("proj"));
        assert_eq!(held.parent_selected.as_deref(), Some("plans"));

        set_floor(&mut harness, None)?;
        assert_eq!(
            spot(&mut harness).parent,
            tree.repo,
            "the link applies again"
        );

        set_floor(&mut harness, Some(&central))?;
        up(&mut harness)?;
        assert_eq!(spot(&mut harness).current, central.join("proj"));
        Ok(())
    }

    /// Jump to `directory`, which back returns from.
    fn jump(harness: &mut Harness, directory: &Path) -> canopy::error::Result<()> {
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.jump_to(context, directory, None)
        })
    }

    fn back(harness: &mut Harness) -> canopy::error::Result<()> {
        harness.with_root_widget_context(|browser: &mut FileSelect, context| browser.back(context))
    }

    fn forward(harness: &mut Harness) -> canopy::error::Result<()> {
        harness
            .with_root_widget_context(|browser: &mut FileSelect, context| browser.forward(context))
    }

    fn go_to_target(harness: &mut Harness) -> canopy::error::Result<()> {
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.go_to_target(context)
        })
    }

    fn last_notice(harness: &Harness) -> Option<String> {
        harness
            .canopy
            .notices()
            .last()
            .map(|notice| notice.message.clone())
    }

    #[test]
    fn back_restores_the_link_it_left_through() -> anyhow::Result<()> {
        let tree = linked()?;
        let mut harness = browser(&tree.repo, 80, 12)?;
        enter(&mut harness, "plans")?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "a.md".into())?;
            browser.focus_view(context)
        })?;
        jump(&mut harness, &tree.root)?;
        back(&mut harness)?;
        let restored = spot(&mut harness);
        assert_eq!(
            restored.logical,
            tree.repo.join("plans"),
            "the header shows the link"
        );
        assert_eq!(restored.selected, "a.md");
        up(&mut harness)?;
        assert_eq!(
            spot(&mut harness).selected,
            "plans",
            "h returns through the link"
        );
        Ok(())
    }

    #[test]
    fn back_drops_a_link_that_changed() -> anyhow::Result<()> {
        let elsewhere_of = |tree: &Linked| tree.root.join("elsewhere");
        // The link itself was retargeted, or removed.
        for retarget in [true, false] {
            let tree = linked()?;
            fs::create_dir(elsewhere_of(&tree))?;
            let mut harness = browser(&tree.repo, 80, 12)?;
            enter(&mut harness, "plans")?;
            jump(&mut harness, &tree.root)?;
            fs::remove_file(tree.repo.join("plans"))?;
            if retarget {
                symlink(elsewhere_of(&tree), tree.repo.join("plans"))?;
            }
            let before = harness.canopy.notices().len();
            back(&mut harness)?;
            let restored = spot(&mut harness);
            assert_eq!(restored.current, tree.store);
            assert_eq!(restored.logical, tree.store, "the physical path");
            assert_eq!(harness.canopy.notices().len(), before, "no notice");
        }

        // An ordinary directory below the target became a link: the crossing
        // holds, but no longer leads to the directory the restore enters.
        let tree = linked()?;
        let elsewhere = elsewhere_of(&tree);
        fs::create_dir_all(elsewhere.join("deep"))?;
        let mut harness = browser(&tree.repo, 80, 12)?;
        enter(&mut harness, "plans")?;
        enter(&mut harness, "sub")?;
        jump(&mut harness, &tree.root)?;
        fs::remove_dir_all(tree.store.join("sub"))?;
        symlink(&elsewhere, tree.store.join("sub"))?;
        back(&mut harness)?;
        let restored = spot(&mut harness);
        assert_eq!(restored.current, elsewhere);
        assert_eq!(restored.logical, elsewhere);
        Ok(())
    }

    #[test]
    fn a_restored_link_from_outside_the_floor_stays_hidden() -> anyhow::Result<()> {
        let tree = linked()?;
        let central = tree.root.join("central");
        let mut harness = browser(&tree.repo, 80, 12)?;
        enter(&mut harness, "plans")?;
        jump(&mut harness, &tree.root)?;
        set_floor(&mut harness, Some(&central))?;
        back(&mut harness)?;
        assert_eq!(spot(&mut harness).logical, tree.store);
        up(&mut harness)?;
        assert_eq!(spot(&mut harness).current, central.join("proj"));
        Ok(())
    }

    #[test]
    fn each_jump_keeps_the_link_it_came_through() -> anyhow::Result<()> {
        let tree = linked()?;
        symlink(&tree.store, tree.repo.join("again"))?;
        let mut harness = browser(&tree.repo, 80, 12)?;
        enter(&mut harness, "plans")?;
        jump(&mut harness, &tree.root)?;
        go(&mut harness, &tree.repo)?;
        enter(&mut harness, "again")?;
        jump(&mut harness, &tree.root)?;
        back(&mut harness)?;
        assert_eq!(spot(&mut harness).logical, tree.repo.join("again"));
        // The walk into again is a move too, from where the plain go left
        // the browser.
        back(&mut harness)?;
        assert_eq!(spot(&mut harness).logical, tree.repo);
        back(&mut harness)?;
        assert_eq!(spot(&mut harness).logical, tree.root);
        back(&mut harness)?;
        assert_eq!(spot(&mut harness).logical, tree.repo.join("plans"));
        Ok(())
    }

    #[test]
    fn the_link_target_shows_the_physical_place() -> anyhow::Result<()> {
        let tree = linked()?;
        let mut harness = browser(&tree.repo, 80, 12)?;
        go_to_target(&mut harness)?;
        assert_eq!(last_notice(&harness).as_deref(), Some("not within a link"));
        assert_eq!(spot(&mut harness).current, tree.repo, "nothing moves");

        enter(&mut harness, "plans")?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "a.md".into())?;
            browser.focus_view(context)
        })?;
        go_to_target(&mut harness)?;
        let physical = spot(&mut harness);
        assert_eq!(physical.current, tree.store);
        assert_eq!(physical.logical, tree.store);
        assert_eq!(physical.selected, "a.md");
        assert_eq!(physical.parent, tree.root.join("central/proj"));
        assert!(
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                Ok(browser.view_focused(context))
            })?,
            "the view keeps the keys"
        );

        back(&mut harness)?;
        assert_eq!(spot(&mut harness).logical, tree.repo.join("plans"));
        forward(&mut harness)?;
        assert_eq!(spot(&mut harness).logical, tree.store);
        Ok(())
    }

    #[test]
    fn filesystem_root_shows_empty_parent_column_with_root_marker() -> anyhow::Result<()> {
        let mut harness = browser(Path::new("/"), 80, 12)?;
        harness.render()?;
        let (parent_empty, parent_selected, current_nonempty) =
            harness.with_root_widget(|browser: &mut FileSelect| {
                (
                    browser.parent.entries.is_empty(),
                    browser.parent_selected,
                    !browser.directory.entries.is_empty(),
                )
            });
        assert!(parent_empty, "parent listing is empty at /");
        assert_eq!(parent_selected, None, "nothing selected in parent at /");
        assert!(current_nonempty, "current listing shows root entries");
        let screen = harness.tbuf().lines().join("\n");
        assert!(
            screen.contains("<root>"),
            "parent column renders <root> marker:\n{screen}"
        );
        Ok(())
    }
}
